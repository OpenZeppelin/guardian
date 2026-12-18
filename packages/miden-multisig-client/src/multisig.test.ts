import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { isProposalActionable, type Proposal, type ProposalType } from './types/proposal.js';
import type { ProcedureName } from './procedures.js';
import { Multisig } from './multisig.js';
import {
  GuardianExecutionRefusedError,
  LocalExecutionRequiredError,
  ProposalNotHeldLocallyError,
} from './multisig/guardianExecution.js';
import {
  GuardianMixedSchemesUnsupportedError,
  KeySchemeMismatchError,
  SignerSchemeMismatchError,
} from './account/signers.js';
import {
  GuardianHttpClient,
  GuardianHttpError,
  type ProposalExecution,
  type Signer,
} from '@openzeppelin/guardian-client';
import { BoundBlockMismatchError } from './multisig/authArgErrors.js';
import { GuardianExecutionInDoubtError } from './multisig/executionDoubt.js';
import { UnkeptPendingTransactionError } from './multisig/pendingExecution.js';
import { ApprovalConfig } from './multisig/approvalConfig.js';
import {
  buildUpdateProcedureThresholdTransactionRequest,
  buildUpdateGuardianTransactionRequest,
  buildUpdateSignersTransactionRequest,
  executeForSummaryAtTip,
  isStaleChainError,
  prepareTipExecution,
  requestBoundBlockNum,
  syncToBoundBlock,
  summaryApprovalExpirationBlockNum,
  summaryBoundBlockNum,
  summarySalt,
} from './transaction.js';

const {
  mockRpcGetAccountDetails,
  mockAccountDeserialize,
  mockDetectConfig,
  mockNoteFileDeserialize,
  mockGetSignerCommitments,
  mockGetGuardianCommitment,
  mockImportNotesFromProposals,
  mockBackfillPublicNotesByTag,
  mockNoteDeserialize,
  mockCreateClient,
} = vi.hoisted(() => ({
  mockRpcGetAccountDetails: vi.fn(),
  mockAccountDeserialize: vi.fn(),
  mockDetectConfig: vi.fn(),
  mockNoteFileDeserialize: vi.fn(),
  mockGetSignerCommitments: vi.fn(),
  mockGetGuardianCommitment: vi.fn(),
  mockImportNotesFromProposals: vi.fn(),
  mockBackfillPublicNotesByTag: vi.fn(),
  mockNoteDeserialize: vi.fn(),
  mockCreateClient: vi.fn(async () => {
    throw new Error("opened a second WASM client over the caller's store");
  }),
}));

vi.mock('./recovery/proposalNoteImport.js', async (importOriginal) => {
  const actual =
    await importOriginal<typeof import('./recovery/proposalNoteImport.js')>();
  return {
    ...actual,
    importNotesFromProposals: mockImportNotesFromProposals,
  };
});

const { mockEnsureNotesAuthenticated } = vi.hoisted(() => ({
  mockEnsureNotesAuthenticated: vi.fn(async () => undefined),
}));
vi.mock('./transaction/noteAuthentication.js', () => ({
  ensureNotesAuthenticated: mockEnsureNotesAuthenticated,
}));

vi.mock('./recovery/publicNoteBackfill.js', () => ({
  backfillPublicNotesByTag: mockBackfillPublicNotesByTag,
}));

const {
  MOCK_CHAIN_ANCHOR_B64,
  MOCK_SALT_HEX,
  MOCK_BOUND_BLOCK_NUM,
} = vi.hoisted(() => {
  const MOCK_CHAIN_ANCHOR_B64 = 'bW9jay1jaGFpbi1hbmNob3I=';
  // A rebuildable proposal carries its salt as well as its bound block: the request declares
  // the salt and miden-client commits it into the auth arg, so the summary holds a
  // commitment that cannot be inverted back to it. Same value the `summarySalt` mock
  // returns, so pinning it here changes no expectation downstream.
  const MOCK_SALT_HEX = '0x' + 'd'.repeat(64);
  const MOCK_BOUND_BLOCK_NUM = 4242;
  return {
    MOCK_CHAIN_ANCHOR_B64,
    MOCK_SALT_HEX,
    MOCK_BOUND_BLOCK_NUM,
  };
});

// Mock the Miden SDK
vi.mock('@miden-sdk/miden-sdk', () => ({
  // A tripwire: the SDK must never open a second client over the caller's store.
  WasmWebClient: {
    createClient: mockCreateClient,
  },
  Account: {
    deserialize: mockAccountDeserialize,
  },
  AccountId: {
    fromHex: vi.fn((hex: string) => ({ toString: () => hex })),
  },
  NoteType: {
    Private: 0,
    Public: 1,
  },
  NoteExportFormat: {
    Id: 0,
    Full: 1,
    Details: 2,
  },
  NoteFile: {
    deserialize: mockNoteFileDeserialize,
    fromInputNote: vi.fn((inputNote: unknown) => ({
      kind: 'full',
      inputNote,
      serialize: () => new Uint8Array([1]),
    })),
    fromExpectedNote: vi.fn((details: unknown, tag: unknown, afterBlockNum: number) => ({
      kind: 'expected',
      details,
      tag,
      afterBlockNum,
      serialize: () => new Uint8Array([2]),
    })),
  },
  InputNote: {
    authenticated: vi.fn((note: unknown, proof: unknown) => ({ note, proof })),
  },
  NoteDetails: vi.fn().mockImplementation(function (assets: unknown, recipient: unknown) {
    return { assets, recipient };
  }),
  Note: {
    deserialize: mockNoteDeserialize,
  },
  TransactionSummary: {
    // Input-sensitive: 4-byte summary data commits to 0xdd…, so a test can
    // model a second, non-aliasing proposal alongside the shared 0xcc…
    // commitment every 3-byte ('AQID') summary produces.
    deserialize: vi.fn((bytes: Uint8Array) => ({
      toCommitment: () => ({
        toHex: () => (bytes.length === 4 ? '0x' + 'd'.repeat(64) : '0x' + 'c'.repeat(64)),
      }),
      blockCommitment: () => ({
        toHex: () => '0x' + 'b'.repeat(64),
      }),
      userParams: () => [0, 0, 0, 1, 2, 3, 4],
      expirationDelta: () => 0,
      serialize: () => new Uint8Array([1, 2, 3]),
    })),
  },
  Word: {
    fromHex: vi.fn((hex: string) => ({
      toHex: () => hex,
      toFelts: () => [1, 2, 3, 4],
    })),
  },
  Signature: {
    deserialize: vi.fn().mockReturnValue({
      toPreparedSignature: () => [1, 2, 3],
    }),
  },
  TransactionRequest: {
    deserialize: vi.fn().mockReturnValue({}),
  },
  AdviceMap: vi.fn().mockImplementation(function () {
    return {
      insert: vi.fn(),
    };
  }),
  FeltArray: vi.fn().mockImplementation(function (arr: any[]) {
    return arr;
  }),
  Poseidon2: {
    hashElements: vi.fn().mockReturnValue({
      toHex: () => '0x' + 'e'.repeat(64),
    }),
  },
  Endpoint: vi.fn().mockImplementation(function (url: string) {
    return { url };
  }),
  RpcClient: vi.fn().mockImplementation(function () {
    return {
      getAccountDetails: mockRpcGetAccountDetails,
    };
  }),
}));

// The consume-notes v2 binding path rebuilds the request from embedded
// notes; stub the builder so re-execution can run under the mocked SDK.
vi.mock('./transaction/consumeNotes.js', () => ({
  buildConsumeNotesTransactionRequestFromNotes: vi.fn(async () => ({
    request: {},
    salt: { toHex: () => '0x' + 'd'.repeat(64) },
  })),
}));

// Mock transaction module
vi.mock('./transaction.js', () => ({
  executeForSummaryAtTip: vi.fn(),
  prepareTipExecution: vi.fn(),
  syncToBoundBlock: vi.fn(),
  isStaleChainError: vi.fn(() => false),
  requestBoundBlockNum: vi.fn(() => MOCK_BOUND_BLOCK_NUM),
  summaryBoundBlockNum: vi.fn(() => MOCK_BOUND_BLOCK_NUM),
  summarySalt: vi.fn(() => ({
    toHex: () => MOCK_SALT_HEX,
  })),
  summaryApprovalExpirationBlockNum: vi.fn(() => undefined),
  buildUpdateSignersTransactionRequest: vi.fn().mockResolvedValue({
    request: {},
    salt: { toHex: () => '0x' + 'd'.repeat(64) },
    configHash: { toHex: () => '0x' + 'e'.repeat(64) },
  }),
  buildUpdateProcedureThresholdTransactionRequest: vi.fn().mockResolvedValue({
    request: {},
    salt: { toHex: () => '0x' + 'd'.repeat(64) },
    configHash: { toHex: () => '0x' + 'e'.repeat(64) },
  }),
  buildUpdateGuardianTransactionRequest: vi.fn().mockResolvedValue({
    request: {},
    salt: { toHex: () => '0x' + 'd'.repeat(64) },
  }),
  buildConsumeNotesTransactionRequest: vi.fn().mockResolvedValue({
    request: {},
    salt: { toHex: () => '0x' + 'd'.repeat(64) },
  }),
  buildP2idTransactionRequest: vi.fn().mockResolvedValue({
    request: {},
    salt: { toHex: () => '0x' + 'd'.repeat(64) },
  }),
  buildP2idNoteFromMetadata: vi.fn().mockReturnValue({
    id: () => ({ toString: () => '0x' + 'ab'.repeat(32) }),
  }),
  // Mirrors the real implementations against the mocked NoteType values
  // (Private = 0, Public = 1).
  parseP2idNoteType: vi.fn((value?: string) => {
    if (value === undefined || value === 'public') return 1;
    if (value === 'private') return 0;
    throw new Error(`unsupported metadata.noteType '${value}': expected 'public' or 'private'`);
  }),
  p2idNoteTypeToMetadata: vi.fn((noteType?: number) => (noteType === 0 ? 'private' : undefined)),
}));

vi.mock('./utils/signature.js', async () => {
  const actual = await vi.importActual<typeof import('./utils/signature.js')>('./utils/signature.js');
  return {
    ...actual,
    buildSignatureAdviceEntry: vi.fn().mockImplementation((signerCommitment: { toHex?: () => string }) => ({
      key: { toHex: () => signerCommitment.toHex ? signerCommitment.toHex() : '0x' + 'f'.repeat(64) },
      values: [1, 2, 3],
    })),
    signatureHexToBytes: vi.fn((hex: string) => new Uint8Array([0, 1, 2, 3])),
    // These tests use synthetic signature bytes to exercise advice routing;
    // recoverability is covered by tests/ecdsa-advice-encoding.test.ts.
    assertEcdsaSignatureRecoverable: vi.fn(),
  };
});

vi.mock('./utils/encoding.js', async () => {
  const actual = await vi.importActual<typeof import('./utils/encoding.js')>('./utils/encoding.js');
  return {
    ...actual,
    normalizeHexWord: vi.fn((hex: string) => '0x' + hex.replace(/^0x/i, '').toLowerCase().padStart(64, '0')),
  };
});

// Keep the real assertCompleteDetectedConfig so refreshConfigFromAccount's
// fail-closed validation is exercised. Fixtures that do not spell out
// `signers` read every approver (and the guardian) as Falcon.
vi.mock('./inspector.js', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./inspector.js')>();
  return {
    ...actual,
    AccountInspector: {
      fromAccount: (account: unknown) => {
        const detected = mockDetectConfig(account);
        if (!detected || detected.signers) {
          return detected;
        }
        return {
          ...detected,
          signers: detected.signerCommitments.map((commitment: string) => ({
            commitment,
            scheme: 'falcon',
          })),
          guardianScheme: detected.guardianScheme ?? 'falcon',
        };
      },
      getSignerPublicKeyCommitments: mockGetSignerCommitments,
      getGuardianPublicKeyCommitment: mockGetGuardianCommitment,
    },
  };
});

// Mock fetch for GUARDIAN client
const mockFetch = vi.fn();
vi.stubGlobal('fetch', mockFetch);

const MIDEN_RPC_ENDPOINT = 'https://rpc.devnet.miden.io';

// The commitment of the default account snapshot: the state an execution
// runs on when the store holds no newer record, and the base the fixtures
// have GUARDIAN pin proposals to.
const LOCAL_ACCOUNT_COMMITMENT = '0x' + 'b'.repeat(64);

/** The bodies the client posted to the GUARDIAN route ending in `path`. */
function pushesTo(path: string): any[] {
  return mockFetch.mock.calls
    .filter(([url]) => String(url).endsWith(path))
    .map(([, init]) => JSON.parse((init as RequestInit).body as string));
}

/** The execution pushes (`POST /delta`) the client made. */
function executionPushes(): any[] {
  return pushesTo('/delta');
}

/**
 * A proposal as GUARDIAN serves it (`GET /delta/proposal`), pinned to
 * `prevCommitment`: what the pinned-base check reads before executing.
 */
function servedProposal(prevCommitment: string = LOCAL_ACCOUNT_COMMITMENT, nonce = 1): any {
  return {
    ok: true,
    json: async () => ({
      account_id: '0x' + 'a'.repeat(30),
      nonce,
      prev_commitment: prevCommitment,
      delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
      status: {
        status: 'pending',
        timestamp: '2024-01-01T00:00:00Z',
        proposer_id: '0x' + 'a'.repeat(64),
        cosigner_sigs: [],
      },
    }),
  };
}

/** A GUARDIAN refusal (`ok: false`) with a stable error code. */
function guardianRefusal(status: number, code: string): any {
  return {
    ok: false,
    status,
    statusText: 'refused',
    headers: new Headers(),
    text: async () =>
      JSON.stringify({ code, message: `GUARDIAN refused: ${code}`, meta: { retryable: false } }),
  };
}

/**
 * Make the store's account carry `config`: execution reads the signer config
 * from the store, so a test that builds the multisig with one config must
 * hold the same config in the store it executes on.
 */
function storeHoldsConfig(config: {
  threshold: number;
  signerCommitments: string[];
  guardianCommitment: string;
  // Omitted, the inspector mock reads every approver and the guardian as Falcon.
  signers?: Array<{ commitment: string; scheme: 'falcon' | 'ecdsa' }>;
  guardianScheme?: 'falcon' | 'ecdsa';
}): void {
  mockDetectConfig.mockReturnValue({
    threshold: config.threshold,
    numSigners: config.signerCommitments.length,
    signerCommitments: config.signerCommitments,
    guardianCommitment: config.guardianCommitment,
    vaultBalances: [],
    procedureThresholds: new Map(),
    ...(config.signers ? { signers: config.signers } : {}),
    ...(config.guardianScheme ? { guardianScheme: config.guardianScheme } : {}),
  });
}

const falconSpec = (commitment: string) => ({ commitment, scheme: 'falcon' as const });
const ecdsaSpec = (commitment: string) => ({ commitment, scheme: 'ecdsa' as const });

function mockedAccount(commitmentHex: string, nonce = 0): any {
  return {
    commitment: () => ({
      toHex: () => commitmentHex,
    }),
    to_commitment: () => ({
      toHex: () => commitmentHex,
    }),
    nonce: () => ({
      asInt: () => BigInt(nonce),
    }),
  };
}

describe('Multisig', () => {
  let guardian: GuardianHttpClient;
  let mockSigner: Signer;
  let mockAccount: any;
  let mockWebClient: any;

  function createTestMultisig(
    config: ConstructorParameters<typeof Multisig>[1],
    signer: Signer = mockSigner,
    accountId?: string,
    proverConfig?: ConstructorParameters<typeof Multisig>[7],
  ): Multisig {
    return new Multisig(
      mockAccount,
      config,
      guardian,
      signer,
      mockWebClient,
      accountId,
      MIDEN_RPC_ENDPOINT,
      proverConfig,
    );
  }

  beforeEach(() => {
    mockFetch.mockReset();
    vi.mocked(executeForSummaryAtTip).mockResolvedValue({
      toCommitment: () => ({
        toHex: () => '0x' + 'c'.repeat(64),
      }),
      serialize: () => new Uint8Array([1, 2, 3]),
    } as any);
    vi.mocked(prepareTipExecution).mockResolvedValue(undefined);
    vi.mocked(syncToBoundBlock).mockResolvedValue(undefined);
    vi.mocked(isStaleChainError).mockImplementation(() => false);
    mockRpcGetAccountDetails.mockReset();
    mockAccountDeserialize.mockReset();
    mockRpcGetAccountDetails.mockResolvedValue({
      commitment: () => ({
        toHex: () => '0x' + 'b'.repeat(64),
      }),
    });
    mockAccountDeserialize.mockReturnValue(mockedAccount('0x' + 'b'.repeat(64), 1));
    mockDetectConfig.mockReset();
    mockDetectConfig.mockReturnValue({
      threshold: 1,
      numSigners: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
      vaultBalances: [],
      procedureThresholds: new Map(),
    });

    guardian = new GuardianHttpClient('http://localhost:3000');

    mockSigner = {
      commitment: '0x' + '1'.repeat(64),
      publicKey: '0x' + '2'.repeat(64),
      scheme: 'falcon',
      signAccountIdWithTimestamp: vi.fn().mockResolvedValue('0x' + 'a'.repeat(128)),
      signRequest: vi.fn().mockReturnValue('0x' + 'a'.repeat(128)),
      signCommitment: vi.fn().mockReturnValue('0x' + 'b'.repeat(128)),
    };

    guardian.setSigner(mockSigner);
    vi.mocked(summarySalt).mockReturnValue({ toHex: () => MOCK_SALT_HEX } as never);
    vi.mocked(summaryBoundBlockNum).mockReturnValue(MOCK_BOUND_BLOCK_NUM);
    vi.mocked(requestBoundBlockNum).mockReturnValue(MOCK_BOUND_BLOCK_NUM);

    mockAccount = {
      id: () => ({
        toString: () => '0x' + 'a'.repeat(30),
        prefix: () => ({ asInt: () => BigInt(1) }),
        suffix: () => ({ asInt: () => BigInt(2) }),
      }),
      serialize: () => new Uint8Array([1, 2, 3]),
      to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      // A fresh account: the proposal-nonce default labels with nonce 1.
      nonce: () => ({ asInt: () => BigInt(0) }),
    };

    // The `MidenClient` surface the SDK is allowed to reach. The four
    // pipeline stages below only back `transactions.executeRequest`'s handle.
    mockWebClient = {
      getSyncHeight: vi.fn().mockResolvedValue(0),
      sync: vi.fn(),
      syncChain: vi.fn(),
      defaultProver: null,
      executeTransaction: vi.fn(),
      proveTransaction: vi.fn(),
      submitProvenTransaction: vi.fn(),
      applyTransaction: vi.fn(),
      transactions: {
        executeRequest: vi.fn(),
      },
      accounts: {
        get: vi.fn().mockResolvedValue(null),
        insert: vi.fn(),
      },
      notes: {
        get: vi.fn().mockResolvedValue(null),
        listSent: vi.fn().mockResolvedValue([]),
        listAvailable: vi.fn().mockResolvedValue([]),
        import: vi.fn(),
        export: vi.fn(),
      },
      settings: {
        get: vi.fn().mockResolvedValue(null),
        set: vi.fn().mockResolvedValue(undefined),
        remove: vi.fn().mockResolvedValue(undefined),
      },
    };
    mockWebClient.transactions.executeRequest.mockImplementation(
      async (accountId: unknown, request: unknown) => {
        const result = await mockWebClient.executeTransaction(accountId, request);
        return {
          result,
          prove: async (options?: { prover?: unknown }) => {
            const proof = options?.prover === undefined
              ? await mockWebClient.proveTransaction(result)
              : await mockWebClient.proveTransaction(result, options.prover);
            return {
              proof,
              result,
              submit: async () => {
                const blockNumber = await mockWebClient.submitProvenTransaction(proof, result);
                return {
                  blockNumber,
                  result,
                  apply: () => mockWebClient.applyTransaction(result, blockNumber),
                };
              },
            };
          },
        };
      },
    );
  });

  describe('constructor', () => {
    it('should create Multisig with account', () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      expect(multisig.threshold).toBe(2);
      expect(multisig.signerCommitments).toEqual(config.signerCommitments);
      expect(multisig.guardianCommitment).toBe(config.guardianCommitment);
      expect(multisig.account).toBe(mockAccount);
    });

    it('should create Multisig with explicit accountId override', () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const accountId = '0x' + 'd'.repeat(30);
      const multisig = createTestMultisig(config, mockSigner, accountId);

      expect(multisig.account).toBe(mockAccount);
      expect(multisig.accountId).toBe(accountId);
    });

    it('should reject a missing Miden RPC endpoint immediately', () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      expect(
        () => new Multisig(
          mockAccount,
          config,
          guardian,
          mockSigner,
          mockWebClient,
          undefined,
          undefined as unknown as string
        )
      ).toThrow('missing required configuration: midenRpcEndpoint');
    });
  });

  describe('accountId', () => {
    it('should return account ID from account', () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      expect(multisig.accountId).toBe('0x' + 'a'.repeat(30));
    });

    it('should return provided account ID when constructor override is set', () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const accountId = '0x' + 'e'.repeat(30);
      const multisig = createTestMultisig(config, mockSigner, accountId);
      expect(multisig.accountId).toBe(accountId);
    });
  });

  describe('history (issue #413)', () => {
    it('delegates to the guardian client with the account id and options', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      const page = {
        entries: [
          {
            nonce: 3,
            status: 'canonical' as const,
            timestamp: '2026-08-01T12:00:03Z',
            newCommitment: '0x' + 'b'.repeat(64),
            inputNotes: [],
            outputNotes: [],
            decodeWarnings: [],
          },
        ],
        nextCursor: 'cursor-token',
      };
      const spy = vi.spyOn(guardian, 'getDeltaHistory').mockResolvedValue(page);

      const result = await multisig.deltaHistory({ limit: 5, cursor: 'prev' });

      expect(result).toBe(page);
      expect(spy).toHaveBeenCalledWith('0x' + 'a'.repeat(30), { limit: 5, cursor: 'prev' });
    });
  });

  describe('recoverNotes wiring', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it("wires the strategies with this client's endpoint, rpc settings, and a pre-backfill chain sync", async () => {
      const multisig = createTestMultisig(config);
      const outcomes = [{ identifier: '0x1', source: 'proposal', status: 'imported' }];
      mockImportNotesFromProposals.mockResolvedValue(outcomes);
      const report = {
        scannedFrom: 5,
        scannedTo: 9,
        discovered: 0,
        skippedPrivate: 0,
        skippedIrrelevant: 0,
        skippedUnscreenable: 0,
        outcomes: [],
        uncovered: [],
        retryable: false,
      };
      mockBackfillPublicNotesByTag.mockResolvedValue(report);
      const proposalsSpy = vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockWebClient.syncChain = vi.fn().mockResolvedValue(undefined);

      const result = await multisig.recoverNotes({
        transportDrain: false,
        syncAfter: false,
        fromBlock: 5,
        toBlock: 9,
      });

      expect(proposalsSpy).toHaveBeenCalledWith('0x' + 'a'.repeat(30));
      expect(mockImportNotesFromProposals).toHaveBeenCalledWith(mockWebClient, [], {
        midenRpcEndpoint: MIDEN_RPC_ENDPOINT,
        // Reuses the client's resolved retry budget (default: 2 attempts).
        rpc: { retry: { maxAttempts: 2 } },
      });
      // A store that has never seen the chain cannot import proofs, so the
      // backfill strategy syncs the chain state first.
      expect(mockWebClient.syncChain).toHaveBeenCalled();
      expect(mockBackfillPublicNotesByTag).toHaveBeenCalledWith(mockWebClient, {
        accountId: '0x' + 'a'.repeat(30),
        midenRpcEndpoint: MIDEN_RPC_ENDPOINT,
        rpc: { retry: { maxAttempts: 2 } },
        fromBlock: 5,
        toBlock: 9,
      });
      expect(result.proposalImport).toEqual(outcomes);
      expect(result.backfill).toBe(report);
      expect(result.problems).toEqual([]);
    });

    it('omits unset block bounds so the backfill genesis/tip defaults apply', async () => {
      const multisig = createTestMultisig(config);
      mockBackfillPublicNotesByTag.mockResolvedValue({ outcomes: [] } as never);
      mockWebClient.syncChain = vi.fn().mockResolvedValue(undefined);

      await multisig.recoverNotes({
        transportDrain: false,
        proposalImport: false,
        syncAfter: false,
      });

      const options = mockBackfillPublicNotesByTag.mock.calls.at(-1)?.[1] as object;
      expect('fromBlock' in options).toBe(false);
      expect('toBlock' in options).toBe(false);
    });

    it('merges a listing delta with the cached proposal it aliases: listing nonce wins, cached metadata is inherited', async () => {
      // The listing computes each delta's id from its summary; when that id
      // matches a cached proposal, the factory reuses the cached metadata
      // while the listing's nonce wins — and the merged proposal must still
      // clear the stale-nonce filter on the listing nonce, not the cached
      // one. This is the branch the pre-switch import crosses when the
      // GUARDIAN re-serves a proposal this client already knows.
      const cachedId = '0x' + 'c'.repeat(64);
      const accountWithNonce = {
        ...mockAccount,
        nonce: () => ({ asInt: () => BigInt(1) }),
      };
      const multisig = new Multisig(
        accountWithNonce,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        MIDEN_RPC_ENDPOINT,
      );
      (multisig as any).proposals.set(cachedId, {
        id: cachedId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });
      // 'AQID' (3 bytes) computes the cached id; the listing serves it at
      // nonce 2 (above the account's nonce 1) with no metadata of its own.
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([
        {
          accountId: multisig.accountId,
          nonce: 2,
          prevCommitment: '0x' + 'b'.repeat(64),
          deltaPayload: { txSummary: { data: 'AQID' }, signatures: [], metadata: {} },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposerId: '0x' + 'a'.repeat(64),
            cosignerSigs: [],
          },
        },
      ] as never);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);

      const result = await multisig.recoverNotes({
        transportDrain: false,
        publicBackfill: false,
        syncAfter: false,
      });

      expect(result.problems).toEqual([]);
      expect(mockImportNotesFromProposals).toHaveBeenCalledWith(
        mockWebClient,
        [
          expect.objectContaining({
            id: cachedId,
            nonce: 2,
            metadata: expect.objectContaining({ proposalType: 'switch_guardian' }),
          }),
        ],
        expect.objectContaining({ midenRpcEndpoint: MIDEN_RPC_ENDPOINT }),
      );
    });

    it.each([
      ['keeps', true],
      ['drops', false],
    ])('%s a listed proposal at the account nonce when its recorded transaction is pending: %s', async (_label, recorded) => {
      const cachedId = '0x' + 'c'.repeat(64);
      const multisig = new Multisig(
        { ...mockAccount, nonce: () => ({ asInt: () => BigInt(1) }) },
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        MIDEN_RPC_ENDPOINT,
      );
      (multisig as any).proposals.set(cachedId, {
        id: cachedId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([
        {
          accountId: multisig.accountId,
          nonce: 1,
          prevCommitment: '0x' + 'b'.repeat(64),
          deltaPayload: { txSummary: { data: 'AQID' }, signatures: [], metadata: {} },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposerId: '0x' + 'a'.repeat(64),
            cosignerSigs: [],
          },
        },
      ] as never);
      const find = vi
        .spyOn((multisig as any).pendingExecutions, 'find')
        .mockResolvedValue(recorded ? ({ id: () => ({ toHex: () => '0x' }) } as never) : undefined);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);

      await multisig.recoverNotes({ transportDrain: false, publicBackfill: false, syncAfter: false });

      expect(find).toHaveBeenCalledWith(cachedId);
      const imported = mockImportNotesFromProposals.mock.calls.at(-1)?.[1] as Proposal[];
      expect(imported.map((proposal) => proposal.id)).toEqual(recorded ? [cachedId] : []);
    });

    it.each([
      ['keeps', true],
      ['skips', false],
    ])(
      '%s a recorded proposal approved by a signer its transaction removes when the signers before it are kept: %s',
      async (_label, keptSigners) => {
        const removedSigner = '0x' + 'd'.repeat(64);
        const multisig = new Multisig(
          { ...mockAccount, nonce: () => ({ asInt: () => BigInt(1) }) },
          config,
          guardian,
          mockSigner,
          mockWebClient,
          undefined,
          MIDEN_RPC_ENDPOINT,
        );
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([
          {
            accountId: multisig.accountId,
            nonce: 1,
            prevCommitment: '0x' + 'b'.repeat(64),
            deltaPayload: {
              txSummary: { data: 'AQID' },
              signatures: [],
              metadata: {
                proposalType: 'switch_guardian',
                boundBlockNum: MOCK_BOUND_BLOCK_NUM,
                salt: MOCK_SALT_HEX,
                newGuardianPubkey: '0x' + '1'.repeat(64),
                newGuardianEndpoint: 'http://new-guardian.com',
              },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposerId: removedSigner,
              cosignerSigs: [
                {
                  signerId: removedSigner,
                  signature: { scheme: 'falcon', signature: '0x' + 'f'.repeat(128) },
                  timestamp: '2024-01-01T00:00:00Z',
                },
              ],
            },
          },
        ] as never);
        vi.spyOn((multisig as any).pendingExecutions, 'find').mockResolvedValue({
          id: () => ({ toHex: () => '0x' }),
        } as never);
        const approvalConfigsAt = vi
          .spyOn((multisig as any).pendingExecutions, 'approvalConfigsAt')
          .mockResolvedValue(
            new Map(
              keptSigners
                ? [[1, new ApprovalConfig([...config.signerCommitments, removedSigner], 2, new Map())]]
                : [],
            ),
          );
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);

        const result = await multisig.recoverNotes({ transportDrain: false, publicBackfill: false, syncAfter: false });

        expect(approvalConfigsAt).toHaveBeenCalledWith([{ id: expect.any(String), nonce: 1 }]);
        const imported = mockImportNotesFromProposals.mock.calls.at(-1)?.[1] as Proposal[];
        expect(imported).toHaveLength(keptSigners ? 1 : 0);
        expect(result.proposalImport?.some((outcome) => outcome.status === 'invalid')).toBe(!keptSigners);
      },
    );

    it.each([
      ['lists', true],
      ['fails', false],
    ])(
      'syncProposals %s a recorded proposal approved by a signer its transaction removes when the signers before it are kept: %s',
      async (_label, keptSigners) => {
        const removedSigner = '0x' + 'd'.repeat(64);
        const multisig = new Multisig(
          { ...mockAccount, nonce: () => ({ asInt: () => BigInt(1) }) },
          config,
          guardian,
          mockSigner,
          mockWebClient,
          undefined,
          MIDEN_RPC_ENDPOINT,
        );
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([
          {
            accountId: multisig.accountId,
            nonce: 1,
            prevCommitment: '0x' + 'b'.repeat(64),
            deltaPayload: {
              txSummary: { data: 'AQID' },
              signatures: [],
              metadata: {
                proposalType: 'switch_guardian',
                boundBlockNum: MOCK_BOUND_BLOCK_NUM,
                salt: MOCK_SALT_HEX,
                newGuardianPubkey: '0x' + '1'.repeat(64),
                newGuardianEndpoint: 'http://new-guardian.com',
              },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposerId: removedSigner,
              cosignerSigs: [
                {
                  signerId: removedSigner,
                  signature: { scheme: 'falcon', signature: '0x' + 'f'.repeat(128) },
                  timestamp: '2024-01-01T00:00:00Z',
                },
              ],
            },
          },
        ] as never);
        vi.spyOn((multisig as any).pendingExecutions, 'find').mockResolvedValue({
          id: () => ({ toHex: () => '0x' }),
        } as never);
        const approvalConfigsAt = vi
          .spyOn((multisig as any).pendingExecutions, 'approvalConfigsAt')
          .mockResolvedValue(
            new Map(
              keptSigners
                ? [[1, new ApprovalConfig([...config.signerCommitments, removedSigner], 2, new Map())]]
                : [],
            ),
          );
        vi.spyOn(multisig as any, 'refreshConfigFromStore').mockResolvedValue(undefined);
        vi.spyOn(multisig as any, 'verifyProposalMetadataBinding').mockResolvedValue(undefined);

        const listing = multisig.syncProposals();

        if (keptSigners) {
          const listed = await listing;
          expect(listed).toHaveLength(1);
          expect(listed[0].status).toBe('pending');
        } else {
          await expect(listing).rejects.toThrow('Invalid server proposal signatures');
        }
        expect(approvalConfigsAt).toHaveBeenCalled();
      },
    );

    it('isolates a corrupt proposal as an invalid outcome instead of failing the step', async () => {
      const multisig = createTestMultisig(config);
      mockImportNotesFromProposals.mockResolvedValue([]);
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([
        // A payload that cannot even produce a proposal id: the listing must
        // skip it with a reason instead of throwing away the whole step.
        { nonce: 3, deltaPayload: { txSummary: { data: '!!! garbage !!!' } } },
      ] as never);

      const result = await multisig.recoverNotes({
        transportDrain: false,
        publicBackfill: false,
        syncAfter: false,
      });

      expect(result.problems).toEqual([]);
      expect(result.proposalImport).toHaveLength(1);
      expect(result.proposalImport?.[0]?.status).toBe('invalid');
      expect(result.proposalImport?.[0]?.identifier).toContain('nonce 3');
      // The healthy remainder (here: none) still reaches the import.
      expect(mockImportNotesFromProposals).toHaveBeenCalledWith(
        mockWebClient,
        [],
        expect.objectContaining({ midenRpcEndpoint: MIDEN_RPC_ENDPOINT }),
      );
    });
  });

  describe('signerCommitment', () => {
    it('should return signer commitment', () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      expect(multisig.signerCommitment).toBe(mockSigner.commitment);
    });
  });

  describe('getEffectiveThreshold', () => {
    const baseConfig = {
      threshold: 2,
      signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64), '0x' + 'd'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it('does not lower a P2ID transfer below the create_note threshold', () => {
      const multisig = createTestMultisig({
        ...baseConfig,
        procedureThresholds: [{ procedure: 'send_asset', threshold: 1 }],
      });
      expect(multisig.getEffectiveThreshold('p2id')).toBe(2);
    });

    it('takes the higher of the send_asset and create_note thresholds for a P2ID transfer', () => {
      const lowered = createTestMultisig({
        ...baseConfig,
        procedureThresholds: [
          { procedure: 'send_asset', threshold: 1 },
          { procedure: 'create_note', threshold: 1 },
        ],
      });
      expect(lowered.getEffectiveThreshold('p2id')).toBe(1);

      const raised = createTestMultisig({
        ...baseConfig,
        procedureThresholds: [
          { procedure: 'send_asset', threshold: 1 },
          { procedure: 'create_note', threshold: 3 },
        ],
      });
      expect(raised.getEffectiveThreshold('p2id')).toBe(3);
    });

    interface ThresholdVector {
      name: string;
      threshold: number;
      overrides: Record<string, number>;
      expected: Record<string, number>;
    }

    const vectors = JSON.parse(
      readFileSync(
        fileURLToPath(
          new URL('../../../fixtures/miden-multisig-client/threshold-vectors.json', import.meta.url),
        ),
        'utf8',
      ),
    ) as ThresholdVector[];

    for (const vector of vectors) {
      it(`matches the shared Rust threshold vector: ${vector.name}`, () => {
        const multisig = createTestMultisig({
          ...baseConfig,
          threshold: vector.threshold,
          procedureThresholds: Object.entries(vector.overrides).map(([procedure, threshold]) => ({
            procedure: procedure as ProcedureName,
            threshold,
          })),
        });
        for (const [proposalType, expected] of Object.entries(vector.expected)) {
          expect(multisig.getEffectiveThreshold(proposalType as ProposalType), proposalType).toBe(
            expected,
          );
        }
      });
    }
  });

  describe('relayCollectedApprovals', () => {
    const caller = '0x' + '1'.repeat(64);
    const other = '0x' + 'a'.repeat(64);
    const approval = (signerId: string, fill: string) => ({
      signerId,
      signature: { scheme: 'falcon' as const, signature: '0x' + fill.repeat(128) },
      timestamp: '2024-01-01T00:00:00Z',
    });
    const pending = (cosignerSigs: ReturnType<typeof approval>[]): any => ({
      status: { status: 'pending', timestamp: '2024-01-01T00:00:00Z', proposerId: caller, cosignerSigs },
    });
    const config = {
      threshold: 2,
      signerCommitments: [caller, other],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it("relays the caller's own approval first", async () => {
      const multisig = createTestMultisig(config);
      const theirs = approval(other, 'e');
      const mine = approval(caller, 'f');
      const sign = vi
        .spyOn(guardian, 'signDeltaProposal')
        .mockResolvedValueOnce(pending([mine]))
        .mockResolvedValueOnce(pending([mine, theirs]));

      await (multisig as any).relayCollectedApprovals('0x' + 'c'.repeat(64), [theirs, mine], pending([]));

      expect(sign.mock.calls.map(([request]) => request.signature)).toEqual([
        mine.signature,
        theirs.signature,
      ]);
    });

    it('stops when GUARDIAN stores a relayed approval under another signer', async () => {
      const multisig = createTestMultisig(config);
      const theirs = approval(other, 'e');
      vi.spyOn(guardian, 'signDeltaProposal').mockResolvedValueOnce(
        pending([{ ...theirs, signerId: caller }]),
      );

      await expect(
        (multisig as any).relayCollectedApprovals('0x' + 'c'.repeat(64), [theirs], pending([])),
      ).rejects.toThrow(/stored the relayed approval/);
    });
  });

  describe('getSignerPublicKeyCommitments (issue #306)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it('reads commitments from the store-backed account', async () => {
      const storeAccount = mockedAccount('0x' + 'b'.repeat(64), 1);
      mockWebClient.accounts.get.mockResolvedValueOnce(storeAccount);
      const expected = ['0x' + '1'.repeat(64), '0x' + '2'.repeat(64)];
      mockGetSignerCommitments.mockReturnValueOnce(expected);

      const multisig = createTestMultisig(config);
      const commitments = await multisig.getSignerPublicKeyCommitments();

      expect(commitments).toEqual(expected);
      expect(mockGetSignerCommitments).toHaveBeenCalledWith(storeAccount);
    });

    it('falls back to the account snapshot when the store has no record', async () => {
      mockWebClient.accounts.get.mockResolvedValueOnce(null);
      mockGetSignerCommitments.mockReturnValueOnce(['0x' + '3'.repeat(64)]);

      const multisig = createTestMultisig(config);
      await multisig.getSignerPublicKeyCommitments();

      expect(mockGetSignerCommitments).toHaveBeenCalledWith(mockAccount);
    });
  });

  describe('the supplied Miden client (issue #481)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it('does its store work through the supplied client and never opens another', async () => {
      mockWebClient.storeIdentifier = vi.fn().mockResolvedValue('MidenClientDB');
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      await multisig.syncState();
      await multisig.getStoreAccount();
      await multisig.getConsumableNotes();

      expect(mockWebClient.accounts.get).toHaveBeenCalledWith(multisig.accountId);
      expect(mockWebClient.accounts.insert).toHaveBeenCalledWith(
        expect.objectContaining({ overwrite: true }),
      );
      expect(mockWebClient.notes.listAvailable).toHaveBeenCalledTimes(1);
      expect(mockWebClient.storeIdentifier).not.toHaveBeenCalled();
      expect(mockCreateClient).not.toHaveBeenCalled();
    });
  });

  describe('getConsumableNotes', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    function inputNoteRecord(idHex: string | undefined, assets: Array<[string, bigint]>) {
      return {
        id: () => (idHex === undefined ? undefined : { toString: () => idHex }),
        details: () => ({
          assets: () => ({
            fungibleAssets: () =>
              assets.map(([faucetId, amount]) => ({
                faucetId: () => ({ toString: () => faucetId }),
                amount: () => amount,
              })),
          }),
        }),
      };
    }

    it("lists the notes the client screened as consumable now by this account, with their assets", async () => {
      const noteId = '0x' + '01'.repeat(32);
      mockWebClient.notes.listAvailable.mockResolvedValue([
        inputNoteRecord(noteId, [
          ['0x' + '5a'.repeat(15), 5n],
          ['0x' + '6b'.repeat(15), 7n],
        ]),
      ]);
      const multisig = createTestMultisig(config);

      const notes = await multisig.getConsumableNotes();

      // Block-locked and never-consumable notes are the client's call to leave out.
      expect(mockWebClient.notes.listAvailable).toHaveBeenCalledWith({ account: multisig.accountId });
      expect(notes).toEqual([
        {
          id: noteId,
          assets: [
            { faucetId: '0x' + '5a'.repeat(15), amount: 5n },
            { faucetId: '0x' + '6b'.repeat(15), amount: 7n },
          ],
        },
      ]);
    });

    it('skips a record that carries no note id', async () => {
      mockWebClient.notes.listAvailable.mockResolvedValue([
        inputNoteRecord(undefined, [['0x' + '5a'.repeat(15), 1n]]),
        inputNoteRecord('0x' + '02'.repeat(32), []),
      ]);
      const multisig = createTestMultisig(config);

      const notes = await multisig.getConsumableNotes();

      expect(notes).toEqual([{ id: '0x' + '02'.repeat(32), assets: [] }]);
    });

    it('returns an empty list when nothing is consumable', async () => {
      const multisig = createTestMultisig(config);

      await expect(multisig.getConsumableNotes()).resolves.toEqual([]);
    });

    it('surfaces a store failure', async () => {
      mockWebClient.notes.listAvailable.mockRejectedValue(new Error('store closed'));
      const multisig = createTestMultisig(config);

      await expect(multisig.getConsumableNotes()).rejects.toThrow('store closed');
    });
  });

  describe('getGuardianPublicKeyCommitment (issue #306)', () => {
    it('reads the guardian commitment from the store-backed account', async () => {
      const storeAccount = mockedAccount('0x' + 'b'.repeat(64), 1);
      mockWebClient.accounts.get.mockResolvedValueOnce(storeAccount);
      mockGetGuardianCommitment.mockReturnValueOnce('0x' + '4'.repeat(64));

      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });

      const commitment = await multisig.getGuardianPublicKeyCommitment();

      expect(commitment).toBe('0x' + '4'.repeat(64));
      expect(mockGetGuardianCommitment).toHaveBeenCalledWith(storeAccount);
    });
  });

  describe('fetchState', () => {
    it('should fetch account state from GUARDIAN', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'base64state' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      const state = await multisig.fetchState();

      expect(state.accountId).toBe('0x' + 'a'.repeat(30));
      expect(state.commitment).toBe('0x' + 'b'.repeat(64));
      expect(state.stateDataBase64).toBe('base64state');
    });
  });

  describe('syncState', () => {
    it('should overwrite local state when account is missing locally', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValueOnce(null);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      const result = await multisig.syncState();

      expect(result.source).toBe('guardian');
      // GUARDIAN's state lands in the caller's own client, the one that goes on
      // to execute and apply against it.
      expect(mockWebClient.accounts.insert).toHaveBeenCalledTimes(1);
      expect(mockWebClient.accounts.insert).toHaveBeenCalledWith({
        account: mockAccountDeserialize.mock.results[0]?.value,
        overwrite: true,
      });
      expect(mockRpcGetAccountDetails).toHaveBeenCalledTimes(1);
      // No local account means no nonce to compare: the pre-check is skipped.
      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(String(mockFetch.mock.calls[0][0])).toContain('/state?');
    });

    it('should overwrite local state when incoming commitment matches on-chain commitment', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'a'.repeat(64), 0));
      mockRpcGetAccountDetails.mockResolvedValueOnce({
        commitment: () => ({
          toHex: () => '0x' + 'b'.repeat(64),
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      const result = await multisig.syncState();

      expect(result.source).toBe('guardian');
      expect(mockWebClient.accounts.insert).toHaveBeenCalledTimes(1);
      expect(String(mockFetch.mock.calls[0][0])).toContain('/state/nonce?');
      expect(String(mockFetch.mock.calls[1][0])).toContain('/state?');
    });

    it('refreshes multisig config from the local account when GUARDIAN is not ahead', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'b'.repeat(64), 0));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 0,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      mockDetectConfig.mockReturnValueOnce({
        threshold: 2,
        numSigners: 2,
        signerCommitments: ['0x' + '1'.repeat(64), '0x' + '2'.repeat(64)],
        guardianCommitment: '0x' + 'd'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      });

      const result = await multisig.syncState();

      expect(result).toEqual({ source: 'local', localNonce: 0n, guardianNonce: 0n });
      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(String(mockFetch.mock.calls[0][0])).toContain('/state/nonce?');
      expect(multisig.threshold).toBe(2);
      expect(multisig.signerCommitments).toEqual([
        '0x' + '1'.repeat(64),
        '0x' + '2'.repeat(64),
      ]);
      expect(multisig.guardianCommitment).toBe('0x' + 'd'.repeat(64));
      expect(mockWebClient.accounts.insert).not.toHaveBeenCalled();
    });

    it('keeps the previous config when a refresh reads an incomplete signer set (issue #306 review)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));

      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'b'.repeat(64), 0));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 0,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      // Storage reports 3 signers but only 1 entry was readable: adopting
      // this would let membership proposals rewrite the on-chain set without
      // the omitted keys. The refresh must keep the previous config instead.
      mockDetectConfig.mockReturnValueOnce({
        threshold: 2,
        numSigners: 3,
        signerCommitments: ['0x' + '1'.repeat(64)],
        guardianCommitment: '0x' + 'd'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      });

      await multisig.syncState();

      expect(multisig.threshold).toBe(1);
      expect(multisig.signerCommitments).toEqual(['0x' + 'a'.repeat(64)]);
      expect(multisig.guardianCommitment).toBe('0x' + 'c'.repeat(64));
    });

    it('should overwrite local state when account is not found on-chain', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'a'.repeat(64), 0));
      mockRpcGetAccountDetails.mockRejectedValueOnce(
        new Error('No account header record found for given ID')
      );
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      await multisig.syncState();

      expect(mockWebClient.accounts.insert).toHaveBeenCalledTimes(1);
    });

    it('should throw when incoming commitment does not match on-chain commitment', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'a'.repeat(64), 0));
      mockAccountDeserialize.mockReturnValueOnce(mockedAccount('0x' + 'b'.repeat(64), 1));
      mockRpcGetAccountDetails.mockResolvedValueOnce({
        commitment: () => ({
          toHex: () => '0x' + 'c'.repeat(64),
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      await expect(multisig.syncState()).rejects.toThrow('Refusing to overwrite local state');
      expect(mockWebClient.accounts.insert).not.toHaveBeenCalled();
    });

    it('keeps local state and refreshes config from it when GUARDIAN nonce is behind local', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      const localAccount = mockedAccount('0x' + 'a'.repeat(64), 3);
      mockWebClient.accounts.get.mockResolvedValueOnce(localAccount);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 2,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      mockDetectConfig.mockReturnValueOnce({
        threshold: 2,
        numSigners: 2,
        signerCommitments: ['0x' + '1'.repeat(64), '0x' + '2'.repeat(64)],
        guardianEnabled: true,
        guardianCommitment: '0x' + 'd'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      });

      // GUARDIAN behind local (nonce 2 < 3): the pre-check settles it — no
      // throw, local kept, no overwrite, no state fetch, no deserialize, and
      // no on-chain round-trip.
      await expect(multisig.syncState()).resolves.toEqual({
        source: 'local',
        localNonce: 3n,
        guardianNonce: 2n,
      });
      expect(mockWebClient.accounts.insert).not.toHaveBeenCalled();
      expect(mockRpcGetAccountDetails).not.toHaveBeenCalled();
      expect(mockAccountDeserialize).not.toHaveBeenCalled();
      expect(mockFetch).toHaveBeenCalledTimes(1);
      // Config refreshed from the authoritative local account (UI unfreezes).
      expect(multisig.account).toBe(localAccount);
      expect(multisig.threshold).toBe(2);
    });

    it('settles a superseded pending transaction only after the pending-transaction changes queued before it', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue(mockedAccount('0x' + 'a'.repeat(64), 2));
      vi.spyOn(guardian, 'getCanonicalNonce').mockResolvedValue({
        accountId: multisig.accountId,
        nonce: 3,
        commitment: '0x' + 'b'.repeat(64),
      });
      const settle = vi.spyOn(multisig as any, 'settleSupersededAgainstChain').mockResolvedValue(false);
      vi.spyOn(multisig as any, 'fetchState').mockRejectedValue(new Error('stop'));
      let release: () => void = () => undefined;
      const recording = (multisig as any).queuePendingChange(() => new Promise<void>((resolve) => (release = resolve)));

      const sync = multisig.syncState();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(settle).not.toHaveBeenCalled();
      release();
      await recording;

      await expect(sync).rejects.toThrow('stop');
      expect(settle).toHaveBeenCalledTimes(1);
    });

    it('rolls back the pending transaction another transaction at its nonce superseded, then adopts GUARDIAN state', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );
      const withState = (id: string, finalState: string) => ({
        id: () => ({ toHex: () => id }),
        finalAccountState: () => ({ toHex: () => finalState }),
      });
      const supersededId = { toHex: () => '0x' + '1'.repeat(64) };
      const list = vi.fn().mockResolvedValue([
        withState('0x' + '2'.repeat(64), '0x' + 'e'.repeat(64)),
        { ...withState('', '0x' + 'a'.repeat(64)), id: () => supersededId },
      ]);
      const discardPending = vi.fn().mockResolvedValue(true);
      Object.assign(mockWebClient.transactions, { list, discardPending });

      mockWebClient.accounts.get
        .mockResolvedValueOnce(mockedAccount('0x' + 'a'.repeat(64), 2))
        .mockResolvedValueOnce(mockedAccount('0x' + 'a'.repeat(64), 2))
        .mockResolvedValueOnce(mockedAccount('0x' + 'd'.repeat(64), 1));
      mockAccountDeserialize.mockReturnValueOnce(mockedAccount('0x' + 'b'.repeat(64), 2));
      mockRpcGetAccountDetails.mockResolvedValueOnce({
        commitment: () => ({ toHex: () => '0x' + 'b'.repeat(64) }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ account_id: multisig.accountId, nonce: 2, commitment: '0x' + 'b'.repeat(64) }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      const result = await multisig.syncState();

      expect(list).toHaveBeenCalledWith({ account: multisig.accountId, status: 'pending' });
      expect(discardPending).toHaveBeenCalledTimes(1);
      expect(discardPending).toHaveBeenCalledWith(supersededId);
      expect(result.source).toBe('guardian');
      expect(mockWebClient.accounts.insert).toHaveBeenCalledTimes(1);
    });

    it('should throw when incoming state nonce equals local nonce but commitment differs', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValue(mockedAccount('0x' + 'a'.repeat(64), 2));
      mockAccountDeserialize.mockReturnValueOnce(mockedAccount('0x' + 'b'.repeat(64), 2));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 2,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'AQID' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-02T00:00:00Z',
        }),
      });

      await expect(multisig.syncState()).rejects.toThrow(
        'incoming nonce 2 equals local nonce 2 but commitments differ'
      );
      expect(mockWebClient.accounts.insert).not.toHaveBeenCalled();
      // An equal nonce at a different commitment is divergence, not
      // "nothing to pull": the pre-check must hand over to the full fetch.
      expect(mockFetch).toHaveBeenCalledTimes(2);
    });

    it('unfreezes Multisig.account after execute when GUARDIAN still lags by one nonce (regression, #343)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      // Post-execute: local advanced to nonce 1, GUARDIAN still reports nonce 0
      // (candidate not canonicalized yet). Before the fix this threw and left
      // Multisig.account frozen at the pre-execute snapshot.
      const localAccount = mockedAccount('0x' + 'a'.repeat(64), 1);
      mockWebClient.accounts.get.mockResolvedValueOnce(localAccount);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 0,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });

      await expect(multisig.syncState()).resolves.toMatchObject({ source: 'local' });
      expect(mockWebClient.accounts.insert).not.toHaveBeenCalled();
      expect(multisig.account).toBe(localAccount);
    });

    it('surfaces a failed canonical-nonce pre-check without fetching the state', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'a'.repeat(64), 1));
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 503,
        statusText: 'Service Unavailable',
        text: async () =>
          JSON.stringify({
            code: 'account_data_unavailable',
            message: 'Account data unavailable',
            meta: { retryable: true },
          }),
      });

      await expect(multisig.syncState()).rejects.toMatchObject({
        code: 'account_data_unavailable',
      });
      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(mockWebClient.accounts.insert).not.toHaveBeenCalled();
      expect(mockAccountDeserialize).not.toHaveBeenCalled();
    });
  });

  describe('verifyStateCommitment', () => {
    it('should pass when local and on-chain commitments match', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'b'.repeat(64), 0));

      const multisigWithRpc = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      await expect(
        multisigWithRpc.verifyStateCommitment()
      ).resolves.toMatchObject({
        accountId: multisigWithRpc.accountId,
      });
    });

    it('should throw when local account state is missing', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      mockWebClient.accounts.get.mockResolvedValueOnce(null);

      const multisigWithRpc = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      await expect(
        multisigWithRpc.verifyStateCommitment()
      ).rejects.toThrow('Local account state not found');
    });

    it('should throw when local and on-chain commitments differ', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'f'.repeat(64), 0));
      mockRpcGetAccountDetails.mockResolvedValueOnce({
        commitment: () => ({
          toHex: () => '0x' + 'b'.repeat(64),
        }),
      });

      const multisigWithRpc = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        'https://rpc.devnet.miden.io'
      );

      await expect(
        multisigWithRpc.verifyStateCommitment()
      ).rejects.toThrow('Local account commitment does not match on-chain commitment');
    });
  });

  describe('registerOnGuardian', () => {
    it('should register account on GUARDIAN', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          success: true,
          message: 'Account configured',
          ack_pubkey: '0x' + 'd'.repeat(64),
        }),
      });

      await expect(multisig.registerOnGuardian()).resolves.toBeUndefined();
    });

    it('should register ECDSA accounts with MidenEcdsa auth', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        signatureScheme: 'ecdsa' as const,
      };

      const ecdsaSigner: Signer = {
        ...mockSigner,
        publicKey: '0x' + '2'.repeat(66),
        scheme: 'ecdsa',
      };

      guardian.setSigner(ecdsaSigner);
      const multisig = createTestMultisig(config, ecdsaSigner);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          success: true,
          message: 'Account configured',
          ack_pubkey: '0x' + 'd'.repeat(66),
        }),
      });

      await expect(multisig.registerOnGuardian()).resolves.toBeUndefined();

      const [, requestInit] = mockFetch.mock.calls[0] as [string, RequestInit];
      const body = JSON.parse(String(requestInit.body));
      expect(body.auth).toEqual({
        MidenEcdsa: {
          cosigner_commitments: config.signerCommitments,
        },
      });
    });

    it('should accept explicit initial state base64', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        '0x' + 'e'.repeat(30),
        MIDEN_RPC_ENDPOINT,
      );

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          success: true,
          message: 'Account configured',
        }),
      });

      await expect(multisig.registerOnGuardian('base64initialstate')).resolves.toBeUndefined();
    });

    it('does not retry a registration GUARDIAN refuses as not on chain', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockFetch.mockResolvedValueOnce(guardianRefusal(409, 'state_not_on_chain'));

      await expect(multisig.registerOnGuardian()).rejects.toMatchObject({
        code: 'state_not_on_chain',
      });
      expect(mockFetch).toHaveBeenCalledTimes(1);
    });

    it('gives up waiting for a switched state that never reaches the chain, without registering', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockRpcGetAccountDetails.mockResolvedValue({
        commitment: () => ({ toHex: () => '0x' + '9'.repeat(64) }),
      });

      vi.useFakeTimers();
      try {
        const wait = (multisig as any).waitForOnChainState(LOCAL_ACCOUNT_COMMITMENT);
        const refused = expect(wait).rejects.toThrow(/has not reached the chain/);
        await vi.runAllTimersAsync();
        await refused;
      } finally {
        vi.useRealTimers();
      }
      expect(mockFetch).not.toHaveBeenCalled();
      expect(mockRpcGetAccountDetails).toHaveBeenCalledTimes(10);
    });

    it('does not retry any other registration refusal', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockFetch.mockResolvedValueOnce(guardianRefusal(409, 'commitment_mismatch'));

      await expect(multisig.registerOnGuardian()).rejects.toMatchObject({
        code: 'commitment_mismatch',
      });
      expect(mockFetch).toHaveBeenCalledTimes(1);
    });

    it('should throw on GUARDIAN registration failure', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          success: false,
          message: 'Account already exists',
        }),
      });

      await expect(multisig.registerOnGuardian()).rejects.toThrow('Failed to register on GUARDIAN');
    });
  });

  describe('syncProposals', () => {
    function pendingDeltaProposal(txSummaryData: string, nonce = 1) {
      return {
        account_id: '0x' + 'a'.repeat(30),
        nonce,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: txSummaryData },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };
    }

    it('should prune proposals GUARDIAN no longer reports (executed/canonicalized)', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const first = await multisig.syncProposals();
      expect(first.length).toBe(1);

      // Another signer executed the proposal, so GUARDIAN pruned it and now
      // returns an empty list. The cache must reconcile to empty rather than
      // keep returning the stale (still-pending-looking) proposal forever.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const second = await multisig.syncProposals();
      expect(second).toEqual([]);
      expect(multisig.listProposals()).toEqual([]);
    });

    it('should keep proposals GUARDIAN still reports across syncs', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const first = await multisig.syncProposals();
      expect(first.length).toBe(1);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const second = await multisig.syncProposals();
      expect(second.length).toBe(1);
      expect(multisig.listProposals().length).toBe(1);
    });

    it('should keep a locally-created proposal for one lagging listing, then prune it', async () => {
      // createProposal pushes to GUARDIAN then caches. If GUARDIAN's
      // read-your-writes lags and the immediately-following sync omits the
      // just-pushed proposal, it must NOT be evicted on that first listing.
      // A second consecutive omission means GUARDIAN genuinely does not have
      // it as pending (the #404 creator path: another signer executed it
      // before this client ever saw it listed), so it is pruned.
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });
      const created = await multisig.createProposal(1, 'AQID', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 1,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      });
      expect(multisig.listProposals().length).toBe(1);

      // GUARDIAN's next getDeltaProposals lags and returns [].
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const synced = await multisig.syncProposals();
      expect(synced.length).toBe(1);
      expect(synced[0].id).toBe(created.id);
      expect(multisig.listProposals().length).toBe(1);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const second = await multisig.syncProposals();
      expect(second).toEqual([]);
      expect(multisig.listProposals()).toEqual([]);
    });

    it('should keep an imported proposal GUARDIAN never lists (offline flow)', async () => {
      // importProposal is the offline side channel: GUARDIAN may never have
      // received the proposal (e.g. an offline guardian switch), so listing
      // omissions must not expire it.
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));

      const imported = await multisig.importProposal(
        JSON.stringify({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          commitment: '0x' + 'c'.repeat(64),
          txSummaryBase64: 'AQID',
          signatures: [],
          metadata: {
            proposalType: 'add_signer',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        })
      );
      expect(multisig.listProposals().map((p) => p.id)).toEqual([imported.id]);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const first = await multisig.syncProposals();
      expect(first.map((p) => p.id)).toEqual([imported.id]);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const second = await multisig.syncProposals();
      expect(second.map((p) => p.id)).toEqual([imported.id]);
      expect(multisig.listProposals().map((p) => p.id)).toEqual([imported.id]);
    });

    it('should prune an imported proposal once GUARDIAN acknowledged it via online signing', async () => {
      // A successful signDeltaProposal response returns GUARDIAN's own copy
      // of the delta, so the imported proposal is provably guardian-held and
      // listing omissions fall under the bounded grace instead of the
      // offline exemption.
      const config = {
        threshold: 2,
        signerCommitments: [mockSigner.commitment, '0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));

      const imported = await multisig.importProposal(
        JSON.stringify({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          commitment: '0x' + 'c'.repeat(64),
          txSummaryBase64: 'AQID',
          signatures: [],
          metadata: {
            proposalType: 'add_signer',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        })
      );

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: mockSigner.commitment,
                signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
                timestamp: '2024-01-01T01:00:00Z',
              },
            ],
          },
        }),
      });
      await multisig.signProposal(imported.id);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const first = await multisig.syncProposals();
      expect(first.map((p) => p.id)).toEqual([imported.id]);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      expect(await multisig.syncProposals()).toEqual([]);
      expect(multisig.listProposals()).toEqual([]);
    });

    it('should not prune a proposal replaced by online signing while a stale listing was in flight', async () => {
      // signProposal(P) succeeding mid-sync means GUARDIAN re-acknowledged P
      // after the in-flight (empty) listing was served, so that listing must
      // not delete the freshly signed cache entry.
      const config = {
        threshold: 2,
        signerCommitments: [mockSigner.commitment, '0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [seeded] = await multisig.syncProposals();
      expect(seeded.signatures).toHaveLength(1);

      let releaseListing!: (value: unknown) => void;
      mockFetch.mockImplementationOnce(
        () => new Promise((resolve) => { releaseListing = resolve; })
      );
      const sync = multisig.syncProposals();
      await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledTimes(2));

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
              {
                signer_id: mockSigner.commitment,
                signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
                timestamp: '2024-01-01T01:00:00Z',
              },
            ],
          },
        }),
      });
      const signed = await multisig.signProposal('0x' + 'c'.repeat(64));
      expect(signed.signatures).toHaveLength(2);

      releaseListing({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const synced = await sync;
      expect(synced.map((p) => p.id)).toEqual(['0x' + 'c'.repeat(64)]);
      expect(
        multisig.listProposals().find((p) => p.id === '0x' + 'c'.repeat(64))?.signatures
      ).toHaveLength(2);
    });

    it('should preserve a signature added while the listing was being verified', async () => {
      // signProposalOffline(A) completing while the sync stalls verifying B
      // must not be clobbered when the sync applies its pre-signing snapshot
      // of A.
      const config = {
        threshold: 2,
        signerCommitments: [mockSigner.commitment, '0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [seeded] = await multisig.syncProposals();
      expect(seeded.signatures).toHaveLength(1);

      let releaseVerify: (() => void) | undefined;
      vi.mocked(executeForSummaryAtTip)
        .mockResolvedValueOnce({
          toCommitment: () => ({ toHex: () => '0x' + 'c'.repeat(64) }),
        } as any)
        .mockImplementationOnce(
          () =>
            new Promise((resolve) => {
              releaseVerify = () =>
                resolve({
                  toCommitment: () => ({ toHex: () => '0x' + 'd'.repeat(64) }),
                } as any);
            })
        );
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [pendingDeltaProposal('AQID'), pendingDeltaProposal('AQIDBA==', 2)],
        }),
      });
      const sync = multisig.syncProposals();
      await vi.waitFor(() => expect(releaseVerify).toBeTruthy());

      await multisig.signProposalOffline('0x' + 'c'.repeat(64));

      releaseVerify!();
      const synced = await sync;
      const signedA = synced.find((p) => p.id === '0x' + 'c'.repeat(64));
      expect(signedA?.signatures).toHaveLength(2);
      expect(
        multisig.listProposals().find((p) => p.id === '0x' + 'c'.repeat(64))?.signatures
      ).toHaveLength(2);
    });

    it('should keep a proposal executed while the listing was being verified finalized', async () => {
      // executeProposal(P) completing while the sync stalls verifying Q must
      // not be clobbered when the sync applies P's pre-execution pending
      // delta: a UI keyed on status would show Execute again on a proposal
      // that already landed on chain.
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [seeded] = await multisig.syncProposals();
      expect(seeded.status).toBe('ready');

      let releaseVerify: (() => void) | undefined;
      vi.mocked(executeForSummaryAtTip)
        .mockResolvedValueOnce({
          toCommitment: () => ({ toHex: () => '0x' + 'c'.repeat(64) }),
        } as any)
        .mockImplementationOnce(
          () =>
            new Promise((resolve) => {
              releaseVerify = () =>
                resolve({
                  toCommitment: () => ({ toHex: () => '0x' + 'd'.repeat(64) }),
                } as any);
            })
        );
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [pendingDeltaProposal('AQID'), pendingDeltaProposal('AQIDBA==', 2)],
        }),
      });
      const sync = multisig.syncProposals();
      await vi.waitFor(() => expect(releaseVerify).toBeTruthy());

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => pendingDeltaProposal('AQID'),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          ack_sig: '0x' + '6'.repeat(130),
          ack_pubkey: '0x' + 'f'.repeat(64),
          ack_scheme: 'falcon',
        }),
      });
      await multisig.executeProposal(proposalId);
      expect(multisig.listProposals().find((p) => p.id === proposalId)?.status).toBe('finalized');

      releaseVerify!();
      const synced = await sync;
      expect(synced.map((p) => p.id).sort()).toEqual([proposalId, '0x' + 'd'.repeat(64)]);
      expect(synced.find((p) => p.id === proposalId)?.status).toBe('finalized');
      expect(multisig.listProposals().find((p) => p.id === proposalId)?.status).toBe('finalized');

      // GUARDIAN drops the executed proposal on the next listing and the
      // finalized entry prunes like any other reported id.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQIDBA==', 2)] }),
      });
      const after = await multisig.syncProposals();
      expect(after.map((p) => p.id)).toEqual(['0x' + 'd'.repeat(64)]);
    });

    it('judges listed proposals by the signer config after its chain sync', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment, '0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));
      let undone = false;
      mockWebClient.syncChain.mockImplementation(async () => {
        undone = true;
      });
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockDetectConfig.mockImplementation(() => ({
        threshold: undone ? 2 : 1,
        numSigners: config.signerCommitments.length,
        signerCommitments: config.signerCommitments,
        guardianCommitment: config.guardianCommitment,
        vaultBalances: [],
        procedureThresholds: new Map(),
      }));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });

      const [listed] = await multisig.syncProposals();

      expect(listed.signatures).toHaveLength(1);
      expect(listed.status).toBe('pending');
    });

    it('judges an offline signature by the signer config after its chain sync', async () => {
      // The chain sync undoes a dropped transaction that had lowered the
      // threshold: before it the store says 2, after it 3. Two signatures
      // must leave the proposal pending.
      const config = {
        threshold: 2,
        signerCommitments: [mockSigner.commitment, '0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));
      const proposalId = '0x' + 'c'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [seeded] = await multisig.syncProposals();
      expect(seeded.signatures).toHaveLength(1);

      let undone = false;
      mockWebClient.syncChain.mockImplementation(async () => {
        undone = true;
      });
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockDetectConfig.mockImplementation(() => ({
        threshold: undone ? 3 : 2,
        numSigners: config.signerCommitments.length,
        signerCommitments: config.signerCommitments,
        guardianCommitment: config.guardianCommitment,
        vaultBalances: [],
        procedureThresholds: new Map(),
      }));

      await multisig.signProposalOffline(proposalId);

      const signed = multisig.listProposals().find((p) => p.id === proposalId);
      expect(signed?.signatures).toHaveLength(2);
      expect(signed?.status).toBe('pending');
    });

    it('is each multisig\'s own, after one of two multisigs sharing a signer switches', async () => {
      const signer: Signer = {
        ...mockSigner,
        signProposal: vi.fn().mockResolvedValue('0x' + 'b'.repeat(128)),
      };
      const config = {
        threshold: 2,
        signerCommitments: [signer.commitment, '0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const proposalId = '0x' + 'c'.repeat(64);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockDetectConfig.mockReturnValue({
        threshold: 2,
        numSigners: 2,
        signerCommitments: config.signerCommitments,
        guardianCommitment: config.guardianCommitment,
        vaultBalances: [],
        procedureThresholds: new Map(),
      });

      const switched = createTestMultisig(config, signer, '0x' + 'a'.repeat(30));
      guardian = new GuardianHttpClient('http://kept-guardian:3000');
      guardian.setSigner(signer);
      const kept = createTestMultisig(config, signer, '0x' + 'a'.repeat(30));
      switched.setGuardianClient(new GuardianHttpClient('http://new-guardian:3000'));

      for (const multisig of [kept, switched]) {
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
        });
        await multisig.syncProposals();
        await multisig.signProposalOffline(proposalId);
      }

      expect(vi.mocked(signer.signProposal!).mock.calls.map(([proposal]) => proposal.guardianEndpoint)).toEqual([
        'http://kept-guardian:3000',
        'http://new-guardian:3000',
      ]);
    });

    it('checks offline signatures against the signer set after its chain sync', async () => {
      // Before the chain sync the store still holds a dropped signer change
      // that removed 0xaa..; the sync undoes it. The existing signature from
      // 0xaa.. is valid against the restored set and must be kept.
      const removed = '0x' + 'a'.repeat(64);
      const config = {
        threshold: 3,
        signerCommitments: [mockSigner.commitment, removed, '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));
      const proposalId = '0x' + 'c'.repeat(64);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      let phase: 'seeded' | 'dropped' | 'undone' = 'seeded';
      mockDetectConfig.mockImplementation(() => {
        const signerCommitments =
          phase === 'dropped' ? config.signerCommitments.filter((c) => c !== removed) : config.signerCommitments;
        return {
          threshold: phase === 'dropped' ? 2 : 3,
          numSigners: signerCommitments.length,
          signerCommitments,
          guardianCommitment: config.guardianCommitment,
          vaultBalances: [],
          procedureThresholds: new Map(),
        };
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [seeded] = await multisig.syncProposals();
      expect(seeded.signatures).toHaveLength(1);

      phase = 'dropped';
      mockWebClient.syncChain.mockImplementation(async () => {
        phase = 'undone';
      });

      await multisig.signProposalOffline(proposalId);

      const signed = multisig.listProposals().find((p) => p.id === proposalId);
      expect(signed?.signatures.map((entry) => entry.signerId).sort()).toEqual(
        [mockSigner.commitment, removed].sort(),
      );
      expect(signed?.status).toBe('pending');
    });

    it('should not prune a reported proposal signed offline while a stale empty listing was in flight', async () => {
      // signProposalOffline writes to the cache while the sync is awaiting
      // GUARDIAN; the sync's pre-signing snapshot must not match the signed
      // entry, or the empty listing deletes a proposal the user just signed.
      const config = {
        threshold: 2,
        signerCommitments: [mockSigner.commitment, '0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config, mockSigner, '0x' + 'a'.repeat(30));
      const proposalId = '0x' + 'c'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [seeded] = await multisig.syncProposals();
      expect(seeded.signatures).toHaveLength(1);

      let releaseListing!: (value: unknown) => void;
      mockFetch.mockImplementationOnce(
        () => new Promise((resolve) => { releaseListing = resolve; })
      );
      const sync = multisig.syncProposals();
      await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledTimes(2));

      await multisig.signProposalOffline(proposalId);
      expect(multisig.listProposals().find((p) => p.id === proposalId)?.signatures).toHaveLength(2);

      releaseListing({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const synced = await sync;
      expect(synced.map((p) => p.id)).toEqual([proposalId]);
      expect(synced[0].signatures).toHaveLength(2);
      expect(synced[0].status).toBe('ready');
    });

    it('should leave the cache and pruning state untouched when a listing fails to parse', async () => {
      // A response of [valid, malformed] must not cache the valid proposal
      // before throwing on the malformed one: a proposal cached that way was
      // never recorded as reported, so no later sync could ever prune it and
      // it would show as pending forever (the same shape as issue #404).
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            pendingDeltaProposal('AQID'),
            { ...pendingDeltaProposal('AQIDBA==', 2), account_id: '0x' + 'f'.repeat(30) },
          ],
        }),
      });
      await expect(multisig.syncProposals()).rejects.toThrow(
        'Proposal is for a different account'
      );
      expect(multisig.listProposals()).toEqual([]);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      await expect(multisig.syncProposals()).resolves.toEqual([]);
    });

    it('should cache a proposal that fails verification as reported and prune it once omitted (issue #462)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      // The 4-byte summary commits to 0xdd… while the default re-execution
      // mock reconstructs 0xcc…, so the second proposal fails the binding.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [pendingDeltaProposal('AQID'), pendingDeltaProposal('AQIDBA==', 2)],
        }),
      });
      const synced = await multisig.syncProposals();
      expect(synced).toHaveLength(2);
      expect(synced.find((p) => p.nonce === 1)?.verification).toEqual({ status: 'verified' });
      expect(synced.find((p) => p.nonce === 2)?.verification).toMatchObject({
        status: 'failed',
        retryable: false,
        message: expect.stringContaining('metadata does not match tx_summary'),
      });

      // Both were reported, so a listing that omits them prunes both at once.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      await expect(multisig.syncProposals()).resolves.toEqual([]);
    });

    it('should keep a seeded reported proposal cached and prunable across a failed listing', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const seeded = await multisig.syncProposals();
      expect(seeded.length).toBe(1);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            pendingDeltaProposal('AQID'),
            { ...pendingDeltaProposal('AQIDBA==', 2), account_id: '0x' + 'f'.repeat(30) },
          ],
        }),
      });
      await expect(multisig.syncProposals()).rejects.toThrow(
        'Proposal is for a different account'
      );
      expect(multisig.listProposals().map((p) => p.id)).toEqual(['0x' + 'c'.repeat(64)]);

      // The failed listing did not disturb the pruning state: the seeded
      // proposal is still recorded as reported, so the next listing that
      // omits it prunes it immediately.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      await expect(multisig.syncProposals()).resolves.toEqual([]);
    });

    it('should abandon an in-flight sync when the GUARDIAN client is replaced', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      let releaseListing!: (value: unknown) => void;
      mockFetch.mockImplementationOnce(
        () => new Promise((resolve) => { releaseListing = resolve; })
      );
      const sync = multisig.syncProposals();
      await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledTimes(1));

      multisig.setGuardianClient(new GuardianHttpClient('http://other-guardian:3000'));

      releaseListing({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      await expect(sync).rejects.toThrow('GUARDIAN client was replaced');
      expect(multisig.listProposals()).toEqual([]);
    });

    it('should abandon a sync whose GUARDIAN is replaced during its last store read', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      let releaseRead!: (value: unknown) => void;
      let reads = 0;
      mockWebClient.accounts.get.mockImplementation(() => {
        reads += 1;
        return reads < 2
          ? Promise.resolve(null)
          : new Promise((resolve) => { releaseRead = resolve; });
      });

      const sync = multisig.syncProposals();
      await vi.waitFor(() => expect(reads).toBe(2));
      multisig.setGuardianClient(new GuardianHttpClient('http://other-guardian:3000'));
      releaseRead(null);

      await expect(sync).rejects.toThrow('GUARDIAN client was replaced');
      expect(multisig.listProposals()).toEqual([]);
    });

    it('should not prune from the old GUARDIAN reported set after a repoint', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const onOldGuardian = await multisig.syncProposals();
      expect(onOldGuardian.length).toBe(1);

      multisig.setGuardianClient(new GuardianHttpClient('http://other-guardian:3000'));

      // The new GUARDIAN's reported set starts empty, so its first listing
      // must not prune on the strength of what the old GUARDIAN reported;
      // the survivor is now unreported and falls to the bounded grace.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const first = await multisig.syncProposals();
      expect(first.length).toBe(1);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      expect(await multisig.syncProposals()).toEqual([]);
    });

    it('should share one in-flight sync between overlapping callers', async () => {
      // Without dedupe, a stalled sync applied late prunes with a stale view:
      // sync A fetches [P] and stalls, createProposal(Q) caches Q, sync B
      // fetches [P, Q] and completes, then A applies and deletes Q. Sharing
      // the in-flight sync removes the overlap entirely.
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      let releaseListing!: (value: unknown) => void;
      mockFetch.mockImplementationOnce(
        () => new Promise((resolve) => { releaseListing = resolve; })
      );
      const syncA = multisig.syncProposals();
      const syncB = multisig.syncProposals();
      expect(syncB).toBe(syncA);
      await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledTimes(1));

      // While the listing is in flight, a proposal is created locally (the
      // 4-byte summary commits to 0xdd…, distinct from the listing's 0xcc…).
      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({ toHex: () => '0x' + 'd'.repeat(64) }),
      } as any);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 2,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: { tx_summary: { data: 'AQIDBA==' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'd'.repeat(64),
        }),
      });
      const created = await multisig.createProposal(2, 'AQIDBA==', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 1,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      });

      releaseListing({
        ok: true,
        json: async () => ({ proposals: [pendingDeltaProposal('AQID')] }),
      });
      const [resultA, resultB] = await Promise.all([syncA, syncB]);
      expect(resultB).toBe(resultA);
      expect(resultA.map((p) => p.id).sort()).toEqual([
        '0x' + 'c'.repeat(64),
        '0x' + 'd'.repeat(64),
      ]);
      expect(multisig.listProposals().map((p) => p.id)).toContain(created.id);

      // The next sync starts fresh: the reported proposal is pruned once
      // GUARDIAN drops it, while the never-reported local one survives.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [] }),
      });
      const after = await multisig.syncProposals();
      expect(after.map((p) => p.id)).toEqual([created.id]);
    });

    it('should sync proposals from GUARDIAN', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      const proposals = await multisig.syncProposals();

      expect(proposals.length).toBe(1);
      expect(proposals[0].nonce).toBe(1);
      expect(proposals[0].status).toBe('pending');
    });

    it('should return ready status when enough signatures', async () => {
      const config = {
        threshold: 1, // Only 1 signature needed
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      const proposals = await multisig.syncProposals();

      expect(proposals[0].status).toBe('ready');
    });

    it('should reject proposals whose metadata does not match tx_summary', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  target_threshold: 1,
                  signer_commitments: ['0x' + 'a'.repeat(64)],
                  description: '',
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'f'.repeat(64),
        }),
      } as any);

      // Issue #462: the listing reports the failure instead of failing.
      const [listed] = await multisig.syncProposals();
      expect(listed.verification).toMatchObject({
        status: 'failed',
        retryable: false,
        message: expect.stringContaining('Invalid proposal: metadata does not match tx_summary'),
      });
    });

    it('verifies a proposal whose pending GUARDIAN execution this client recorded without rebuilding it', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      const holdsVerified = vi.spyOn((multisig as any).pendingExecutions, 'holdsVerified').mockResolvedValue(true);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  target_threshold: 1,
                  signer_commitments: ['0x' + 'a'.repeat(64)],
                  description: '',
                },
              },
              status: { status: 'pending', timestamp: '2024-01-01T00:00:00Z', proposer_id: '0x' + 'c'.repeat(64), cosigner_sigs: [] },
            },
          ],
        }),
      });
      vi.mocked(executeForSummaryAtTip).mockClear();

      const [listed] = await multisig.syncProposals();

      expect(listed.verification).toEqual({ status: 'verified' });
      expect(executeForSummaryAtTip).not.toHaveBeenCalled();
      expect(holdsVerified).toHaveBeenCalledWith(listed.id, listed.metadata);
    });

    /// A proposal a 0.18.0 client made names no bound block; the summary does.
    it('rebuilds a built-in proposal that names no bound block at the block its summary binds', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  salt: MOCK_SALT_HEX,
                  target_threshold: 1,
                  signer_commitments: ['0x' + 'a'.repeat(64)],
                  description: '',
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });

      vi.mocked(summaryBoundBlockNum).mockReturnValue(4300);

      const [listed] = await multisig.syncProposals();
      expect(listed.verification).toEqual({ status: 'verified' });
      expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][3]).toMatchObject({
        boundBlockNum: 4300,
      });
    });

    /// Issue #462: one proposal whose binding fails (here: a served salt that
    /// rebuilds to a different summary) must not hide the healthy one. Both
    /// are returned; only the bad one carries `verificationError`.
    it('lists a verified and an unverifiable proposal side by side (issue #462)', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      const delta = (nonce: number, txSummary: string) => ({
        account_id: '0x' + 'a'.repeat(30),
        nonce,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: txSummary },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        // 'AQIDBA==' (4 bytes) commits to 0xdd…, 'AQID' (3 bytes) to 0xcc…; the
        // mocked re-execution reproduces 0xcc… only, so the first is unverifiable.
        json: async () => ({ proposals: [delta(1, 'AQIDBA=='), delta(2, 'AQID')] }),
      });

      const proposals = await multisig.syncProposals();
      expect(proposals).toHaveLength(2);
      const bad = proposals.find((p) => p.nonce === 1);
      const good = proposals.find((p) => p.nonce === 2);
      expect(bad?.verification).toMatchObject({
        status: 'failed',
        retryable: false,
        message: expect.stringContaining('metadata does not match tx_summary'),
      });
      expect(good?.verification).toEqual({ status: 'verified' });

      // Signing re-verifies and refuses the unverifiable one; the listing did
      // not make it signable.
      await expect(multisig.signProposal(bad!.id)).rejects.toThrow(
        'metadata does not match tx_summary'
      );
    });

    /// `status` keeps meaning "threshold met"; actionable is verified AND ready.
    it('isProposalActionable requires both a verified check and a met threshold (issue #462)', async () => {
      const base = {
        id: '0x' + '1'.repeat(64),
        accountId: '0x' + 'a'.repeat(30),
        nonce: 1,
        txSummary: 'AQID',
        signatures: [],
        metadata: { proposalType: 'custom', description: '' },
      } as unknown as Proposal;
      const verified = { status: 'verified' } as const;
      const failed = { status: 'failed', retryable: false, message: 'pruned' } as const;
      expect(isProposalActionable({ ...base, status: 'ready', verification: verified })).toBe(true);
      expect(isProposalActionable({ ...base, status: 'pending', verification: verified })).toBe(false);
      expect(isProposalActionable({ ...base, status: 'ready', verification: failed })).toBe(false);
      expect(isProposalActionable({ ...base, status: 'ready', verification: { status: 'unchecked' } })).toBe(false);
    });

    /// Issue #409: a cosigner syncing at a later block than the proposer must
    /// still reproduce the signed summary. Verification therefore rebuilds at
    /// the block the proposal's own metadata names, never at this client's
    /// sync height.
    it('should re-execute a pending proposal at the tip, bound to the block its boundBlockNum names (issues #409, #462)', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  target_threshold: 1,
                  signer_commitments: ['0x' + 'a'.repeat(64)],
                  description: '',
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });

      vi.mocked(executeForSummaryAtTip).mockClear();
      vi.mocked(buildUpdateSignersTransactionRequest).mockClear();

      const proposals = await multisig.syncProposals();
      expect(proposals).toHaveLength(1);
      expect(proposals[0].verification).toEqual({ status: 'verified' });

      // Rebuilt bound to the block the metadata names, not the sync height...
      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledTimes(1);
      expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][3]).toMatchObject({
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
      });
      // ...after syncing to that block, so a cosigner that has only just
      // loaded the account has the chain state the rebuild reads...
      expect(vi.mocked(syncToBoundBlock).mock.calls[0][1]).toBe(MOCK_BOUND_BLOCK_NUM);
      expect(vi.mocked(syncToBoundBlock).mock.invocationCallOrder[0]).toBeLessThan(
        vi.mocked(buildUpdateSignersTransactionRequest).mock.invocationCallOrder[0],
      );
      // ...and re-executed exactly once at the tip, never at the bound block,
      // whose account state a node prunes (issue #462).
      expect(executeForSummaryAtTip).toHaveBeenCalledTimes(1);
      expect(vi.mocked(executeForSummaryAtTip).mock.calls[0]).toHaveLength(3);
      // The listing brought the store to the tip once, before re-executing:
      // an execution loads the fee faucet at the store's sync height.
      expect(mockWebClient.syncChain).toHaveBeenCalledTimes(1);
      expect(mockWebClient.syncChain.mock.invocationCallOrder[0]).toBeLessThan(
        vi.mocked(executeForSummaryAtTip).mock.invocationCallOrder[0],
      );
    });

    it('keeps listing when the chain sync fails and records a stale-chain failure as retryable (issue #462)', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  target_threshold: 1,
                  signer_commitments: ['0x' + 'a'.repeat(64)],
                  description: '',
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });

      vi.mocked(executeForSummaryAtTip).mockClear();
      vi.mocked(buildUpdateSignersTransactionRequest).mockClear();

      // The node is unreachable for the pre-listing sync, and the re-execution
      // then fails on account state the node has pruned.
      mockWebClient.syncChain.mockRejectedValueOnce(new Error('node unreachable'));
      const pruned = new Error('failed to get foreign account inputs: block 4242 has been pruned');
      vi.mocked(executeForSummaryAtTip).mockRejectedValueOnce(pruned);
      vi.mocked(isStaleChainError).mockImplementationOnce((error) => error === pruned);

      const proposals = await multisig.syncProposals();
      expect(proposals).toHaveLength(1);
      expect(proposals[0].verification).toMatchObject({
        status: 'failed',
        retryable: true,
      });
      expect(mockWebClient.syncChain).toHaveBeenCalledTimes(1);
    });

    it('syncs the chain at most once per listing, however many proposals bind blocks above the sync height', async () => {
      const actual = await vi.importActual<typeof import('./transaction/summary.js')>(
        './transaction/summary.js',
      );
      vi.mocked(syncToBoundBlock).mockImplementation(actual.syncToBoundBlock);
      vi.mocked(isStaleChainError).mockImplementation(actual.isStaleChainError);
      vi.mocked(summaryBoundBlockNum).mockReturnValue(1_000_000);

      const multisig = createTestMultisig({
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      // 3- and 4-byte summaries commit differently, so the two do not alias.
      const boundFarAhead = (nonce: number, summary: string) => ({
        account_id: '0x' + 'a'.repeat(30),
        nonce,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: summary },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: 1_000_000,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      });
      const listing = () => ({
        ok: true,
        json: async () => ({ proposals: [boundFarAhead(1, 'AQID'), boundFarAhead(2, 'AQIDBA==')] }),
      });
      mockFetch.mockResolvedValueOnce(listing()).mockResolvedValueOnce(listing());
      mockWebClient.syncChain.mockClear();

      const proposals = await multisig.syncProposals();
      expect(mockWebClient.syncChain).toHaveBeenCalledTimes(1);
      expect(proposals).toHaveLength(2);
      for (const proposal of proposals) {
        expect(proposal.verification).toMatchObject({ status: 'failed', retryable: true });
      }

      mockWebClient.syncChain.mockClear();
      mockImportNotesFromProposals.mockResolvedValue([]);
      const result = await multisig.recoverNotes({
        transportDrain: false,
        publicBackfill: false,
        syncAfter: false,
      });
      expect(mockWebClient.syncChain).toHaveBeenCalledTimes(1);
      expect(result.proposalImport?.map((outcome) => outcome.status)).toEqual(['invalid', 'invalid']);
    });

    describe('when verification itself syncs the chain', () => {
      // Verifying a consume_notes v2 proposal authenticates its notes, which
      // can sync the chain and undo a dropped change that had lowered the
      // threshold: 1 before, 2 after. Readiness must follow the store after it.
      const signer = '0x' + 'a'.repeat(64);
      const noteId = '0x' + '77'.repeat(32);

      function thresholdRestoredByVerification(): void {
        mockNoteDeserialize.mockReturnValue({ id: () => ({ toString: () => noteId }) });
        mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
        let undone = false;
        mockDetectConfig.mockImplementation(() => ({
          threshold: undone ? 2 : 1,
          numSigners: 2,
          signerCommitments: [signer, '0x' + 'b'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
          vaultBalances: [],
          procedureThresholds: new Map(),
        }));
        mockEnsureNotesAuthenticated.mockImplementationOnce(async () => {
          undone = true;
        });
      }

      const config = {
        threshold: 1,
        signerCommitments: [signer, '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      it('judges an imported proposal after it', async () => {
        const multisig = createTestMultisig(config);
        thresholdRestoredByVerification();

        const imported = await multisig.importProposal(
          JSON.stringify({
            accountId: '0x' + 'a'.repeat(30),
            nonce: 1,
            commitment: '0x' + 'c'.repeat(64),
            txSummaryBase64: 'AQID',
            signatures: [{ commitment: signer, signatureHex: '0x' + 'e'.repeat(128), scheme: 'falcon' }],
            metadata: {
              proposalType: 'consume_notes',
              metadataVersion: 2,
              noteIds: [noteId],
              notes: ['bm90ZQ=='],
              boundBlockNum: MOCK_BOUND_BLOCK_NUM,
              saltHex: MOCK_SALT_HEX,
              description: '',
            },
          }),
        );

        expect(mockEnsureNotesAuthenticated).toHaveBeenCalled();
        expect(imported.verification.status).toBe('verified');
        expect(imported.signatures).toHaveLength(1);
        expect(imported.status).toBe('pending');
      });

      it('judges an offline signature after it', async () => {
        const third = '0x' + 'd'.repeat(64);
        const multisig = createTestMultisig(
          { ...config, signerCommitments: [mockSigner.commitment, signer, third], threshold: 2 },
          mockSigner,
          '0x' + 'a'.repeat(30),
        );
        mockNoteDeserialize.mockReturnValue({ id: () => ({ toString: () => noteId }) });
        mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
        let undone = false;
        mockDetectConfig.mockImplementation(() => ({
          threshold: undone ? 3 : 2,
          numSigners: 3,
          signerCommitments: [mockSigner.commitment, signer, third],
          guardianCommitment: '0x' + 'c'.repeat(64),
          vaultBalances: [],
          procedureThresholds: new Map(),
        }));
        const imported = await multisig.importProposal(
          JSON.stringify({
            accountId: '0x' + 'a'.repeat(30),
            nonce: 1,
            commitment: '0x' + 'c'.repeat(64),
            txSummaryBase64: 'AQID',
            signatures: [{ commitment: signer, signatureHex: '0x' + 'e'.repeat(128), scheme: 'falcon' }],
            metadata: {
              proposalType: 'consume_notes',
              metadataVersion: 2,
              noteIds: [noteId],
              notes: ['bm90ZQ=='],
              boundBlockNum: MOCK_BOUND_BLOCK_NUM,
              saltHex: MOCK_SALT_HEX,
              description: '',
            },
          }),
        );
        mockEnsureNotesAuthenticated.mockImplementationOnce(async () => {
          undone = true;
        });

        await multisig.signProposalOffline(imported.id);

        const signed = multisig.listProposals().find((p) => p.id === imported.id);
        expect(signed?.signatures).toHaveLength(2);
        expect(signed?.status).toBe('pending');
      });

      it('judges a listed proposal after it', async () => {
        const multisig = createTestMultisig(config);
        thresholdRestoredByVerification();
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            proposals: [
              {
                account_id: '0x' + 'a'.repeat(30),
                nonce: 1,
                prev_commitment: '0x' + 'b'.repeat(64),
                delta_payload: {
                  tx_summary: { data: 'AQID' },
                  signatures: [],
                  metadata: {
                    proposal_type: 'consume_notes',
                    consume_notes_metadata_version: 2,
                    note_ids: [noteId],
                    consume_notes_notes: ['bm90ZQ=='],
                    bound_block_num: MOCK_BOUND_BLOCK_NUM,
                    salt: MOCK_SALT_HEX,
                    description: '',
                  },
                },
                status: {
                  status: 'pending',
                  timestamp: '2024-01-01T00:00:00Z',
                  proposer_id: '0x' + 'c'.repeat(64),
                  cosigner_sigs: [
                    {
                      signer_id: signer,
                      signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                      timestamp: '2024-01-01T00:00:00Z',
                    },
                  ],
                },
              },
            ],
          }),
        });

        const [listed] = await multisig.syncProposals();

        expect(mockEnsureNotesAuthenticated).toHaveBeenCalled();
        expect(listed.verification.status).toBe('verified');
        expect(listed.status).toBe('pending');
      });
    });

    /// Issue #409, second cause: miden-client consumes a note as authenticated
    /// or unauthenticated depending on the local store, and the two commit
    /// differently. Verification must put the store in the canonical
    /// (authenticated) mode for the proposal's embedded notes BEFORE it
    /// rebuilds and re-executes.
    it('authenticates a consume_notes v2 proposal\'s embedded notes before re-executing (issue #409)', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      const noteId = '0x' + '77'.repeat(32);
      const embeddedNote = { id: () => ({ toString: () => noteId }) };
      mockNoteDeserialize.mockReturnValue(embeddedNote);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'consume_notes',
                  consume_notes_metadata_version: 2,
                  note_ids: [noteId],
                  consume_notes_notes: ['bm90ZQ=='],
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  description: '',
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });

      const order: string[] = [];
      mockEnsureNotesAuthenticated.mockClear();
      mockEnsureNotesAuthenticated.mockImplementationOnce(async () => {
        order.push('authenticate');
      });
      vi.mocked(executeForSummaryAtTip).mockClear();
      vi.mocked(executeForSummaryAtTip).mockImplementationOnce(async () => {
        order.push('re-execute');
        return {
          toCommitment: () => ({ toHex: () => '0x' + 'c'.repeat(64) }),
          serialize: () => new Uint8Array([1, 2, 3]),
        } as never;
      });

      const proposals = await multisig.syncProposals();
      expect(proposals).toHaveLength(1);

      expect(mockEnsureNotesAuthenticated).toHaveBeenCalledTimes(1);
      const [, notes, options] = mockEnsureNotesAuthenticated.mock.calls[0] as unknown as [
        unknown,
        unknown[],
        { midenRpcEndpoint: string },
      ];
      expect(notes).toEqual([embeddedNote]);
      expect(options.midenRpcEndpoint).toEqual(expect.any(String));
      expect(order).toEqual(['authenticate', 're-execute']);
    });

    it('does not touch note authentication for proposals without input notes', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  target_threshold: 1,
                  signer_commitments: ['0x' + 'a'.repeat(64)],
                  description: '',
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });
      mockEnsureNotesAuthenticated.mockClear();
      await multisig.syncProposals();
      expect(mockEnsureNotesAuthenticated).not.toHaveBeenCalled();
    });

    it('should reject non-32-byte signer IDs from GUARDIAN proposals', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x1',
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      await expect(multisig.syncProposals()).rejects.toThrow('expected signerId as 32-byte hex');
    });

    it('should reject duplicate normalized signer IDs from GUARDIAN proposals', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 2,
              signer_commitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'A'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'f'.repeat(128) },
                timestamp: '2024-01-01T00:00:01Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      await expect(multisig.syncProposals()).rejects.toThrow('duplicate signatures for signer');
    });
  });

  describe('listProposals', () => {
    it('should return empty list initially', () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      expect(multisig.listProposals()).toEqual([]);
    });
  });

  describe('policy discovery', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };
    const payP2id = {
      type: 'p2id' as const,
      recipientId: '0xrecipient',
      faucetId: '0xfaucet',
      amount: 100n,
      options: { nonce: 1 },
    };
    const lastRequest = () => {
      const [url, init] = mockFetch.mock.calls[mockFetch.mock.calls.length - 1];
      const body = (init as RequestInit | undefined)?.body;
      return { url: String(url), body: body === undefined ? undefined : JSON.parse(String(body)) };
    };

    it('checks a transaction built as proposing would build it, storing nothing', async () => {
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ allowed: true, complete: false }) });

      const result = await multisig.checkTransaction(payP2id);

      expect(result).toEqual({ allowed: true, complete: false });
      const { url, body } = lastRequest();
      expect(url).toContain('/delta/proposal/check');
      expect(body.delta_payload.metadata).toMatchObject({
        proposal_type: 'p2id',
        recipient_id: '0xrecipient',
        faucet_id: '0xfaucet',
        amount: '100',
      });
      expect(multisig.listProposals()).toEqual([]);
    });

    it('rejects a refused check with the refusal creation would return', async () => {
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 403,
        statusText: 'Forbidden',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_MODULE_DENIED',
            message: "This Guardian's policy doesn't allow this request.",
            meta: { retryable: false, reason_code: 'policy_denied' },
          }),
      });

      const error = await multisig.checkTransaction(payP2id).catch((e: unknown) => e);

      expect(error).toBeInstanceOf(GuardianHttpError);
      expect((error as GuardianHttpError).moduleRefusal()).toMatchObject({
        kind: 'denied',
        reasonCode: 'policy_denied',
        module: null,
      });
      expect(multisig.listProposals()).toEqual([]);
    });

    it('lists the policies GUARDIAN discloses for the account', async () => {
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          policies: [
            { module_id: 'caps', hooks: ['before_transaction_approved'], description: 'At most 5 per transaction' },
          ],
        }),
      });

      const policies = await multisig.getPolicies();

      expect(policies).toEqual([
        { moduleId: 'caps', hooks: ['before_transaction_approved'], description: 'At most 5 per transaction' },
      ]);
      expect(lastRequest().url).toContain('/policies');
    });
  });

  describe('createProposal', () => {
    it('refuses on a guardian_executable client, which must store the request with the summary', async () => {
      const multisig = new Multisig(
        mockAccount,
        {
          threshold: 1,
          signerCommitments: ['0x' + 'a'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
        },
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        MIDEN_RPC_ENDPOINT,
        undefined,
        undefined,
        'guardian_executable',
      );
      await expect(multisig.createProposal(1, 'AQID', { proposalType: 'custom' } as never)).rejects.toThrow(
        /Guardian cannot execute/,
      );
      expect(mockFetch).not.toHaveBeenCalled();
    });

    it('refuses to decide on a store record whose signer set reads incomplete', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockDetectConfig.mockReturnValue({
        threshold: 1,
        numSigners: 2,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      });

      await expect(
        multisig.createProposal(1, 'AQID', {
          proposalType: 'p2id',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          description: '',
        } as never),
      ).rejects.toThrow(/incomplete signer set/);
      expect(mockFetch).not.toHaveBeenCalled();
    });

    it('surfaces a policy refusal at creation as the typed GuardianHttpError', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      storeHoldsConfig(config);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 403,
        statusText: 'Forbidden',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_MODULE_DENIED',
            message: "This Guardian's policy doesn't allow this request.",
            meta: { retryable: false, module: 'caps', reason_code: 'amount_cap_exceeded', layer: 'global' },
          }),
      });

      const error = await multisig
        .createProposal(1, 'AQID', {
          proposalType: 'p2id',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          description: '',
          recipientId: '0x' + '1'.repeat(30),
          faucetId: '0x' + '2'.repeat(30),
          amount: '1',
        } as never)
        .catch((e: unknown) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect((error as GuardianHttpError).moduleRefusal()).toMatchObject({
        kind: 'denied',
        module: 'caps',
        reasonCode: 'amount_cap_exceeded',
      });
      expect(multisig.listProposals()).toEqual([]);
    });

    it('parses the reply against the signer config in the store', async () => {
      // The cache predates an executed add of 0xbb.. that also lowered the
      // threshold; GUARDIAN already holds 0xbb..'s signature.
      const added = '0x' + 'b'.repeat(64);
      const multisig = createTestMultisig({
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      storeHoldsConfig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64), added],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [
                {
                  signer_id: added,
                  signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                  timestamp: '2024-01-01T00:00:00Z',
                },
              ],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createProposal(1, 'AQID', {
        proposalType: 'p2id',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        description: '',
        recipientId: '0x' + '1'.repeat(30),
        faucetId: '0x' + '2'.repeat(30),
        amount: '1',
      } as never);

      expect(proposal.signatures.map((entry) => entry.signerId)).toEqual([added]);
      expect(proposal.status).toBe('ready');
    });

    it('should create a new proposal', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createProposal(1, 'AQID', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 1,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      });

      expect(proposal.nonce).toBe(1);
      expect(proposal.id).toBe('0x' + 'c'.repeat(64));
    });

    it('should reject a mismatched returned commitment', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'd'.repeat(64),
        }),
      });

      await expect(
        multisig.createProposal(1, 'AQID', {
          proposalType: 'add_signer',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          description: '',
        }),
      ).rejects.toThrow(
        'Invalid proposal: commitment 0xdddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd does not match tx_summary 0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc',
      );
    });

    it('should reject a response whose tx_summary does not match the provided metadata', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'f'.repeat(64),
        }),
      } as any);

      await expect(
        multisig.createProposal(1, 'AQID', {
          proposalType: 'add_signer',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          description: '',
        })
      ).rejects.toThrow('Invalid proposal: metadata does not match tx_summary');
    });
  });

  describe('createP2idProposal', () => {
    it('stores the request and both bounds only on a guardian_executable client', async () => {
      const { executeForSummaryAtTip, buildP2idTransactionRequest } = await import('./transaction.js');
      vi.mocked(executeForSummaryAtTip).mockResolvedValue({
        toCommitment: () => ({ toHex: () => '0x' + 'c'.repeat(64) }),
        serialize: () => new Uint8Array([1, 2, 3]),
      } as any);
      vi.mocked(buildP2idTransactionRequest).mockResolvedValue({
        request: { serialize: () => new TextEncoder().encode('abc') },
        salt: { toHex: () => '0x' + 'd'.repeat(64) },
      } as any);
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const pushed: any[] = [];
      mockFetch.mockImplementation(async (_url: string, init: RequestInit) => {
        pushed.push(JSON.parse(String(init.body)));
        return {
          ok: true,
          json: async () => ({
            delta: {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: { tx_summary: { data: 'AQID' }, signatures: [], metadata: { proposal_type: 'p2id' } },
              status: { status: 'pending', timestamp: '2024-01-01T00:00:00Z', proposer_id: '0x', cosigner_sigs: [] },
            },
            commitment: '0x' + 'c'.repeat(64),
          }),
        };
      });

      for (const mode of ['self_executed', 'guardian_executable'] as const) {
        const multisig = new Multisig(
          mockAccount,
          config,
          guardian,
          mockSigner,
          mockWebClient,
          undefined,
          MIDEN_RPC_ENDPOINT,
          undefined,
          undefined,
          mode,
        );
        await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, { nonce: 1 }).catch(() => undefined);
      }
      mockFetch.mockReset();

      const [selfExecuted, guardianExecutable] = pushed.map((body) => body.delta_payload);
      expect(selfExecuted).not.toHaveProperty('transaction_request');
      expect(guardianExecutable.transaction_request).toMatchObject({
        format_version: 1,
        protocol_line: '0.19',
        checksum: '0xba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
        bytes: 'YWJj',
      });
      // Creation calls only: each creation is followed by a verification rebuild pinned to its
      // bound block.
      const creations = vi
        .mocked(buildP2idTransactionRequest)
        .mock.calls.map((call) => call[5] as Record<string, unknown>)
        .filter((options) => options.boundBlockNum === undefined)
        .slice(-2);
      expect(creations[0].approvalExpirationDelta).toBeUndefined();
      expect(creations[0].transactionExpirationDelta).toBeUndefined();
      expect(creations[1]).toMatchObject({ approvalExpirationDelta: 28_800, transactionExpirationDelta: 256 });
    });

    it('should include the faucet asset in the proposal description', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'p2id',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            recipient_id: '0xrecipient',
            faucet_id: '0xfaucet',
            amount: '100',
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, { nonce: 1 });

      expect(proposal.metadata.description).toBe('Send 100 of asset 0xfaucet... to 0xrecipien...');
    });

    it('threads a private noteType into the request and wire metadata (issue #322)', async () => {
      const { buildP2idTransactionRequest } = await import('./transaction.js');
      const { NoteType } = await import('@miden-sdk/miden-sdk');

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'p2id',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            recipient_id: '0xrecipient',
            faucet_id: '0xfaucet',
            amount: '100',
            note_type: 'private',
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, {
        nonce: 1,
        noteType: NoteType.Private,
      });

      // Propose path builds the private note...
      expect(vi.mocked(buildP2idTransactionRequest)).toHaveBeenCalledWith(
        mockWebClient,
        expect.any(String),
        '0xrecipient',
        '0xfaucet',
        100n,
        { noteType: NoteType.Private },
      );
      // ...and the rebuild-from-metadata path parses note_type back to Private.
      const lastCall = vi.mocked(buildP2idTransactionRequest).mock.calls.at(-1)!;
      expect(lastCall[5]).toMatchObject({ noteType: NoteType.Private });

      // The pushed wire metadata carries note_type so cosigners rebuild the
      // same private note at verification/execution.
      const pushBody = JSON.parse(mockFetch.mock.calls.at(-1)![1].body as string);
      expect(pushBody.delta_payload.metadata.note_type).toBe('private');

      expect(proposal.metadata.proposalType).toBe('p2id');
      expect((proposal.metadata as { noteType?: string }).noteType).toBe('private');
    });

    it('threads P2IDE reclaim/timelock heights into the request and wire metadata (issue #366)', async () => {
      const { buildP2idTransactionRequest } = await import('./transaction.js');

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'p2id',
            recipient_id: '0xrecipient',
            faucet_id: '0xfaucet',
            amount: '100',
            reclaim_height: 12345,
            timelock_height: 700,
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, {
        nonce: 1,
        reclaimHeight: 12345,
        timelockHeight: 700,
      });

      // Propose path builds the P2IDE note from the heights...
      const lastCall = vi.mocked(buildP2idTransactionRequest).mock.calls.at(-1)!;
      expect(lastCall[5]).toMatchObject({ reclaimHeight: 12345, timelockHeight: 700 });

      // ...and the pushed wire metadata carries the heights so cosigners
      // rebuild the same P2IDE note at verification/execution.
      const pushBody = JSON.parse(mockFetch.mock.calls.at(-1)![1].body as string);
      expect(pushBody.delta_payload.metadata.reclaim_height).toBe(12345);
      expect(pushBody.delta_payload.metadata.timelock_height).toBe(700);

      expect(proposal.metadata.proposalType).toBe('p2id');
      expect(proposal.metadata).toMatchObject({ reclaimHeight: 12345, timelockHeight: 700 });
    });

    it('omits the heights from wire metadata for a plain P2ID send (pre-#366 shape)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'p2id',
            recipient_id: '0xrecipient',
            faucet_id: '0xfaucet',
            amount: '100',
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, { nonce: 1 });

      const pushBody = JSON.parse(mockFetch.mock.calls.at(-1)![1].body as string);
      expect('reclaim_height' in pushBody.delta_payload.metadata).toBe(false);
      expect('timelock_height' in pushBody.delta_payload.metadata).toBe(false);
    });
  });

  describe('exportNoteToBytes / importNoteFromBytes (issue #356)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + '1'.repeat(64)],
      guardianCommitment: '0x' + '3'.repeat(64),
    };

    it('exports the full note with proof when the inclusion proof is known', async () => {
      const noteFile = { serialize: () => new Uint8Array([9, 9, 9]) };
      mockWebClient.notes.listSent.mockResolvedValue([{ inclusionProof: () => ({}) }]);
      mockWebClient.notes.export.mockResolvedValue(noteFile);

      const multisig = createTestMultisig(config);
      const bytes = await multisig.exportNoteToBytes('0x' + 'ab'.repeat(32));

      expect(bytes).toEqual(new Uint8Array([9, 9, 9]));
      expect(mockWebClient.notes.listSent).toHaveBeenCalledWith({ ids: ['0x' + 'ab'.repeat(32)] });
      // NoteExportFormat.Full = 1 in the SDK mock
      expect(mockWebClient.notes.export).toHaveBeenCalledWith('0x' + 'ab'.repeat(32), { format: 1 });
    });

    it('falls back to a details-only export before the note commits on chain', async () => {
      const noteFile = { serialize: () => new Uint8Array([7]) };
      mockWebClient.notes.listSent.mockResolvedValue([{ inclusionProof: () => undefined }]);
      mockWebClient.notes.export.mockResolvedValue(noteFile);

      const multisig = createTestMultisig(config);
      await multisig.exportNoteToBytes(' 0x' + 'ab'.repeat(32) + ' ');

      // NoteExportFormat.Details = 2 in the SDK mock; the id is trimmed
      expect(mockWebClient.notes.export).toHaveBeenCalledWith('0x' + 'ab'.repeat(32), { format: 2 });
    });

    it('rejects exporting a note the local store does not know', async () => {
      mockWebClient.notes.listSent.mockResolvedValue([]);

      const multisig = createTestMultisig(config);
      await expect(multisig.exportNoteToBytes('0x' + 'ab'.repeat(32))).rejects.toThrow(
        /not found in the local store/,
      );
      expect(mockWebClient.notes.export).not.toHaveBeenCalled();
    });

    it('rejects exporting when the store read fails, keeping the cause', async () => {
      mockWebClient.notes.listSent.mockRejectedValue(new Error('invalid note id'));

      const multisig = createTestMultisig(config);
      await expect(multisig.exportNoteToBytes('0xnot-a-note')).rejects.toThrow(
        /not found in the local store; only notes created by this client can be exported: invalid note id/,
      );
      expect(mockWebClient.notes.export).not.toHaveBeenCalled();
    });

    it('imports note file bytes and returns the resolved identifier', async () => {
      const decoded = { marker: 'note-file' };
      mockNoteFileDeserialize.mockReturnValue(decoded);
      mockWebClient.notes.import.mockResolvedValue('0x' + 'cd'.repeat(32));

      const multisig = createTestMultisig(config);
      const noteId = await multisig.importNoteFromBytes(new Uint8Array([1, 2, 3]));

      expect(mockNoteFileDeserialize).toHaveBeenCalledWith(new Uint8Array([1, 2, 3]));
      expect(mockWebClient.notes.import).toHaveBeenCalledWith(decoded);
      expect(noteId).toBe('0x' + 'cd'.repeat(32));
    });

    it('rejects bytes that do not decode as a note file', async () => {
      mockNoteFileDeserialize.mockImplementation(() => {
        throw new Error('bad bytes');
      });

      const multisig = createTestMultisig(config);
      await expect(multisig.importNoteFromBytes(new Uint8Array([0]))).rejects.toThrow(
        /failed to decode note file: bad bytes/,
      );
      expect(mockWebClient.notes.import).not.toHaveBeenCalled();
    });
  });

  describe('exportNoteToFile / importNoteFromFile (issue #356)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + '1'.repeat(64)],
      guardianCommitment: '0x' + '3'.repeat(64),
    };

    it('rejects exportNoteToFile outside a browser environment', async () => {
      const multisig = createTestMultisig(config);
      await expect(multisig.exportNoteToFile('0x' + 'ab'.repeat(32))).rejects.toThrow(
        /requires a browser environment/,
      );
    });

    it('imports from a File/Blob by delegating to importNoteFromBytes', async () => {
      const decoded = { marker: 'note-file' };
      mockNoteFileDeserialize.mockReturnValue(decoded);
      mockWebClient.notes.import.mockResolvedValue('0x' + 'cd'.repeat(32));

      const multisig = createTestMultisig(config);
      const noteId = await multisig.importNoteFromFile(new Blob([new Uint8Array([1, 2, 3])]));

      expect(mockNoteFileDeserialize).toHaveBeenCalledWith(new Uint8Array([1, 2, 3]));
      expect(noteId).toBe('0x' + 'cd'.repeat(32));
    });
  });

  describe('getP2idNoteId (issue #356)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + '1'.repeat(64)],
      guardianCommitment: '0x' + '3'.repeat(64),
    };

    it('computes the deterministic note ID from p2id proposal metadata', async () => {
      const multisig = createTestMultisig(config);
      const proposal = {
        metadata: {
          proposalType: 'p2id',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          recipientId: '0x' + 'b'.repeat(30),
          faucetId: '0x' + 'c'.repeat(30),
          amount: '100',
          saltHex: '0x' + 'd'.repeat(64),
          noteType: 'private',
        },
      } as any;

      const noteId = await multisig.getP2idNoteId(proposal);
      expect(noteId).toBe('0x' + 'ab'.repeat(32));
    });

    it('rejects non-p2id proposals', async () => {
      const multisig = createTestMultisig(config);
      const proposal = {
        metadata: { proposalType: 'consume_notes' },
      } as any;

      await expect(multisig.getP2idNoteId(proposal)).rejects.toThrow(
        /requires a P2ID proposal/,
      );
    });
  });

  describe('exportP2idNoteToBytes', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + '1'.repeat(64)],
      guardianCommitment: '0x' + '3'.repeat(64),
    };
    const NOTE_ID = '0x' + 'ab'.repeat(32);
    const note = {
      id: () => ({ toString: () => NOTE_ID }),
      assets: () => 'assets',
      recipient: () => 'recipient',
      metadata: () => ({ tag: () => 'tag' }),
    };
    const p2idProposal = {
      id: '0x' + 'c'.repeat(64),
      txSummary: 'AQID',
      metadata: {
        proposalType: 'p2id',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        recipientId: '0x' + 'b'.repeat(30),
        faucetId: '0x' + 'c'.repeat(30),
        amount: '100',
        saltHex: '0x' + 'd'.repeat(64),
        noteType: 'private',
      },
    } as any;

    async function exporting(
      createdIds: string[],
      fetched: unknown[] | null,
      committedTo: string = p2idProposal.id,
    ) {
      const { TransactionSummary, RpcClient, NoteFile, InputNote } = await import('@miden-sdk/miden-sdk');
      const { buildP2idNoteFromMetadata } = await import('./transaction.js');
      vi.mocked(buildP2idNoteFromMetadata).mockReturnValue(note as any);
      const summary = {
        toCommitment: () => ({ toHex: () => committedTo }),
        outputNotes: () => ({
          notes: () => createdIds.map((id) => ({ id: () => ({ toString: () => id }) })),
        }),
      } as any;
      vi.mocked(TransactionSummary.deserialize).mockReturnValueOnce(summary);
      const getNotesById = vi.fn().mockResolvedValue(fetched);
      if (fetched !== null) {
        vi.mocked(RpcClient).mockImplementationOnce(function () {
          return { getNotesById } as any;
        });
      }
      return { NoteFile, InputNote, getNotesById };
    }

    it('exports the note with its inclusion proof once the node has it', async () => {
      const proof = { label: 'proof' };
      const { NoteFile, InputNote, getNotesById } = await exporting([NOTE_ID], [{ inclusionProof: proof }]);

      const bytes = await createTestMultisig(config).exportP2idNoteToBytes(p2idProposal);

      expect(bytes).toEqual(new Uint8Array([1]));
      expect(getNotesById).toHaveBeenCalledTimes(1);
      expect(InputNote.authenticated).toHaveBeenCalledWith(note, proof);
      expect(NoteFile.fromInputNote).toHaveBeenCalledTimes(1);
      expect(NoteFile.fromExpectedNote).not.toHaveBeenCalled();
    });

    it('exports the note details and tag while the note is not on chain yet', async () => {
      const { NoteFile } = await exporting([NOTE_ID], []);

      const bytes = await createTestMultisig(config).exportP2idNoteToBytes(p2idProposal);

      expect(bytes).toEqual(new Uint8Array([2]));
      expect(NoteFile.fromExpectedNote).toHaveBeenCalledWith(
        { assets: 'assets', recipient: 'recipient' },
        'tag',
        MOCK_BOUND_BLOCK_NUM,
      );
      expect(NoteFile.fromInputNote).not.toHaveBeenCalled();
    });

    it('refuses a rebuilt note the signed transaction does not create, without reading the node', async () => {
      const { getNotesById } = await exporting(['0x' + 'ef'.repeat(32)], null);

      await expect(createTestMultisig(config).exportP2idNoteToBytes(p2idProposal)).rejects.toThrow(
        /does not create/,
      );
      expect(getNotesById).not.toHaveBeenCalled();
    });

    it('refuses a summary the proposal id does not commit to, without reading the node', async () => {
      const { getNotesById } = await exporting([NOTE_ID], null, '0x' + '9'.repeat(64));

      await expect(createTestMultisig(config).exportP2idNoteToBytes(p2idProposal)).rejects.toThrow(
        /carries a summary committing to/,
      );
      expect(getNotesById).not.toHaveBeenCalled();
    });

    it('rejects a proposal that is not a P2ID', async () => {
      await exporting([NOTE_ID], null);
      await expect(
        createTestMultisig(config).exportP2idNoteToBytes({
          ...p2idProposal,
          metadata: { proposalType: 'consume_notes' },
        } as any),
      ).rejects.toThrow(/exportP2idNoteToBytes requires a P2ID proposal/);
    });
  });

  describe('per-signer signature schemes (issue #576)', () => {
    const A = '0x' + 'a'.repeat(64);
    const B = '0x' + 'b'.repeat(64);
    const E = '0x' + 'e'.repeat(64);
    const GUARDIAN = '0x' + 'c'.repeat(64);
    const PROPOSAL_ID = '0x' + 'c'.repeat(64);

    // A Falcon approver, an ECDSA approver, and the Falcon GUARDIAN the builder
    // writes when `signatureScheme` is omitted.
    const mixedConfig = {
      threshold: 1,
      signerCommitments: [A, { commitment: B, scheme: 'ecdsa' as const }],
      guardianCommitment: GUARDIAN,
    };
    // All approvers ECDSA, `signatureScheme` omitted: a Falcon GUARDIAN.
    const falconGuardianConfig = {
      threshold: 1,
      signerCommitments: [
        { commitment: A, scheme: 'ecdsa' as const },
        { commitment: B, scheme: 'ecdsa' as const },
      ],
      guardianCommitment: GUARDIAN,
    };

    // Built per test: `mockSigner` is only assigned in beforeEach.
    const ecdsaSigner = (): Signer => ({
      ...mockSigner,
      publicKey: '0x' + '2'.repeat(66),
      scheme: 'ecdsa',
    });

    function configureOk(): any {
      return {
        ok: true,
        json: async () => ({ success: true, message: 'Account configured' }),
      };
    }

    function configuredAuth(): unknown {
      const [body] = pushesTo('/configure');
      return body.auth;
    }

    /** The proposal creations (`POST /delta/proposal`) the client made. */
    function proposalCreations(): any[] {
      return mockFetch.mock.calls
        .filter(
          ([url, init]) =>
            String(url).endsWith('/delta/proposal') && (init as RequestInit)?.method === 'POST',
        )
        .map(([, init]) => JSON.parse((init as RequestInit).body as string));
    }

    function proposalPushResponse(proposalType: string): any {
      return {
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: 'AQID' },
              signatures: [],
              metadata: { proposal_type: proposalType, description: '' },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: PROPOSAL_ID,
        }),
      };
    }

    /** A pending signer update GUARDIAN lists, with `metadata` on the wire. */
    function listedSignerUpdate(metadata: Record<string, unknown>): any {
      return {
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  description: '',
                  target_threshold: 1,
                  ...metadata,
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      };
    }

    function lastUpdateSignersTargets(): unknown {
      const calls = vi.mocked(buildUpdateSignersTransactionRequest).mock.calls;
      return calls[calls.length - 1][2];
    }

    it('exposes each approver with its scheme next to the bare commitments', () => {
      const multisig = createTestMultisig(mixedConfig);

      expect(multisig.signerCommitments).toEqual([A, B]);
      expect(multisig.signers).toEqual([falconSpec(A), ecdsaSpec(B)]);
    });

    it('exposes the GUARDIAN scheme, defaulting to Falcon like the account builder', () => {
      expect(createTestMultisig(mixedConfig).guardianScheme).toBe('falcon');
      expect(
        createTestMultisig({ ...mixedConfig, signatureScheme: 'ecdsa' as const }).guardianScheme,
      ).toBe('ecdsa');
    });

    describe('registerOnGuardian', () => {
      it('registers a mixed-scheme account with the per-signer Miden auth', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(configureOk());

        await multisig.registerOnGuardian();

        expect(configuredAuth()).toEqual({
          Miden: {
            cosigners: [falconSpec(A), ecdsaSpec(B)],
            guardian_scheme: 'falcon',
          },
        });
      });

      it("registers approvers that share a scheme other than the GUARDIAN's with the Miden auth", async () => {
        // The single-scheme variants name one scheme for the approvers and the
        // GUARDIAN alike, so MidenEcdsa would have GUARDIAN acknowledge under
        // ECDSA an account that verifies its GUARDIAN as Falcon.
        const signer = ecdsaSigner();
        guardian.setSigner(signer);
        const multisig = createTestMultisig(falconGuardianConfig, signer);
        mockFetch.mockResolvedValueOnce(configureOk());

        await multisig.registerOnGuardian();

        expect(configuredAuth()).toEqual({
          Miden: { cosigners: [ecdsaSpec(A), ecdsaSpec(B)], guardian_scheme: 'falcon' },
        });
      });

      it("picks the single-scheme variant from the account's schemes, not the signer's", async () => {
        // A Falcon signer registering an all-ECDSA account keeps the wire shape
        // servers up to 0.18.3 accept.
        const multisig = createTestMultisig({
          ...falconGuardianConfig,
          signatureScheme: 'ecdsa' as const,
        });
        mockFetch.mockResolvedValueOnce(configureOk());

        await multisig.registerOnGuardian();

        expect(configuredAuth()).toEqual({ MidenEcdsa: { cosigner_commitments: [A, B] } });
      });

      it('registers the schemes the store holds, not the cached ones', async () => {
        const multisig = createTestMultisig({ ...mixedConfig, signerCommitments: [A, B] });
        mockWebClient.accounts.get.mockResolvedValue({
          ...mockAccount,
          ...mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1),
        });
        storeHoldsConfig({
          threshold: 1,
          signerCommitments: [A, B],
          guardianCommitment: GUARDIAN,
          signers: [falconSpec(A), ecdsaSpec(B)],
          guardianScheme: 'ecdsa',
        });
        mockFetch.mockResolvedValueOnce(configureOk());

        await multisig.registerOnGuardian();

        expect(configuredAuth()).toEqual({
          Miden: { cosigners: [falconSpec(A), ecdsaSpec(B)], guardian_scheme: 'ecdsa' },
        });
      });

      // What the published v0.18.3 image answers, verbatim: axum's JSON
      // rejection, plain text.
      const oldServerRejection = (): any => ({
        ok: false,
        status: 422,
        statusText: 'Unprocessable Entity',
        headers: new Headers(),
        text: async () =>
          'Failed to deserialize the JSON body into the target type: auth: unknown variant ' +
          '`Miden`, expected one of `MidenFalconRpo`, `MidenEcdsa`, `EvmEcdsa` at line 1 column 38',
      });

      it('names a GUARDIAN that predates per-signer schemes', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(oldServerRejection());

        const error = await multisig.registerOnGuardian().catch((e: unknown) => e);

        expect(error).toBeInstanceOf(GuardianMixedSchemesUnsupportedError);
        expect(error).toMatchObject({ code: 'mixed_schemes_unsupported' });
        expect((error as Error).message).toMatch(/servers up to 0\.18\.3/);
        expect((error as Error).cause).toBeInstanceOf(GuardianHttpError);
        expect((error as Error).cause).toMatchObject({ status: 422 });
      });

      it('passes every other refusal through unchanged', async () => {
        // A per-signer registration GUARDIAN refuses on its merits.
        const mixed = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(guardianRefusal(403, 'authorization_failed'));
        const refused = await mixed.registerOnGuardian().catch((e: unknown) => e);
        expect(refused).toBeInstanceOf(GuardianHttpError);
        expect(refused).toMatchObject({ code: 'authorization_failed' });

        // A single-scheme registration is never reported as a per-signer one.
        const uniform = createTestMultisig({ ...mixedConfig, signerCommitments: [A, B] });
        mockFetch.mockResolvedValueOnce(oldServerRejection());
        const rejected = await uniform.registerOnGuardian().catch((e: unknown) => e);
        expect(rejected).toBeInstanceOf(GuardianHttpError);
        expect(rejected).not.toBeInstanceOf(GuardianMixedSchemesUnsupportedError);

        // Nor is a per-signer registration a body parser refuses for another reason.
        mockFetch.mockResolvedValueOnce({
          ...oldServerRejection(),
          text: async () =>
            'Failed to deserialize the JSON body into the target type: missing field `initial_state`',
        });
        const malformed = await mixed.registerOnGuardian().catch((e: unknown) => e);
        expect(malformed).toBeInstanceOf(GuardianHttpError);
        expect(malformed).not.toBeInstanceOf(GuardianMixedSchemesUnsupportedError);
      });
    });

    describe('signer updates', () => {
      it("add: keeps each approver's stored scheme and names every scheme on a mixed account", async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(proposalPushResponse('add_signer'));

        const proposal = await multisig.createAddSignerProposal(E, { nonce: 1 });

        expect(buildUpdateSignersTransactionRequest).toHaveBeenNthCalledWith(
          1,
          mockWebClient,
          1,
          [falconSpec(A), ecdsaSpec(B), falconSpec(E)],
          { accountId: expect.any(String), signatureScheme: 'falcon' },
        );
        const [created] = proposalCreations();
        expect(created.delta_payload.metadata).toMatchObject({
          signer_commitments: [A, B, E],
          signer_schemes: ['falcon', 'ecdsa', 'falcon'],
        });
        expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledTimes(1);
        expect(proposal.verification).toEqual({ status: 'unchecked' });
      });

      it('add: gives a SignerSpec its own scheme', async () => {
        const multisig = createTestMultisig({ ...mixedConfig, signerCommitments: [A, B] });
        mockFetch.mockResolvedValueOnce(proposalPushResponse('add_signer'));

        await multisig.createAddSignerProposal({ commitment: E, scheme: 'ecdsa' }, { nonce: 1 });

        expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][2]).toEqual([
          falconSpec(A),
          falconSpec(B),
          ecdsaSpec(E),
        ]);
        expect(proposalCreations()[0].delta_payload.metadata.signer_schemes).toEqual([
          'falcon',
          'falcon',
          'ecdsa',
        ]);
      });

      it('keeps the single-scheme wire shape when every target uses the proposer scheme', async () => {
        const multisig = createTestMultisig({ ...mixedConfig, signerCommitments: [A, B] });
        mockFetch.mockResolvedValueOnce(proposalPushResponse('add_signer'));

        const proposal = await multisig.createAddSignerProposal(E, { nonce: 1 });

        expect(proposalCreations()[0].delta_payload.metadata).not.toHaveProperty('signer_schemes');
        expect(proposal.metadata).not.toHaveProperty('targetSignerSchemes');
      });

      it('remove: names the schemes unless the kept approvers read them back', async () => {
        const multisig = createTestMultisig({ ...mixedConfig, threshold: 1 });
        mockFetch.mockResolvedValueOnce(proposalPushResponse('remove_signer'));
        mockFetch.mockResolvedValueOnce(proposalPushResponse('remove_signer'));

        // Only the Falcon approver is kept, which is the proposer's scheme.
        await multisig.createRemoveSignerProposal(B, { nonce: 1 });
        // Only the ECDSA approver is kept: a reader without names would give it
        // the proposer's Falcon, so the scheme is named.
        await multisig.createRemoveSignerProposal(A, { nonce: 1 });

        const [keptFalcon, keptEcdsa] = proposalCreations().map(
          (created) => created.delta_payload.metadata,
        );
        expect(keptFalcon.signer_commitments).toEqual([A]);
        expect(keptFalcon).not.toHaveProperty('signer_schemes');
        expect(keptEcdsa.signer_commitments).toEqual([B]);
        expect(keptEcdsa.signer_schemes).toEqual(['ecdsa']);
        expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls.map((call) => call[2])).toEqual([
          [falconSpec(A)],
          [ecdsaSpec(B)],
        ]);
      });

      it('remove: finds the signer whatever its hex case or prefix', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(proposalPushResponse('remove_signer'));

        await multisig.createRemoveSignerProposal('B'.repeat(64), { nonce: 1 });

        expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][2]).toEqual([
          falconSpec(A),
        ]);
      });

      it('change threshold: keeps both schemes of a mixed account', async () => {
        const multisig = createTestMultisig({ ...mixedConfig, threshold: 2 });
        mockFetch.mockResolvedValueOnce(proposalPushResponse('change_threshold'));

        await multisig.createChangeThresholdProposal(1, { nonce: 1 });

        expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][2]).toEqual([
          falconSpec(A),
          ecdsaSpec(B),
        ]);
        expect(proposalCreations()[0].delta_payload.metadata.signer_schemes).toEqual([
          'falcon',
          'ecdsa',
        ]);
      });
    });

    describe('rebuilding a signer update', () => {
      it('rebuilds a listed signer update from its signer_schemes', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(
          listedSignerUpdate({
            signer_commitments: [A, B, E],
            signer_schemes: ['falcon', 'ecdsa', 'ecdsa'],
          }),
        );

        const [listed] = await multisig.syncProposals();

        expect(listed.verification).toEqual({ status: 'verified' });
        expect(lastUpdateSignersTargets()).toEqual([falconSpec(A), ecdsaSpec(B), ecdsaSpec(E)]);
        expect(listed.metadata).toMatchObject({ targetSignerSchemes: ['falcon', 'ecdsa', 'ecdsa'] });
      });

      it("rebuilds an unnamed signer update under the schemes the account stores, not the reader's", async () => {
        // A Falcon reader of an all-ECDSA account: the proposal predates
        // per-signer schemes, and its ECDSA proposer wrote ECDSA for every signer.
        const multisig = createTestMultisig({
          ...falconGuardianConfig,
          signatureScheme: 'ecdsa' as const,
        });
        mockFetch.mockResolvedValueOnce(listedSignerUpdate({ signer_commitments: [A, B, E] }));

        const [listed] = await multisig.syncProposals();

        expect(listed.verification).toEqual({ status: 'verified' });
        expect(lastUpdateSignersTargets()).toEqual([ecdsaSpec(A), ecdsaSpec(B), ecdsaSpec(E)]);
      });

      it('refuses an unnamed signer update that would rewrite a kept approver', async () => {
        // What an SDK before per-signer schemes proposes on a mixed account: its
        // own scheme for every approver, so the ECDSA approver would become Falcon.
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(listedSignerUpdate({ signer_commitments: [A, B, E] }));

        const [listed] = await multisig.syncProposals();

        expect(listed.verification).toMatchObject({
          status: 'failed',
          retryable: false,
          message: expect.stringContaining(`${B} (stored 'ecdsa', proposed 'falcon')`),
        });
        expect(buildUpdateSignersTransactionRequest).not.toHaveBeenCalled();

        const signing = await multisig.signProposal(PROPOSAL_ID).catch((e: unknown) => e);
        expect(signing).toBeInstanceOf(SignerSchemeMismatchError);
        expect(signing).toMatchObject({
          code: 'signer_scheme_mismatch',
          changes: [{ commitment: B, stored: 'ecdsa', proposed: 'falcon' }],
        });
        expect(mockSigner.signCommitment).not.toHaveBeenCalled();
        expect(mockFetch).toHaveBeenCalledTimes(1);
      });

      it('refuses a named signer update that would rewrite a kept approver', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(
          listedSignerUpdate({ signer_commitments: [A, B], signer_schemes: ['falcon', 'falcon'] }),
        );

        const [listed] = await multisig.syncProposals();

        expect(listed.verification).toMatchObject({
          status: 'failed',
          message: expect.stringContaining(`${B} (stored 'ecdsa', proposed 'falcon')`),
        });
      });

      it.each([
        [['falcon'], /names 1 signerSchemes for 3 signer commitments/],
        [['falcon', 'ecdsa', 'rsa'], /unsupported signature scheme 'rsa'/],
        ['falcon', /must be an array of scheme names/],
      ])('fails verification for signer_schemes %j', async (signerSchemes, message) => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(
          listedSignerUpdate({ signer_commitments: [A, B, E], signer_schemes: signerSchemes }),
        );

        const [listed] = await multisig.syncProposals();

        expect(listed.verification).toMatchObject({
          status: 'failed',
          retryable: false,
          message: expect.stringMatching(message),
        });
        expect(buildUpdateSignersTransactionRequest).not.toHaveBeenCalled();
      });

      it('reads scheme names in any case, as the Rust SDK does', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(
          listedSignerUpdate({
            signer_commitments: [A, B, E],
            signer_schemes: ['FALCON', 'Ecdsa', 'ecdsa'],
          }),
        );

        const [listed] = await multisig.syncProposals();

        expect(listed.verification).toEqual({ status: 'verified' });
        expect(lastUpdateSignersTargets()).toEqual([falconSpec(A), ecdsaSpec(B), ecdsaSpec(E)]);
      });
    });

    describe('execution', () => {
      const ackPubkey = '0x' + '4'.repeat(66);
      const ackSignature = '0x' + '6'.repeat(130);
      const falconApproval = '0x' + 'e'.repeat(128);
      const ecdsaApproval = '0x' + '5'.repeat(130);
      const ecdsaApprovalKey = '0x' + '3'.repeat(66);

      function cacheReadyProposal(multisig: Multisig, proposal: Record<string, unknown>): void {
        (multisig as any).proposals.set(PROPOSAL_ID, {
          id: PROPOSAL_ID,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: 'AQID',
          ...proposal,
        });
      }

      it('counts only approvals made under the scheme the account stores for their signer', async () => {
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
        const config = { threshold: 1, signerCommitments: [A], guardianCommitment: GUARDIAN };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({ ...config, signers: [falconSpec(A)], guardianScheme: 'falcon' });
        cacheReadyProposal(multisig, {
          signatures: [
            {
              signerId: A,
              signature: { scheme: 'ecdsa', signature: ecdsaApproval, publicKey: ecdsaApprovalKey },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'p2id',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            recipientId: '0x' + '7'.repeat(30),
            faucetId: '0x' + '8'.repeat(30),
            amount: '10',
            description: '',
          },
        });

        await expect(multisig.executeProposal(PROPOSAL_ID)).rejects.toThrow('not ready for execution');
        expect(warn).toHaveBeenCalledWith(expect.stringContaining(`skipping the approval of ${A}`));
        expect(mockFetch).not.toHaveBeenCalled();
        warn.mockRestore();
      });

      it('executes a mixed-scheme signer update, each approval under its own scheme', async () => {
        const { buildSignatureAdviceEntry, signatureHexToBytes } = await import('./utils/signature.js');
        vi.mocked(signatureHexToBytes).mockClear();
        vi.mocked(buildSignatureAdviceEntry).mockClear();
        // An ECDSA GUARDIAN and a Falcon executor: the ack falls back to the
        // GUARDIAN's scheme when GUARDIAN does not name one.
        const config = {
          threshold: 2,
          signerCommitments: [falconSpec(A), ecdsaSpec(B)],
          guardianCommitment: GUARDIAN,
          guardianPublicKey: '0x' + '1'.repeat(66),
          signatureScheme: 'ecdsa' as const,
        };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({
          threshold: 2,
          signerCommitments: [A, B],
          guardianCommitment: GUARDIAN,
          signers: [falconSpec(A), ecdsaSpec(B)],
          guardianScheme: 'ecdsa',
        });
        const approvals = [
          {
            signerId: A,
            signature: { scheme: 'falcon' as const, signature: falconApproval },
            timestamp: '2024-01-01T00:00:00Z',
          },
          {
            signerId: B,
            signature: {
              scheme: 'ecdsa' as const,
              signature: ecdsaApproval,
              publicKey: ecdsaApprovalKey,
            },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ];
        cacheReadyProposal(multisig, {
          signatures: approvals,
          metadata: {
            proposalType: 'change_threshold',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: [A, B],
            targetSignerSchemes: ['falcon', 'ecdsa'],
            description: '',
          },
        });
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            account_id: multisig.accountId,
            nonce: 1,
            prev_commitment: LOCAL_ACCOUNT_COMMITMENT,
            delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: A,
              cosigner_sigs: [
                {
                  signer_id: A,
                  timestamp: '2024-01-01T00:00:00Z',
                  signature: { scheme: 'falcon', signature: falconApproval },
                },
                {
                  signer_id: B,
                  timestamp: '2024-01-01T00:00:00Z',
                  signature: { scheme: 'ecdsa', signature: ecdsaApproval, public_key: ecdsaApprovalKey },
                },
              ],
            },
          }),
        });
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            account_id: multisig.accountId,
            nonce: 1,
            ack_sig: ackSignature,
            ack_pubkey: ackPubkey,
          }),
        });

        await expect(multisig.executeProposal(PROPOSAL_ID)).resolves.toBeUndefined();

        expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
        expect(lastUpdateSignersTargets()).toEqual([falconSpec(A), ecdsaSpec(B)]);
        expect(vi.mocked(signatureHexToBytes).mock.calls).toEqual([
          [falconApproval, 'falcon'],
          [ecdsaApproval, 'ecdsa'],
          [ackSignature, 'ecdsa'],
        ]);
        expect(
          vi.mocked(buildSignatureAdviceEntry).mock.calls.map(([commitment]) => commitment.toHex()),
        ).toEqual([A, B, GUARDIAN]);
      });

      it("refuses a signer update the store's schemes reject before relaying or pushing", async () => {
        // Cached as uniform Falcon, against which the proposal verifies; the
        // store holds the ECDSA approver the unnamed proposal would rewrite.
        const config = { threshold: 1, signerCommitments: [A, B], guardianCommitment: GUARDIAN };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({ ...config, signers: [falconSpec(A), ecdsaSpec(B)], guardianScheme: 'falcon' });
        cacheReadyProposal(multisig, {
          signatures: [
            {
              signerId: A,
              signature: { scheme: 'falcon', signature: falconApproval },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'change_threshold',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: [A, B],
            description: '',
          },
        });
        // What the execution would reach without the early refusal.
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_sig: ackSignature }),
        });

        const error = await multisig.executeProposal(PROPOSAL_ID).catch((e: unknown) => e);

        expect(error).toBeInstanceOf(SignerSchemeMismatchError);
        expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledTimes(1);
        expect(mockFetch).not.toHaveBeenCalled();
        expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
      });
    });

    describe('switching GUARDIAN', () => {
      const NEW_GUARDIAN = 'http://new-guardian.com';
      const newGuardianPubkey = '0x' + '9'.repeat(64);

      it("asks the new GUARDIAN for its key of the account's GUARDIAN scheme and keeps it", async () => {
        // An ECDSA signer on an account whose GUARDIAN is Falcon.
        const signer = ecdsaSigner();
        guardian.setSigner(signer);
        const multisig = createTestMultisig(falconGuardianConfig, signer);
        mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ commitment: newGuardianPubkey }) });
        mockFetch.mockResolvedValueOnce(proposalPushResponse('switch_guardian'));

        await multisig.createSwitchGuardianProposal(NEW_GUARDIAN, newGuardianPubkey, { nonce: 1 });

        expect(mockFetch).toHaveBeenCalledWith(
          `${NEW_GUARDIAN}/pubkey?scheme=falcon`,
          expect.objectContaining({ method: 'GET' }),
        );
        expect(buildUpdateGuardianTransactionRequest).toHaveBeenCalledWith(
          mockWebClient,
          newGuardianPubkey,
          { accountId: expect.any(String), signatureScheme: 'falcon' },
        );
      });

      it('builds an offline switch under the GUARDIAN scheme the node sync refreshed', async () => {
        // Cached with a Falcon GUARDIAN; the account the sync reads back has an
        // ECDSA one, rotated by another client. The offline proposer signs, so
        // it is an approver.
        const multisig = createTestMultisig({
          threshold: 1,
          signerCommitments: [mockSigner.commitment],
          guardianCommitment: GUARDIAN,
        });
        mockWebClient.accounts.get.mockResolvedValue({
          ...mockAccount,
          ...mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1),
        });
        storeHoldsConfig({
          threshold: 1,
          signerCommitments: [mockSigner.commitment],
          guardianCommitment: '0x' + 'f'.repeat(64),
          signers: [falconSpec(mockSigner.commitment)],
          guardianScheme: 'ecdsa',
        });
        mockFetch.mockImplementation(async (url: string) => {
          if (new URL(url).origin !== NEW_GUARDIAN) {
            throw new Error(`current GUARDIAN unreachable: ${url}`);
          }
          return { ok: true, json: async () => ({ commitment: newGuardianPubkey }) };
        });

        await multisig.createSwitchGuardianProposalOffline(NEW_GUARDIAN, newGuardianPubkey);

        expect(mockFetch).toHaveBeenCalledWith(
          `${NEW_GUARDIAN}/pubkey?scheme=ecdsa`,
          expect.objectContaining({ method: 'GET' }),
        );
        expect(buildUpdateGuardianTransactionRequest).toHaveBeenCalledWith(
          mockWebClient,
          newGuardianPubkey,
          expect.objectContaining({ signatureScheme: 'ecdsa' }),
        );
      });

      it("executes a switch under the account's GUARDIAN scheme and registers it on the new GUARDIAN", async () => {
        // A Falcon executor on an all-ECDSA account.
        const config = {
          threshold: 1,
          signerCommitments: [A],
          guardianCommitment: GUARDIAN,
          signatureScheme: 'ecdsa' as const,
        };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({ ...config, signers: [ecdsaSpec(A)], guardianScheme: 'ecdsa' });
        (multisig as any).proposals.set(PROPOSAL_ID, {
          id: PROPOSAL_ID,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: 'AQID',
          signatures: [
            {
              signerId: A,
              signature: { scheme: 'ecdsa', signature: '0x' + '5'.repeat(130), publicKey: '0x' + '3'.repeat(66) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'switch_guardian',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            newGuardianPubkey,
            newGuardianEndpoint: NEW_GUARDIAN,
            description: '',
          },
        });
        // Pinned base, new endpoint key, relay, push back, then the
        // registration on the new GUARDIAN.
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ commitment: newGuardianPubkey }) });
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_sig: '0x' + '6'.repeat(130) }),
        });
        mockFetch.mockResolvedValueOnce(configureOk());
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });

        await expect(multisig.executeProposal(PROPOSAL_ID)).resolves.toBeUndefined();

        expect(mockFetch).toHaveBeenCalledWith(
          `${NEW_GUARDIAN}/pubkey?scheme=ecdsa`,
          expect.objectContaining({ method: 'GET' }),
        );
        expect(buildUpdateGuardianTransactionRequest).toHaveBeenLastCalledWith(
          mockWebClient,
          newGuardianPubkey,
          expect.objectContaining({ signatureScheme: 'ecdsa' }),
        );
        expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
        const [registration] = mockFetch.mock.calls
          .filter(([url]) => String(url) === `${NEW_GUARDIAN}/configure`)
          .map(([, init]) => JSON.parse((init as RequestInit).body as string));
        expect(registration.auth).toEqual({ MidenEcdsa: { cosigner_commitments: [A] } });
      });
it('logs the session out on the GUARDIAN it leaves before registering on the new one', async () => {
        // A Falcon executor on an all-ECDSA account.
        const config = {
          threshold: 1,
          signerCommitments: [A],
          guardianCommitment: GUARDIAN,
          signatureScheme: 'ecdsa' as const,
        };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({ ...config, signers: [ecdsaSpec(A)], guardianScheme: 'ecdsa' });
        (multisig as any).proposals.set(PROPOSAL_ID, {
          id: PROPOSAL_ID,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: 'AQID',
          signatures: [
            {
              signerId: A,
              signature: { scheme: 'ecdsa', signature: '0x' + '5'.repeat(130), publicKey: '0x' + '3'.repeat(66) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'switch_guardian',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            newGuardianPubkey,
            newGuardianEndpoint: NEW_GUARDIAN,
            description: '',
          },
        });
        // Pinned base, new endpoint key, relay, push back, then the
        // registration on the new GUARDIAN.
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ commitment: newGuardianPubkey }) });
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_sig: '0x' + '6'.repeat(130) }),
        });
        mockFetch.mockResolvedValueOnce(configureOk());
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });

        const revoke = vi.spyOn(guardian, 'revokeSession').mockResolvedValue(true);

        await expect(multisig.executeProposal(PROPOSAL_ID)).resolves.toBeUndefined();

        expect(mockFetch).toHaveBeenCalledWith(
          `${NEW_GUARDIAN}/pubkey?scheme=ecdsa`,
          expect.objectContaining({ method: 'GET' }),
        );
        expect(buildUpdateGuardianTransactionRequest).toHaveBeenLastCalledWith(
          mockWebClient,
          newGuardianPubkey,
          expect.objectContaining({ signatureScheme: 'ecdsa' }),
        );
        expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
        const [registration] = mockFetch.mock.calls
          .filter(([url]) => String(url) === `${NEW_GUARDIAN}/configure`)
          .map(([, init]) => JSON.parse((init as RequestInit).body as string));
        expect(registration.auth).toEqual({ MidenEcdsa: { cosigner_commitments: [A] } });
        expect(revoke).toHaveBeenCalledTimes(1);
        const configureCall = mockFetch.mock.calls.findIndex(
          ([url]) => String(url) === `${NEW_GUARDIAN}/configure`,
        );
        expect(revoke.mock.invocationCallOrder[0]).toBeLessThan(
          mockFetch.mock.invocationCallOrder[configureCall],
        );
      });
it('completes a switch when the GUARDIAN it leaves cannot log the session out', async () => {
        // A Falcon executor on an all-ECDSA account.
        const config = {
          threshold: 1,
          signerCommitments: [A],
          guardianCommitment: GUARDIAN,
          signatureScheme: 'ecdsa' as const,
        };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({ ...config, signers: [ecdsaSpec(A)], guardianScheme: 'ecdsa' });
        (multisig as any).proposals.set(PROPOSAL_ID, {
          id: PROPOSAL_ID,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: 'AQID',
          signatures: [
            {
              signerId: A,
              signature: { scheme: 'ecdsa', signature: '0x' + '5'.repeat(130), publicKey: '0x' + '3'.repeat(66) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'switch_guardian',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            newGuardianPubkey,
            newGuardianEndpoint: NEW_GUARDIAN,
            description: '',
          },
        });
        // Pinned base, new endpoint key, relay, push back, then the
        // registration on the new GUARDIAN.
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ commitment: newGuardianPubkey }) });
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_sig: '0x' + '6'.repeat(130) }),
        });
        mockFetch.mockResolvedValueOnce(configureOk());
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });

        vi.spyOn(guardian, 'revokeSession').mockRejectedValue(new Error('connection refused'));

        await expect(multisig.executeProposal(PROPOSAL_ID)).resolves.toBeUndefined();

        expect(mockFetch).toHaveBeenCalledWith(
          `${NEW_GUARDIAN}/pubkey?scheme=ecdsa`,
          expect.objectContaining({ method: 'GET' }),
        );
        expect(buildUpdateGuardianTransactionRequest).toHaveBeenLastCalledWith(
          mockWebClient,
          newGuardianPubkey,
          expect.objectContaining({ signatureScheme: 'ecdsa' }),
        );
        expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
        const [registration] = mockFetch.mock.calls
          .filter(([url]) => String(url) === `${NEW_GUARDIAN}/configure`)
          .map(([, init]) => JSON.parse((init as RequestInit).body as string));
        expect(registration.auth).toEqual({ MidenEcdsa: { cosigner_commitments: [A] } });
        expect(
          mockFetch.mock.calls.some(([url]) => String(url) === `${NEW_GUARDIAN}/configure`),
        ).toBe(true);
      });
      it('keeps a new GUARDIAN refusing a mixed-scheme account reachable as the cause', async () => {
        const config = {
          threshold: 1,
          signerCommitments: [A, ecdsaSpec(B)],
          guardianCommitment: GUARDIAN,
        };
        const multisig = createTestMultisig(config);
        storeHoldsConfig({
          threshold: 1,
          signerCommitments: [A, B],
          guardianCommitment: GUARDIAN,
          signers: [falconSpec(A), ecdsaSpec(B)],
          guardianScheme: 'falcon',
        });
        (multisig as any).proposals.set(PROPOSAL_ID, {
          id: PROPOSAL_ID,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: 'AQID',
          signatures: [
            {
              signerId: A,
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'switch_guardian',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            newGuardianPubkey,
            newGuardianEndpoint: NEW_GUARDIAN,
            description: '',
          },
        });
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ commitment: newGuardianPubkey }) });
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_sig: '0x' + '6'.repeat(130) }),
        });
        mockFetch.mockResolvedValueOnce({
          ok: false,
          status: 422,
          statusText: 'Unprocessable Entity',
          headers: new Headers(),
          text: async () =>
            'Failed to deserialize the JSON body into the target type: auth: unknown variant `Miden`',
        });
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });

        const error = await multisig.executeProposal(PROPOSAL_ID).catch((e: unknown) => e);

        expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
        expect((error as Error).message).toMatch(/failed to register on new GUARDIAN/);
        expect((error as Error).cause).toBeInstanceOf(GuardianMixedSchemesUnsupportedError);
      });
    });

    describe("this signer's own scheme", () => {
      // The account stores this Falcon signer's commitment as an ECDSA approver.
      const misregistered = () => ({
        threshold: 1,
        signerCommitments: [
          { commitment: mockSigner.commitment, scheme: 'ecdsa' as const },
          { commitment: B, scheme: 'ecdsa' as const },
        ],
        guardianCommitment: GUARDIAN,
        signatureScheme: 'ecdsa' as const,
      });

      it('refuses to propose when the account stores this key under another scheme', async () => {
        const multisig = createTestMultisig(misregistered());
        const attempts: Array<[string, () => Promise<unknown>]> = [
          ['change threshold', () => multisig.createChangeThresholdProposal(2)],
          ['add signer', () => multisig.createAddSignerProposal(E)],
          ['remove signer', () => multisig.createRemoveSignerProposal(B)],
          ['procedure threshold', () => multisig.createUpdateProcedureThresholdProposal('send_asset', 1)],
          ['p2id', () => multisig.createP2idProposal('0x' + '7'.repeat(30), '0x' + '8'.repeat(30), 1n)],
          ['custom', () => multisig.createCustomProposal(new Uint8Array([1]), 'my_type')],
          ['switch', () => multisig.createSwitchGuardianProposal('http://new-guardian.com', E)],
          ['offline switch', () => multisig.createSwitchGuardianProposalOffline('http://new-guardian.com', E)],
          [
            'raw proposal',
            () =>
              multisig.createProposal(1, 'AQID', {
                proposalType: 'p2id',
                recipientId: '0x' + '7'.repeat(30),
                faucetId: '0x' + '8'.repeat(30),
                amount: '1',
                description: '',
              }),
          ],
        ];

        for (const [name, attempt] of attempts) {
          const error = await attempt().catch((e: unknown) => e);
          expect(error, name).toBeInstanceOf(KeySchemeMismatchError);
          expect(error, name).toMatchObject({
            code: 'key_scheme_mismatch',
            commitment: mockSigner.commitment,
            keyScheme: 'falcon',
            storedScheme: 'ecdsa',
          });
        }
        expect(buildUpdateSignersTransactionRequest).not.toHaveBeenCalled();
        expect(buildUpdateGuardianTransactionRequest).not.toHaveBeenCalled();
        expect(mockFetch).not.toHaveBeenCalled();
      });

      it('refuses to sign when the account stores this key under another scheme', async () => {
        const multisig = createTestMultisig(misregistered());
        const exported = {
          accountId: multisig.accountId,
          nonce: 1,
          commitment: PROPOSAL_ID,
          txSummaryBase64: 'AQID',
          signatures: [],
          metadata: {
            proposalType: 'p2id' as const,
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            recipientId: '0x' + '7'.repeat(30),
            faucetId: '0x' + '8'.repeat(30),
            amount: '1',
            description: '',
          },
        };
        await multisig.importProposal(JSON.stringify(exported));

        await expect(multisig.signProposal(PROPOSAL_ID)).rejects.toBeInstanceOf(KeySchemeMismatchError);
        await expect(multisig.signProposalOffline(PROPOSAL_ID)).rejects.toBeInstanceOf(
          KeySchemeMismatchError,
        );
        expect(mockSigner.signCommitment).not.toHaveBeenCalled();
        expect(mockFetch).not.toHaveBeenCalled();
      });

      it('checks the scheme the store holds for this key, not the cached one', async () => {
        const stored = (scheme: 'falcon' | 'ecdsa') =>
          storeHoldsConfig({
            threshold: 1,
            signerCommitments: [mockSigner.commitment, B],
            guardianCommitment: GUARDIAN,
            signers: [{ commitment: mockSigner.commitment, scheme }, falconSpec(B)],
            guardianScheme: 'falcon',
          });
        mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));

        // Cached as this key's own scheme, stored under the other one.
        const matching = createTestMultisig({
          threshold: 1,
          signerCommitments: [mockSigner.commitment, B],
          guardianCommitment: GUARDIAN,
        });
        stored('ecdsa');
        await expect(matching.createChangeThresholdProposal(2)).rejects.toBeInstanceOf(
          KeySchemeMismatchError,
        );

        // Cached under the other scheme, stored under this key's own.
        const mismatched = createTestMultisig(misregistered());
        stored('falcon');
        mockFetch.mockResolvedValueOnce(proposalPushResponse('change_threshold'));
        await expect(mismatched.createChangeThresholdProposal(2, { nonce: 1 })).resolves.toBeDefined();
      });

      it('matches this key whatever the hex case the account stores it in', async () => {
        const signer: Signer = { ...mockSigner, commitment: '0x' + 'ab'.repeat(32) };
        guardian.setSigner(signer);
        const multisig = createTestMultisig(
          {
            threshold: 1,
            signerCommitments: [{ commitment: '0x' + 'AB'.repeat(32), scheme: 'ecdsa' as const }, ecdsaSpec(B)],
            guardianCommitment: GUARDIAN,
            signatureScheme: 'ecdsa' as const,
          },
          signer,
        );

        await expect(multisig.createChangeThresholdProposal(2)).rejects.toBeInstanceOf(
          KeySchemeMismatchError,
        );
      });

      it('leaves a signer that is not an approver to the checks that refuse it', async () => {
        const multisig = createTestMultisig(mixedConfig);
        mockFetch.mockResolvedValueOnce(proposalPushResponse('change_threshold'));

        await expect(multisig.createChangeThresholdProposal(2, { nonce: 1 })).resolves.toBeDefined();
      });
    });
  });

  describe('createChangeThresholdProposal', () => {
    it('builds update-signers requests from the approvers and their stored schemes', async () => {
      const ecdsaSigner: Signer = {
        ...mockSigner,
        publicKey: '0x' + '2'.repeat(66),
        scheme: 'ecdsa',
      };
      guardian.setSigner(ecdsaSigner);

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        signatureScheme: 'ecdsa' as const,
      };

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'change_threshold',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 2,
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const multisig = createTestMultisig(config, ecdsaSigner);
      await multisig.createChangeThresholdProposal(2, { nonce: 1 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        2,
        config.signerCommitments.map(ecdsaSpec),
        { accountId: expect.any(String), signatureScheme: 'ecdsa' },
      );
    });
  });

  describe('signOnCreate', () => {
    const PROPOSER = '0x' + '1'.repeat(64);
    const config = {
      threshold: 1,
      signerCommitments: [PROPOSER, '0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    function pushResponse(
      cosignerSigs: unknown[],
      summary = 'AQID',
      commitment = '0x' + 'c'.repeat(64),
    ): any {
      return {
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: summary },
              signatures: [],
              metadata: { proposal_type: 'change_threshold', description: '' },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: PROPOSER,
              cosigner_sigs: cosignerSigs,
            },
          },
          commitment,
        }),
      };
    }

    function pushedPayload(): any {
      const [, init] = mockFetch.mock.calls.find(
        ([url, init]) =>
          String(url).endsWith('/delta/proposal') && (init as RequestInit)?.method === 'POST',
      )!;
      return JSON.parse((init as RequestInit).body as string).delta_payload;
    }

    it('creates the proposal unsigned by default and leaves it unchecked without re-executing', async () => {
      mockFetch.mockResolvedValueOnce(pushResponse([]));
      const multisig = createTestMultisig(config);

      const proposal = await multisig.createChangeThresholdProposal(2, { nonce: 1 });

      expect(pushedPayload().signatures).toEqual([]);
      expect(mockSigner.signCommitment).not.toHaveBeenCalled();
      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledTimes(1);
      expect(executeForSummaryAtTip).toHaveBeenCalledTimes(1);
      expect(proposal.signatures).toEqual([]);
      expect(proposal.status).toBe('pending');
      expect(proposal.verification).toEqual({ status: 'unchecked' });
    });

    it("pushes the proposer's approval of the summary commitment with the proposal", async () => {
      const approval = { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) };
      mockFetch.mockResolvedValueOnce(
        pushResponse([{ signer_id: PROPOSER, signature: approval, timestamp: '2024-01-01T00:00:00Z' }]),
      );
      const multisig = createTestMultisig(config);

      const proposal = await multisig.createChangeThresholdProposal(2, { nonce: 1, signOnCreate: true });

      expect(mockSigner.signCommitment).toHaveBeenCalledWith('0x' + 'c'.repeat(64));
      expect(pushedPayload().signatures).toEqual([{ signer_id: PROPOSER, signature: approval }]);
      expect(proposal.signatures.map((entry) => entry.signerId)).toEqual([PROPOSER]);
      expect(proposal.status).toBe('ready');
      expect(executeForSummaryAtTip).toHaveBeenCalledTimes(1);
      expect(mockFetch.mock.calls.map(([, init]) => (init as RequestInit)?.method)).not.toContain('PUT');
    });

    it("names its GUARDIAN to a proposer that approves from the summary", async () => {
      const approval = { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) };
      mockFetch.mockResolvedValueOnce(
        pushResponse([{ signer_id: PROPOSER, signature: approval, timestamp: '2024-01-01T00:00:00Z' }]),
      );
      const signer: Signer = { ...mockSigner, signProposal: vi.fn().mockResolvedValue('0x' + 'b'.repeat(128)) };
      guardian.setSigner(signer);
      const multisig = createTestMultisig(config, signer);

      const proposal = await multisig.createChangeThresholdProposal(2, { nonce: 1, signOnCreate: true });

      expect(signer.signProposal).toHaveBeenCalledWith(
        expect.objectContaining({ commitment: '0x' + 'c'.repeat(64), guardianEndpoint: 'http://localhost:3000' }),
      );
      expect(proposal.status).toBe('ready');
    });

    it('pushes an ECDSA approval with its public key', async () => {
      const ecdsa: Signer = { ...mockSigner, publicKey: '0x' + '2'.repeat(66), scheme: 'ecdsa' };
      guardian.setSigner(ecdsa);
      const approval = { scheme: 'ecdsa', signature: '0x' + 'b'.repeat(128), public_key: ecdsa.publicKey };
      mockFetch.mockResolvedValueOnce(
        pushResponse([{ signer_id: PROPOSER, signature: approval, timestamp: '2024-01-01T00:00:00Z' }]),
      );
      const multisig = createTestMultisig({ ...config, signatureScheme: 'ecdsa' as const }, ecdsa);

      const proposal = await multisig.createChangeThresholdProposal(2, { nonce: 1, signOnCreate: true });

      expect(pushedPayload().signatures).toEqual([
        { signer_id: PROPOSER, signature: { scheme: 'ecdsa', signature: '0x' + 'b'.repeat(128), public_key: ecdsa.publicKey } },
      ]);
      expect(proposal.status).toBe('ready');
    });

    it('refuses a reply that dropped the approval because GUARDIAN already held the proposal', async () => {
      mockFetch.mockResolvedValueOnce(pushResponse([]));
      const multisig = createTestMultisig(config);

      await expect(
        multisig.createChangeThresholdProposal(2, { nonce: 1, signOnCreate: true }),
      ).rejects.toThrow(/without the proposer's approval/);
      expect(multisig.listProposals()).toEqual([]);
    });

    it('refuses a reply whose proposal is not the summary this client built', async () => {
      mockFetch.mockResolvedValueOnce(pushResponse([], 'AQIDBA==', '0x' + 'd'.repeat(64)));
      const multisig = createTestMultisig(config);

      await expect(
        multisig.createChangeThresholdProposal(2, { nonce: 1, signOnCreate: true }),
      ).rejects.toThrow(/GUARDIAN returned proposal commitment 0x(d){64} but expected 0x(c){64}/);
      expect(multisig.listProposals()).toEqual([]);
    });
  });

  describe('createAddSignerProposal / createRemoveSignerProposal', () => {
    const config = {
      threshold: 2,
      signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64), '0x' + 'd'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    const mockPushResponse = (proposalType: string) => {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: 'AQID' },
              signatures: [],
              metadata: { proposal_type: proposalType, description: '' },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });
    };

    it('add: passes newThreshold from the options bag and appends the commitment', async () => {
      mockPushResponse('add_signer');
      const newCommitment = '0x' + 'e'.repeat(64);

      const multisig = createTestMultisig(config);
      await multisig.createAddSignerProposal(newCommitment, { nonce: 1, newThreshold: 3 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        3,
        [...config.signerCommitments, newCommitment].map(falconSpec),
        { accountId: expect.any(String), signatureScheme: mockSigner.scheme },
      );
    });

    it("add: takes a SignerSpec in the acting signer's scheme like a bare commitment", async () => {
      mockPushResponse('add_signer');
      const newCommitment = '0x' + 'e'.repeat(64);

      const multisig = createTestMultisig(config);
      await multisig.createAddSignerProposal(
        { commitment: newCommitment, scheme: 'falcon' },
        { nonce: 1, newThreshold: 3 },
      );

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        3,
        [...config.signerCommitments, newCommitment].map(falconSpec),
        { accountId: expect.any(String), signatureScheme: 'falcon' },
      );
    });

    it('add: targets the signer set the store holds, not a cached one', async () => {
      // A signer was added since this multisig cached its config (an
      // execution applied it, or another device's change was synced into
      // the store). The new target must keep it.
      mockPushResponse('add_signer');
      const addedSince = '0x' + '9'.repeat(64);
      const newCommitment = '0x' + 'e'.repeat(64);

      const multisig = createTestMultisig(config);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      storeHoldsConfig({
        ...config,
        signerCommitments: [...config.signerCommitments, addedSince],
      });
      await multisig.createAddSignerProposal(newCommitment, { nonce: 2 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        config.threshold,
        [...config.signerCommitments, addedSince, newCommitment].map(falconSpec),
        { accountId: expect.any(String), signatureScheme: mockSigner.scheme },
      );
    });

    it('remove: targets the signer set the store holds, not a cached one', async () => {
      mockPushResponse('remove_signer');
      const addedSince = '0x' + '9'.repeat(64);
      const removed = config.signerCommitments[0];

      const multisig = createTestMultisig(config);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      storeHoldsConfig({
        ...config,
        signerCommitments: [...config.signerCommitments, addedSince],
      });
      await multisig.createRemoveSignerProposal(removed, { nonce: 2 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        config.threshold,
        [...config.signerCommitments.filter((c) => c !== removed), addedSince].map(falconSpec),
        { accountId: expect.any(String), signatureScheme: mockSigner.scheme },
      );
    });

    it('add: rejects the GUARDIAN commitment as a signer before collecting signatures', async () => {
      const multisig = createTestMultisig(config);

      await expect(
        multisig.createAddSignerProposal(config.guardianCommitment, { nonce: 1 }),
      ).rejects.toThrow(/different from all signer commitments/);
      expect(buildUpdateSignersTransactionRequest).not.toHaveBeenCalled();
    });

    it('add: rejects growing the signer set past the on-chain cap of 64', async () => {
      const full = {
        threshold: 1,
        signerCommitments: Array.from({ length: 64 }, (_, i) =>
          '0x' + i.toString(16).padStart(64, '0'),
        ),
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(full);

      await expect(
        multisig.createAddSignerProposal('0x' + 'e'.repeat(64), { nonce: 1 }),
      ).rejects.toThrow(/at most 64/);
      expect(buildUpdateSignersTransactionRequest).not.toHaveBeenCalled();
    });

    it('add: defaults to the current threshold when newThreshold is omitted', async () => {
      mockPushResponse('add_signer');

      const multisig = createTestMultisig(config);
      await multisig.createAddSignerProposal('0x' + 'e'.repeat(64), { nonce: 1 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        config.threshold,
        expect.any(Array),
        { accountId: expect.any(String), signatureScheme: mockSigner.scheme },
      );
    });

    it('remove: passes newThreshold from the options bag and drops the commitment', async () => {
      mockPushResponse('remove_signer');

      const multisig = createTestMultisig(config);
      await multisig.createRemoveSignerProposal('0x' + 'd'.repeat(64), { nonce: 1, newThreshold: 1 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        1,
        [config.signerCommitments[0], config.signerCommitments[1]].map(falconSpec),
        { accountId: expect.any(String), signatureScheme: mockSigner.scheme },
      );
    });

    it('remove: defaults to min(current threshold, remaining signers) when newThreshold is omitted', async () => {
      mockPushResponse('remove_signer');

      const multisig = createTestMultisig(config);
      await multisig.createRemoveSignerProposal('0x' + 'd'.repeat(64), { nonce: 1 });

      expect(buildUpdateSignersTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        2,
        expect.any(Array),
        { accountId: expect.any(String), signatureScheme: mockSigner.scheme },
      );
    });
  });

  describe('legacy positional-caller guard (issue #387)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it('rejects a legacy positional nonce where the options bag is expected', async () => {
      const multisig = createTestMultisig(config);

      await expect(
        multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, 1 as any),
      ).rejects.toThrow(/issue #387/);
      await expect(
        multisig.createConsumeNotesProposal(['0x1'], 1 as any),
      ).rejects.toThrow(/issue #387/);
      await expect(
        multisig.createAddSignerProposal('0x' + 'e'.repeat(64), 1 as any),
      ).rejects.toThrow(/issue #387/);
      await expect(
        multisig.createCustomProposal(new Uint8Array([1]), 'label', 1 as any),
      ).rejects.toThrow(/issue #387/);
    });

    it('rejects a legacy trailing argument after the options slot', async () => {
      const multisig = createTestMultisig(config);

      // Pre-#387 pattern: createP2idProposal(r, f, amount, nonceHole, { noteType })
      await expect(
        (multisig.createP2idProposal as any)('0xrecipient', '0xfaucet', 100n, undefined, {
          noteType: 'private',
        }),
      ).rejects.toThrow(/issue #387/);
      // Pre-#387 pattern: createAddSignerProposal(commitment, nonceHole, newThreshold)
      await expect(
        (multisig.createAddSignerProposal as any)('0x' + 'e'.repeat(64), undefined, 3),
      ).rejects.toThrow(/issue #387/);
    });
  });

  describe('proposal nonce default (the account nonce plus one)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    /** The proposal pushes (`POST /delta/proposal`) the client made. */
    function proposalPushes(): any[] {
      return pushesTo('/delta/proposal');
    }

    function acceptedAt(nonce: number) {
      return {
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce,
            prev_commitment: LOCAL_ACCOUNT_COMMITMENT,
            delta_payload: {
              tx_summary: { data: 'AQID' },
              signatures: [],
              metadata: {
                proposal_type: 'p2id',
                bound_block_num: MOCK_BOUND_BLOCK_NUM,
                salt: MOCK_SALT_HEX,
                recipient_id: '0xrecipient',
                faucet_id: '0xfaucet',
                amount: '100',
                description: '',
              },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      };
    }

    it("labels a proposal with the store account's nonce plus one", async () => {
      const multisig = createTestMultisig(config);
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 41));
      mockFetch.mockResolvedValueOnce(acceptedAt(42));

      const proposal = await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n);

      expect(proposalPushes().map((push) => push.nonce)).toEqual([42]);
      expect(proposal.nonce).toBe(42);
    });

    it('labels from the account snapshot when the store holds no record', async () => {
      // The snapshot is a fresh account (nonce 0): its first transaction
      // will carry nonce 1, so that is the label.
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce(acceptedAt(1));

      await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n);

      expect(proposalPushes().map((push) => push.nonce)).toEqual([1]);
    });

    it('keeps an explicit nonce, still naming the state the summary was built on', async () => {
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce(acceptedAt(7));
      // The signer config refresh reads the store first, then the label.
      mockWebClient.accounts.get
        .mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 41))
        .mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 41));

      await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n, { nonce: 7 });

      const [push] = proposalPushes();
      expect(push.nonce).toBe(7);
      expect(push.delta_payload.base_commitment).toBe(LOCAL_ACCOUNT_COMMITMENT);
    });

    it('names the store account a built summary was built on as its base (#517)', async () => {
      const multisig = createTestMultisig(config);
      const builtOn = '0x' + 'D'.repeat(64);
      mockWebClient.accounts.get
        .mockResolvedValueOnce(mockedAccount(builtOn, 41))
        .mockResolvedValueOnce(mockedAccount(builtOn, 41));
      mockFetch.mockResolvedValueOnce(acceptedAt(42));

      await multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n);

      const [push] = proposalPushes();
      expect(push.nonce).toBe(42);
      expect(push.delta_payload.base_commitment).toBe('0x' + 'd'.repeat(64));
    });

    it('names no base for a summary its caller built', async () => {
      const multisig = createTestMultisig(config);
      mockFetch.mockResolvedValueOnce(acceptedAt(7));

      await multisig.createProposal(7, 'AQID', {
        proposalType: 'p2id',
        recipientId: '0xrecipient',
        faucetId: '0xfaucet',
        amount: '100',
        description: '',
      }).catch(() => undefined);

      const [push] = proposalPushes();
      expect(push.nonce).toBe(7);
      expect('base_commitment' in push.delta_payload).toBe(false);
    });

    it('refuses to label when the next nonce does not fit a safe integer', async () => {
      const multisig = createTestMultisig(config);
      // 2^53 exactly: the next nonce, 2^53 + 1, is past MAX_SAFE_INTEGER.
      mockWebClient.accounts.get.mockResolvedValueOnce(
        mockedAccount(LOCAL_ACCOUNT_COMMITMENT, Number.MAX_SAFE_INTEGER + 1),
      );

      await expect(
        multisig.createP2idProposal('0xrecipient', '0xfaucet', 100n),
      ).rejects.toThrow(/too large to label a proposal with as a number; pass options\.nonce/);
      expect(proposalPushes()).toEqual([]);
    });
  });

  describe('createSwitchGuardianProposal', () => {
    it('should verify new endpoint commitment before creating proposal', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: multisig.accountId,
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createSwitchGuardianProposal('http://new-guardian.com', newGuardianPubkey);

      expect(proposal.metadata?.proposalType).toBe('switch_guardian');
      expect(pushesTo('/delta/proposal').at(-1).delta_payload.base_commitment).toMatch(
        /^0x[0-9a-f]{64}$/,
      );
      if (proposal.metadata?.proposalType === 'switch_guardian') {
        expect(proposal.metadata.newGuardianEndpoint).toBe('http://new-guardian.com');
      }
      expect(mockFetch).toHaveBeenCalledWith(
        'http://new-guardian.com/pubkey?scheme=falcon',
        expect.objectContaining({ method: 'GET' })
      );
    });

    it('records the threshold the store holds, not a cached one', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      storeHoldsConfig({ ...config, threshold: 2 });
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: multisig.accountId,
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createSwitchGuardianProposal(
        'http://new-guardian.com',
        newGuardianPubkey,
        { nonce: 2 },
      );

      expect(proposal.metadata?.requiredSignatures).toBe(2);
    });

    it('rejects a new GUARDIAN that is one of the approvers before contacting its endpoint', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });

      await expect(
        multisig.createSwitchGuardianProposal('http://new-guardian.com', '0x' + 'a'.repeat(64)),
      ).rejects.toThrow(/different from all signer commitments/);
      expect(mockFetch).not.toHaveBeenCalled();
      expect(buildUpdateGuardianTransactionRequest).not.toHaveBeenCalled();
    });

    it('should reject switch proposal when endpoint commitment does not match', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: '0x' + '2'.repeat(64) }),
      });

      await expect(
        multisig.createSwitchGuardianProposal('http://new-guardian.com', '0x' + '1'.repeat(64))
      ).rejects.toThrow('Refusing to use GUARDIAN endpoint');
    });

    it('should use the signer scheme when resolving new GUARDIAN commitments', async () => {
      const ecdsaSigner: Signer = {
        ...mockSigner,
        publicKey: '0x' + '2'.repeat(66),
        scheme: 'ecdsa',
      };
      guardian.setSigner(ecdsaSigner);

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        signatureScheme: 'ecdsa' as const,
      };

      const multisig = createTestMultisig(config, ecdsaSigner);
      const newGuardianCommitment = '0x' + '1'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianCommitment }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: multisig.accountId,
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createSwitchGuardianProposal('http://new-guardian.com', newGuardianCommitment);

      expect(mockFetch).toHaveBeenCalledWith(
        'http://new-guardian.com/pubkey?scheme=ecdsa',
        expect.objectContaining({ method: 'GET' }),
      );
      expect(buildUpdateGuardianTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        newGuardianCommitment,
        { accountId: expect.any(String), signatureScheme: 'ecdsa' },
      );
    });

    it('builds a self_executed switch on a guardian_executable client', async () => {
      vi.mocked(executeForSummaryAtTip).mockResolvedValue({
        serialize: () => new Uint8Array([1, 2, 3]),
      } as any);
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const newGuardianCommitment = '0x' + '1'.repeat(64);
      const pushed: any[] = [];
      mockFetch.mockImplementation(async (url: string, init: RequestInit) => {
        if (new URL(url).pathname === '/pubkey') {
          return { ok: true, json: async () => ({ commitment: newGuardianCommitment }) };
        }
        pushed.push(JSON.parse(String(init.body)));
        return {
          ok: true,
          json: async () => ({
            delta: {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: { tx_summary: { data: 'AQID' }, signatures: [] },
              status: { status: 'pending', timestamp: '2024-01-01T00:00:00Z', proposer_id: '0x', cosigner_sigs: [] },
            },
            commitment: '0x' + 'c'.repeat(64),
          }),
        };
      });
      const multisig = new Multisig(
        mockAccount,
        config,
        guardian,
        mockSigner,
        mockWebClient,
        undefined,
        MIDEN_RPC_ENDPOINT,
        undefined,
        undefined,
        'guardian_executable',
      );
      vi.mocked(buildUpdateGuardianTransactionRequest).mockClear();

      await multisig.createSwitchGuardianProposal('http://new-guardian.com', newGuardianCommitment, { nonce: 1 });
      await multisig.createSwitchGuardianProposal('http://new-guardian.com', newGuardianCommitment, {
        nonce: 1,
        approvalExpirationDelta: 500,
      });
      mockFetch.mockReset();

      expect(pushed).toHaveLength(2);
      for (const body of pushed) {
        expect(body.delta_payload).not.toHaveProperty('transaction_request');
      }
      const bounds = vi
        .mocked(buildUpdateGuardianTransactionRequest)
        .mock.calls.map((call) => call[2]);
      expect(bounds[0].approvalExpirationDelta).toBeUndefined();
      expect(bounds[0].transactionExpirationDelta).toBeUndefined();
      expect(bounds[1].approvalExpirationDelta).toBe(500);
      expect(bounds[1].transactionExpirationDelta).toBeUndefined();
    });
  });

  describe('createSwitchGuardianProposalOffline (issue #433)', () => {
    const NEW_GUARDIAN_ENDPOINT = 'http://new-guardian.com';
    const newGuardianPubkey = '0x' + '9'.repeat(64);

    // Routes fetch by target: the new GUARDIAN answers, everything else — in
    // particular the current GUARDIAN at localhost:3000 — is network-dead.
    // This is the exact scenario the offline path exists for (0xMiden/wallet#782).
    function stubFetchWithDeadCurrentGuardian(
      newGuardianResponses: Record<string, unknown> = {},
    ): void {
      mockFetch.mockImplementation(async (url: string) => {
        const parsed = new URL(url);
        if (parsed.origin !== NEW_GUARDIAN_ENDPOINT) {
          throw new Error(`current GUARDIAN unreachable: ${url}`);
        }
        if (parsed.pathname === '/pubkey') {
          return { ok: true, json: async () => ({ commitment: newGuardianPubkey }) };
        }
        return {
          ok: true,
          json: async () => ({ success: true, message: 'ok', ...newGuardianResponses }),
        };
      });
    }

    it('keeps the cached offline proposal across listings that cannot include it', async () => {
      // The current GUARDIAN never received this proposal, so its listings
      // omit it forever; syncs must not expire it before export/execution.
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      stubFetchWithDeadCurrentGuardian();

      const exported = await multisig.createSwitchGuardianProposalOffline(
        NEW_GUARDIAN_ENDPOINT,
        newGuardianPubkey,
        { nonce: 7 },
      );

      mockFetch.mockImplementation(async () => ({
        ok: true,
        json: async () => ({ proposals: [] }),
      }));
      await multisig.syncProposals();
      const second = await multisig.syncProposals();
      expect(second.map((p) => p.id)).toEqual([exported.commitment]);
      expect(multisig.listProposals().map((p) => p.id)).toEqual([exported.commitment]);
    });

    it('labels with the nonce of the account the sync refreshed, plus one', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      stubFetchWithDeadCurrentGuardian();
      // The node sync refreshes the account to nonce 4 before the proposal
      // is built, so the default label is 5, not the snapshot's 1. The
      // refresh re-detects the config from that account, so the detector
      // must report this test's signer.
      mockDetectConfig.mockReturnValue({
        threshold: 1,
        numSigners: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      });
      mockWebClient.accounts.get.mockResolvedValue({
        ...mockAccount,
        ...mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1),
      });
      mockWebClient.syncChain.mockImplementationOnce(async () => {
        mockWebClient.accounts.get.mockResolvedValue({
          ...mockAccount,
          ...mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 4),
        });
      });

      const exported = await multisig.createSwitchGuardianProposalOffline(
        NEW_GUARDIAN_ENDPOINT,
        newGuardianPubkey,
      );

      // Read after the sync (4 + 1), not from the account before it (1 + 1).
      expect(exported.nonce).toBe(5);
      expect(mockWebClient.syncChain).toHaveBeenCalled();
    });

    it('creates, signs, and caches the proposal without contacting the current GUARDIAN', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      stubFetchWithDeadCurrentGuardian();

      const exported = await multisig.createSwitchGuardianProposalOffline(
        NEW_GUARDIAN_ENDPOINT,
        newGuardianPubkey,
        { nonce: 7 },
      );

      expect(exported.accountId).toBe(multisig.accountId);
      expect(exported.nonce).toBe(7);
      expect(exported.commitment).toBe('0x' + 'c'.repeat(64));
      expect(exported.metadata.proposalType).toBe('switch_guardian');
      if (exported.metadata.proposalType === 'switch_guardian') {
        expect(exported.metadata.newGuardianEndpoint).toBe(NEW_GUARDIAN_ENDPOINT);
        expect(exported.metadata.newGuardianPubkey).toBe(newGuardianPubkey);
        expect(exported.metadata.boundBlockNum).toBe(MOCK_BOUND_BLOCK_NUM);
        expect(exported.metadata.chainAnchor).toBeUndefined();
        expect(exported.metadata.saltHex).toBe('0x' + 'd'.repeat(64));
      }

      // The proposer's signature is included, over the exported commitment.
      expect(exported.signatures).toHaveLength(1);
      expect(exported.signatures[0].commitment).toBe(mockSigner.commitment);
      expect(exported.signatures[0].scheme).toBe('falcon');
      expect(mockSigner.signCommitment).toHaveBeenCalledWith(exported.commitment);

      // The only network call is the new endpoint's /pubkey verification.
      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(mockFetch).toHaveBeenCalledWith(
        `${NEW_GUARDIAN_ENDPOINT}/pubkey?scheme=falcon`,
        expect.objectContaining({ method: 'GET' }),
      );
      // Pre-build node sync (mirrors the Rust sync_network_only).
      expect(mockWebClient.syncChain).toHaveBeenCalled();

      // Cached locally, ready at threshold 1 (proposer already signed).
      const cached = multisig.listProposals();
      expect(cached).toHaveLength(1);
      expect(cached[0].id).toBe(exported.commitment);
      expect(cached[0].status).toBe('ready');
    });

    it('picks up an on-chain threshold change during the pre-build sync (PR #436 review)', async () => {
      const signerB = '0x' + '8'.repeat(64);
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment, signerB],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      stubFetchWithDeadCurrentGuardian();

      // The synced store reports the threshold now at 2; with the stale
      // cached config (threshold 1) the proposal would flip to 'ready' on the
      // proposer's signature alone and fail only at submission.
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount('0x' + 'b'.repeat(64), 1));
      mockDetectConfig.mockReturnValueOnce({
        threshold: 2,
        numSigners: 2,
        signerCommitments: [mockSigner.commitment, signerB],
        guardianCommitment: '0x' + 'c'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      });

      const exported = await multisig.createSwitchGuardianProposalOffline(
        NEW_GUARDIAN_ENDPOINT,
        newGuardianPubkey,
        { nonce: 9 },
      );

      expect(exported.metadata.requiredSignatures).toBe(2);
      expect(exported.signatures).toHaveLength(1);
      expect(multisig.listProposals()[0].status).toBe('pending');
    });

    it('rejects when the new endpoint commitment does not match, before building or signing', async () => {
      vi.mocked(buildUpdateGuardianTransactionRequest).mockClear();
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: '0x' + '2'.repeat(64) }),
      });

      await expect(
        multisig.createSwitchGuardianProposalOffline(NEW_GUARDIAN_ENDPOINT, newGuardianPubkey),
      ).rejects.toThrow('Refusing to use GUARDIAN endpoint');
      expect(buildUpdateGuardianTransactionRequest).not.toHaveBeenCalled();
      expect(mockSigner.signCommitment).not.toHaveBeenCalled();
      expect(multisig.listProposals()).toHaveLength(0);
    });

    it('rejects legacy positional callers (issue #387)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      await expect(
        (multisig.createSwitchGuardianProposalOffline as any)(
          NEW_GUARDIAN_ENDPOINT,
          newGuardianPubkey,
          123,
        ),
      ).rejects.toThrow('trailing options object');
    });

    it('supports the full offline trio: create → cosign → execute against a dead current GUARDIAN', async () => {
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      try {
        const signerB: Signer = {
          ...mockSigner,
          commitment: '0x' + '8'.repeat(64),
          signCommitment: vi.fn().mockReturnValue('0x' + 'e'.repeat(128)),
        };
        const config = {
          threshold: 2,
          signerCommitments: [mockSigner.commitment, signerB.commitment],
          guardianCommitment: '0x' + 'c'.repeat(64),
        };
        stubFetchWithDeadCurrentGuardian({ ack_pubkey: '0x' + 'f'.repeat(64) });

        // Proposer (signer A) creates the proposal fully offline.
        const proposerClient = createTestMultisig(config);
        storeHoldsConfig(config);
        const exported = await proposerClient.createSwitchGuardianProposalOffline(
          NEW_GUARDIAN_ENDPOINT,
          newGuardianPubkey,
          { nonce: 1 },
        );
        expect(proposerClient.listProposals()[0].status).toBe('pending');

        // Cosigner (signer B) imports and signs side-channel.
        const cosignerClient = createTestMultisig(config, signerB);
        const importedByCosigner = await cosignerClient.importProposal(JSON.stringify(exported));
        expect(importedByCosigner.status).toBe('pending');
        const signedJson = await cosignerClient.signProposalOffline(importedByCosigner.id);

        // Proposer imports the cosigned proposal — now at threshold.
        const readyProposal = await proposerClient.importProposal(signedJson);
        expect(readyProposal.status).toBe('ready');
        expect(readyProposal.signatures).toHaveLength(2);

        // Execution succeeds with the current GUARDIAN unreachable: the
        // canonicalization push is best-effort, and registration goes to the
        // new GUARDIAN only. The store is read for the state the switch
        // executes on, then refreshed after it.
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });
        await expect(proposerClient.executeProposal(readyProposal.id)).resolves.toBeUndefined();

        expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
        expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
        expect(proposerClient.listProposals()[0].status).toBe('finalized');
        expect(warnSpy).toHaveBeenCalledWith(
          expect.stringContaining('pre-switch GUARDIAN'),
          expect.any(Error),
        );
      } finally {
        warnSpy.mockRestore();
      }
    });
  });

  describe('createUpdateProcedureThresholdProposal', () => {
    it('should create procedure-threshold update proposals', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'update_procedure_threshold',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            target_procedure: 'send_asset',
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createUpdateProcedureThresholdProposal('send_asset', 1, { nonce: 1 });

      expect(buildUpdateProcedureThresholdTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        'send_asset',
        1,
        { accountId: expect.any(String), signatureScheme: 'falcon' },
      );
      expect(proposal.metadata.proposalType).toBe('update_procedure_threshold');
      if (proposal.metadata.proposalType === 'update_procedure_threshold') {
        expect(proposal.metadata.targetProcedure).toBe('send_asset');
        expect(proposal.metadata.targetThreshold).toBe(1);
      }
    });

    it('passes the signer scheme to ECDSA procedure-threshold updates', async () => {
      const ecdsaSigner: Signer = {
        ...mockSigner,
        publicKey: '0x' + '2'.repeat(66),
        scheme: 'ecdsa',
      };
      guardian.setSigner(ecdsaSigner);

      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        signatureScheme: 'ecdsa' as const,
      };

      const multisig = createTestMultisig(config, ecdsaSigner);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'update_procedure_threshold',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            target_procedure: 'send_asset',
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createUpdateProcedureThresholdProposal('send_asset', 1, { nonce: 1 });

      expect(buildUpdateProcedureThresholdTransactionRequest).toHaveBeenCalledWith(
        mockWebClient,
        'send_asset',
        1,
        { accountId: expect.any(String), signatureScheme: 'ecdsa' },
      );
    });
  });

  describe('signProposal', () => {
    it('should sign a proposal', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // First create a proposal
      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createProposal(1, 'AQID', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 1,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      });

      const signedDelta = {
        ...mockDelta,
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: mockSigner.commitment,
              signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
              timestamp: '2024-01-01T01:00:00Z',
            },
          ],
        },
        delta_payload: {
          ...mockDelta.delta_payload,
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            description: '',
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
          },
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => signedDelta,
      });

      const proposalId = '0x' + 'c'.repeat(64);
      const signedProposal = await multisig.signProposal(proposalId);

      expect(mockSigner.signCommitment).toHaveBeenCalledWith(proposalId);
      expect(signedProposal.signatures.length).toBe(1);
    });

    it('names its GUARDIAN to a signer that approves from the summary', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const signer: Signer = { ...mockSigner, signProposal: vi.fn().mockResolvedValue('0x' + 'b'.repeat(128)) };
      guardian.setSigner(signer);
      const multisig = createTestMultisig(config, signer);

      // First create a proposal
      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createProposal(1, 'AQID', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 1,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      });

      const signedDelta = {
        ...mockDelta,
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: mockSigner.commitment,
              signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
              timestamp: '2024-01-01T01:00:00Z',
            },
          ],
        },
        delta_payload: {
          ...mockDelta.delta_payload,
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            description: '',
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
          },
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => signedDelta,
      });

      const proposalId = '0x' + 'c'.repeat(64);
      const signedProposal = await multisig.signProposal(proposalId);

      expect(signer.signProposal).toHaveBeenCalledWith(
        expect.objectContaining({ commitment: proposalId, guardianEndpoint: 'http://localhost:3000' }),
      );
      expect(signedProposal.signatures.length).toBe(1);
    });

    it('should reject signing when metadata does not match tx_summary', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createProposal(1, 'AQID', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 1,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      });

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'f'.repeat(64),
        }),
      } as any);

      await expect(multisig.signProposal('0x' + 'c'.repeat(64))).rejects.toThrow(
        'Invalid proposal: metadata does not match tx_summary'
      );
    });

    it('should reject proposals for a different account before signing', async () => {
      const config = {
        threshold: 1,
        signerCommitments: [mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'd'.repeat(64);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'f'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: {
                  proposal_type: 'add_signer',
                  bound_block_num: MOCK_BOUND_BLOCK_NUM,
                  salt: MOCK_SALT_HEX,
                  description: '',
                  target_threshold: 1,
                  signer_commitments: [mockSigner.commitment],
                },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });

      await expect(multisig.signProposal(proposalId)).rejects.toThrow(
        'Proposal is for a different account: 0x' + 'f'.repeat(30),
      );
      expect(mockSigner.signCommitment).not.toHaveBeenCalled();
    });
  });

  describe('importProposal', () => {
    it('should reject imported proposals whose metadata does not match tx_summary', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'f'.repeat(64),
        }),
      } as any);

      await expect(
        multisig.importProposal(
          JSON.stringify({
            accountId: '0x' + 'a'.repeat(30),
            nonce: 1,
            commitment: '0x' + 'c'.repeat(64),
            txSummaryBase64: 'AQID',
            signatures: [],
            metadata: {
              proposalType: 'add_signer',
              boundBlockNum: MOCK_BOUND_BLOCK_NUM,
              saltHex: MOCK_SALT_HEX,
              targetThreshold: 1,
              targetSignerCommitments: ['0x' + 'a'.repeat(64)],
              description: '',
            },
          })
        )
      ).rejects.toThrow('Invalid proposal: metadata does not match tx_summary');
    });
  });

  describe('signProposalOffline', () => {
    it('should reject signing imported proposals whose metadata does not match tx_summary', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'c'.repeat(64),
        }),
      } as any);

      const proposal = await multisig.importProposal(
        JSON.stringify({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          commitment: '0x' + 'c'.repeat(64),
          txSummaryBase64: 'AQID',
          signatures: [],
          metadata: {
            proposalType: 'add_signer',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        })
      );

      proposal.metadata = {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 2,
        targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        description: '',
      };

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'f'.repeat(64),
        }),
      } as any);

      await expect(multisig.signProposalOffline(proposal.id)).rejects.toThrow(
        'Invalid proposal: metadata does not match tx_summary'
      );
    });
  });

  describe('a proposal carrying a stored request', () => {
    const ENVELOPE = {
      format_version: 1,
      protocol_line: '0.19',
      checksum: '0xba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
      bytes: 'YWJj',
    };

    function served(transactionRequest: typeof ENVELOPE | undefined, cosignerSigs: unknown[]) {
      return {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            chain_anchor: MOCK_CHAIN_ANCHOR_B64,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
          ...(transactionRequest ? { transaction_request: transactionRequest } : {}),
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: cosignerSigs,
        },
      };
    }

    const FIRST_SIGNATURE = {
      signer_id: '0x' + 'a'.repeat(64),
      signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
      timestamp: '2024-01-01T00:00:00Z',
    };
    const ourSignature = () => ({
      signer_id: mockSigner.commitment,
      signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
      timestamp: '2024-01-01T01:00:00Z',
    });

    async function listSignAndExport(transactionRequest: typeof ENVELOPE | undefined) {
      const multisig = createTestMultisig({
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockFetch.mockReset();
      mockFetch
        .mockResolvedValueOnce({
          ok: true,
          json: async () => ({ proposals: [served(transactionRequest, [FIRST_SIGNATURE])] }),
        })
        .mockResolvedValueOnce({
          ok: true,
          json: async () => served(transactionRequest, [FIRST_SIGNATURE, ourSignature()]),
        })
        .mockResolvedValueOnce({
          ok: true,
          json: async () => served(transactionRequest, [FIRST_SIGNATURE, ourSignature()]),
        });

      const [listed] = await multisig.syncProposals();
      const signed = await multisig.signProposal(listed.id);
      const exported = await multisig.exportProposal(listed.id);
      const signRequestBody = JSON.parse(String(mockFetch.mock.calls[1][1].body));
      mockFetch.mockReset();
      return { listed, signed, exported, signRequestBody };
    }

    it('is listed, verified, signed and exported exactly like one without it', async () => {
      const without = await listSignAndExport(undefined);
      const withRequest = await listSignAndExport(ENVELOPE);

      expect(withRequest.listed.verification).toEqual(without.listed.verification);
      expect(withRequest.listed).toEqual(without.listed);
      expect(withRequest.signRequestBody).toEqual(without.signRequestBody);
      expect(withRequest.signed).toEqual(without.signed);
      expect(withRequest.signed.signatures).toHaveLength(2);
      expect(withRequest.exported).toEqual(without.exported);
    });
  });

  describe('exportProposal', () => {
    it('should export proposal for offline signing', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => mockProposals[0],
      });

      // The proposal ID is computed from tx_summary, which is mocked to return 'c'.repeat(64)
      const exported = await multisig.exportProposal('0x' + 'c'.repeat(64));

      expect(exported.accountId).toBe('0x' + 'a'.repeat(30));
      expect(exported.nonce).toBe(1);
      expect(exported.txSummaryBase64).toBe('AQID');
      expect(exported.signatures.length).toBe(1);
    });

    it('should preserve ECDSA signature metadata in exported proposals', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const publicKey = '0x' + 'd'.repeat(66);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'change_threshold',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
              target_threshold: 2,
              signer_commitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: {
                  scheme: 'ecdsa',
                  signature: '0x' + 'e'.repeat(130),
                  public_key: publicKey,
                  message_format: 'eip712',
                },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        }),
      });

      const exported = await multisig.exportProposal('0x' + 'c'.repeat(64));

      expect(exported.signatures).toEqual([
        {
          commitment: '0x' + 'a'.repeat(64),
          signatureHex: '0x' + 'e'.repeat(130),
          scheme: 'ecdsa',
          publicKey,
          messageFormat: 'eip712',
          timestamp: '2024-01-01T00:00:00Z',
        },
      ]);
    });

    it('should throw if proposal not found', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      mockFetch.mockResolvedValueOnce({
        ok: false,
        status: 404,
        statusText: 'Not Found',
        headers: new Headers(),
        // Feature 009: only a conforming { code, message, meta } envelope is
        // folded into the error message; raw text bodies are dropped.
        text: async () =>
          JSON.stringify({
            code: 'proposal_not_found',
            message: 'Proposal not found',
            meta: { retryable: false },
          }),
      });

      await expect(
        multisig.exportProposal('0x' + 'nonexistent'.repeat(5))
      ).rejects.toThrow('Proposal not found');
    });
  });

  describe('importProposal', () => {
    it('should reject imported signatures with non-32-byte signer IDs', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const exported = {
        accountId: multisig.accountId,
        nonce: 1,
        commitment: '0x' + 'c'.repeat(64),
        txSummaryBase64: 'AQID',
        signatures: [
          {
            commitment: '0x1',
            signatureHex: '0x' + 'b'.repeat(128),
          },
        ],
        metadata: {
          proposalType: 'add_signer' as const,
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          description: '',
        },
      };

      await expect(multisig.importProposal(JSON.stringify(exported))).rejects.toThrow(
        'expected signerId as 32-byte hex',
      );
    });

    it.each([
      ['raw', undefined],
      ['EIP-712', 'eip712'],
    ] as const)('should preserve ECDSA imported signature metadata (%s)', async (_label, messageFormat) => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const publicKey = '0x' + 'd'.repeat(66);

      const proposal = await multisig.importProposal(
        JSON.stringify({
          accountId: multisig.accountId,
          nonce: 1,
          commitment: '0x' + 'c'.repeat(64),
          txSummaryBase64: 'AQID',
          signatures: [
            {
              commitment: '0x' + 'a'.repeat(64),
              signatureHex: '0x' + 'b'.repeat(130),
              scheme: 'ecdsa',
              publicKey,
              ...(messageFormat ? { messageFormat } : {}),
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'change_threshold',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        })
      );

      expect(proposal.signatures).toEqual([
        {
          signerId: '0x' + 'a'.repeat(64),
          signature: {
            scheme: 'ecdsa',
            signature: '0x' + 'b'.repeat(130),
            publicKey,
            ...(messageFormat ? { messageFormat } : {}),
          },
          timestamp: '2024-01-01T00:00:00Z',
        },
      ]);
      const exported = JSON.parse(multisig.exportProposalToJson(proposal.id));
      expect(exported.signatures[0].messageFormat).toBe(messageFormat);
      if (messageFormat === undefined) {
        expect(exported.signatures[0]).not.toHaveProperty('messageFormat');
      }
      const reimported = await multisig.importProposal(JSON.stringify(exported));
      expect(reimported.signatures[0].signature).toEqual(proposal.signatures[0].signature);
      exported.signatures[0].messageFormat = 'unknown';
      await expect(multisig.importProposal(JSON.stringify(exported)))
        .rejects.toThrow('unsupported message format');
    });

    it('should reject imported ECDSA signatures without a public key', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      await expect(
        multisig.importProposal(
          JSON.stringify({
            accountId: multisig.accountId,
            nonce: 1,
            commitment: '0x' + 'c'.repeat(64),
            txSummaryBase64: 'AQID',
            signatures: [
              {
                commitment: '0x' + 'a'.repeat(64),
                signatureHex: '0x' + 'b'.repeat(130),
                scheme: 'ecdsa',
              },
            ],
            metadata: {
              proposalType: 'change_threshold',
              boundBlockNum: MOCK_BOUND_BLOCK_NUM,
              saltHex: MOCK_SALT_HEX,
              targetThreshold: 1,
              targetSignerCommitments: ['0x' + 'a'.repeat(64)],
              description: '',
            },
          })
        )
      ).rejects.toThrow('ECDSA signature for 0x' + 'a'.repeat(64) + ' is missing publicKey');
    });

    it('should reject offline signing if an imported proposal account is changed', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), mockSigner.commitment],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const exported = {
        accountId: multisig.accountId,
        nonce: 1,
        commitment: '0x' + 'c'.repeat(64),
        txSummaryBase64: 'AQID',
        signatures: [],
        metadata: {
          proposalType: 'add_signer' as const,
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          targetThreshold: 2,
          targetSignerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
          description: '',
        },
      };

      const proposal = await multisig.importProposal(JSON.stringify(exported));
      proposal.accountId = '0x' + 'f'.repeat(30);

      await expect(multisig.signProposalOffline(proposal.id)).rejects.toThrow(
        'Proposal is for a different account: 0x' + 'f'.repeat(30),
      );
      expect(mockSigner.signCommitment).not.toHaveBeenCalled();
    });
  });

  describe('createTransactionProposalRequest', () => {
    it('should return a ready non-switch_guardian request without executing it', async () => {
      const { buildSignatureAdviceEntry, signatureHexToBytes } = await import('./utils/signature.js');
      vi.mocked(signatureHexToBytes).mockClear();
      vi.mocked(buildSignatureAdviceEntry).mockClear();

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        guardianPublicKey: '0x' + '1'.repeat(66),
        signatureScheme: 'ecdsa' as const,
      };

      const ecdsaSigner: Signer = {
        ...mockSigner,
        scheme: 'ecdsa',
        publicKey: '0x' + '2'.repeat(66),
      };

      // The store holds the ECDSA account the cached config describes.
      storeHoldsConfig({
        ...config,
        signers: config.signerCommitments.map((commitment) => ({ commitment, scheme: 'ecdsa' as const })),
        guardianScheme: 'ecdsa',
      });
      const multisig = createTestMultisig(config, ecdsaSigner);
      const cachedProposalId = '0x' + 'c'.repeat(64);
      const requestedProposalId = '0x' + 'C'.repeat(64);
      const cosignerPubkey = '0x' + '3'.repeat(66);
      const ackPubkey = '0x' + '4'.repeat(66);
      const cosignerSignature = '0x' + '5'.repeat(130);
      const ackSignature = '0x' + '6'.repeat(130);
      const saltHex = '0x' + '7'.repeat(64);
      vi.mocked(summarySalt).mockReturnValue({ toHex: () => saltHex } as never);
      const finalRequest = { kind: 'final-change-threshold-request' };

      vi.mocked(buildUpdateSignersTransactionRequest)
        .mockResolvedValueOnce({
          request: { kind: 'verify-change-threshold-request' },
          salt: { toHex: () => '0x' + 'd'.repeat(64) },
          configHash: { toHex: () => '0x' + 'e'.repeat(64) },
        } as any)
        .mockResolvedValueOnce({
          request: finalRequest,
          salt: { toHex: () => '0x' + 'd'.repeat(64) },
          configHash: { toHex: () => '0x' + 'e'.repeat(64) },
        } as any);

      (multisig as any).proposals.set(cachedProposalId, {
        id: cachedProposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: {
              scheme: 'ecdsa',
              signature: cosignerSignature,
              publicKey: cosignerPubkey,
            },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'change_threshold',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          saltHex,
          description: '',
        },
      });

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'change_threshold',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'a'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                timestamp: '2024-01-01T00:00:00Z',
                signature: {
                  scheme: 'ecdsa',
                  signature: cosignerSignature,
                  public_key: cosignerPubkey,
                },
              },
            ],
          },
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: ackSignature,
          ack_pubkey: ackPubkey,
          ack_scheme: 'ecdsa',
        }),
      });

      await expect(
        multisig.createTransactionProposalRequest(requestedProposalId)
      ).resolves.toBe(finalRequest);

      expect(vi.mocked(signatureHexToBytes)).toHaveBeenNthCalledWith(
        1,
        cosignerSignature,
        'ecdsa',
      );
      expect(vi.mocked(signatureHexToBytes)).toHaveBeenNthCalledWith(
        2,
        ackSignature,
        'ecdsa',
      );
      expect(vi.mocked(buildSignatureAdviceEntry)).toHaveBeenNthCalledWith(
        1,
        expect.anything(),
        expect.anything(),
        expect.anything(),
      );
      expect(vi.mocked(buildSignatureAdviceEntry)).toHaveBeenNthCalledWith(
        2,
        expect.anything(),
        expect.anything(),
        expect.anything(),
      );
      // The advice payload now comes from the SDK, so the routing assertion is
      // the commitment each entry is keyed on: cosigner first, GUARDIAN ack
      // second. Swapping the two entries must not pass.
      const adviceCalls = vi.mocked(buildSignatureAdviceEntry).mock.calls;
      expect(adviceCalls[0][0].toHex()).toBe(config.signerCommitments[0]);
      expect(adviceCalls[1][0].toHex()).toBe(config.guardianCommitment);
      const executionOptions = vi.mocked(buildUpdateSignersTransactionRequest).mock.calls.at(-1)?.[3];
      expect(executionOptions?.salt?.toHex()).toBe(saltHex);
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.proveTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.submitProvenTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.applyTransaction).not.toHaveBeenCalled();
    });

    it('refuses to assemble a request whose approval has expired (protocol 0.17)', async () => {
      const { buildSignatureAdviceEntry, signatureHexToBytes } = await import('./utils/signature.js');
      vi.mocked(signatureHexToBytes).mockClear();
      vi.mocked(buildSignatureAdviceEntry).mockClear();

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        guardianPublicKey: '0x' + '1'.repeat(66),
        signatureScheme: 'ecdsa' as const,
      };

      const ecdsaSigner: Signer = {
        ...mockSigner,
        scheme: 'ecdsa',
        publicKey: '0x' + '2'.repeat(66),
      };

      // The store holds the ECDSA account the cached config describes, so the
      // ECDSA approval counts and the expiry is what refuses the request.
      storeHoldsConfig({
        ...config,
        signers: config.signerCommitments.map(ecdsaSpec),
        guardianScheme: 'ecdsa',
      });
      const multisig = createTestMultisig(config, ecdsaSigner);
      const cachedProposalId = '0x' + 'c'.repeat(64);
      const requestedProposalId = '0x' + 'C'.repeat(64);
      const cosignerPubkey = '0x' + '3'.repeat(66);
      const ackPubkey = '0x' + '4'.repeat(66);
      const cosignerSignature = '0x' + '5'.repeat(130);
      const ackSignature = '0x' + '6'.repeat(130);
      const saltHex = '0x' + '7'.repeat(64);
      vi.mocked(summarySalt).mockReturnValue({ toHex: () => saltHex } as never);
      const finalRequest = { kind: 'final-change-threshold-request' };
      // The summary binds an approval that expired at the current sync height.
      vi.mocked(summaryApprovalExpirationBlockNum).mockReturnValue(MOCK_BOUND_BLOCK_NUM + 10);
      mockWebClient.getSyncHeight.mockResolvedValue(MOCK_BOUND_BLOCK_NUM + 10);

      vi.mocked(buildUpdateSignersTransactionRequest)
        .mockResolvedValueOnce({
          request: { kind: 'verify-change-threshold-request' },
          salt: { toHex: () => '0x' + 'd'.repeat(64) },
          configHash: { toHex: () => '0x' + 'e'.repeat(64) },
        } as any)
        .mockResolvedValueOnce({
          request: finalRequest,
          salt: { toHex: () => '0x' + 'd'.repeat(64) },
          configHash: { toHex: () => '0x' + 'e'.repeat(64) },
        } as any);

      (multisig as any).proposals.set(cachedProposalId, {
        id: cachedProposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: {
              scheme: 'ecdsa',
              signature: cosignerSignature,
              publicKey: cosignerPubkey,
            },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'change_threshold',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          saltHex,
          description: '',
        },
      });

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'change_threshold',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'a'.repeat(64),
            cosigner_sigs: [],
          },
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: ackSignature,
          ack_pubkey: ackPubkey,
          ack_scheme: 'ecdsa',
        }),
      });

      await expect(
        multisig.createTransactionProposalRequest(requestedProposalId),
      ).rejects.toThrow(/approval expired at block/);
      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
    });

    it('should return a ready switch_guardian request without executing it', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);
      const finalRequest = { kind: 'final-switch-guardian-request' };

      // switch_guardian is exempt from binding re-execution, so only the single
      // final-request build happens here.
      vi.mocked(buildUpdateGuardianTransactionRequest)
        .mockResolvedValueOnce({
          request: finalRequest,
          salt: { toHex: () => '0x' + 'd'.repeat(64) },
        } as any);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      // The pre-switch GUARDIAN serves the proposal, pinned to the state this
      // client holds: the pinned-base check reads it first and passes.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });

      await expect(multisig.createTransactionProposalRequest(proposalId)).resolves.toBe(finalRequest);

      // The served proposal and the endpoint commitment: no push, no execution.
      expect(mockFetch).toHaveBeenCalledTimes(2);
      expect(String(mockFetch.mock.calls[0][0])).toContain('/delta/proposal');
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.proveTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.submitProvenTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.applyTransaction).not.toHaveBeenCalled();
    });

    it('should throw if proposal not found locally', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      await expect(
        multisig.createTransactionProposalRequest('0x' + 'nonexistent'.repeat(5))
      ).rejects.toThrow('Proposal not found');
    });

    it('should throw if proposal is still pending', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      storeHoldsConfig(config);

      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
              target_threshold: 2,
              signer_commitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      await multisig.syncProposals();

      await expect(
        multisig.createTransactionProposalRequest('0x' + 'c'.repeat(64))
      ).rejects.toThrow('not ready for execution');
    });

    it('should throw when proposal metadata does not match tx_summary', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + 'd'.repeat(64),
        }),
      } as any);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'change_threshold',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          description: '',
        },
      });

      await expect(multisig.createTransactionProposalRequest(proposalId)).rejects.toThrow(
        `Invalid proposal: metadata does not match tx_summary for ${proposalId}`
      );
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
    });

    it('should reject switch_guardian requests when endpoint commitment mismatches', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: '0x' + '2'.repeat(64) }),
      });

      await expect(multisig.createTransactionProposalRequest(proposalId)).rejects.toThrow(
        'Refusing to use GUARDIAN endpoint'
      );
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
    });

    it('should reject duplicate normalized signer IDs during request creation', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
          {
            signerId: '0x' + 'A'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'c'.repeat(128) },
            timestamp: '2024-01-01T00:00:01Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      await expect(multisig.createTransactionProposalRequest(proposalId)).rejects.toThrow(
        'duplicate signatures for signer',
      );
    });

    it('should build a fresh tx commitment word for each advice entry during request creation', async () => {
      const { buildSignatureAdviceEntry } = await import('./utils/signature.js');
      const { Word } = await import('@miden-sdk/miden-sdk');

      const originalAdviceImpl = vi.mocked(buildSignatureAdviceEntry).getMockImplementation();
      const originalWordFromHexImpl = vi.mocked(Word.fromHex).getMockImplementation();

      try {
        vi.mocked(Word.fromHex).mockImplementation((hex: string) => {
          let consumed = false;
          return {
            toHex: () => hex,
            toFelts: () => {
              if (consumed) {
                throw new Error('Word already consumed');
              }
              consumed = true;
              return [1, 2, 3, 4];
            },
          } as any;
        });

        vi.mocked(buildSignatureAdviceEntry).mockImplementation(
          (signerCommitment: any, message: any) => {
            message.toFelts();
            return {
              key: { toHex: () => signerCommitment.toHex() },
              values: [1, 2, 3],
            } as any;
          },
        );

        const config = {
          threshold: 1,
          signerCommitments: ['0x' + 'a'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
        };

        const multisig = createTestMultisig(config);
        const proposalId = '0x' + 'c'.repeat(64);
        const finalRequest = { kind: 'fresh-message-word-request' };

        vi.mocked(buildUpdateSignersTransactionRequest)
          .mockResolvedValueOnce({
            request: { kind: 'verify-change-threshold-request' },
            salt: { toHex: () => '0x' + 'd'.repeat(64) },
            configHash: { toHex: () => '0x' + 'e'.repeat(64) },
          } as any)
          .mockResolvedValueOnce({
            request: finalRequest,
            salt: { toHex: () => '0x' + 'd'.repeat(64) },
            configHash: { toHex: () => '0x' + 'e'.repeat(64) },
          } as any);

        (multisig as any).proposals.set(proposalId, {
          id: proposalId,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: 'AQID',
          signatures: [
            {
              signerId: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'change_threshold',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        });

        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            account_id: multisig.accountId,
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: 'AQID' },
              signatures: [],
              metadata: {
                proposal_type: 'change_threshold',
                bound_block_num: MOCK_BOUND_BLOCK_NUM,
                salt: MOCK_SALT_HEX,
                target_threshold: 1,
                signer_commitments: ['0x' + 'a'.repeat(64)],
              },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'a'.repeat(64),
              cosigner_sigs: [
                {
                  signer_id: '0x' + 'a'.repeat(64),
                  timestamp: '2024-01-01T00:00:00Z',
                  signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
                },
              ],
            },
          }),
        });
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            account_id: multisig.accountId,
            nonce: 1,
            ack_sig: '0x' + 'f'.repeat(128),
            ack_scheme: 'falcon',
          }),
        });

        await expect(multisig.createTransactionProposalRequest(proposalId)).resolves.toBe(finalRequest);
      } finally {
        if (originalAdviceImpl) {
          vi.mocked(buildSignatureAdviceEntry).mockImplementation(originalAdviceImpl);
        }
        if (originalWordFromHexImpl) {
          vi.mocked(Word.fromHex).mockImplementation(originalWordFromHexImpl);
        }
      }
    });

    it('should reject advice-map key collisions during request creation', async () => {
      const { buildSignatureAdviceEntry } = await import('./utils/signature.js');
      vi.mocked(buildSignatureAdviceEntry)
        .mockImplementationOnce(() => ({
          key: { toHex: () => '0x' + 'f'.repeat(64) },
          values: [1, 2, 3],
        }) as any)
        .mockImplementationOnce(() => ({
          key: { toHex: () => '0x' + 'f'.repeat(64) },
          values: [1, 2, 3],
        }) as any);

      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      storeHoldsConfig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
          {
            signerId: '0x' + 'b'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'c'.repeat(128) },
            timestamp: '2024-01-01T00:00:01Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      await expect(multisig.createTransactionProposalRequest(proposalId)).rejects.toThrow(
        'Duplicate advice-map key detected',
      );
    });
  });

  describe('executeProposal', () => {
    it('should throw if proposal not found locally', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      await expect(
        multisig.executeProposal('0x' + 'nonexistent'.repeat(5))
      ).rejects.toThrow('Proposal not found');
    });

    it('should throw if proposal is still pending', async () => {
      const config = {
        threshold: 2, // Need 2 signatures
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      storeHoldsConfig(config);

      // Sync with pending proposal (only 1 signature)
      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
              target_threshold: 2,
              signer_commitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      await multisig.syncProposals();

      // Proposal ID is mocked to return 'c'.repeat(64)
      await expect(
        multisig.executeProposal('0x' + 'c'.repeat(64))
      ).rejects.toThrow('not ready for execution');
    });

    it('rejects a re-fetched tx_summary that is not the one the id was verified against', async () => {
      // executeProposal re-fetches the summary from GUARDIAN rather than using the one
      // already bound to the id. It then keys the advice map from it and rebuilds the
      // request against it, so an unrelated summary served here collects signatures for
      // one transaction and assembles advice for another. `ensureProposalCommitmentMatchesSummary`
      // pins the CACHED summary only. On an ECDSA roster the recoverability check would
      // notice; on a Falcon roster nothing else compares them.
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });

      const delta = (txSummaryData: string) => ({
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: txSummaryData },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            description: '',
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      });

      // 'AQID' deserializes to the 'c' commitment, which is the proposal id.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [delta('AQID')] }),
      });
      await multisig.syncProposals();

      // 'AQIDBA==' deserializes to the 'd' commitment — a different transaction.
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => delta('AQIDBA==') });

      await expect(multisig.executeProposal('0x' + 'c'.repeat(64))).rejects.toThrow(
        'does not match the proposal id it belongs to'
      );
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
    });

    it.each([['0x'], ['0X'], ['']])(
      'rejects the salt %p rather than padding it to the zero word',
      async (saltHex) => {
        // `normalizeHexWord` left-pads, so a bare prefix becomes the zero word — a salt
        // nobody chose, which rebuilds a different request and reports itself as a
        // summary mismatch. GUARDIAN serves this field and the response is cast, not
        // parsed, so a truthiness test is not enough.
        const multisig = createTestMultisig({
          threshold: 1,
          signerCommitments: ['0x' + 'a'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
        });

        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            proposals: [
              {
                account_id: '0x' + 'a'.repeat(30),
                nonce: 1,
                prev_commitment: '0x' + 'b'.repeat(64),
                delta_payload: {
                  tx_summary: { data: 'AQID' },
                  signatures: [],
                  metadata: {
                    proposal_type: 'add_signer',
                    bound_block_num: MOCK_BOUND_BLOCK_NUM,
                    salt: saltHex,
                    description: '',
                    target_threshold: 1,
                    signer_commitments: ['0x' + 'a'.repeat(64)],
                  },
                },
                status: {
                  status: 'pending',
                  timestamp: '2024-01-01T00:00:00Z',
                  proposer_id: '0x' + 'c'.repeat(64),
                  cosigner_sigs: [],
                },
              },
            ],
          }),
        });

        const [listed] = await multisig.syncProposals();
        expect(listed.verification).toMatchObject({
          status: 'failed',
          message: expect.stringContaining(saltHex === '' ? 'has no salt' : 'malformed metadata salt'),
        });
      },
    );

    it('refuses to sync a proposal GUARDIAN served without a salt', async () => {
      // The request declares the salt and miden-client commits
      // `hash(CONVERSION_INFO || SALT)` into the auth arg, so the summary carries the
      // commitment and nothing recovers the salt from it. Before the request declared a
      // salt the auth arg WAS the bare salt, so `summaryAuthArg(summary)` stood in here
      // correctly; it silently cannot any more. `salt` is optional on the wire, the
      // server stores the payload opaquely, and GUARDIAN is untrusted -- so a salt-less
      // proposal is reachable, and must fail by name rather than build a request around
      // a salt that is really somebody else's commitment.
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });

      const saltlessDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            description: '',
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [saltlessDelta] }),
      });

      // The binding check rebuilds the request to compare summaries, so it needs the salt;
      // the listing reports that on the proposal instead of failing (issue #462).
      const [listed] = await multisig.syncProposals();
      expect(listed.verification).toMatchObject({
        status: 'failed',
        message: expect.stringContaining('has no salt'),
      });
    });

    it('should fail when GUARDIAN ack signature is missing', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const readyDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            description: '',
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };

      const proposalId = '0x' + 'c'.repeat(64);

      // Prime local cache via syncProposals
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [readyDelta] }),
      });
      await multisig.syncProposals();

      // executeProposal: getDeltaProposal
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => readyDelta,
      });
      // executeProposal: pushDelta without ack_sig
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ ...readyDelta, ack_sig: null }),
      });

      await expect(multisig.executeProposal(proposalId)).rejects.toThrow(
        'GUARDIAN did not return acknowledgment signature'
      );
    });

    it('should refuse a proposal pinned to a state this client does not hold, before pushing anything', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // GUARDIAN pinned the proposal to a state this client has not reached:
      // a server queueing chained candidates pins it to the newest queued
      // candidate's post-state.
      const pinnedBase = '0x' + 'e'.repeat(64);
      const readyDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: pinnedBase,
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            description: '',
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: [readyDelta] }),
      });
      await multisig.syncProposals();

      // executeProposal: getDeltaProposal, and nothing after it
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => readyDelta,
      });

      await expect(multisig.executeProposal('0x' + 'c'.repeat(64))).rejects.toThrow(
        `was made for account state ${pinnedBase}, but this client's account is at ${LOCAL_ACCOUNT_COMMITMENT}`,
      );
      expect(executionPushes()).toEqual([]);
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
    });

    it('should encode ECDSA proposal and ack signatures with scheme-aware advice', async () => {
      const { buildSignatureAdviceEntry, signatureHexToBytes } = await import('./utils/signature.js');
      vi.mocked(signatureHexToBytes).mockClear();
      vi.mocked(buildSignatureAdviceEntry).mockClear();

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        guardianPublicKey: '0x' + '1'.repeat(66),
        signatureScheme: 'ecdsa' as const,
      };

      const ecdsaSigner: Signer = {
        ...mockSigner,
        scheme: 'ecdsa',
        publicKey: '0x' + '2'.repeat(66),
      };

      // The store holds the ECDSA account the cached config describes.
      storeHoldsConfig({
        ...config,
        signers: config.signerCommitments.map((commitment) => ({ commitment, scheme: 'ecdsa' as const })),
        guardianScheme: 'ecdsa',
      });
      const multisig = createTestMultisig(config, ecdsaSigner, undefined, {
        kind: 'remote',
        maxAttempts: 2,
        createProver: () => ({} as never),
      });
      const proposalId = '0x' + 'c'.repeat(64);
      const cosignerPubkey = '0x' + '3'.repeat(66);
      const ackPubkey = '0x' + '4'.repeat(66);
      const cosignerSignature = '0x' + '5'.repeat(130);
      const ackSignature = '0x' + '6'.repeat(130);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: {
              scheme: 'ecdsa',
              signature: cosignerSignature,
              publicKey: cosignerPubkey,
            },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'change_threshold',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
          description: '',
        },
      });

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'change_threshold',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'a'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                timestamp: '2024-01-01T00:00:00Z',
                signature: {
                  scheme: 'ecdsa',
                  signature: cosignerSignature,
                  public_key: cosignerPubkey,
                },
              },
            ],
          },
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: ackSignature,
          ack_pubkey: ackPubkey,
          ack_scheme: 'ecdsa',
        }),
      });
      mockWebClient.proveTransaction
        .mockRejectedValueOnce(Object.assign(new Error('unavailable'), { code: 'Unavailable' }))
        .mockResolvedValueOnce({});
      vi.useFakeTimers();
      try {
        const execution = multisig.executeProposal(proposalId);
        await vi.runAllTimersAsync();
        await expect(execution).resolves.toBeUndefined();
      } finally {
        vi.useRealTimers();
      }
      expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.proveTransaction).toHaveBeenCalledTimes(2);
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.applyTransaction).toHaveBeenCalledTimes(1);
      // Executed at the chain tip once synced: the store is brought to the tip
      // first, and the final request is never executed against the anchor.
      expect(mockWebClient.syncChain).toHaveBeenCalled();
      expect(mockWebClient.syncChain.mock.invocationCallOrder[0]).toBeLessThan(
        mockWebClient.transactions.executeRequest.mock.invocationCallOrder[0],
      );
      expect(prepareTipExecution).toHaveBeenCalledTimes(1);
      expect(vi.mocked(prepareTipExecution).mock.invocationCallOrder[0]).toBeLessThan(
        mockWebClient.transactions.executeRequest.mock.invocationCallOrder[0],
      );
      expect(mockWebClient.transactions.executeRequest.mock.calls[0]).toHaveLength(2);
      // The push names the base GUARDIAN pinned the proposal to, which is the
      // state this client executes on.
      expect(executionPushes().map((push) => push.prev_commitment)).toEqual([
        LOCAL_ACCOUNT_COMMITMENT,
      ]);

      expect(vi.mocked(signatureHexToBytes)).toHaveBeenNthCalledWith(
        1,
        cosignerSignature,
        'ecdsa',
      );
      expect(vi.mocked(signatureHexToBytes)).toHaveBeenNthCalledWith(
        2,
        ackSignature,
        'ecdsa',
      );
      expect(vi.mocked(buildSignatureAdviceEntry)).toHaveBeenNthCalledWith(
        1,
        expect.anything(),
        expect.anything(),
        expect.anything(),
      );
      expect(vi.mocked(buildSignatureAdviceEntry)).toHaveBeenNthCalledWith(
        2,
        expect.anything(),
        expect.anything(),
        expect.anything(),
      );
      // The advice payload now comes from the SDK, so the routing assertion is
      // the commitment each entry is keyed on: cosigner first, GUARDIAN ack
      // second. Swapping the two entries must not pass.
      const adviceCalls = vi.mocked(buildSignatureAdviceEntry).mock.calls;
      expect(adviceCalls[0][0].toHex()).toBe(config.signerCommitments[0]);
      expect(adviceCalls[1][0].toHex()).toBe(config.guardianCommitment);
    });

    it('should execute imported ECDSA proposals with scheme-aware advice', async () => {
      const { buildSignatureAdviceEntry, signatureHexToBytes } = await import('./utils/signature.js');
      vi.mocked(signatureHexToBytes).mockClear();
      vi.mocked(buildSignatureAdviceEntry).mockClear();

      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        guardianPublicKey: '0x' + '1'.repeat(66),
        signatureScheme: 'ecdsa' as const,
      };

      const ecdsaSigner: Signer = {
        ...mockSigner,
        scheme: 'ecdsa',
        publicKey: '0x' + '2'.repeat(66),
      };

      // The store holds the ECDSA account the cached config describes.
      storeHoldsConfig({
        ...config,
        signers: config.signerCommitments.map((commitment) => ({ commitment, scheme: 'ecdsa' as const })),
        guardianScheme: 'ecdsa',
      });
      const multisig = createTestMultisig(config, ecdsaSigner);
      const proposalId = '0x' + 'c'.repeat(64);
      const cosignerPubkey = '0x' + '3'.repeat(66);
      const ackPubkey = '0x' + '4'.repeat(66);
      const cosignerSignature = '0x' + '5'.repeat(130);
      const ackSignature = '0x' + '6'.repeat(130);

      await multisig.importProposal(
        JSON.stringify({
          accountId: multisig.accountId,
          nonce: 1,
          commitment: proposalId,
          txSummaryBase64: 'AQID',
          signatures: [
            {
              commitment: '0x' + 'a'.repeat(64),
              signatureHex: cosignerSignature,
              scheme: 'ecdsa',
              publicKey: cosignerPubkey,
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
          metadata: {
            proposalType: 'change_threshold',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 1,
            targetSignerCommitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        })
      );

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'change_threshold',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 1,
              signer_commitments: ['0x' + 'a'.repeat(64)],
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'a'.repeat(64),
            cosigner_sigs: [],
          },
        }),
      });
      // GUARDIAN does not hold the imported document's approval, so the
      // execute flow relays it through the signing endpoint before the
      // acknowledgement push (issue #524).
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'a'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                timestamp: '2024-01-01T00:00:00Z',
                signature: {
                  scheme: 'ecdsa',
                  signature: cosignerSignature,
                  public_key: cosignerPubkey,
                },
              },
            ],
          },
        }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: ackSignature,
          ack_pubkey: ackPubkey,
          ack_scheme: 'ecdsa',
        }),
      });
      await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
      const relayCall = mockFetch.mock.calls.find(
        ([url, init]) =>
          String(url).includes('/delta/proposal') && (init as RequestInit)?.method === 'PUT',
      );
      expect(relayCall).toBeDefined();
      expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.proveTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.applyTransaction).toHaveBeenCalledTimes(1);

      expect(vi.mocked(signatureHexToBytes)).toHaveBeenNthCalledWith(
        1,
        cosignerSignature,
        'ecdsa',
      );
      expect(vi.mocked(signatureHexToBytes)).toHaveBeenNthCalledWith(
        2,
        ackSignature,
        'ecdsa',
      );
      expect(vi.mocked(buildSignatureAdviceEntry)).toHaveBeenNthCalledWith(
        1,
        expect.anything(),
        expect.anything(),
        expect.anything(),
      );
      expect(vi.mocked(buildSignatureAdviceEntry)).toHaveBeenNthCalledWith(
        2,
        expect.anything(),
        expect.anything(),
        expect.anything(),
      );
      // The advice payload now comes from the SDK, so the routing assertion is
      // the commitment each entry is keyed on: cosigner first, GUARDIAN ack
      // second. Swapping the two entries must not pass.
      const adviceCalls = vi.mocked(buildSignatureAdviceEntry).mock.calls;
      expect(adviceCalls[0][0].toHex()).toBe(config.signerCommitments[0]);
      expect(adviceCalls[1][0].toHex()).toBe(config.guardianCommitment);
    });

    it('should verify switch_guardian endpoint commitment before execution', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      // The pre-switch GUARDIAN serves the proposal (read first, for the
      // pinned-base check), then the new endpoint's commitment, then the
      // post-switch push back.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      // The approval the served proposal lacks is relayed before the push.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: '0x' + '6'.repeat(130),
          ack_pubkey: '0x' + 'f'.repeat(64),
          ack_scheme: 'falcon',
        }),
      });
      // #417 pre-switch note import: the old-GUARDIAN proposal listing (no
      // pending proposals here) runs off the fetch queue via the spy.
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);
      // The pinned-base check reads the store account first (it holds the
      // state the served proposal is pinned to); the post-switch refresh
      // reads it again.
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
      mockWebClient.accounts.get.mockResolvedValueOnce({
        serialize: () => new Uint8Array([1, 2, 3]),
        to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
      });
      await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
      expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.proveTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.applyTransaction).toHaveBeenCalledTimes(1);
    });

    it('repoints to the new GUARDIAN before waiting for a switch that never reaches the chain', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      // The pre-switch GUARDIAN serves the proposal (read first, for the
      // pinned-base check), then the new endpoint's commitment, then the
      // post-switch push back.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      // The approval the served proposal lacks is relayed before the push.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: '0x' + '6'.repeat(130),
          ack_pubkey: '0x' + 'f'.repeat(64),
          ack_scheme: 'falcon',
        }),
      });
      // #417 pre-switch note import: the old-GUARDIAN proposal listing (no
      // pending proposals here) runs off the fetch queue via the spy.
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);
      // The pinned-base check reads the store account first (it holds the
      // state the served proposal is pinned to); the post-switch refresh
      // reads it again.
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
      mockWebClient.accounts.get.mockResolvedValueOnce({
        serialize: () => new Uint8Array([1, 2, 3]),
        to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      });
      mockRpcGetAccountDetails.mockResolvedValue({
        commitment: () => ({ toHex: () => '0x' + '9'.repeat(64) }),
      });

      vi.useFakeTimers();
      try {
        const execution = multisig.executeProposal(proposalId);
        const refused = expect(execution).rejects.toThrow(/has not reached the chain/);
        await vi.runAllTimersAsync();
        await refused;
      } finally {
        vi.useRealTimers();
      }
      const configureCalls = mockFetch.mock.calls.filter(([url]) => String(url).endsWith('/configure'));
      expect(configureCalls).toHaveLength(0);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
      });
      await multisig.registerOnGuardian();
      expect(String(mockFetch.mock.calls.at(-1)![0])).toBe('http://new-guardian.com/configure');
    });


    it('refuses a switch_guardian proposal the pre-switch GUARDIAN pinned to another state', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      // The pre-switch GUARDIAN serves the proposal pinned to a state this
      // client has never held: a queue tail behind another device's
      // candidate.
      mockFetch.mockResolvedValueOnce(servedProposal('0x' + 'e'.repeat(64)));

      await expect(multisig.executeProposal(proposalId)).rejects.toThrow(
        /was made for account state 0xe+, but this client's account is at 0xb+/,
      );
      // Refused before anything executed or was pushed.
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
      expect(executionPushes()).toEqual([]);
      expect(multisig.listProposals().find((p) => p.id === proposalId)?.status).toBe('ready');
    });

    it('should still switch GUARDIAN when the pre-switch canonicalization push fails', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      // The approval the served proposal lacks is relayed first.
      mockFetch.mockResolvedValueOnce(servedProposal());
      // The push back to the old GUARDIAN fails — must be swallowed.
      mockFetch.mockRejectedValueOnce(new Error('pre-switch GUARDIAN went away'));
      // #417 pre-switch note import: the old-GUARDIAN proposal listing (no
      // pending proposals here) runs off the fetch queue via the spy.
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
      mockWebClient.accounts.get.mockResolvedValueOnce({
        serialize: () => new Uint8Array([1, 2, 3]),
        to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
      });
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      try {
        await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
        expect(warnSpy).toHaveBeenCalledWith(
          expect.stringContaining('SwitchGuardian delta push to the pre-switch GUARDIAN failed'),
          expect.anything(),
        );
      } finally {
        warnSpy.mockRestore();
      }
      expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.proveTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.applyTransaction).toHaveBeenCalledTimes(1);
      // The push was attempted, naming the state the switch executed on and
      // carrying the summary this client holds (as the Rust SDK pushes).
      expect(executionPushes()).toEqual([
        expect.objectContaining({
          nonce: 1,
          prev_commitment: LOCAL_ACCOUNT_COMMITMENT,
          delta_payload: { data: 'AQID' },
        }),
      ]);
    });

    function readySwitchProposal(multisig: Multisig, proposalId: string, newGuardianPubkey: string): void {
      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });
    }

    for (const [label, relayResponse, expectedWarning] of [
      ['accepted', () => servedProposal(), undefined],
      // A server without the gate accepts only the caller's own approval; the
      // push is still made, and that server acknowledges it without the rest.
      [
        'refused by a server without the gate',
        () => guardianRefusal(400, 'invalid_proposal_signature'),
        'GUARDIAN refused the relayed approval',
      ],
      // A failed relay still leaves the push to be tried: the stored proposal
      // may already carry a threshold.
      [
        'failed',
        () => guardianRefusal(503, 'service_unavailable'),
        'Relaying collected approvals to the pre-switch GUARDIAN failed',
      ],
    ] as const) {
      it(`relays collected approvals to the pre-switch GUARDIAN before pushing the switch back (${label})`, async () => {
        const config = {
          threshold: 1,
          signerCommitments: ['0x' + 'a'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
        };
        const multisig = createTestMultisig(config);
        const proposalId = '0x' + 'c'.repeat(64);
        const newGuardianPubkey = '0x' + '1'.repeat(64);
        readySwitchProposal(multisig, proposalId, newGuardianPubkey);

        // The pre-switch GUARDIAN serves the proposal without the approval
        // collected off channel, so it would refuse the push back (issue #524).
        mockFetch.mockResolvedValueOnce(servedProposal());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ commitment: newGuardianPubkey }),
        });
        mockFetch.mockResolvedValueOnce(relayResponse());
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_scheme: 'falcon' }),
        });
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
        });
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
          await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
          if (expectedWarning) {
            expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining(expectedWarning), expect.anything());
          } else {
            expect(warnSpy).not.toHaveBeenCalled();
          }
          expect(warnSpy).not.toHaveBeenCalledWith(
            expect.stringContaining('SwitchGuardian delta push to the pre-switch GUARDIAN failed'),
            expect.anything(),
          );
        } finally {
          warnSpy.mockRestore();
        }
        const calls = mockFetch.mock.calls.map(([url, init]) => ({
          url: String(url),
          method: (init as RequestInit | undefined)?.method,
        }));
        const relayIndex = calls.findIndex(
          ({ url, method }) => url.includes('/delta/proposal') && method === 'PUT',
        );
        const pushIndex = calls.findIndex(({ url }) => url.endsWith('/delta'));
        expect(relayIndex).toBeGreaterThanOrEqual(0);
        expect(pushIndex).toBeGreaterThan(relayIndex);
        expect(JSON.parse((mockFetch.mock.calls[relayIndex][1] as RequestInit).body as string)).toEqual(
          expect.objectContaining({ commitment: proposalId }),
        );
      });
    }

    it('still switches when the pre-switch GUARDIAN is unreachable, and still pushes back', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);
      readySwitchProposal(multisig, proposalId, newGuardianPubkey);

      // Unreachable: the pinned base cannot be checked, the switch proceeds.
      mockFetch.mockRejectedValueOnce(new Error('pre-switch GUARDIAN unreachable'));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      // The push back is attempted all the same, from this client's data.
      mockFetch.mockRejectedValueOnce(new Error('pre-switch GUARDIAN unreachable'));
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
      mockWebClient.accounts.get.mockResolvedValueOnce({
        serialize: () => new Uint8Array([1, 2, 3]),
        to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
      });
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      try {
        await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
        expect(warnSpy).toHaveBeenCalledWith(
          expect.stringContaining('The pre-switch GUARDIAN did not serve the switch proposal'),
          expect.anything(),
        );
      } finally {
        warnSpy.mockRestore();
      }
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(executionPushes()).toEqual([
        expect.objectContaining({ nonce: 1, prev_commitment: LOCAL_ACCOUNT_COMMITMENT }),
      ]);
    });

    it('still switches when the pre-switch GUARDIAN never received the proposal (made offline)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);
      readySwitchProposal(multisig, proposalId, newGuardianPubkey);

      mockFetch.mockResolvedValueOnce(guardianRefusal(404, 'proposal_not_found'));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ account_id: multisig.accountId, nonce: 1, ack_scheme: 'falcon' }),
      });
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
      mockWebClient.accounts.get.mockResolvedValueOnce({
        serialize: () => new Uint8Array([1, 2, 3]),
        to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
      });
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      try {
        await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
        // Not holding the proposal is the designed offline case: no warning.
        expect(warnSpy).not.toHaveBeenCalled();
      } finally {
        warnSpy.mockRestore();
      }
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(executionPushes()).toHaveLength(1);
      // Nothing is stored there to relay approvals to.
      expect(
        mockFetch.mock.calls.some(
          ([url, init]) =>
            String(url).includes('/delta/proposal') && (init as RequestInit)?.method === 'PUT',
        ),
      ).toBe(false);
    });

    for (const [status, code] of [
      [401, 'authentication_failed'],
      [409, 'GUARDIAN_ACCOUNT_PAUSED'],
      [429, 'rate_limited'],
      [503, 'service_unavailable'],
    ] as const) {
      it(`still switches when the pre-switch GUARDIAN refuses to serve the proposal (${status})`, async () => {
        const config = {
          threshold: 1,
          signerCommitments: ['0x' + 'a'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
        };
        const multisig = createTestMultisig(config);
        const proposalId = '0x' + 'c'.repeat(64);
        const newGuardianPubkey = '0x' + '1'.repeat(64);
        readySwitchProposal(multisig, proposalId, newGuardianPubkey);

        // Up and refusing: an operator the account is rotating away from
        // must not be able to block the rotation by answering with an error.
        mockFetch.mockResolvedValueOnce(guardianRefusal(status, code));
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ commitment: newGuardianPubkey }),
        });
        mockFetch.mockResolvedValueOnce(guardianRefusal(status, code));
        vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
        mockImportNotesFromProposals.mockReset();
        mockImportNotesFromProposals.mockResolvedValue([]);
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
        });
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
          await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();
          expect(warnSpy).toHaveBeenCalledWith(
            expect.stringContaining('The pre-switch GUARDIAN did not serve the switch proposal'),
            expect.anything(),
          );
        } finally {
          warnSpy.mockRestore();
        }
        expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
        expect(executionPushes()).toEqual([
          expect.objectContaining({ nonce: 1, prev_commitment: LOCAL_ACCOUNT_COMMITMENT }),
        ]);
      });
    }

    it('imports notes embedded in pending proposals from the pre-switch GUARDIAN before repointing (#417)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);
      const consumeProposalId = '0x' + 'd'.repeat(64);
      const noteId = '0x' + '9'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      // A genuine consume-notes v2 proposal still pending on the old
      // GUARDIAN at switch time, with a distinct summary ('AQIDBA==', 4
      // bytes -> the factory mock's 0xdd… commitment) so its computed id
      // cannot alias the cached switch proposal: it must flow through the
      // real listing -> metadata parse -> binding re-execution -> import
      // pipeline.
      mockNoteDeserialize.mockReturnValue({
        id: () => ({ toString: () => noteId }),
      });
      // The consume binding re-execution must reproduce the consume
      // proposal's summary commitment.
      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({ toHex: () => consumeProposalId }),
        serialize: () => new Uint8Array([1, 2, 3]),
      } as never);

      const pendingConsumeDelta = {
        accountId: multisig.accountId,
        nonce: 2,
        prevCommitment: '0x' + 'b'.repeat(64),
        deltaPayload: {
          txSummary: { data: 'AQIDBA==' },
          signatures: [],
          metadata: {
            proposalType: 'consume_notes',
            consumeNotesMetadataVersion: 2,
            noteIds: [noteId],
            consumeNotesNotes: ['bm90ZQ=='],
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            salt: MOCK_SALT_HEX,
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposerId: '0x' + 'a'.repeat(64),
          cosignerSigs: [],
        },
      };
      const listingSpy = vi
        .spyOn(guardian, 'getDeltaProposals')
        .mockResolvedValue([pendingConsumeDelta as never]);

      const events: string[] = [];
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockImplementation(async () => {
        events.push('import');
        return [
          {
            identifier: noteId,
            source: 'proposal',
            status: 'imported',
            retryable: false,
          },
          // A per-note failure at this point is a permanent loss (the old
          // GUARDIAN is about to be left behind), so it must be warned even
          // though it is not a step-level problem.
          {
            identifier: '0x' + '8'.repeat(64),
            source: 'proposal',
            status: 'failed',
            retryable: true,
            reason: 'node RPC hiccup fetching the inclusion proof',
          },
        ];
      });
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

      // The pre-switch GUARDIAN serves the proposal (read first, for the
      // pinned-base check), then the new endpoint's commitment, then the
      // post-switch push back.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: newGuardianPubkey }),
      });
      // The approval the served proposal lacks is relayed before the push.
      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: multisig.accountId,
          nonce: 1,
          ack_sig: '0x' + '6'.repeat(130),
          ack_pubkey: '0x' + 'f'.repeat(64),
          ack_scheme: 'falcon',
        }),
      });
      // The pinned-base check reads the store account first; the post-switch
      // refresh reads it again.
      mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
      mockWebClient.accounts.get.mockResolvedValueOnce({
        serialize: () => new Uint8Array([1, 2, 3]),
        to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
      });
      // The switch transaction submit — the import must precede it, because
      // summary-binding re-verification only reproduces before the account
      // state advances.
      mockWebClient.submitProvenTransaction.mockImplementationOnce(async () => {
        events.push('execute');
        return undefined;
      });
      // Registration on the new GUARDIAN — must happen after the import.
      mockFetch.mockImplementationOnce(async () => {
        events.push('register');
        return {
          ok: true,
          json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
        };
      });

      try {
        await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();

        // The listing ran against the OLD guardian client (this instance is
        // replaced by the repoint), and the consume-notes proposal flowed
        // through metadata parsing and binding verification into the import.
        expect(listingSpy).toHaveBeenCalledWith(multisig.accountId);
        expect(mockImportNotesFromProposals).toHaveBeenCalledTimes(1);
        expect(mockImportNotesFromProposals).toHaveBeenCalledWith(
          mockWebClient,
          [
            expect.objectContaining({
              id: consumeProposalId,
              nonce: 2,
              metadata: expect.objectContaining({
                proposalType: 'consume_notes',
                metadataVersion: 2,
                noteIds: [noteId],
              }),
            }),
          ],
          expect.objectContaining({ midenRpcEndpoint: MIDEN_RPC_ENDPOINT }),
        );
        // The embedded notes were in the local store before the switch
        // transaction executed, and long before the client repointed and
        // registered on the new GUARDIAN.
        expect(events).toEqual(['import', 'execute', 'register']);
        // The per-note failure was surfaced — it is the last moment the note
        // is reachable, so it must not disappear into the discarded report.
        expect(warnSpy).toHaveBeenCalledWith(
          expect.stringContaining(`could not preserve embedded note ${'0x' + '8'.repeat(64)}`),
          'node RPC hiccup fetching the inclusion proof',
        );
      } finally {
        warnSpy.mockRestore();
      }
    });

    it('should still switch GUARDIAN when the pre-switch note import cannot run (#417)', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);
      const newGuardianPubkey = '0x' + '1'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey,
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      // The old GUARDIAN cannot list pending proposals — the import step must
      // fold into a warning, never block the switch.
      vi.spyOn(guardian, 'getDeltaProposals').mockRejectedValue(
        new Error('old GUARDIAN listing failed'),
      );
      mockImportNotesFromProposals.mockReset();
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

      try {
        // The pre-switch GUARDIAN is unreachable: the pinned-base read and
        // the push back both fail and are swallowed.
        mockFetch.mockRejectedValueOnce(new Error('pre-switch GUARDIAN unreachable'));
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ commitment: newGuardianPubkey }),
        });
        mockFetch.mockRejectedValueOnce(new Error('pre-switch GUARDIAN unreachable'));
        mockWebClient.accounts.get.mockResolvedValueOnce(mockedAccount(LOCAL_ACCOUNT_COMMITMENT));
        mockWebClient.accounts.get.mockResolvedValueOnce({
          serialize: () => new Uint8Array([1, 2, 3]),
          to_commitment: () => ({ toHex: () => LOCAL_ACCOUNT_COMMITMENT }),
        });
        mockFetch.mockResolvedValueOnce({
          ok: true,
          json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x' + 'f'.repeat(64) }),
        });

        await expect(multisig.executeProposal(proposalId)).resolves.toBeUndefined();

        expect(mockImportNotesFromProposals).not.toHaveBeenCalled();
        expect(warnSpy).toHaveBeenCalledWith(
          expect.stringContaining("Pre-switch proposal-note import step 'proposal-import'"),
          expect.anything(),
        );
        expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      } finally {
        warnSpy.mockRestore();
      }
    });

    it('should reject switch_guardian execution when endpoint commitment mismatches', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      mockFetch.mockResolvedValueOnce(servedProposal());
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: '0x' + '2'.repeat(64) }),
      });

      await expect(multisig.executeProposal(proposalId)).rejects.toThrow(
        'Refusing to use GUARDIAN endpoint'
      );
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
    });

    it('should reject duplicate normalized signer IDs during execution', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
          {
            signerId: '0x' + 'A'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'c'.repeat(128) },
            timestamp: '2024-01-01T00:00:01Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      await expect(multisig.executeProposal(proposalId)).rejects.toThrow(
        'duplicate signatures for signer',
      );
    });

    it('should reject advice-map key collisions during execution', async () => {
      const { buildSignatureAdviceEntry } = await import('./utils/signature.js');
      vi.mocked(buildSignatureAdviceEntry)
        .mockImplementationOnce(() => ({
          key: { toHex: () => '0x' + 'f'.repeat(64) },
          values: [1, 2, 3],
        }) as any)
        .mockImplementationOnce(() => ({
          key: { toHex: () => '0x' + 'f'.repeat(64) },
          values: [1, 2, 3],
        }) as any);

      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      storeHoldsConfig(config);
      const proposalId = '0x' + 'c'.repeat(64);

      (multisig as any).proposals.set(proposalId, {
        id: proposalId,
        accountId: multisig.accountId,
        nonce: 1,
        status: 'ready',
        txSummary: 'AQID',
        signatures: [
          {
            signerId: '0x' + 'a'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'b'.repeat(128) },
            timestamp: '2024-01-01T00:00:00Z',
          },
          {
            signerId: '0x' + 'b'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'c'.repeat(128) },
            timestamp: '2024-01-01T00:00:01Z',
          },
        ],
        metadata: {
          proposalType: 'switch_guardian',
          boundBlockNum: MOCK_BOUND_BLOCK_NUM,
          saltHex: MOCK_SALT_HEX,
          newGuardianPubkey: '0x' + '1'.repeat(64),
          newGuardianEndpoint: 'http://new-guardian.com',
          description: '',
        },
      });

      await expect(multisig.executeProposal(proposalId)).rejects.toThrow(
        'Duplicate advice-map key detected',
      );
    });
  });

  describe('preservePreSwitchProposalNotes (#417)', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    it('returns the recovery report on success (mirror of the Rust Option<NoteRecoveryReport>)', async () => {
      const multisig = createTestMultisig(config);
      vi.spyOn(guardian, 'getDeltaProposals').mockResolvedValue([]);
      mockImportNotesFromProposals.mockReset();
      mockImportNotesFromProposals.mockResolvedValue([]);

      const report = await multisig.preservePreSwitchProposalNotes();

      expect(report).toBeDefined();
      expect(report?.proposalImport).toEqual([]);
      expect(report?.problems).toEqual([]);
      // The switch slice never runs the other strategies or the sync.
      expect(report?.transport).toBeUndefined();
      expect(report?.backfill).toBeUndefined();
      expect(report?.synced).toBe(false);
    });

    it('cancels the flow on timeout: returns undefined and does no work after the deadline', async () => {
      const multisig = createTestMultisig(config);

      // A listing that hangs past the deadline, releasable later to prove
      // the cancellation token stops the resumed flow at its next
      // checkpoint instead of letting it import against the shared client.
      let releaseListing!: (deltas: never[]) => void;
      vi.spyOn(guardian, 'getDeltaProposals').mockReturnValue(
        new Promise<never[]>((resolve) => {
          releaseListing = resolve;
        }) as never,
      );
      mockImportNotesFromProposals.mockReset();
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      vi.useFakeTimers();

      try {
        const pending = multisig.preservePreSwitchProposalNotes();
        // 30s deadline, then the bounded settle grace for the hung listing.
        await vi.advanceTimersByTimeAsync(30_000);
        await vi.advanceTimersByTimeAsync(5_000);
        const report = await pending;

        expect(report).toBeUndefined();
        expect(warnSpy).toHaveBeenCalledWith(
          expect.stringContaining('timed out after 30000ms and was cancelled'),
        );

        // The hung listing resolving later must not restart work: with the
        // token set, the flow throws at the post-listing checkpoint and the
        // import never runs.
        releaseListing([]);
        await vi.runAllTimersAsync();
        expect(mockImportNotesFromProposals).not.toHaveBeenCalled();
      } finally {
        warnSpy.mockRestore();
        vi.useRealTimers();
      }
    });
  });

  describe('submitTransaction', () => {
    it('checks the served signatures against the signer config in the store', async () => {
      const added = '0x' + 'b'.repeat(64);
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      storeHoldsConfig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64), added],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'b2agg',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: added,
                signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        }),
      });

      await multisig.submitTransaction('0x' + 'c'.repeat(64), {} as never);

      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
    });

    it('uses the configured total proof-attempt budget without repeating other stages', async () => {
      const multisig = createTestMultisig(
        {
          threshold: 1,
          signerCommitments: ['0x' + 'a'.repeat(64)],
          guardianCommitment: '0x' + 'c'.repeat(64),
        },
        mockSigner,
        undefined,
        {
          kind: 'remote',
          maxAttempts: 4,
          createProver: () => ({} as never),
        },
      );
      const transient = Object.assign(new Error('unavailable'), { code: 'Unavailable' });
      mockWebClient.proveTransaction
        .mockRejectedValueOnce(transient)
        .mockRejectedValueOnce(transient)
        .mockRejectedValueOnce(transient)
        .mockResolvedValueOnce({});

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'b2agg',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        }),
      });

      vi.useFakeTimers();
      try {
        const submission = multisig.submitTransaction('0x' + 'c'.repeat(64), {} as never);
        await vi.runAllTimersAsync();
        await submission;
      } finally {
        vi.useRealTimers();
      }

      expect(mockWebClient.executeTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.proveTransaction).toHaveBeenCalledTimes(4);
      expect(mockWebClient.submitProvenTransaction).toHaveBeenCalledTimes(1);
      expect(mockWebClient.applyTransaction).toHaveBeenCalledTimes(1);
      // The integration's request executes at the chain tip, not at the block
      // the proposal's summary binds.
      expect(prepareTipExecution).toHaveBeenCalledTimes(1);
      expect(mockWebClient.transactions.executeRequest.mock.calls[0]).toHaveLength(2);
    });

    it('refuses a proposal whose id is not its summary commitment before executing anything', async () => {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      // The served 'AQID' summary commits to 0xcc..., not the requested id.
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'b2agg',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        }),
      });

      await expect(
        multisig.submitTransaction('0x' + 'd'.repeat(64), {} as never),
      ).rejects.toThrow(/does not match tx_summary/);
      expect(prepareTipExecution).not.toHaveBeenCalled();
      expect(mockWebClient.executeTransaction).not.toHaveBeenCalled();
      expect(mockWebClient.proveTransaction).not.toHaveBeenCalled();
    });
  });

  describe('prepareCustomExecution', () => {
    const requestBytes = new Uint8Array([9, 8, 7]);

    function customDelta(
      proposalType: string,
      cosignerSigs: any[],
    ): any {
      return {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: proposalType,
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: cosignerSigs,
        },
      };
    }

    function falconSig(signerId: string): any {
      return {
        signer_id: signerId,
        signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
        timestamp: '2024-01-01T00:00:00Z',
      };
    }

    it('rejects a built-in proposal type', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      const builtinDelta = {
        ...customDelta('change_threshold', [falconSig('0x' + 'a'.repeat(64))]),
      };
      builtinDelta.delta_payload.metadata = {
        proposal_type: 'change_threshold',
        bound_block_num: MOCK_BOUND_BLOCK_NUM,
        description: '',
        target_threshold: 1,
        signer_commitments: ['0x' + 'a'.repeat(64)],
      } as any;

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => builtinDelta,
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow('prepareCustomExecution is only for custom proposals');
    });

    it('judges readiness by the signer config the store holds, not a cached one', async () => {
      // The cache says one signature suffices; the store, where a threshold
      // change landed since, requires two.
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      storeHoldsConfig({ ...config, threshold: 2 });

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => customDelta('b2agg', [falconSig('0x' + 'a'.repeat(64))]),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow('have 1 of 2 required signatures');
    });

    it('leaves out an approval made under another scheme than the account stores', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      storeHoldsConfig({ ...config, signers: [falconSpec('0x' + 'a'.repeat(64))], guardianScheme: 'falcon' });
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () =>
          customDelta('b2agg', [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'ecdsa', signature: '0x' + '5'.repeat(130), public_key: '0x' + '3'.repeat(66) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ]),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow('have 0 of 1 required signatures');
      expect(executionPushes()).toEqual([]);
      warn.mockRestore();
    });

    it("reads an acknowledgement GUARDIAN names no scheme for under the account's GUARDIAN scheme", async () => {
      const { signatureHexToBytes } = await import('./utils/signature.js');
      vi.mocked(signatureHexToBytes).mockClear();
      // A Falcon signer on an account whose GUARDIAN is ECDSA.
      const config = {
        threshold: 1,
        signerCommitments: [falconSpec('0x' + 'a'.repeat(64))],
        guardianCommitment: '0x' + 'c'.repeat(64),
        signatureScheme: 'ecdsa' as const,
      };
      const multisig = createTestMultisig(config);
      storeHoldsConfig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        signers: [falconSpec('0x' + 'a'.repeat(64))],
        guardianScheme: 'ecdsa',
      });
      const ready = customDelta('b2agg', [falconSig('0x' + 'a'.repeat(64))]);
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ready });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          ...ready,
          ack_sig: '0x' + '6'.repeat(130),
          ack_pubkey: '0x' + '4'.repeat(66),
        }),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).resolves.toBeDefined();

      expect(vi.mocked(signatureHexToBytes).mock.calls.at(-1)).toEqual(['0x' + '6'.repeat(130), 'ecdsa']);
    });

    it('rejects a proposal that is below its signature threshold', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      storeHoldsConfig(config);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => customDelta('b2agg', [falconSig('0x' + 'a'.repeat(64))]),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow('have 1 of 2 required signatures');
    });

    it('rejects when the rebuilt request does not reproduce the signed commitment', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      // Signed commitment comes from TransactionSummary.deserialize -> 'c' * 64.
      // Make the binding request derive a different commitment so the check fails.
      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce({
        toCommitment: () => ({
          toHex: () => '0x' + '9'.repeat(64),
        }),
        serialize: () => new Uint8Array([1, 2, 3]),
      } as any);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => customDelta('b2agg', [falconSig('0x' + 'a'.repeat(64))]),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow('Custom proposal binding mismatch');
    });

    it('fails when GUARDIAN does not return an acknowledgment signature', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);

      const ready = customDelta('b2agg', [falconSig('0x' + 'a'.repeat(64))]);

      // getDeltaProposal
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ready,
      });
      // pushDelta returns no ack_sig
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ ...ready, ack_sig: null }),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow('GUARDIAN did not return acknowledgment signature');
    });

    it('refuses a proposal pinned to a state the account has left, before pushing anything', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      // The store has moved past the state GUARDIAN pinned the proposal to:
      // the transaction would run again on the newer state.
      const storeCommitment = '0x' + '8'.repeat(64);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(storeCommitment, 1));

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => customDelta('b2agg', [falconSig('0x' + 'a'.repeat(64))]),
      });

      await expect(
        multisig.prepareCustomExecution('0x' + 'c'.repeat(64), requestBytes),
      ).rejects.toThrow(
        `was made for account state ${LOCAL_ACCOUNT_COMMITMENT}, but this client's account is at ${storeCommitment}`,
      );
      expect(executionPushes()).toEqual([]);
      expect(executeForSummaryAtTip).not.toHaveBeenCalled();
    });
  });

  describe('proposal metadata preservation', () => {
    it('should preserve local metadata when syncing proposals', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // Create a proposal with metadata
      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 2,
            signer_commitments: ['0x1', '0x2'],
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createProposal(1, 'AQID', {
        proposalType: 'add_signer',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        targetThreshold: 2,
        targetSignerCommitments: ['0x1', '0x2'],
        description: '',
      });

      expect(proposal.metadata?.proposalType).toBe('add_signer');

      // Now sync - should preserve local metadata
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [mockDelta],
        }),
      });

      const syncedProposals = await multisig.syncProposals();
      const syncedProposal = syncedProposals.find(p => p.nonce === 1);

      expect(syncedProposal?.metadata?.proposalType).toBe('add_signer');
    });

    it('should use GUARDIAN metadata for new proposals from other signers', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // Sync proposals - no local proposals exist
      const mockProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'p2id',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              recipient_id: '0xrecipient',
              faucet_id: '0xfaucet',
              amount: '100',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'other'.repeat(12),
            cosigner_sigs: [],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposals }),
      });

      const proposals = await multisig.syncProposals();

      expect(proposals.length).toBe(1);
      expect(proposals[0].metadata?.proposalType).toBe('p2id');
    });
  });

  describe('createProposal with different metadata types', () => {
    it('should create consume_notes proposal', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 2,
            signer_commitments: ['0x1', '0x2'],
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createProposal(1, 'AQID', {
        proposalType: 'consume_notes',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        noteIds: ['0xnote1', '0xnote2'],
        description: '',
      });

      expect(proposal.metadata?.proposalType).toBe('consume_notes');
    });

    /// Issue #409: the proposer authenticates the notes BEFORE the summary is
    /// derived, so the signed summary is the one every cosigner's
    /// authenticated rebuild reproduces.
    it('authenticates the notes before deriving the consume_notes summary (issue #409)', async () => {
      const { executeForSummaryAtTip } = await import('./transaction.js');
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };
      const multisig = createTestMultisig(config);
      const noteId = '0x' + '88'.repeat(32);
      const note = { id: () => ({ toString: () => noteId }), serialize: () => new Uint8Array([9]) };
      mockWebClient.notes.get.mockResolvedValue({ toNote: () => note });
      // The returned delta's embedded bytes decode back to the same note.
      mockNoteDeserialize.mockReturnValue(note);

      const order: string[] = [];
      mockEnsureNotesAuthenticated.mockClear();
      mockEnsureNotesAuthenticated.mockImplementationOnce(async () => {
        order.push('authenticate');
      });
      vi.mocked(executeForSummaryAtTip).mockImplementationOnce(async () => {
        order.push('summary');
        return {
          toCommitment: () => ({ toHex: () => '0x' + 'c'.repeat(64) }),
          serialize: () => new Uint8Array([1, 2, 3]),
        } as never;
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: 'AQID' },
              signatures: [],
              metadata: {
                proposal_type: 'consume_notes',
                consume_notes_metadata_version: 2,
                note_ids: [noteId],
                consume_notes_notes: ['CQ=='],
                bound_block_num: MOCK_BOUND_BLOCK_NUM,
                salt: MOCK_SALT_HEX,
                description: '',
              },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      await multisig.createConsumeNotesProposal([noteId], { nonce: 1 });

      // Called before the summary; the post-push binding check of the served
      // proposal calls it again (a no-op once the notes are authenticated).
      expect(mockEnsureNotesAuthenticated).toHaveBeenCalled();
      const [authenticatedOn, authenticatedNotes] = mockEnsureNotesAuthenticated.mock
        .calls[0] as unknown as [unknown, unknown[]];
      expect(authenticatedOn).toBe(mockWebClient);
      expect(authenticatedNotes).toEqual([note]);
      expect(mockWebClient.notes.get).toHaveBeenCalledWith(noteId);
      expect(order).toEqual(['authenticate', 'summary']);
      expect(pushesTo('/delta/proposal').at(-1).delta_payload.metadata.bound_block_num).toBe(MOCK_BOUND_BLOCK_NUM);
      expect(pushesTo('/delta/proposal').at(-1).delta_payload.base_commitment).toMatch(
        /^0x[0-9a-f]{64}$/,
      );
    });

    it('judges a consume_notes proposal by the signer config after note authentication', async () => {
      // Authenticating the notes can sync the chain, which undoes a dropped
      // change that had lowered the threshold: 1 before, 2 after.
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      const noteId = '0x' + '88'.repeat(32);
      const note = { id: () => ({ toString: () => noteId }), serialize: () => new Uint8Array([9]) };
      mockWebClient.notes.get.mockResolvedValue({ toNote: () => note });
      mockNoteDeserialize.mockReturnValue(note);
      mockWebClient.accounts.get.mockResolvedValue(mockedAccount(LOCAL_ACCOUNT_COMMITMENT, 1));
      let undone = false;
      mockDetectConfig.mockImplementation(() => ({
        threshold: undone ? 2 : 1,
        numSigners: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
        vaultBalances: [],
        procedureThresholds: new Map(),
      }));
      mockEnsureNotesAuthenticated.mockImplementationOnce(async () => {
        undone = true;
      });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: 'AQID' },
              signatures: [],
              metadata: {
                proposal_type: 'consume_notes',
                consume_notes_metadata_version: 2,
                note_ids: [noteId],
                consume_notes_notes: ['CQ=='],
                bound_block_num: MOCK_BOUND_BLOCK_NUM,
                salt: MOCK_SALT_HEX,
                description: '',
              },
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: '0x' + 'c'.repeat(64),
              cosigner_sigs: [
                {
                  signer_id: '0x' + 'a'.repeat(64),
                  signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
                  timestamp: '2024-01-01T00:00:00Z',
                },
              ],
            },
          },
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createConsumeNotesProposal([noteId], { nonce: 1 });

      expect(pushesTo('/delta/proposal').at(-1).delta_payload.metadata.required_signatures).toBe(2);
      expect(proposal.status).toBe('pending');
    });

    it('should create p2id proposal', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'add_signer',
            bound_block_num: MOCK_BOUND_BLOCK_NUM,
            salt: MOCK_SALT_HEX,
            target_threshold: 1,
            signer_commitments: ['0x' + 'a'.repeat(64)],
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createProposal(1, 'AQID', {
        proposalType: 'p2id',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        recipientId: '0xrecipient',
        faucetId: '0xfaucet',
        amount: '100',
        description: '',
      });

      expect(proposal.metadata?.proposalType).toBe('p2id');
    });

    it('should create switch_guardian proposal', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const mockDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposalType: 'add_signer',
            boundBlockNum: MOCK_BOUND_BLOCK_NUM,
            saltHex: MOCK_SALT_HEX,
            targetThreshold: 2,
            targetSignerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: mockDelta,
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const proposal = await multisig.createProposal(1, 'AQID', {
        proposalType: 'switch_guardian',
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
        saltHex: MOCK_SALT_HEX,
        newGuardianPubkey: '0xnewpubkey',
        newGuardianEndpoint: 'http://new-guardian.com',
        description: '',
      });

      expect(proposal.metadata?.proposalType).toBe('switch_guardian');
    });
  });

  describe('proposal status transitions', () => {
    it('should transition from pending to ready when threshold met', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // First sync with 1 signature (pending)
      const mockProposalsPending = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 2,
              signer_commitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'sig'.repeat(40) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposalsPending }),
      });

      let proposals = await multisig.syncProposals();
      expect(proposals[0].status).toBe('pending');

      // Second sync with 2 signatures (ready)
      const mockProposalsReady = [
        {
          ...mockProposalsPending[0],
          delta_payload: {
            ...mockProposalsPending[0].delta_payload,
            metadata: {
              proposal_type: 'add_signer',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              salt: MOCK_SALT_HEX,
              target_threshold: 2,
              signer_commitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
              description: '',
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'sig'.repeat(40) },
                timestamp: '2024-01-01T00:00:00Z',
              },
              {
                signer_id: '0x' + 'b'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'sig2'.repeat(40) },
                timestamp: '2024-01-01T01:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: mockProposalsReady }),
      });

      proposals = await multisig.syncProposals();
      expect(proposals[0].status).toBe('ready');
    });
  });

  describe('getters', () => {
    it('should expose threshold', () => {
      const config = {
        threshold: 3,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64), '0x' + 'c'.repeat(64)],
        guardianCommitment: '0x' + 'd'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      expect(multisig.threshold).toBe(3);
    });

    it('should expose signerCommitments', () => {
      const signerCommitments = ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)];
      const config = {
        threshold: 2,
        signerCommitments,
        guardianCommitment: '0x' + 'd'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      expect(multisig.signerCommitments).toEqual(signerCommitments);
    });

    it('should expose guardianCommitment', () => {
      const guardianCommitment = '0x' + 'guardian'.repeat(20);
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment,
      };

      const multisig = createTestMultisig(config);
      expect(multisig.guardianCommitment).toBe(guardianCommitment);
    });

    it('should expose account when provided', () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'd'.repeat(64),
      };

      const multisig = createTestMultisig(config);
      expect(multisig.account).toBe(mockAccount);
    });
  });

  describe('cross-client compatibility: sync with snake_case metadata', () => {
    it('should parse Rust client proposals with snake_case metadata', async () => {
      const config = {
        threshold: 2,
        signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // Simulates a GUARDIAN response with canonical snake_case metadata
      const rustProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'change_threshold',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              target_threshold: 3,
              signer_commitments: ['0xa', '0xb', '0xc'],
              salt: MOCK_SALT_HEX,
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'rust_client'.repeat(5),
            cosigner_sigs: [],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: rustProposals }),
      });

      const proposals = await multisig.syncProposals();

      expect(proposals.length).toBe(1);
      // The TS client should normalize snake_case to camelCase
      expect(proposals[0].metadata?.proposalType).toBe('change_threshold');
      if (proposals[0].metadata?.proposalType === 'change_threshold') {
        expect(proposals[0].metadata.targetThreshold).toBe(3);
        expect(proposals[0].metadata.targetSignerCommitments).toEqual(['0xa', '0xb', '0xc']);
      }
    });

    it('should parse Rust client P2ID proposal with snake_case fields', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      // P2ID proposal with canonical snake_case fields
      const p2idProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'p2id',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              recipient_id: '0xrecipient',
              faucet_id: '0xfaucet',
              amount: '12345',
              salt: MOCK_SALT_HEX,
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [
              {
                signer_id: '0x' + 'a'.repeat(64),
                signature: { scheme: 'falcon', signature: '0x' + 'sig'.repeat(40) },
                timestamp: '2024-01-01T00:00:00Z',
              },
            ],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: p2idProposals }),
      });

      const proposals = await multisig.syncProposals();

      expect(proposals.length).toBe(1);
      expect(proposals[0].metadata?.proposalType).toBe('p2id');
      if (proposals[0].metadata?.proposalType === 'p2id') {
        expect(proposals[0].metadata.recipientId).toBe('0xrecipient');
        expect(proposals[0].metadata.faucetId).toBe('0xfaucet');
        expect(proposals[0].metadata.amount).toBe('12345');
      }
    });

    it('should parse switch_guardian proposal with snake_case fields', async () => {
      const config = {
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      };

      const multisig = createTestMultisig(config);

      const switchGuardianProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'AQID' },
            signatures: [],
            metadata: {
              proposal_type: 'switch_guardian',
              bound_block_num: MOCK_BOUND_BLOCK_NUM,
              new_guardian_pubkey: '0xnewpubkey',
              new_guardian_endpoint: 'http://new-guardian.com',
              salt: MOCK_SALT_HEX,
            },
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: switchGuardianProposals }),
      });

      const proposals = await multisig.syncProposals();

      expect(proposals.length).toBe(1);
      expect(proposals[0].metadata?.proposalType).toBe('switch_guardian');
      if (proposals[0].metadata?.proposalType === 'switch_guardian') {
        expect(proposals[0].metadata.newGuardianPubkey).toBe('0xnewpubkey');
        expect(proposals[0].metadata.newGuardianEndpoint).toBe('http://new-guardian.com');
      }
    });
  });

  describe('requestGuardianExecution local-execution rule', () => {
    const proposalId = '0x' + 'e'.repeat(64);
    const accepted = {
      accountId: '0xacc',
      proposalId,
      state: 'pending',
      error: null,
      deltaNonce: null,
      newlyAccepted: true,
      proposalExists: true,
      ignoredSignatures: 0,
      updatedAt: '2026-10-07T00:00:00Z',
      attempt: 1,
    } satisfies ProposalExecution;

    function holding(
      metadata: Proposal['metadata'] | null,
      verification: Proposal['verification'] = { status: 'verified' },
    ) {
      const multisig = createTestMultisig({
        threshold: 1,
        signerCommitments: ['0x' + 'a'.repeat(64)],
        guardianCommitment: '0x' + 'c'.repeat(64),
      });
      if (metadata !== null) {
        (multisig as any).proposals.set(proposalId, {
          id: proposalId,
          accountId: multisig.accountId,
          nonce: 1,
          status: 'ready',
          txSummary: '',
          signatures: [],
          metadata,
          verification,
        } satisfies Proposal);
      }
      const execute = vi.spyOn(guardian, 'executeDeltaProposal').mockResolvedValue(accepted);
      vi.spyOn(guardian, 'getDeltaProposalExecution').mockRejectedValue(
        new GuardianHttpError(404, 'Not Found', JSON.stringify({ code: 'GUARDIAN_EXECUTION_NOT_FOUND', message: '' })),
      );
      return { multisig, execute };
    }

    const publicP2id: Proposal['metadata'] = {
      proposalType: 'p2id',
      description: '',
      recipientId: '0xr',
      faucetId: '0xf',
      amount: '1',
      noteType: 'public',
    };

    it('relays the approvals it holds before asking GUARDIAN to execute', async () => {
      // An imported, offline-signed proposal: its approvals exist only in this client, and
      // GUARDIAN executes only a stored proposal carrying a threshold of them.
      const { multisig, execute } = holding(publicP2id);
      const signer = '0x' + 'a'.repeat(64);
      const approval = {
        signerId: signer,
        signature: { scheme: 'falcon' as const, signature: '0x' + 'f'.repeat(128) },
        timestamp: '2024-01-01T00:00:00Z',
      };
      (multisig as any).proposals.get(proposalId).signatures = [approval];
      const pending = (cosignerSigs: (typeof approval)[]): any => ({
        status: { status: 'pending', timestamp: '2024-01-01T00:00:00Z', proposerId: signer, cosignerSigs },
      });
      vi.spyOn(guardian, 'getDeltaProposal').mockResolvedValueOnce(pending([]));
      const sign = vi.spyOn(guardian, 'signDeltaProposal').mockResolvedValueOnce(pending([approval]));

      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(sign).toHaveBeenCalledTimes(1);
      expect(sign.mock.invocationCallOrder[0]).toBeLessThan(execute.mock.invocationCallOrder[0]);
    });

    it('retries a recorded proposal without checking or relaying approvals from signers it changed', async () => {
      // A recorded signer change already reflects in the account, so an approval from the
      // removed signer is no longer one of its cosigners; it was relayed before the recording.
      const { multisig, execute } = holding(publicP2id);
      (multisig as any).proposals.get(proposalId).signatures = [
        {
          signerId: '0x' + 'd'.repeat(64),
          signature: { scheme: 'falcon' as const, signature: '0x' + 'f'.repeat(128) },
          timestamp: '2024-01-01T00:00:00Z',
        },
      ];
      vi.spyOn((multisig as any).pendingExecutions, 'holdsVerified').mockResolvedValue(true);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue(null);
      const sign = vi.spyOn(guardian, 'signDeltaProposal');

      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(sign).not.toHaveBeenCalled();
      expect(execute).toHaveBeenCalledTimes(1);
    });

    it('relays only approvals under the scheme the account stores for their signer', async () => {
      // The account stores this signer under Falcon: an ECDSA approval from it counts toward
      // no threshold, so it is not relayed, as executeProposal does not relay it.
      const { multisig, execute } = holding(publicP2id);
      (multisig as any).proposals.get(proposalId).signatures = [
        {
          signerId: '0x' + 'a'.repeat(64),
          signature: {
            scheme: 'ecdsa' as const,
            signature: '0x' + 'f'.repeat(130),
            publicKey: '0x' + '2'.repeat(66),
          },
          timestamp: '2024-01-01T00:00:00Z',
        },
      ];
      const stored = vi.spyOn(guardian, 'getDeltaProposal');
      const sign = vi.spyOn(guardian, 'signDeltaProposal');
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);

      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(stored).not.toHaveBeenCalled();
      expect(sign).not.toHaveBeenCalled();
      expect(execute).toHaveBeenCalledTimes(1);
      warn.mockRestore();
    });

    it('maps a refusal while relaying the approvals to GuardianExecutionRefusedError', async () => {
      const { multisig, execute } = holding(publicP2id);
      (multisig as any).proposals.get(proposalId).signatures = [
        {
          signerId: '0x' + 'a'.repeat(64),
          signature: { scheme: 'falcon' as const, signature: '0x' + 'f'.repeat(128) },
          timestamp: '2024-01-01T00:00:00Z',
        },
      ];
      vi.spyOn(guardian, 'getDeltaProposal').mockRejectedValueOnce(
        new GuardianHttpError(
          404,
          'Not Found',
          JSON.stringify({
            code: 'GUARDIAN_PROPOSAL_NOT_FOUND',
            message: 'proposal not found',
            meta: { retryable: false },
          }),
        ),
      );

      const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(GuardianExecutionRefusedError);
      expect((error as GuardianExecutionRefusedError).code).toBe('GUARDIAN_PROPOSAL_NOT_FOUND');
      expect(execute).not.toHaveBeenCalled();
    });

    it('refuses a held proposal whose metadata failed verification, without calling GUARDIAN', async () => {
      const { multisig, execute } = holding(
        publicP2id,
        { status: 'failed', retryable: false, message: 'metadata does not rebuild the summary' },
      );
      const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(ProposalNotHeldLocallyError);
      expect(execute).not.toHaveBeenCalled();
    });

    it('verifies an unchecked proposal before sending it, and refuses it when that fails', async () => {
      const { multisig, execute } = holding(publicP2id, { status: 'unchecked' });
      const sync = vi.spyOn(multisig as any, 'syncChain').mockResolvedValue(undefined);
      const check = vi
        .spyOn(multisig as any, 'checkProposalMetadataBinding')
        .mockRejectedValueOnce(new Error('metadata does not rebuild the summary'))
        .mockResolvedValueOnce(proposalId);

      const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(ProposalNotHeldLocallyError);
      expect(execute).not.toHaveBeenCalled();
      expect(sync).toHaveBeenCalledTimes(1);
      expect(sync.mock.invocationCallOrder[0]).toBeLessThan(check.mock.invocationCallOrder[0]);

      (multisig as any).proposals.get(proposalId).verification = { status: 'unchecked' };
      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(check).toHaveBeenCalledTimes(2);
      expect(execute).toHaveBeenCalledTimes(1);
    });

    const privateP2id: Proposal['metadata'] = {
      proposalType: 'p2id',
      description: '',
      recipientId: '0xr',
      faucetId: '0xf',
      amount: '1',
      noteType: 'private',
    };

    it('refuses a switch_guardian proposal without calling GUARDIAN', async () => {
      const { multisig, execute } = holding({
        proposalType: 'switch_guardian',
        description: '',
        newGuardianPubkey: '0xpk',
      });
      const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(LocalExecutionRequiredError);
      expect((error as LocalExecutionRequiredError).reason).toBe('switch_guardian');
      expect(execute).not.toHaveBeenCalled();
    });

    it('sends a private-note p2id', async () => {
      const { multisig, execute } = holding(privateP2id);
      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(execute).toHaveBeenCalledTimes(1);
      expect(execute).toHaveBeenCalledWith(multisig.accountId, proposalId);
    });

    it('maps a GUARDIAN local-execution refusal to LocalExecutionRequiredError', async () => {
      const { multisig, execute } = holding({ ...privateP2id, noteType: 'public' });
      for (const reason of ['switch_guardian'] as const) {
        execute.mockRejectedValueOnce(
          new GuardianHttpError(
            409,
            'Conflict',
            JSON.stringify({
              code: 'GUARDIAN_PROPOSAL_EXECUTES_LOCALLY',
              message: 'execute it from your wallet',
              meta: { retryable: false, proposal_type: 'p2id', reason },
            }),
          ),
        );
        const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
        expect(error).toBeInstanceOf(LocalExecutionRequiredError);
        expect((error as LocalExecutionRequiredError).proposalId).toBe(proposalId);
        expect((error as LocalExecutionRequiredError).reason).toBe(reason);
      }
    });

    it('keeps a local-execution refusal without a known reason a refusal', async () => {
      const { multisig, execute } = holding({ ...privateP2id, noteType: 'public' });
      execute.mockRejectedValueOnce(
        new GuardianHttpError(
          409,
          'Conflict',
          JSON.stringify({
            code: 'GUARDIAN_PROPOSAL_EXECUTES_LOCALLY',
            message: 'execute it from your wallet',
            meta: { retryable: false, reason: 'private_note' },
          }),
        ),
      );
      const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(GuardianExecutionRefusedError);
      expect((error as GuardianExecutionRefusedError).code).toBe('GUARDIAN_PROPOSAL_EXECUTES_LOCALLY');
    });

    it('records the pending transaction against the pinned base before asking GUARDIAN to execute', async () => {
      const { multisig, execute } = holding(publicP2id);
      const base = '0x' + 'b'.repeat(64);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn(guardian, 'getDeltaProposal').mockResolvedValue({ prevCommitment: base } as never);
      const record = vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue('0xrecorded');

      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);

      expect(record.mock.invocationCallOrder[0]).toBeLessThan(execute.mock.invocationCallOrder[0]);
      expect(record.mock.calls[0][0]).toBe(proposalId);
      const readPinnedBase = record.mock.calls[0][3] as () => Promise<string>;
      await expect(readPinnedBase()).resolves.toBe(base);
    });

    it('records one at a time, so a concurrent recording reads the account the one before left', async () => {
      const { multisig } = holding(publicP2id);
      vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
      const events: string[] = [];
      vi.spyOn(multisig as any, 'readStoreAccount').mockImplementation(async () => {
        events.push('read');
        return {};
      });
      let release: () => void = () => undefined;
      const firstInsert = new Promise<void>((resolve) => {
        release = resolve;
      });
      vi.spyOn((multisig as any).pendingExecutions, 'record')
        .mockImplementationOnce(async () => {
          await firstInsert;
          events.push('recorded');
          return '0xrecorded';
        })
        .mockImplementationOnce(async () => {
          events.push('skipped');
          return null;
        });

      const pinned = async () => '0x' + 'b'.repeat(64);
      const first = (multisig as any).recordPendingExecution(proposalId, publicP2id, pinned);
      const second = (multisig as any).recordPendingExecution('0x' + 'c'.repeat(64), publicP2id, pinned);
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(events).toEqual(['read']);
      release();
      await Promise.all([first, second]);

      expect(events).toEqual(['read', 'recorded', 'read', 'skipped']);
    });

    it('keeps the transaction an unkept recording left pending and reloads the account', async () => {
      const { multisig } = holding(publicP2id);
      const refresh = vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockRejectedValue(
        new UnkeptPendingTransactionError('0xleft', new Error('settings'), new Error('rollback')),
      );
      vi.spyOn(console, 'warn').mockImplementation(() => undefined);

      const recorded = await (multisig as any).recordPendingExecution(proposalId, publicP2id, async () => '0x');

      expect(recorded).toBe('0xleft');
      expect(refresh).toHaveBeenCalledTimes(1);
    });

    it('shares one request among concurrent requests for the same proposal', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue('0xrecorded');
      vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);

      const [first, second] = await Promise.all([
        multisig.requestGuardianExecution(proposalId),
        multisig.requestGuardianExecution(proposalId.slice(2).toUpperCase()),
      ]);

      expect(first).toBe(accepted);
      expect(second).toBe(accepted);
      expect(execute).toHaveBeenCalledTimes(1);
      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(execute).toHaveBeenCalledTimes(2);
    });

    it('reloads the account and signer config after recording the pending transaction', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      const record = vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue('0xrecorded');
      const refresh = vi.spyOn(multisig as any, 'refreshConfigFromStore').mockResolvedValue(undefined);

      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);

      expect(refresh).toHaveBeenCalledTimes(1);
      expect(record.mock.invocationCallOrder[0]).toBeLessThan(refresh.mock.invocationCallOrder[0]);
      expect(refresh.mock.invocationCallOrder[0]).toBeLessThan(execute.mock.invocationCallOrder[0]);
    });

    it('reloads the account and signer config after discarding, even when the discard throws', async () => {
      const { multisig } = holding(publicP2id);
      const refresh = vi.spyOn(multisig as any, 'refreshConfigFromStore').mockResolvedValue(undefined);
      vi.spyOn((multisig as any).pendingExecutions, 'discard')
        .mockResolvedValueOnce(true)
        .mockRejectedValueOnce(new Error('settings are unavailable'));

      await expect(multisig.discardPendingExecution(proposalId)).resolves.toBe(true);
      await expect(multisig.discardPendingExecution(proposalId)).rejects.toThrow('settings are unavailable');

      expect(refresh).toHaveBeenCalledTimes(2);
    });

    it('runs a discard after a recording already under way', async () => {
      const { multisig } = holding(publicP2id);
      vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      const events: string[] = [];
      let release: () => void = () => undefined;
      const insert = new Promise<void>((resolve) => {
        release = resolve;
      });
      let recordingStarted: () => void = () => undefined;
      const underWay = new Promise<void>((resolve) => {
        recordingStarted = resolve;
      });
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockImplementationOnce(async () => {
        recordingStarted();
        await insert;
        events.push('recorded');
        return '0xrecorded';
      });
      vi.spyOn((multisig as any).pendingExecutions, 'discard').mockImplementationOnce(async () => {
        events.push('discarded');
        return true;
      });

      const request = multisig.requestGuardianExecution(proposalId);
      await underWay;
      const discard = multisig.discardPendingExecution(proposalId);
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(events).toEqual([]);
      release();
      await Promise.all([request, discard]);

      expect(events).toEqual(['recorded', 'discarded']);
    });

    it('asks GUARDIAN to execute without a pending transaction when recording it fails', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockRejectedValue(new Error('the node is unreachable'));
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);

      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);

      expect(execute).toHaveBeenCalledTimes(1);
      expect(warn).toHaveBeenCalledWith(
        expect.stringContaining('Recording the pending transaction'),
        expect.objectContaining({
          error: expect.objectContaining({ message: 'the node is unreachable' }),
          pending: null,
        }),
      );
    });

    describe('a failed request', () => {
      const guardianError = (status: number, code: string) =>
        new GuardianHttpError(status, 'error', JSON.stringify({ code, message: code, meta: { retryable: false } }));
      const RECORDED_TX = '0x' + 'a'.repeat(64);
      const LEFTOVER_TX = '0x' + 'c'.repeat(64);

      function recordedRequest(recorded = true) {
        const held = holding(publicP2id);
        vi.spyOn(held.multisig as any, 'readStoreAccount').mockResolvedValue({});
        vi.spyOn((held.multisig as any).pendingExecutions, 'record').mockResolvedValue(recorded ? RECORDED_TX : null);
        const discard = vi.spyOn((held.multisig as any).pendingExecutions, 'discard').mockResolvedValue(true);
        const discardRecorded = vi
          .spyOn((held.multisig as any).pendingExecutions, 'discardRecorded')
          .mockResolvedValue(true);
        vi.spyOn(held.multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
        const find = vi
          .spyOn((held.multisig as any).pendingExecutions, 'find')
          .mockResolvedValue({ id: () => ({ toHex: () => LEFTOVER_TX }) });
        const status = vi.spyOn(guardian, 'getDeltaProposalExecution');
        return { ...held, discard, discardRecorded, find, status };
      }

      it('rolls back and rethrows a refusal GUARDIAN answered, without reading the execution', async () => {
        const { multisig, execute, discard, discardRecorded, status } = recordedRequest();
        execute.mockRejectedValueOnce(guardianError(409, 'GUARDIAN_EXECUTION_CONFLICT'));

        const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);

        expect(error).toBeInstanceOf(GuardianExecutionRefusedError);
        expect((error as GuardianExecutionRefusedError).code).toBe('GUARDIAN_EXECUTION_CONFLICT');
        expect(discardRecorded).toHaveBeenCalledWith(proposalId, RECORDED_TX);
        expect(discard).not.toHaveBeenCalled();
        expect(status).not.toHaveBeenCalled();
      });

      it('keeps a pending transaction an earlier request left and throws a refusal in doubt', async () => {
        const { multisig, execute, discard } = recordedRequest(false);
        execute.mockRejectedValueOnce(guardianError(404, 'GUARDIAN_PROPOSAL_NOT_FOUND'));

        const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);

        expect(error).toBeInstanceOf(GuardianExecutionInDoubtError);
        expect(error).toMatchObject({ proposalId, pendingTransactionId: LEFTOVER_TX });
        expect(((error as Error).cause as GuardianExecutionRefusedError).code).toBe('GUARDIAN_PROPOSAL_NOT_FOUND');
        expect(discard).not.toHaveBeenCalled();
      });

      it.each([
        ['a lost answer', () => new TypeError('fetch failed')],
        ['a server error', () => new GuardianHttpError(500, 'Internal Server Error', '')],
        ['a server error carrying a GUARDIAN code', () => guardianError(500, 'storage_error')],
      ])('keeps the pending transaction and throws in doubt after %s', async (_, failure) => {
        const { multisig, execute, discard, status } = recordedRequest();
        const lost = failure();
        execute.mockRejectedValueOnce(lost);

        const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);

        expect(error).toBeInstanceOf(GuardianExecutionInDoubtError);
        expect(error).toMatchObject({ proposalId, pendingTransactionId: RECORDED_TX });
        const cause = (error as Error).cause;
        expect(cause === lost || (cause as Error).cause === lost).toBe(true);
        expect(discard).not.toHaveBeenCalled();
        expect(status).not.toHaveBeenCalled();
      });

      it('throws a busy refusal in doubt, since another request may hold the account', async () => {
        const { multisig, execute, discard } = recordedRequest();
        execute.mockRejectedValueOnce(guardianError(409, 'GUARDIAN_EXECUTION_BUSY'));

        const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);

        expect(error).toBeInstanceOf(GuardianExecutionInDoubtError);
        expect((error as Error).cause).toBeInstanceOf(GuardianExecutionRefusedError);
        expect(((error as Error).cause as GuardianExecutionRefusedError).code).toBe('GUARDIAN_EXECUTION_BUSY');
        expect(discard).not.toHaveBeenCalled();
      });

      it('throws in doubt naming a pending transaction an earlier request left', async () => {
        const { multisig, execute, find } = recordedRequest(false);
        execute.mockRejectedValueOnce(new TypeError('fetch failed'));

        const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);

        expect(error).toMatchObject({ proposalId, pendingTransactionId: LEFTOVER_TX });
        expect(find).toHaveBeenCalledWith(proposalId);
      });

      it('rethrows the request error when no pending transaction is held', async () => {
        const { multisig, execute, find } = recordedRequest(false);
        find.mockResolvedValue(undefined);
        execute.mockRejectedValueOnce(new TypeError('fetch failed'));

        await expect(multisig.requestGuardianExecution(proposalId)).rejects.toThrow('fetch failed');
      });

      it('keeps the refusal when rolling back the pending transaction fails', async () => {
        const { multisig, execute, discardRecorded } = recordedRequest();
        discardRecorded.mockRejectedValue(new Error('the store is closed'));
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
        execute.mockRejectedValueOnce(guardianError(409, 'GUARDIAN_EXECUTION_CONFLICT'));

        await expect(multisig.requestGuardianExecution(proposalId)).rejects.toBeInstanceOf(
          GuardianExecutionRefusedError,
        );
        expect(warn).toHaveBeenCalledWith(
          expect.stringContaining('Rolling back the pending transaction'),
          expect.objectContaining({ message: 'the store is closed' }),
        );
      });
    });

    it("rolls back the proposal's pending transaction on request and reports whether there was one", async () => {
      const { multisig } = holding(publicP2id);
      const discard = vi
        .spyOn((multisig as any).pendingExecutions, 'discard')
        .mockResolvedValueOnce(true)
        .mockResolvedValueOnce(false);

      await expect(multisig.discardPendingExecution(proposalId)).resolves.toBe(true);
      await expect(multisig.discardPendingExecution(proposalId)).resolves.toBe(false);
      expect(discard).toHaveBeenCalledWith(proposalId);
    });

    it('throws a failure to roll back the pending transaction on request', async () => {
      const { multisig } = holding(publicP2id);
      vi.spyOn((multisig as any).pendingExecutions, 'discard').mockRejectedValue(new Error('the store is closed'));

      await expect(multisig.discardPendingExecution(proposalId)).rejects.toThrow('the store is closed');
    });

    it("reports the ID of the proposal's pending transaction, or null when the store holds none", async () => {
      const { multisig } = holding(publicP2id);
      const transactionId = '0x' + 'd'.repeat(64);
      const find = vi
        .spyOn((multisig as any).pendingExecutions, 'find')
        .mockResolvedValueOnce({ id: () => ({ toHex: () => transactionId.toUpperCase().replace('0X', '0x') }) })
        .mockResolvedValueOnce(undefined);

      await expect(multisig.pendingExecutionTransactionId(proposalId)).resolves.toBe(transactionId);
      await expect(multisig.pendingExecutionTransactionId(proposalId)).resolves.toBeNull();
      expect(find).toHaveBeenCalledWith(proposalId);
    });

    it.each([
      ['settles', 'failed', 1],
      ['keeps', 'committed', 0],
    ] as const)('%s the pending transaction of a %s execution the wait resolves with', async (_, state, settlements) => {
      const { multisig } = holding(publicP2id);
      const finished = { ...accepted, state, deltaNonce: 3 } as unknown as ProposalExecution;
      vi.spyOn(guardian, 'getDeltaProposalExecution').mockResolvedValue(finished);
      vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
      const discardFailed = vi.spyOn((multisig as any).pendingExecutions, 'discardFailed').mockResolvedValue(true);

      await expect(multisig.waitForGuardianExecution(proposalId)).resolves.toBe(finished);

      expect(discardFailed).toHaveBeenCalledTimes(settlements);
      if (settlements > 0) expect(discardFailed).toHaveBeenCalledWith(proposalId, finished);
    });

    it('keeps the pending transaction when a request still under way does not settle before the deadline', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue(null);
      vi.spyOn((multisig as any).pendingExecutions, 'takeAttempt').mockResolvedValue(null);
      execute.mockImplementationOnce(() => new Promise<ProposalExecution>(() => undefined));
      const failed = { ...accepted, state: 'failed', attempt: 1 } as unknown as ProposalExecution;
      vi.spyOn(guardian, 'getDeltaProposalExecution').mockResolvedValue(failed);
      const discardFailed = vi.spyOn((multisig as any).pendingExecutions, 'discardFailed').mockResolvedValue(true);

      void multisig.requestGuardianExecution(proposalId);
      await vi.waitFor(() => expect(execute).toHaveBeenCalled());

      await expect(multisig.waitForGuardianExecution(proposalId, { deadlineMs: 50 })).resolves.toBe(failed);
      expect(discardFailed).not.toHaveBeenCalled();
    });

    it('keeps the attempt GUARDIAN answered with, taking the previous one before asking', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue(null);
      const calls: string[] = [];
      const takeAttempt = vi.spyOn((multisig as any).pendingExecutions, 'takeAttempt').mockImplementation(async () => {
        calls.push('take');
        return 1;
      });
      const keepAttempt = vi
        .spyOn((multisig as any).pendingExecutions, 'keepAttempt')
        .mockImplementation(async () => void calls.push('keep'));
      execute.mockImplementationOnce(async () => {
        calls.push('execute');
        return { ...accepted, attempt: 2 };
      });

      await multisig.requestGuardianExecution(proposalId);

      expect(calls).toEqual(['take', 'execute', 'keep']);
      expect(takeAttempt).toHaveBeenCalledWith(proposalId);
      expect(keepAttempt).toHaveBeenCalledWith(proposalId, 2);
    });

    it('keeps no attempt for a request whose answer never arrived', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue(null);
      vi.spyOn((multisig as any).pendingExecutions, 'find').mockResolvedValue(undefined);
      const takeAttempt = vi.spyOn((multisig as any).pendingExecutions, 'takeAttempt').mockResolvedValue(1);
      const keepAttempt = vi.spyOn((multisig as any).pendingExecutions, 'keepAttempt').mockResolvedValue(undefined);
      execute.mockRejectedValueOnce(new TypeError('fetch failed'));

      await expect(multisig.requestGuardianExecution(proposalId)).rejects.toThrow('fetch failed');

      expect(takeAttempt).toHaveBeenCalledWith(proposalId);
      expect(keepAttempt).not.toHaveBeenCalled();
    });

    it('keeps the previous attempt again after a refusal that started nothing', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue(null);
      vi.spyOn((multisig as any).pendingExecutions, 'find').mockResolvedValue(undefined);
      vi.spyOn((multisig as any).pendingExecutions, 'takeAttempt').mockResolvedValue(1);
      const keepAttempt = vi.spyOn((multisig as any).pendingExecutions, 'keepAttempt').mockResolvedValue(undefined);
      execute.mockRejectedValueOnce(
        new GuardianHttpError(
          404,
          'error',
          JSON.stringify({ code: 'GUARDIAN_PROPOSAL_NOT_FOUND', message: 'gone', meta: { retryable: false } }),
        ),
      );

      await expect(multisig.requestGuardianExecution(proposalId)).rejects.toBeInstanceOf(GuardianExecutionRefusedError);

      expect(keepAttempt).toHaveBeenCalledWith(proposalId, 1);
    });

    it('sends no request and rolls back what it recorded when the previous attempt cannot be forgotten', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue('0xrecorded');
      vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
      vi.spyOn((multisig as any).pendingExecutions, 'takeAttempt').mockRejectedValue(new Error('settings are unavailable'));
      const discardRecorded = vi
        .spyOn((multisig as any).pendingExecutions, 'discardRecorded')
        .mockResolvedValue(true);

      await expect(multisig.requestGuardianExecution(proposalId)).rejects.toThrow('settings are unavailable');

      expect(execute).not.toHaveBeenCalled();
      expect(discardRecorded).toHaveBeenCalledWith(proposalId, '0xrecorded');
    });

    it('settles a failed execution only after a request for the proposal still under way', async () => {
      const { multisig, execute } = holding(publicP2id);
      vi.spyOn(multisig as any, 'readStoreAccount').mockResolvedValue({});
      vi.spyOn((multisig as any).pendingExecutions, 'record').mockResolvedValue(null);
      vi.spyOn((multisig as any).pendingExecutions, 'takeAttempt').mockResolvedValue(null);
      vi.spyOn(multisig as any, 'refreshConfigAfterPendingChange').mockResolvedValue(undefined);
      const calls: string[] = [];
      vi.spyOn((multisig as any).pendingExecutions, 'keepAttempt').mockImplementation(async () => void calls.push('keep'));
      const discardFailed = vi
        .spyOn((multisig as any).pendingExecutions, 'discardFailed')
        .mockImplementation(async () => {
          calls.push('discard');
          return false;
        });
      let answer: (execution: ProposalExecution) => void = () => undefined;
      execute.mockImplementationOnce(() => new Promise<ProposalExecution>((resolve) => (answer = resolve)));
      const failed = { ...accepted, state: 'failed', attempt: 1 } as unknown as ProposalExecution;

      const request = multisig.requestGuardianExecution(proposalId);
      await vi.waitFor(() => expect(execute).toHaveBeenCalled());
      const discard = multisig.discardFailedExecution(failed);
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(discardFailed).not.toHaveBeenCalled();
      answer({ ...accepted, attempt: 2 });
      await request;

      await expect(discard).resolves.toBe(false);
      expect(calls).toEqual(['keep', 'discard']);
    });

    it('sends a public-note p2id and other proposal types', async () => {
      const { multisig, execute } = holding({ ...privateP2id, noteType: 'public' });
      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(execute).toHaveBeenLastCalledWith(multisig.accountId, proposalId);
      (multisig as any).proposals.set(proposalId, {
        ...(multisig as any).proposals.get(proposalId),
        metadata: {
          proposalType: 'change_threshold',
          description: '',
          targetThreshold: 1,
          targetSignerCommitments: ['0x' + 'a'.repeat(64)],
        },
      });
      await expect(multisig.requestGuardianExecution(proposalId)).resolves.toBe(accepted);
      expect(execute).toHaveBeenCalledTimes(2);
    });

    it('fails closed on a proposal it does not hold, without calling GUARDIAN', async () => {
      const { multisig, execute } = holding(null);
      const error = await multisig.requestGuardianExecution(proposalId).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(ProposalNotHeldLocallyError);
      expect(execute).not.toHaveBeenCalled();
    });
  });

  /** Issue #538: every proposal records the block its summary binds. */
  describe('proposal creators write bound_block_num', () => {
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };

    function echoProposalPushes(): void {
      mockFetch.mockImplementation(async (url: string, init?: RequestInit) => {
        if (!String(url).endsWith('/delta/proposal')) {
          throw new Error(`unexpected GUARDIAN call ${url}`);
        }
        const body = JSON.parse(String(init?.body));
        return {
          ok: true,
          json: async () => ({
            delta: {
              account_id: body.account_id,
              nonce: body.nonce,
              prev_commitment: LOCAL_ACCOUNT_COMMITMENT,
              delta_payload: body.delta_payload,
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
            commitment: '0x' + 'c'.repeat(64),
          }),
        };
      });
    }

    const creators: Array<[string, (multisig: Multisig) => Promise<unknown>]> = [
      ['add_signer', (m) => m.createAddSignerProposal('0x' + 'e'.repeat(64), { nonce: 1 })],
      ['remove_signer', (m) => m.createRemoveSignerProposal('0x' + 'b'.repeat(64), { nonce: 1 })],
      ['change_threshold', (m) => m.createChangeThresholdProposal(2, { nonce: 1 })],
      ['update_procedure_threshold', (m) => m.createUpdateProcedureThresholdProposal('send_asset', 2, { nonce: 1 })],
      ['p2id', (m) => m.createP2idProposal('0xrecipient', '0xfaucet', 100n, { nonce: 1 })],
      ['custom', (m) => m.createCustomProposal(new Uint8Array([1]), 'b2agg', { nonce: 1 })],
    ];

    it.each(creators)('%s names the account it was built on as its base (#517)', async (_type, create) => {
      echoProposalPushes();
      const multisig = createTestMultisig(config);
      const builtOn = (await multisig.getStoreAccount()).to_commitment().toHex();
      await create(multisig);

      const [pushed] = pushesTo('/delta/proposal');
      expect(pushed.delta_payload.base_commitment).toBe(builtOn.toLowerCase());
    });

    it.each(creators)('%s writes bound_block_num and no chain_anchor', async (_type, create) => {
      echoProposalPushes();
      await create(createTestMultisig(config));

      const [pushed] = pushesTo('/delta/proposal');
      expect(pushed.delta_payload.metadata.bound_block_num).toBe(MOCK_BOUND_BLOCK_NUM);
      expect(pushed.delta_payload.metadata).not.toHaveProperty('chain_anchor');
    });

    it('records the block the derived summary binds, not the one the request names', async () => {
      echoProposalPushes();
      const derived = {
        toCommitment: () => ({ toHex: () => '0x' + 'c'.repeat(64) }),
        serialize: () => new Uint8Array([1, 2, 3]),
      };
      vi.mocked(executeForSummaryAtTip).mockResolvedValueOnce(derived as never);
      vi.mocked(requestBoundBlockNum).mockReturnValue(5000);
      vi.mocked(summaryBoundBlockNum).mockReturnValue(5001);
      vi.mocked(summaryApprovalExpirationBlockNum).mockReturnValue(undefined);

      await createTestMultisig(config).createAddSignerProposal('0x' + 'e'.repeat(64), { nonce: 1 });

      const [pushed] = pushesTo('/delta/proposal');
      expect(pushed.delta_payload.metadata.bound_block_num).toBe(5001);
      expect(summaryBoundBlockNum).toHaveBeenCalledWith(derived);
    });
  });

  /** Issue #538: which block a rebuild binds, and when a proposal names none. */
  describe('the block a proposal binds', () => {
    const LEGACY_ANCHOR_B64 = MOCK_CHAIN_ANCHOR_B64;
    const config = {
      threshold: 1,
      signerCommitments: ['0x' + 'a'.repeat(64), '0x' + 'b'.repeat(64)],
      guardianCommitment: '0x' + 'c'.repeat(64),
    };
    const addSigner = {
      proposal_type: 'add_signer',
      target_threshold: 1,
      signer_commitments: ['0x' + 'a'.repeat(64)],
    };

    function servePending(metadata: Record<string, unknown>): void {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          proposals: [
            {
              account_id: '0x' + 'a'.repeat(30),
              nonce: 1,
              prev_commitment: '0x' + 'b'.repeat(64),
              delta_payload: {
                tx_summary: { data: 'AQID' },
                signatures: [],
                metadata: { salt: MOCK_SALT_HEX, description: '', ...metadata },
              },
              status: {
                status: 'pending',
                timestamp: '2024-01-01T00:00:00Z',
                proposer_id: '0x' + 'c'.repeat(64),
                cosigner_sigs: [],
              },
            },
          ],
        }),
      });
    }

    it("rebuilds at the summary's block a proposal a 0.18.0 client made, which carries only a chain anchor", async () => {
      servePending({ ...addSigner, chain_anchor: LEGACY_ANCHOR_B64 });
      vi.mocked(buildUpdateSignersTransactionRequest).mockClear();

      const [listed] = await createTestMultisig(config).syncProposals();

      expect(listed.verification).toEqual({ status: 'verified' });
      expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][3]).toMatchObject({
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
      });
    });

    it('accepts block 0 as a bound block', async () => {
      vi.mocked(summaryBoundBlockNum).mockReturnValue(0);
      servePending({ ...addSigner, bound_block_num: 0 });
      vi.mocked(buildUpdateSignersTransactionRequest).mockClear();

      const [listed] = await createTestMultisig(config).syncProposals();

      expect(listed.verification).toEqual({ status: 'verified' });
      expect(vi.mocked(buildUpdateSignersTransactionRequest).mock.calls[0][3]).toMatchObject({ boundBlockNum: 0 });
    });

    it.each(['42', -1, 1.5, 4294967296])('refuses a malformed boundBlockNum %s', async (value) => {
      servePending({ ...addSigner, bound_block_num: value });

      const [listed] = await createTestMultisig(config).syncProposals();

      expect(listed.verification).toMatchObject({
        status: 'failed',
        retryable: false,
        message: expect.stringContaining(`malformed boundBlockNum '${String(value)}'`),
      });
    });

    const switchGuardian = {
      proposal_type: 'switch_guardian',
      new_guardian_pubkey: '0x' + 'e'.repeat(64),
      new_guardian_endpoint: 'https://new.guardian.test',
    };
    const PROPOSAL_ID = '0x' + 'c'.repeat(64);
    const mismatchMessage = () =>
      new BoundBlockMismatchError({
        proposalId: PROPOSAL_ID,
        declaredBoundBlockNum: MOCK_BOUND_BLOCK_NUM + 1,
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
      }).message;

    it('verifies a switch_guardian proposal that names no bound block from its summary', async () => {
      servePending(switchGuardian);

      const [listed] = await createTestMultisig(config).syncProposals();

      expect(listed.verification).toEqual({ status: 'verified' });
      expect(summaryBoundBlockNum).toHaveBeenCalled();
    });

    it("lists a switch_guardian proposal whose bound block is not its summary's as failed", async () => {
      servePending({ ...switchGuardian, bound_block_num: MOCK_BOUND_BLOCK_NUM + 1 });

      const [listed] = await createTestMultisig(config).syncProposals();

      expect(listed.verification.status).toBe('failed');
      expect(listed.verification).toEqual({
        status: 'failed',
        retryable: false,
        message: mismatchMessage(),
      });
    });

    it("refuses to sign a switch_guardian proposal whose bound block is not its summary's", async () => {
      servePending({ ...switchGuardian, bound_block_num: MOCK_BOUND_BLOCK_NUM + 1 });

      const outcome = await createTestMultisig(config)
        .signProposal(PROPOSAL_ID)
        .catch((error: unknown) => error);

      expect(mockSigner.signCommitment).not.toHaveBeenCalled();
      expect(pushesTo('/delta/proposal')).toEqual([]);
      expect(outcome).toBeInstanceOf(BoundBlockMismatchError);
      expect(outcome).toMatchObject({
        code: 'bound_block_mismatch',
        proposalId: PROPOSAL_ID,
        declaredBoundBlockNum: MOCK_BOUND_BLOCK_NUM + 1,
        boundBlockNum: MOCK_BOUND_BLOCK_NUM,
      });
    });

    it("lists a custom proposal whose bound block is not its summary's as failed", async () => {
      servePending({ proposal_type: 'b2agg', bound_block_num: MOCK_BOUND_BLOCK_NUM + 1 });

      const [listed] = await createTestMultisig(config).syncProposals();

      expect(listed.metadata.proposalType).toBe('custom');
      expect(listed.verification.status).toBe('failed');
      expect(listed.verification).toEqual({
        status: 'failed',
        retryable: false,
        message: mismatchMessage(),
      });
    });

    it("refuses to import a custom proposal whose bound block is not its summary's", async () => {
      const multisig = createTestMultisig(config);

      await expect(
        multisig.importProposal(
          JSON.stringify({
            accountId: multisig.accountId,
            nonce: 1,
            commitment: PROPOSAL_ID,
            txSummaryBase64: 'AQID',
            signatures: [],
            metadata: {
              proposalType: 'custom',
              rawProposalType: 'b2agg',
              boundBlockNum: MOCK_BOUND_BLOCK_NUM + 1,
              description: '',
            },
          }),
        ),
      ).rejects.toBeInstanceOf(BoundBlockMismatchError);
    });

    it("refuses custom execution advice for a proposal whose bound block is not its summary's", async () => {
      const multisig = createTestMultisig(config);
      const ready = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: LOCAL_ACCOUNT_COMMITMENT,
        delta_payload: {
          tx_summary: { data: 'AQID' },
          signatures: [],
          metadata: {
            proposal_type: 'b2agg',
            bound_block_num: MOCK_BOUND_BLOCK_NUM + 1,
            salt: MOCK_SALT_HEX,
            description: '',
          },
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'a'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'e'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ready });
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: ready.account_id,
          nonce: 1,
          ack_sig: '0x' + 'f'.repeat(128),
          ack_scheme: 'falcon',
        }),
      });

      await expect(
        multisig.prepareCustomExecution(PROPOSAL_ID, new Uint8Array([9, 8, 7])),
      ).rejects.toBeInstanceOf(BoundBlockMismatchError);
      expect(executionPushes()).toEqual([]);
    });
  });
});
