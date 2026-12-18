/**
 * Multisig class representing a created or loaded multisig account.
 *
 * This class wraps a Miden SDK Account and provides GUARDIAN integration
 * for proposal management.
 */

import { GuardianHttpClient, GuardianHttpError, type CheckProposalResult, type Policy, type ProposalExecution, type TransactionRequestEnvelope, type AbandonCandidateResponse, type AbandonStatus, type DeltaObject, type HistoryOptions, type HistoryPage, type ProposalSignature, type Signer, type AuthConfig, type StateObject } from '@openzeppelin/guardian-client';
import type {
  ConsumableNote,
  ExportedProposal,
  MultisigConfig,
  NoteAsset,
  Proposal,
  ProposalMetadata,
  ProposalSignatureEntry,
  ProposalType,
  SignatureScheme,
  SignerInput,
  SignerSpec,
} from './types.js';
import { BoundBlockMismatchError, ProposalSaltMalformedError } from './multisig/authArgErrors.js';
import {
  assertGuardianMayExecute,
  executionRefusal,
  ExecutionWait,
  refusingExecutionWith,
  refusingWith,
  startWaitRuntime,
  type ExecutionWaitOptions,
} from './multisig/guardianExecution.js';
import { GuardianExecutionInDoubtError, isConclusiveRefusal } from './multisig/executionDoubt.js';
import {
  PendingGuardianExecutions,
  UnkeptPendingTransactionError,
  type CanonicalHead,
  type ListedProposal,
} from './multisig/pendingExecution.js';
import type { ProcedureName } from './procedures.js';
import type { MidenClient, OutputNoteRecord } from '@miden-sdk/miden-sdk';
import {
  Account,
  AccountId,
  AdviceMap,
  Endpoint,
  type Felt,
  FeltArray,
  InputNote,
  Note,
  NoteDetails,
  NoteExportFormat,
  NoteFile,
  NoteType,
  RpcClient,
  Signature,
  TransactionRequest,
  TransactionSummary,
  Word,
} from '@miden-sdk/miden-sdk';
import {
  executeForSummaryAtTip,
  isStaleChainError,
  prepareTipExecution,
  syncToBoundBlock,
  summaryApprovalExpirationBlockNum,
  summaryBoundBlockNum,
  summarySalt,
  buildUpdateSignersTransactionRequest,
  buildUpdateProcedureThresholdTransactionRequest,
  buildUpdateGuardianTransactionRequest,
  buildConsumeNotesTransactionRequest,
  buildP2idNoteFromMetadata,
  buildP2idTransactionRequest,
  parseP2idNoteType,
  p2idNoteTypeToMetadata,
  type P2ideHeightOptions,
} from './transaction.js';
import {
  buildConsumeNotesTransactionRequestFromNotes,
  buildPinnedConsumeNotesTransactionRequest,
} from './transaction/consumeNotes.js';
import {
  approvalExpirationDeltaFor,
  attachmentFor,
  transactionExpirationDeltaFor,
  type ProposalExecutionMode,
} from './transaction/expiration.js';
import type { MultisigRequestOptions } from './transaction/options.js';
import { validateMultisigConfig } from './account/builder.js';
import {
  DEFAULT_SIGNATURE_SCHEME,
  GuardianMixedSchemesUnsupportedError,
  guardianAuthConfig,
  KeySchemeMismatchError,
  resolveSignerSpecs,
  resolveTargetSigners,
  storedSchemeOf,
  targetSignerSchemes,
} from './account/signers.js';
import { ensureNotesAuthenticated } from './transaction/noteAuthentication.js';
import {
  CONSUME_NOTES_METADATA_VERSION_V2,
  MAX_CONSUME_NOTES_METADATA_BYTES,
  type ConsumeNotesProposalMetadata,
  type UpdateSignersProposalMetadata,
} from './types/proposal.js';
import { LEGACY_CONSUME_NOTES_ENABLED } from './multisig/config.js';
import {
  ConsumeNotesMetadataOversizeError,
  LegacyConsumeNotesNoteMissingError,
  NoteBindingMismatchError,
  UnsupportedMetadataVersionError,
} from './multisig/consumeNotesErrors.js';
import { noteFromBase64, noteToBase64 } from './utils/encoding.js';
import {
  base64ToUint8Array,
  uint8ArrayToBase64,
  normalizeHexWord,
} from './utils/encoding.js';
import {
  assertEcdsaSignatureRecoverable,
  buildEip712SignatureAdviceEntry,
  buildSignatureAdviceEntry,
  normalizeSignerCommitment,
  signatureHexToBytes,
  tryComputeEcdsaCommitmentHex,
} from './utils/signature.js';
import { computeCommitmentFromTxSummary, accountIdToHex } from './multisig/helpers.js';
import { buildGuardianSignatureFromSigner } from './multisig/signing.js';
import { AccountInspector, assertCompleteDetectedConfig } from './inspector.js';
import { ProposalFactory } from './proposal/factory.js';
import { ProposalMetadataCodec } from './proposal/metadata.js';
import { ProposalSignatures } from './proposal/signatures.js';
import {
  importNotesFromProposals as importNotesFromProposalsStandalone,
  throwIfCancelled,
  type NoteImportOutcome,
} from './recovery/proposalNoteImport.js';
import {
  backfillPublicNotesByTag as backfillPublicNotesByTagStandalone,
  type PublicBackfillReport,
} from './recovery/publicNoteBackfill.js';
import { drainPrivateNoteBacklog } from './recovery/transportDrain.js';
import {
  GUARDIAN_SWITCH_RECOVERY_OPTIONS,
  runNoteRecovery,
  type NoteRecoveryReport,
  type NoteRecoverySteps,
  type RecoverNotesOptions,
} from './recovery/recoverNotes.js';
import { requireMidenRpcEndpoint } from './config.js';
import {
  resolveProverConfig,
  type ResolvedProverConfig,
} from './prover/config.js';
import { ProverWorkflow } from './prover/workflow.js';
import {
  resolveRpcConfig,
  type ResolvedRpcConfig,
} from './rpc/config.js';
import { isTransientRpcError } from './rpc/errors.js';
import { retryRpcRead } from './rpc/retry.js';
import { productionRetryRuntime, retryDelay } from './retry/runtime.js';
import { isSafeToAdoptGuardianState, readOnChainCommitment } from './state/adopt.js';

/**
 * Result of fetching account state from GUARDIAN.
 */
export interface AccountState {
  /** Account ID */
  accountId: string;
  /** Current commitment */
  commitment: string;
  /** Raw state data (base64-encoded serialized account) */
  stateDataBase64: string;
  createdAt: string;
  updatedAt: string;
}

/**
 * Outcome of {@link Multisig.syncState}.
 *
 * `'guardian'`: GUARDIAN's canonical nonce was above the local nonce (or the
 * local store had no account, or the same nonce carried a different
 * commitment), so the state was fetched and reconciled; `state` is what
 * GUARDIAN served. `'local'`: GUARDIAN's canonical nonce was below the local
 * nonce, or equal to it at the same commitment, so the state fetch was
 * skipped and the local account stands.
 */
export type SyncStateResult =
  | { source: 'guardian'; state: AccountState }
  | { source: 'local'; localNonce: bigint; guardianNonce: bigint };

export interface AccountStateVerificationResult {
  accountId: string;
  localCommitment: string;
  onChainCommitment: string;
}

/**
 * Options shared by the `create*Proposal` family (issue #387). Every optional
 * knob lives in a single trailing options bag, so call sites never need
 * positional `undefined` holes to reach a later option.
 */
/**
 * A transaction to check against GUARDIAN's policy modules before proposing it, one variant per
 * typed `create*Proposal` method with that method's arguments. `switch_guardian` is not listed:
 * leaving a GUARDIAN is never gated by its modules.
 */
export type CheckableTransaction =
  | { type: 'p2id'; recipientId: string; faucetId: string; amount: bigint; options?: CreateP2idProposalOptions }
  | { type: 'addSigner'; newSigner: SignerInput; options?: CreateSignerProposalOptions }
  | { type: 'removeSigner'; signer: string; options?: CreateSignerProposalOptions }
  | { type: 'changeThreshold'; newThreshold: number; options?: CreateProposalOptions }
  | {
      type: 'updateProcedureThreshold';
      procedure: ProcedureName;
      threshold: number;
      options?: CreateProposalOptions;
    }
  | { type: 'consumeNotes'; noteIds: string[]; options?: CreateProposalOptions }
  | {
      type: 'custom';
      transactionRequestBytes: Uint8Array;
      proposalType: string;
      options?: CreateProposalOptions;
    };

/**
 * A proposal built for the account and not yet sent: what GUARDIAN would store. A check and a
 * push send the same draft, so a check answers for exactly the proposal a push would create.
 */
interface ProposalDraft {
  nonce: number;
  /** The commitment of the account state the summary was built on, for a summary this client
   * built (issue #517); GUARDIAN checks it is the queue tail. Absent for a caller-supplied one. */
  baseCommitment?: string;
  txSummaryBase64: string;
  metadata: ProposalMetadata;
  transactionRequest: TransactionRequestEnvelope | undefined;
}

/**
 * The payload GUARDIAN receives for `draft`, with the proposer's approval when it signs on
 * create. A check sends none.
 */
function deltaPayloadOf(
  draft: ProposalDraft,
  signatures: { signerId: string; signature: ProposalSignature }[] = [],
) {
  return {
    txSummary: { data: draft.txSummaryBase64 },
    signatures,
    metadata: ProposalMetadataCodec.toGuardian(draft.metadata),
    ...(draft.transactionRequest ? { transactionRequest: draft.transactionRequest } : {}),
    ...(draft.baseCommitment !== undefined ? { baseCommitment: draft.baseCommitment } : {}),
  };
}

export interface CreateProposalOptions {
  /**
   * Proposal nonce: the account nonce the executed transaction will have.
   * Defaults to the store account's nonce plus one, as the Rust SDK labels
   * proposals. GUARDIAN keys the proposal and its delta by it, orders
   * history and the candidate queue by it, and records a proposal only at
   * the account's next nonce (server 0.19.0, issue #518; earlier servers
   * checked it only behind a queued candidate): a label at or below a queued
   * candidate's nonce is refused with `conflict_pending_delta` (wait for the
   * queue to drain), any other with `invalid_delta`. Pass it only to label
   * from another record of the account's nonce. Through 0.18.0 the default
   * was `Date.now()`.
   */
  nonce?: number;
  /**
   * Blocks after the block the proposal binds by which the transaction must be
   * included; past that the approvers' signatures no longer authorize it. The
   * summary binds it, so the executing party can neither shorten nor extend it.
   * Omitted, the approval never expires (the upstream default).
   */
  approvalExpirationDelta?: number;
  /**
   * Sign the proposal while creating it, as the Rust SDK always does: the
   * proposer's approval rides on the push, so no separate
   * {@link Multisig.signProposal} call (with its chain sync, re-execution and
   * GUARDIAN round trip) is needed. A 1-of-N account's proposal comes back
   * `ready`. Defaults to `false`: the proposal is created unsigned and the
   * proposer approves it later. `createSwitchGuardianProposalOffline` ignores
   * it, since an offline proposal is always signed by its proposer.
   */
  signOnCreate?: boolean;
}

/**
 * How {@link Multisig} pushes a new proposal: whether its summary was derived
 * here from the request built alongside its metadata or handed in by the
 * caller, and whether the proposer's approval rides on the push.
 */
interface ProposalCreation {
  summary: 'built_here' | 'caller_supplied';
  signOnCreate: boolean;
}

/** How a typed `create*Proposal` method pushes the draft it built. */
function builtHere(options: CreateProposalOptions | undefined): ProposalCreation {
  return { summary: 'built_here', signOnCreate: options?.signOnCreate === true };
}

/**
 * What a proposal is pushed under: its nonce label and, for a summary this
 * client built, the commitment of the account state it was built on (issue
 * #517), which GUARDIAN checks is the queue tail.
 */
interface ProposalLabel {
  nonce: number;
  baseCommitment?: string;
}

export interface CreateSignerProposalOptions extends CreateProposalOptions {
  /**
   * New signing threshold. Defaults to the current threshold on add, and to
   * `min(current threshold, remaining signer count)` on remove.
   */
  newThreshold?: number;
}

export interface CreateP2idProposalOptions extends CreateProposalOptions, P2ideHeightOptions {
  /** Visibility of the created note. Defaults to `NoteType.Public` (issue #322). */
  noteType?: NoteType;
}

/**
 * Represents a multisig account with GUARDIAN integration.
 */
const BUILTIN_PROPOSAL_TYPES = new Set<string>([
  'add_signer',
  'remove_signer',
  'change_threshold',
  'update_procedure_threshold',
  'switch_guardian',
  'consume_notes',
  'p2id',
  // Reserved: the SDK's internal bucket name for unmodeled types. A producer
  // must not use it as a custom label, or it would collide with the bucket.
  'custom',
]);

/**
 * Deserialize producer-supplied transaction request bytes, wrapping any failure
 * in a stable message that mirrors the Rust SDK's `deserialize_transaction_request`.
 */
function deserializeTransactionRequest(bytes: Uint8Array): TransactionRequest {
  try {
    return TransactionRequest.deserialize(bytes);
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    throw new Error(`failed to decode transaction request: ${detail}`);
  }
}

/**
 * Runtime guard for pre-#387 positional callers. Untyped JS passing the old
 * `nonce` number (or a legacy trailing argument) would otherwise bind it as
 * the options bag and silently fall back to every default — a public note
 * instead of a private one, or the current threshold instead of the
 * requested one — so it must fail loudly instead.
 */
function assertProposalOptionsBag(
  method: string,
  options: CreateProposalOptions,
  legacyArgs: readonly unknown[] = [],
): void {
  if (typeof options !== 'object' || options === null || legacyArgs.length > 0) {
    throw new Error(
      `${method}: positional optional parameters were replaced by a trailing options object (issue #387); pass { nonce, ... } instead`,
    );
  }
}

/**
 * What a rebuild of a proposal's request pins so the signed summary
 * reproduces: the salt, the block its summary binds, the approval
 * expiration the summary binds, as the delta the builders take, and the
 * transaction expiration it binds.
 */
interface ProposalRequestBinding {
  saltHex: string;
  boundBlockNum: number;
  approvalExpirationDelta: number | undefined;
  transactionExpirationDelta: number | undefined;
}

function proposalRequestBinding(
  summary: TransactionSummary,
  boundBlockNum: number,
  saltHex: string,
): ProposalRequestBinding {
  return {
    saltHex: normalizeHexWord(saltHex),
    boundBlockNum,
    approvalExpirationDelta: approvalExpirationDeltaOf(
      summaryApprovalExpirationBlockNum(summary),
      boundBlockNum,
    ),
    transactionExpirationDelta: summary.expirationDelta() || undefined,
  };
}

/**
 * The approval expiration delta a rebuild has to pass: the absolute expiration
 * block the summary binds, relative to the bound block. `undefined` for an
 * approval that never expires.
 */
function approvalExpirationDeltaOf(
  expirationBlockNum: number | undefined,
  boundBlockNum: number,
): number | undefined {
  if (expirationBlockNum === undefined) {
    return undefined;
  }
  const delta = expirationBlockNum - boundBlockNum;
  if (delta < 1) {
    throw new Error(
      `Invalid proposal: approval expires at block ${expirationBlockNum}, at or before the ` +
        `block ${boundBlockNum} its summary binds`,
    );
  }
  return delta;
}

/**
 * Refuses a relay whose response stores the relayed approval under another
 * signer. A server before 0.18.1 credits every approval to the request
 * signer, and other devices that load such an entry would execute with it.
 */
function assertApprovalCreditedToItsSigner(stored: DeltaObject, relayed: ProposalSignatureEntry): void {
  if (stored.status.status !== 'pending') {
    return;
  }
  const bare = (hex: string) => hex.replace(/^0x/i, '').toLowerCase();
  const signature = bare(relayed.signature.signature);
  const misattributed = stored.status.cosignerSigs.find(
    (sig) =>
      bare(sig.signature.signature) === signature &&
      normalizeHexWord(sig.signerId) !== normalizeHexWord(relayed.signerId),
  );
  if (misattributed) {
    throw new Error(
      `GUARDIAN stored the relayed approval of ${relayed.signerId} as ${misattributed.signerId}; ` +
        'it does not verify relayed approvals (a server before 0.18.1). Upgrade the server ' +
        'before executing this proposal',
    );
  }
}

function summarySaltHex(summary: TransactionSummary): string {
  const salt = summarySalt(summary);
  try {
    return normalizeHexWord(salt.toHex());
  } finally {
    salt.free?.();
  }
}

/**
 * Deadline for `Multisig.preservePreSwitchProposalNotes`: no client in the
 * stack applies request deadlines, and a half-dead old GUARDIAN must not
 * stall the switch. Mirror of the Rust SDK's `PRE_SWITCH_IMPORT_TIMEOUT`.
 */
const PRE_SWITCH_IMPORT_TIMEOUT_MS = 30_000;

/** Race sentinel for the pre-switch import timeout. */
const PRE_SWITCH_IMPORT_TIMED_OUT = Symbol('pre-switch proposal-note import timed out');

/**
 * How long the switch waits after the timeout for the cancelled flow's one
 * uninterruptible in-flight operation to settle, so it cannot overlap the
 * switch transaction on the shared client.
 */
const PRE_SWITCH_SETTLE_GRACE_MS = 5_000;

/** A `Word` is four field elements: 64 hex digits. Anything longer is not a salt. */
const MAX_SALT_HEX_DIGITS = 64;

/**
 * How long an executed switch waits for the GUARDIAN it leaves to log the
 * session out. Best effort: the switch never waits longer or fails on it.
 */
const LEAVE_GUARDIAN_TIMEOUT_MS = 5_000;

/** Block numbers are `u32` on chain. */
const MAX_BLOCK_NUM = 0xffff_ffff;

/**
 * Consecutive successful listings that must omit a guardian-known proposal
 * not yet listed (a fresh create during read-your-writes lag, or one
 * orphaned by a GUARDIAN repoint) before the sync prunes it.
 */
const UNREPORTED_LISTING_MISS_LIMIT = 2;

/**
 * Chain reads while waiting for a state to land. With `retryDelay`'s backoff
 * the last one runs about 45 seconds after the first, past the time a
 * transaction takes to land. Mirrors the Rust SDK's `LANDING_POLLS`.
 */
const LANDING_POLLS = 10;

/**
 * Refuses to execute a proposal GUARDIAN pinned to a state other than the one
 * this client holds; returns the local commitment it executes on. The
 * transaction executes on this client's own record of the account while the
 * execution push names the pinned base, so the two have to be the same state.
 * A proposal pinned to a state the account has since left was made for that
 * state, and its transaction would otherwise run again on the current one.
 * One pinned to a state this client does not hold (a server that queues
 * chained candidates pins a proposal to the newest queued candidate's
 * post-state) would be admitted behind that candidate while the transaction
 * itself lands on the older state, leaving GUARDIAN behind the chain.
 */
function assertExecutesOnPinnedBase(proposalId: string, localCommitment: string, pinnedBase: string): string {
  const pinned = normalizeHexWord(pinnedBase);
  if (localCommitment !== pinned) {
    throw new Error(
      `Proposal ${proposalId} was made for account state ${pinned}, but this client's account is at ${localCommitment}: ` +
        'sync the account (syncState) and retry, or create a new proposal if the account has moved past that state',
    );
  }
  return localCommitment;
}

/** Waits for an execution request under way and reports whether it settled. */
type RequestAwait = (request: Promise<unknown>) => Promise<boolean>;

const awaitWholeRequest: RequestAwait = async (request) => {
  await request.catch(() => undefined);
  return true;
};

/**
 * Whether `error` is a GUARDIAN up to 0.18.3 refusing the per-signer `Miden`
 * auth: its `/configure` body parser knows only the single-scheme variants and
 * answers with a plain-text deserialization error, not the error envelope.
 */
function isMidenAuthVariantRejection(error: unknown): boolean {
  return (
    error instanceof GuardianHttpError &&
    error.rawCode === null &&
    (error.status === 400 || error.status === 422) &&
    /unknown variant `Miden`/.test(error.body)
  );
}

export class Multisig {
  account: Account;
  threshold: number;
  signerCommitments: string[];
  /** The approvers with their registered schemes, index-aligned with `signerCommitments`. */
  signers: SignerSpec[];
  guardianCommitment: string;
  /** The scheme the account verifies the guardian's acknowledgements under. */
  guardianScheme: SignatureScheme;
  procedureThresholds: Map<ProcedureName, number>;
  guardianPublicKey?: string;

  private guardian: GuardianHttpClient;
  private readonly signer: Signer;
  private readonly midenClient: MidenClient;
  private readonly proverWorkflow: ProverWorkflow;
  private readonly pendingExecutions: PendingGuardianExecutions;
  private readonly executionRequests = new Map<string, Promise<ProposalExecution>>();
  private readonly rpcConfig: ResolvedRpcConfig;
  private readonly _accountId: string;
  private readonly midenRpcEndpoint: string;
  private proposals: Map<string, Proposal> = new Map();
  /** Ids GUARDIAN returned on the most recent sync; these prune immediately when dropped. */
  private lastReportedProposalIds: Set<string> = new Set();
  /**
   * Ids GUARDIAN is known to hold: acknowledged `createProposal` pushes,
   * acknowledged `signProposal` signatures, plus every listed id. Only these
   * are subject to miss-based pruning; offline creations and imports GUARDIAN
   * never received are exempt.
   */
  private guardianKnownProposalIds: Set<string> = new Set();
  /**
   * Consecutive successful listings that omitted a guardian-known proposal
   * not yet listed; at {@link UNREPORTED_LISTING_MISS_LIMIT} it is pruned.
   */
  private unreportedMissCounts: Map<string, number> = new Map();
  /** Bumped by {@link setGuardianClient}; a sync spanning a bump aborts unapplied. */
  private syncGeneration = 0;
  /** Pending sync shared by overlapping {@link syncProposals} callers. */
  private syncProposalsInFlight?: Promise<Proposal[]>;

  /** Whether proposals this client creates can be executed by Guardian. */
  readonly executionMode: ProposalExecutionMode;

  constructor(
    account: Account,
    config: MultisigConfig,
    guardian: GuardianHttpClient,
    signer: Signer,
    midenClient: MidenClient,
    accountId: string | undefined,
    midenRpcEndpoint: string,
    proverConfig?: ResolvedProverConfig,
    rpcConfig?: ResolvedRpcConfig,
    executionMode: ProposalExecutionMode = 'self_executed',
  ) {
    this.executionMode = executionMode;
    this.account = account;
    this.threshold = config.threshold;
    this.signers = resolveSignerSpecs(config);
    this.signerCommitments = this.signers.map((signer) => signer.commitment);
    this.guardianCommitment = config.guardianCommitment;
    // The account builder writes `signatureScheme` (default Falcon) into the
    // guardian slot, whatever schemes the approvers carry.
    this.guardianScheme = config.signatureScheme ?? DEFAULT_SIGNATURE_SCHEME;
    this.guardianPublicKey = config.guardianPublicKey;
    this.procedureThresholds = new Map(
      (config.procedureThresholds ?? []).map((pt) => [pt.procedure, pt.threshold])
    );
    this.guardian = guardian;
    this.signer = signer;
    this.midenClient = midenClient;
    this._accountId = accountId ?? (account ? accountIdToHex(account) : '');
    this.midenRpcEndpoint = requireMidenRpcEndpoint(midenRpcEndpoint);
    this.proverWorkflow = new ProverWorkflow(
      this.midenClient,
      proverConfig ?? resolveProverConfig(undefined, midenClient.defaultProver),
    );
    this.pendingExecutions = new PendingGuardianExecutions(this.midenClient, this._accountId);
    this.rpcConfig = rpcConfig ?? resolveRpcConfig(undefined);
  }

  private getMidenRpcEndpoint(): string {
    return this.midenRpcEndpoint;
  }

  private proposalFactory(signerCommitments: string[] = this.signerCommitments): ProposalFactory {
    return new ProposalFactory({
      accountId: this._accountId,
      signerCommitments,
      resolveRequiredSignatures: (proposalType) => this.getEffectiveThreshold(proposalType),
    });
  }

  private async verifyGuardianEndpointCommitment(endpoint: string | undefined, expectedCommitment: string): Promise<void> {
    if (!endpoint) {
      throw new Error('Switch GUARDIAN proposal missing newGuardianEndpoint');
    }

    // A rotation keeps the account's GUARDIAN scheme, so the new endpoint's key
    // of that scheme is the one the account will verify acknowledgements with.
    const endpointClient = new GuardianHttpClient(endpoint);
    const fetchedPubkey = await endpointClient.getPubkey(this.guardianScheme);
    const endpointCommitment = normalizeHexWord(fetchedPubkey.commitment);
    const normalizedExpected = normalizeHexWord(expectedCommitment);

    if (endpointCommitment !== normalizedExpected) {
      throw new Error(
        `Refusing to use GUARDIAN endpoint ${endpoint}: endpoint pubkey commitment ${endpointCommitment} does not match expected ${normalizedExpected}`
      );
    }
  }

  /** The account ID as a string */
  get accountId(): string {
    return this._accountId;
  }

  /** The signer's commitment */
  get signerCommitment(): string {
    return this.signer.commitment;
  }

  /**
   * Resolve the account from the Miden client's store, falling back to the
   * `account` snapshot when the store has no record.
   *
   * Transaction execution reads the store, and other flows (e.g. consume-notes
   * finalize) update it without refreshing the snapshot, so vault lookups must
   * source from the store to see the same state execution will.
   */
  async getStoreAccount(): Promise<Account> {
    return (await this.readStoreAccount()) ?? this.account;
  }

  private readStoreAccount(): Promise<Account | null> {
    return retryRpcRead(() => this.midenClient.accounts.get(this._accountId), this.rpcConfig);
  }

  /**
   * The nonce a proposal is labelled with: `options.nonce`, or the store
   * account's nonce plus one, the nonce the executed transaction will
   * have. That is what the Rust SDK labels with, what the stale-proposal
   * filters compare with the account nonce, and what GUARDIAN's candidate
   * queue requires of a proposal built on its tail (issue #17). Through
   * 0.18.0 the default was `Date.now()`, a key no admission rule
   * could relate to the account's state. The label is read after any sync
   * the method performs (note authentication, the offline switch's node
   * sync), on the account the summary is then built from; a caller that
   * has just read that account passes it to save the store read.
   */
  private async resolveProposalNonce(
    method: string,
    options: CreateProposalOptions,
    legacyArgs: readonly unknown[] = [],
    account?: Account | null,
  ): Promise<number> {
    assertProposalOptionsBag(method, options, legacyArgs);
    if (options.nonce !== undefined && options.nonce !== null) {
      return options.nonce;
    }
    const labelled = account ?? (await this.getStoreAccount());
    const next = labelled.nonce().asInt() + 1n;
    if (next > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new Error(
        `${method}: the account nonce ${next - 1n} is too large to label a proposal with as a number; pass options.nonce`,
      );
    }
    return Number(next);
  }

  /**
   * The label a proposal built here is pushed under: the nonce
   * {@link resolveProposalNonce} resolves, and the commitment of the store
   * account it reads (issue #517). Both come from one read, so the base
   * GUARDIAN checks is the state the label was derived from. The summary is
   * then executed on the same store account: a new proposal binds the
   * store's own sync height, so building it syncs nothing. An app syncing the
   * store concurrently can still move it in between; GUARDIAN then refuses a
   * base it has moved past, and a proposal on one it has not cannot execute.
   */
  private async resolveProposalLabel(
    method: string,
    options: CreateProposalOptions,
    legacyArgs: readonly unknown[] = [],
  ): Promise<ProposalLabel> {
    const account = await this.getStoreAccount();
    return {
      nonce: await this.resolveProposalNonce(method, options, legacyArgs, account),
      baseCommitment: normalizeHexWord(account.to_commitment().toHex()),
    };
  }

  /**
   * Read the current ordered signer public-key commitments from account
   * storage (store-backed state, falling back to the snapshot).
   *
   * Commitments are ordered by signer index as currently stored; indices
   * re-pack when signers are removed, so index 0 is the creation-time first
   * key only until the first membership change. Unlike the
   * `signerCommitments` field, which reflects the config detected at
   * construction / last sync, this reads the account state directly.
   * See `AccountInspector.getSignerPublicKeyCommitments` (issue #306).
   */
  async getSignerPublicKeyCommitments(): Promise<string[]> {
    const account = await this.getStoreAccount();
    return AccountInspector.getSignerPublicKeyCommitments(account);
  }

  /**
   * Read the current guardian public-key commitment from account storage.
   * The guarded-multisig always includes a guardian, so this throws (rather
   * than returning null) when the entry is missing.
   */
  async getGuardianPublicKeyCommitment(): Promise<string> {
    const account = await this.getStoreAccount();
    return AccountInspector.getGuardianPublicKeyCommitment(account);
  }

  /**
   * Maps a proposal type to the procedure that determines its threshold.
   */
  private getProposalProcedure(proposalType: ProposalType): ProcedureName | null {
    switch (proposalType) {
      case 'p2id':
        return 'send_asset';
      case 'consume_notes':
        return 'receive_asset';
      case 'add_signer':
      case 'remove_signer':
      case 'change_threshold':
        return 'update_signers';
      case 'update_procedure_threshold':
        return 'update_procedure_threshold';
      case 'switch_guardian':
        return 'update_guardian';
      default:
        return null;
    }
  }

  /**
   * Get the effective threshold for a given proposal type.
   * Returns the procedure-specific threshold if configured, otherwise the default threshold.
   * A P2ID transfer calls both `send_asset` and `create_note`, and the chain requires the
   * higher of their thresholds.
   *
   * @param proposalType - The type of proposal
   * @returns The threshold that applies to this proposal type
   */
  getEffectiveThreshold(proposalType: ProposalType): number {
    if (proposalType === 'p2id') {
      return Math.max(
        this.getProcedureThreshold('send_asset'),
        this.getProcedureThreshold('create_note'),
      );
    }

    const procedure = this.getProposalProcedure(proposalType);
    if (!procedure) {
      return this.threshold;
    }

    return this.getProcedureThreshold(procedure);
  }

  private getProcedureThreshold(procedure: ProcedureName): number {
    return this.procedureThresholds.get(procedure) ?? this.threshold;
  }

  /**
   * Per-procedure threshold overrides whose effective signing ratio is diluted
   * by growing the signer set to `newNumSigners`.
   *
   * Overrides are absolute signature counts, not ratios, and the on-chain
   * `update_signers_and_threshold` procedure does not re-scale them: growing
   * the approver set silently lowers every override's effective signing ratio
   * (a 2-of-2 override becomes 2-of-n). Callers creating a proposal that grows
   * the signer set should surface these overrides and suggest raising them via
   * an update-procedure-threshold proposal alongside the growth.
   *
   * @param newNumSigners - Signer-set size the proposal produces
   * @returns The configured overrides, or an empty list when the set does not grow
   */
  overridesDilutedBySignerGrowth(
    newNumSigners: number,
  ): Array<{ procedure: ProcedureName; threshold: number }> {
    if (newNumSigners <= this.signerCommitments.length) {
      return [];
    }
    return Array.from(this.procedureThresholds.entries()).map(([procedure, threshold]) => ({
      procedure,
      threshold,
    }));
  }

  /**
   * The request options every `create*Proposal` hands its builder: the account,
   * the caller's approval expiration, and the signer's scheme.
   */
  private proposalRequestOptions(options: {
    approvalExpirationDelta?: number;
  }): Pick<
    MultisigRequestOptions,
    'accountId' | 'approvalExpirationDelta' | 'signatureScheme' | 'transactionExpirationDelta'
  > {
    return {
      accountId: this._accountId,
      signatureScheme: this.signer.scheme,
      ...this.proposalBounds(this.executionMode, options.approvalExpirationDelta),
    };
  }

  /** The two expiration bounds a new proposal applies under `mode`. */
  private proposalBounds(
    mode: ProposalExecutionMode,
    approvalExpirationDelta: number | undefined,
  ): Pick<MultisigRequestOptions, 'approvalExpirationDelta' | 'transactionExpirationDelta'> {
    return {
      approvalExpirationDelta: approvalExpirationDeltaFor(mode, approvalExpirationDelta),
      transactionExpirationDelta: transactionExpirationDeltaFor(mode),
    };
  }

  /**
   * Derives a new proposal's summary at the chain tip, with the block it binds
   * for the proposal's `boundBlockNum`.
   */
  private async deriveProposalSummary(
    request: TransactionRequest,
  ): Promise<{ summaryBase64: string; boundBlockNum: number }> {
    const summary = await executeForSummaryAtTip(this.midenClient, this._accountId, request);
    return {
      summaryBase64: uint8ArrayToBase64(summary.serialize()),
      boundBlockNum: summaryBoundBlockNum(summary),
    };
  }

  /**
   * Refuses to propose or sign when the account stores this signer's key
   * under another scheme than the key's own: its approval could not verify on
   * chain, and GUARDIAN refuses it. A signer that is not an approver is left
   * to the checks that refuse it. The Rust SDK's `ensure_key_scheme_matches`
   * (#549) does the same.
   */
  private assertKeySchemeMatches(): void {
    const stored = storedSchemeOf(this.signers, this.signer.commitment);
    if (stored && stored !== this.signer.scheme) {
      throw new KeySchemeMismatchError(this.signer.commitment, this.signer.scheme, stored);
    }
  }

  /**
   * The approver a signer being added becomes: a bare commitment takes this
   * signer's scheme, a {@link SignerSpec} keeps its own.
   */
  private newSignerSpec(newSigner: SignerInput): SignerSpec {
    const [spec] = resolveSignerSpecs({
      signerCommitments: [newSigner],
      signatureScheme: this.signer.scheme,
    });
    return spec;
  }

  /**
   * The update-signers metadata for `targets`: their commitments, and their
   * schemes unless every cosigner reads them back without (see
   * {@link targetSignerSchemes}).
   */
  private targetSignersMetadata(
    targets: readonly SignerSpec[],
  ): Pick<UpdateSignersProposalMetadata, 'targetSignerCommitments' | 'targetSignerSchemes'> {
    const schemes = targetSignerSchemes(targets, this.signer.scheme, this.signers);
    return {
      targetSignerCommitments: targets.map((target) => target.commitment),
      ...(schemes ? { targetSignerSchemes: schemes } : {}),
    };
  }

  private warnOnOverrideDilution(newNumSigners: number): void {
    const current = this.signerCommitments.length;
    for (const { procedure, threshold } of this.overridesDilutedBySignerGrowth(newNumSigners)) {
      console.warn(
        `growing the signer set dilutes the ${procedure} threshold override ` +
          `(${threshold}-of-${current} becomes ${threshold}-of-${newNumSigners}); consider raising it ` +
          `via an update-procedure-threshold proposal alongside the signer update`,
      );
    }
  }

  /**
   * Update the GUARDIAN client used by this Multisig instance.
   *
   * When repointing to a different GUARDIAN provider after a switch, call
   * {@link preservePreSwitchProposalNotes} first: pending proposals do not
   * survive a switch, and the notes embedded in them can only be imported
   * while the old GUARDIAN is still the current client.
   *
   * Repointing abandons a {@link syncProposals} still in flight: it rejects
   * without applying its listing, though its request to the old GUARDIAN is
   * not cancelled, so callers already awaiting it see the rejection only
   * once that response settles. The reported-id and miss-count bookkeeping
   * is reset; the set of ids GUARDIAN is known to hold is kept on purpose,
   * so proposals orphaned by the repoint expire through the two-miss rule
   * instead of lingering.
   *
   * @param guardianClient - The new GUARDIAN HTTP client
   */
  /**
   * Logs the session this GUARDIAN client uses out on the GUARDIAN the account
   * is leaving, so the delegated key stops working there. Best effort and
   * bounded by {@link LEAVE_GUARDIAN_TIMEOUT_MS}: it never throws, so an
   * unreachable old GUARDIAN cannot hold up or fail a switch.
   */
  private async leaveGuardianSession(): Promise<void> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timedOut = new Promise<void>((resolve) => {
      timer = setTimeout(resolve, LEAVE_GUARDIAN_TIMEOUT_MS);
    });
    try {
      await Promise.race([this.guardian.revokeSession().then(() => undefined), timedOut]);
    } catch (error) {
      console.warn('Logging the session out on the pre-switch GUARDIAN failed', error);
    } finally {
      clearTimeout(timer);
    }
  }

  setGuardianClient(guardianClient: GuardianHttpClient): void {
    this.guardian = guardianClient;
    this.guardian.setSigner(this.signer);
    this.syncGeneration += 1;
    this.syncProposalsInFlight = undefined;
    this.lastReportedProposalIds = new Set();
    this.unreportedMissCounts = new Map();
  }

  /**
   * Fetch the current account state from GUARDIAN.
   *
   * @returns The account state including commitment and serialized data
   */
  async fetchState(): Promise<AccountState> {
    const state: StateObject = await this.guardian.getState(this._accountId);

    return {
      accountId: state.accountId,
      commitment: state.commitment,
      stateDataBase64: state.stateJson.data,
      createdAt: state.createdAt,
      updatedAt: state.updatedAt,
    };
  }

  /**
   * Sync account state from GUARDIAN into the local Miden client store.
   *
   * Starts with the canonical-nonce pre-check (OpenZeppelin/guardian#191):
   * GUARDIAN reports the nonce and commitment of its canonical state, and
   * when that nonce is not above the local account's — at a matching
   * commitment when equal — nothing newer exists to pull, so the state
   * fetch is skipped and the local account stands (`source: 'local'`).
   *
   * Otherwise the state is fetched (`source: 'guardian'`). If the GUARDIAN
   * commitment differs from the local commitment (or the account is missing
   * locally) and the GUARDIAN state is safe to import, the local store is
   * overwritten with the GUARDIAN state. When the GUARDIAN is merely *behind*
   * local — e.g. the pushed execution delta has not been canonicalized yet
   * (see OpenZeppelin/guardian#316) — the local state is already ahead and
   * on-chain-verifiable, so it is kept as authoritative. Either way, config is
   * refreshed from the resulting account so callers reading `Multisig.account`
   * (e.g. the UI) observe the current state instead of a stale snapshot.
   */
  async syncState(): Promise<SyncStateResult> {
    let localAccount = await this.readStoreAccount();

    if (localAccount) {
      const head = await this.guardian.getCanonicalNonce(this._accountId);
      const localNonce = localAccount.nonce().asInt();
      const guardianNonce = BigInt(head.nonce);
      if (this.guardianIsNotAhead(localAccount, localNonce, head.commitment, guardianNonce)) {
        this.refreshConfigFromAccount(localAccount);
        return { source: 'local', localNonce, guardianNonce };
      }
      localAccount = await this.settleSupersededTransaction({ nonce: guardianNonce, commitment: head.commitment });
    }

    const state = await this.fetchState();
    let accountForConfigRefresh: Account | null = localAccount;

    const guardianCommitment = normalizeHexWord(state.commitment);
    const localCommitment = localAccount
      ? normalizeHexWord(localAccount.to_commitment().toHex())
      : null;

    if (!localAccount || localCommitment !== guardianCommitment) {
      const accountBytes = base64ToUint8Array(state.stateDataBase64);
      const incomingAccount = Account.deserialize(accountBytes);
      if (await this.isSafeToOverwriteLocalState(incomingAccount, localAccount ?? undefined)) {
        await this.midenClient.accounts.insert({ account: incomingAccount, overwrite: true });
        accountForConfigRefresh = incomingAccount;
      }
    }

    this.refreshConfigFromAccount(accountForConfigRefresh);

    return { source: 'guardian', state };
  }

  /**
   * {@link PendingGuardianExecutions.settleSuperseded} on the store's account, queued with the
   * other pending-transaction changes, and returns the account it leaves.
   */
  private async settleSupersededTransaction(head: CanonicalHead): Promise<Account | null> {
    return this.queuePendingChange(async () => {
      const localAccount = await this.readStoreAccount();
      if (localAccount !== null && (await this.settleSupersededAgainstChain(localAccount, head))) {
        return this.readStoreAccount();
      }
      return localAccount;
    });
  }

  /**
   * {@link PendingGuardianExecutions.settleSuperseded} against this client's chain reads. A failure
   * to read the chain or to roll back is logged and the local state kept.
   */
  private async settleSupersededAgainstChain(localAccount: Account, head: CanonicalHead): Promise<boolean> {
    try {
      return await this.pendingExecutions.settleSuperseded(localAccount, head, {
        readCommitment: () => this.getOnChainCommitment(AccountId.fromHex(this._accountId)),
        sync: () => this.syncChain(),
      });
    } catch (error) {
      console.warn('Settling a superseded pending transaction failed; keeping the local state', error);
      return false;
    }
  }

  /**
   * The pre-check decision: GUARDIAN has nothing newer when its canonical
   * nonce is below the local nonce, or equal to it at the same commitment.
   * An equal nonce with a different commitment is divergence, which the
   * full fetch reports (see `isSafeToOverwriteLocalState`).
   */
  private guardianIsNotAhead(
    localAccount: Account,
    localNonce: bigint,
    guardianCommitment: string,
    guardianNonce: bigint,
  ): boolean {
    if (guardianNonce < localNonce) {
      return true;
    }
    if (guardianNonce > localNonce) {
      return false;
    }
    return (
      normalizeHexWord(guardianCommitment) ===
      normalizeHexWord(localAccount.to_commitment().toHex())
    );
  }

  async verifyStateCommitment(): Promise<AccountStateVerificationResult> {
    const accountId = AccountId.fromHex(this._accountId);
    const localAccount = await this.readStoreAccount();

    if (!localAccount) {
      throw new Error(
        `Local account state not found for account ${this._accountId}. Sync the account before verifying.`
      );
    }

    const localCommitment = normalizeHexWord(localAccount.to_commitment().toHex());
    const onChainCommitment = await this.getOnChainCommitment(accountId);

    if (!onChainCommitment) {
      throw new Error(`On-chain account details not found for account ${this._accountId}`);
    }

    if (localCommitment !== onChainCommitment) {
      throw new Error(
        `Local account commitment does not match on-chain commitment for account ${this._accountId}`
      );
    }

    return {
      accountId: this._accountId,
      localCommitment,
      onChainCommitment,
    };
  }

  /**
   * Decide whether GUARDIAN-provided state may overwrite the local store.
   *
   * Returns `false` — rather than throwing — when the GUARDIAN state is simply
   * *behind* local (lower nonce). That happens whenever the execution delta the
   * client pushed has not been canonicalized by the GUARDIAN's background worker
   * yet (see OpenZeppelin/guardian#316), or permanently if that candidate was
   * discarded (#312 / #319). In that case the local account is already ahead and
   * is independently verifiable against chain (`verifyStateCommitment`), so it is
   * authoritative and must be kept, not clobbered; the caller keeps local and
   * refreshes config from it.
   *
   * Still throws for genuine divergence: an incoming state at the *same* nonce as
   * local but a different commitment, or an incoming state whose commitment does
   * not match the on-chain commitment.
   */
  private async isSafeToOverwriteLocalState(
    incomingAccount: Account,
    localAccount?: Account,
  ): Promise<boolean> {
    return isSafeToAdoptGuardianState({
      accountId: this._accountId,
      incomingAccount,
      localAccount,
      readCommitment: () => this.getOnChainCommitment(AccountId.fromHex(this._accountId)),
    });
  }

  /**
   * Poll the chain until it holds `commitment` for this account, about 45
   * seconds in all. GUARDIAN registers a state past nonce 0 only once the
   * chain holds it, and a read of the chain needs no wallet signature, so a
   * guardian switch waits here and registers on the new GUARDIAN once.
   */
  private async waitForOnChainState(commitment: string): Promise<void> {
    const accountId = AccountId.fromHex(this._accountId);
    for (let poll = 0; poll < LANDING_POLLS; poll += 1) {
      if ((await this.getOnChainCommitment(accountId)) === commitment) {
        return;
      }
      if (poll + 1 < LANDING_POLLS) {
        await productionRetryRuntime.sleep(retryDelay(poll, productionRetryRuntime.unitRandom()));
      }
    }
    throw new Error(
      `Account ${this._accountId} state ${commitment} has not reached the chain; ` +
        'register again once its transaction lands'
    );
  }

  private async getOnChainCommitment(accountId: AccountId): Promise<string | null> {
    return readOnChainCommitment(this.getMidenRpcEndpoint(), accountId, this.rpcConfig);
  }

  /**
   * Sync the local store with the Miden node, then reload the cached account
   * and multisig config from it (mirrors the Rust `sync_network_only`).
   * Without the refresh, a summary would be built against the freshly synced
   * store while readiness thresholds and signature validation still read the
   * stale cached config. Returns the store-backed account, or `null` when the
   * store has no record for this account (the cached config is then kept, as
   * in `getStoreAccount`); callers that require the account decide how to
   * fail.
   */
  private async syncNetworkOnly(): Promise<Account | null> {
    await this.syncChain();
    const account = await this.readStoreAccount();
    this.refreshConfigFromAccount(account);
    return account;
  }

  /**
   * Re-read the signer config from the local store after a step that can
   * change the store under the cache: an execution applying its post-state,
   * or a chain sync in which miden-client undoes a dropped transaction.
   * `syncState` refreshes on its own. Without this the cache keeps a signer
   * set the store no longer has, and readiness, membership targets and
   * registration read it. Called right before a decision, so a store record
   * whose config cannot be read in full throws rather than leave the decision
   * on the cache. With no store record the cache, last read from the store or
   * the loaded snapshot, is kept.
   */
  private async refreshConfigFromStore(): Promise<void> {
    const account = await this.readStoreAccount();
    if (account) {
      this.adoptConfigFromAccount(account);
    }
  }

  /**
   * Refresh the cache from `account` where a stale cache is tolerable (a
   * sync): an unreadable config warns and keeps the previously validated one.
   */
  private refreshConfigFromAccount(account: Account | null): void {
    if (!account) {
      return;
    }

    try {
      this.adoptConfigFromAccount(account);
    } catch (error) {
      console.warn('Failed to refresh multisig config from account state', error);
    }
  }

  /**
   * Replace the cached config with `account`'s. Throws on a partial read:
   * adopting a truncated signer set would let membership proposals rewrite
   * the account without the omitted keys.
   */
  private adoptConfigFromAccount(account: Account): void {
    const detected = AccountInspector.fromAccount(account);
    assertCompleteDetectedConfig(detected);
    this.account = account;
    this.threshold = detected.threshold;
    this.signerCommitments = detected.signerCommitments;
    this.signers = detected.signers;
    this.guardianCommitment = detected.guardianCommitment;
    this.guardianScheme = detected.guardianScheme;
    this.procedureThresholds = new Map(detected.procedureThresholds);
  }

  /**
   * Register this multisig account on the GUARDIAN server.
   *
   * The initial state must be the serialized Account bytes (base64-encoded).
   * If not provided, the account's serialize() method is used.
   *
   * The account is registered under the schemes it stores: the single-scheme
   * auth when every approver uses the GUARDIAN's scheme, the per-signer
   * `Miden` auth otherwise. A GUARDIAN up to 0.18.3 refuses the per-signer
   * auth with {@link GuardianMixedSchemesUnsupportedError}.
   *
   * GUARDIAN stores a state only when the chain holds it, unless it is a new
   * account's nonce-0 state or the state GUARDIAN already stores. A state
   * whose transaction has not landed yet, such as one right after a guardian
   * switch, is refused as `state_not_on_chain`; register again once the
   * transaction lands. A guardian switch waits for that itself before it
   * registers on the new GUARDIAN.
   *
   * @param initialStateBase64 - Optional base64-encoded serialized Account.
   */
  async registerOnGuardian(initialStateBase64?: string): Promise<void> {
    await this.refreshConfigFromStore();
    // Serialize the account to bytes and base64-encode
    const stateData =
      initialStateBase64 ?? uint8ArrayToBase64(this.account.serialize());

    const auth: AuthConfig = guardianAuthConfig(this.signers, this.guardianScheme);

    let response;
    try {
      response = await this.guardian.configure({
        accountId: this._accountId,
        auth,
        initialState: { data: stateData, accountId: this._accountId },
      });
    } catch (error) {
      if ('Miden' in auth && isMidenAuthVariantRejection(error)) {
        throw new GuardianMixedSchemesUnsupportedError({ cause: error });
      }
      throw error;
    }

    if (!response.success) {
      throw new Error(`Failed to register on GUARDIAN: ${response.message}`);
    }
  }

  /**
   * Sync proposals from the GUARDIAN server, reconciling the local cache to
   * the response. GUARDIAN reports only pending proposals, so a proposal it
   * reported on an earlier sync and now omits is pruned immediately. A
   * proposal GUARDIAN holds but has not listed yet (a fresh `createProposal`
   * its read-your-writes has not caught up with, or a proposal orphaned by a
   * {@link setGuardianClient} repoint) is pruned only after
   * {@link UNREPORTED_LISTING_MISS_LIMIT} consecutive listings omit it.
   * Proposals GUARDIAN never received (an `importProposal`, or a
   * `createSwitchGuardianProposalOffline`) are not pruned by listings; an
   * import graduates to the pruned classes once GUARDIAN acknowledges it
   * (listed, or a successful online `signProposal`).
   * Proposals cached or replaced after the sync started are not evaluated
   * by it.
   *
   * Every synced proposal's metadata is checked against its signed summary
   * and the outcome is recorded in {@link Proposal.verification}. One that
   * fails is still cached and returned, so a single stale or corrupt
   * proposal cannot hide the others (issue #462). Verification re-executes
   * each proposal at the chain tip, so the Miden client is synced once first.
   * `failed` with `retryable: true` means a transient node error or chain
   * state this client had not caught up with, worth syncing again;
   * `retryable: false` means the proposal cannot be reproduced and must be
   * re-proposed. `signProposal` and `executeProposal` re-verify and
   * refuse a failed proposal. A failed proposal still counts as reported, so
   * it is pruned like any other once GUARDIAN stops listing it.
   *
   * The response is parsed in full before the cache or the pruning state
   * changes; a payload that does not parse at all rejects and leaves both
   * untouched, so malformed GUARDIAN data is never silently dropped.
   * Signatures added to a cached proposal while the sync was verifying are
   * preserved by its apply, and a proposal executed locally in that window
   * stays `finalized` rather than reverting to the listed pending state.
   * Overlapping callers share the same in-flight promise. A sync that spans a {@link setGuardianClient} repoint rejects
   * without applying its listing.
   *
   * Nonce-based staleness hiding is the caller's job (see the examples'
   * `filterVisibleProposals`). This SDK labels a proposal with the account's
   * next nonce by default, as the Rust SDK does, but a caller may label with
   * its own `nonce` (and proposals made through 0.18.0 carry a
   * timestamp), so the Rust client's `proposal.nonce <= account.nonce()`
   * filter is not applied here. This is an intentional TS/Rust surface
   * difference.
   */
  syncProposals(): Promise<Proposal[]> {
    if (this.syncProposalsInFlight) {
      return this.syncProposalsInFlight;
    }
    const inFlight = this.reconcileProposals().finally(() => {
      if (this.syncProposalsInFlight === inFlight) {
        this.syncProposalsInFlight = undefined;
      }
    });
    this.syncProposalsInFlight = inFlight;
    return inFlight;
  }

  private async reconcileProposals(): Promise<Proposal[]> {
    const generation = this.syncGeneration;
    const candidates = new Map(this.proposals);
    const deltas = await this.guardian.getDeltaProposals(this._accountId);

    const reported = new Map<string, { delta: (typeof deltas)[number]; verified: Proposal }>();
    if (deltas.length > 0) {
      // Verification re-executes at the store's sync height; bring it to the
      // tip once for the whole listing. Best effort: a node outage then shows
      // up on each proposal as a retryable failure instead of failing the sync.
      await this.syncChain().catch((error) =>
        console.warn('Could not sync the Miden client before verifying proposals', error),
      );
      await this.refreshConfigFromStore();
    }
    const factoryOf = await this.listingFactories(deltas);
    for (const delta of deltas) {
      const proposalId = normalizeHexWord(
        computeCommitmentFromTxSummary(delta.deltaPayload.txSummary.data)
      );
      const existingProposal = this.proposals.get(proposalId);
      const proposal = factoryOf(delta).fromDelta(
        delta,
        proposalId,
        existingProposal?.metadata,
        existingProposal?.signatures ?? [],
      );
      // The outcome lands on the proposal either way; a failure is reported
      // there rather than failing the sync. The chain was synced once above,
      // so a bound block past that height stays a retryable failure until the
      // next listing instead of costing a sync per proposal.
      await this.verifyProposalMetadataBinding(proposal, async () => undefined).catch(
        () => undefined,
      );
      reported.set(proposal.id, { delta, verified: proposal });
    }

    if (reported.size > 0) {
      await this.refreshConfigFromStore();
    }
    if (generation !== this.syncGeneration) {
      throw new Error(
        'Sync aborted: the GUARDIAN client was replaced while the sync was in flight'
      );
    }
    const settledFactoryOf = await this.listingFactories(deltas);
    const applied: Proposal[] = [];
    for (const { delta, verified } of reported.values()) {
      const current = this.proposals.get(verified.id);
      if (current?.status === 'finalized') {
        applied.push(current);
        continue;
      }
      applied.push({
        ...settledFactoryOf(delta).fromDelta(delta, verified.id, verified.metadata, current?.signatures ?? []),
        verification: verified.verification,
      });
    }
    for (const proposal of applied) {
      this.proposals.set(proposal.id, proposal);
      this.guardianKnownProposalIds.add(proposal.id);
    }

    const missCounts = new Map<string, number>();
    for (const [id, snapshot] of candidates) {
      if (reported.has(id) || this.proposals.get(id) !== snapshot) {
        continue;
      }
      if (this.lastReportedProposalIds.has(id)) {
        this.proposals.delete(id);
        this.guardianKnownProposalIds.delete(id);
        continue;
      }
      if (!this.guardianKnownProposalIds.has(id)) {
        continue;
      }
      const misses = (this.unreportedMissCounts.get(id) ?? 0) + 1;
      if (misses >= UNREPORTED_LISTING_MISS_LIMIT) {
        this.proposals.delete(id);
        this.guardianKnownProposalIds.delete(id);
      } else {
        missCounts.set(id, misses);
      }
    }
    this.unreportedMissCounts = missCounts;
    this.lastReportedProposalIds = new Set(reported.keys());

    return Array.from(this.proposals.values());
  }

  /**
   * The factory each listed proposal is built with. A proposal at the nonce of a pending
   * transaction this client recorded was approved under the signers the account had before it,
   * which that transaction may change, so its approvals are checked against those; any other
   * proposal's against the current signers.
   */
  private async listingFactories(deltas: DeltaObject[]): Promise<(delta: DeltaObject) => ProposalFactory> {
    const current = this.proposalFactory();
    const signersAt = await this.pendingExecutions
      .approvalSignersAt(this.proposalsAtOrBelowLocalNonce(deltas))
      .catch(() => new Map<number, string[]>());
    const factories = new Map([...signersAt].map(([nonce, signers]) => [nonce, this.proposalFactory(signers)]));
    return (delta) => factories.get(delta.nonce) ?? current;
  }

  /** The listed proposals at or below the local nonce, the ones a recorded transaction can hold. */
  private proposalsAtOrBelowLocalNonce(deltas: DeltaObject[]): ListedProposal[] {
    let localNonce: bigint;
    try {
      localNonce = this.account.nonce().asInt();
    } catch {
      return [];
    }
    return deltas.flatMap((delta) => {
      if (BigInt(delta.nonce) > localNonce) {
        return [];
      }
      try {
        return [{ id: normalizeHexWord(computeCommitmentFromTxSummary(delta.deltaPayload.txSummary.data)), nonce: delta.nonce }];
      } catch {
        return [];
      }
    });
  }

  /**
   * Whether the account has moved past `proposal`: its nonce is at or below the account's, unless
   * the account is there because this client recorded the proposal's transaction as pending,
   * which is still in flight.
   */
  private async isSuperseded(proposal: Proposal, currentNonce: bigint | undefined): Promise<boolean> {
    if (currentNonce === undefined || BigInt(proposal.nonce) > currentNonce) {
      return false;
    }
    return (await this.pendingExecutions.find(proposal.id).catch(() => undefined)) === undefined;
  }

  /**
   * {@link syncProposals} variant for the recovery flow: per-proposal
   * failures (a payload that does not parse, a metadata binding that does
   * not verify) are isolated as skip reasons instead of failing the whole
   * listing, so one corrupt proposal cannot block recovering notes from the
   * healthy ones. The strict listing stays the signing-path behavior, where
   * a malformed proposal must surface loudly. Proposals at or below the
   * account's committed nonce are dropped (already executed or superseded,
   * matching the Rust SDK's listing), unless this client recorded their
   * transaction as pending, and the shared proposal cache is left
   * untouched. GUARDIAN being unreachable still throws — there is nothing
   * to isolate without a listing.
   */
  private async syncProposalsIsolatingFailures(cancelled?: () => boolean): Promise<{
    proposals: Proposal[];
    skipped: Array<{ identifier: string; reason: string }>;
  }> {
    const deltas = await this.guardian.getDeltaProposals(this._accountId);
    const factoryOf = await this.listingFactories(deltas);

    let currentNonce: bigint | undefined;
    try {
      currentNonce = this.account.nonce().asInt();
    } catch {
      currentNonce = undefined;
    }

    // At most one chain sync for the whole listing, however many proposals
    // bind a block above the store's sync height.
    let listingSync: Promise<void> | undefined;
    const syncOnce = () => (listingSync ??= this.syncChain());

    const proposals: Proposal[] = [];
    const skipped: Array<{ identifier: string; reason: string }> = [];
    for (let position = 0; position < deltas.length; position += 1) {
      throwIfCancelled(cancelled);
      const delta = deltas[position];
      const identifier = `proposal at nonce ${delta.nonce} (#${position})`;
      try {
        const proposalId = normalizeHexWord(
          computeCommitmentFromTxSummary(delta.deltaPayload.txSummary.data)
        );
        const existingProposal = this.proposals.get(proposalId);
        const proposal = factoryOf(delta).fromDelta(
          delta,
          proposalId,
          existingProposal?.metadata,
          existingProposal?.signatures ?? [],
        );
        // Stale-nonce check before the binding verification (matching the
        // Rust listing): the verification re-executes consume proposals in
        // the VM, which is wasted on proposals already executed/superseded.
        if (await this.isSuperseded(proposal, currentNonce)) {
          continue;
        }
        await this.verifyProposalMetadataBinding(proposal, syncOnce);
        proposals.push(proposal);
      } catch (error) {
        skipped.push({
          identifier,
          reason: error instanceof Error ? error.message : String(error),
        });
      }
    }
    return { proposals, skipped };
  }

  /**
   * Returns the proposals cached by the most recent {@link syncProposals}
   * call, plus any locally created or imported proposals GUARDIAN has not
   * reported yet (see {@link syncProposals} for their retention). Not a
   * durable history: proposals GUARDIAN no longer reports were pruned.
   */
  listProposals(): Proposal[] {
    return Array.from(this.proposals.values());
  }

  /**
   * Create a new proposal.
   *
   * @param nonce - The account nonce the transaction leaves the account at, its current nonce
   *   plus one; GUARDIAN 0.19.0 and later refuse any other, with `conflict_pending_delta` at or
   *   below a queued candidate's nonce and with `invalid_delta` otherwise
   * @param txSummaryBase64 - Base64-encoded transaction summary
   * @param metadata - Optional metadata for execution (target config, salt, etc.)
   */
  async createProposal(nonce: number, txSummaryBase64: string, metadata: ProposalMetadata): Promise<Proposal> {
    if (this.executionMode === 'guardian_executable') {
      throw new Error(
        'createProposal takes a summary without its request, which Guardian cannot execute; ' +
          'use a typed create*Proposal method or createCustomProposal on a guardian_executable client',
      );
    }
    await this.refreshConfigFromStore();
    this.assertKeySchemeMatches();
    return this.pushDraft(
      { nonce, txSummaryBase64, metadata, transactionRequest: undefined },
      { summary: 'caller_supplied', signOnCreate: false },
    );
  }

  /**
   * The policies GUARDIAN applies to this account, as far as its operator discloses them, in
   * the order they are evaluated. Mirrors the Rust `MultisigClient::get_policies`.
   */
  async getPolicies(): Promise<Policy[]> {
    return this.guardian.getPolicies(this._accountId);
  }

  /**
   * Asks GUARDIAN whether `transaction` would be accepted as a proposal: it is built exactly as
   * the matching `create*Proposal` method builds it, but nothing is stored and no proposal slot
   * is taken. Resolves with `complete: false` when a module that opts out of checks was skipped.
   * A policy refusal rejects with the same `GuardianHttpError` creation would
   * (`moduleRefusal()`). Advisory: approval still decides, and GUARDIAN rate limits checks per
   * account and signer. Mirrors the Rust `MultisigClient::check_transaction`.
   */
  async checkTransaction(transaction: CheckableTransaction): Promise<CheckProposalResult> {
    const draft = await this.draftFor(transaction);
    return this.guardian.checkDeltaProposal({
      accountId: this._accountId,
      nonce: draft.nonce,
      deltaPayload: deltaPayloadOf(draft),
    });
  }

  /**
   * Push a drafted proposal to GUARDIAN and parse the reply against the signer config the
   * caller refreshed from the store.
   *
   * A summary this client derived from the request it built alongside
   * `metadata` (`built_here`) is checked only against the commitment GUARDIAN
   * returns and stays `unchecked`, as the Rust SDK leaves a proposal it built:
   * re-executing it would rebuild the request this client has just built, and
   * executing it verifies it first. A `caller_supplied` summary and metadata
   * pair is re-executed to verify its binding. A proposal created with
   * `signOnCreate` must come back carrying the proposer's approval; GUARDIAN
   * answers a push of a proposal it already holds with the stored copy, which
   * drops the pushed signature.
   */
  private async pushDraft(draft: ProposalDraft, creation: ProposalCreation): Promise<Proposal> {
    const commitment = normalizeHexWord(computeCommitmentFromTxSummary(draft.txSummaryBase64));
    const signatures = creation.signOnCreate
      ? [
          {
            signerId: normalizeHexWord(this.signer.commitment),
            signature: await buildGuardianSignatureFromSigner(this.signer, commitment),
          },
        ]
      : [];
    const response = await this.guardian.pushDeltaProposal({
      accountId: this._accountId,
      nonce: draft.nonce,
      deltaPayload: deltaPayloadOf(draft, signatures),
    });

    const proposal = this.proposalFactory().fromDelta(response.delta, response.commitment, draft.metadata);
    switch (creation.summary) {
      case 'built_here':
        if (proposal.id !== commitment) {
          throw new Error(
            `GUARDIAN returned proposal commitment ${proposal.id} but expected ${commitment}`,
          );
        }
        break;
      case 'caller_supplied':
        await this.verifyProposalMetadataBinding(proposal);
        break;
    }
    if (
      creation.signOnCreate &&
      !proposal.signatures.some(
        (entry) => normalizeHexWord(entry.signerId) === normalizeHexWord(this.signer.commitment),
      )
    ) {
      throw new Error(
        `GUARDIAN returned proposal ${proposal.id} without the proposer's approval; ` +
          'it already held this proposal, so approve it with signProposal',
      );
    }
    this.proposals.set(proposal.id, proposal);
    this.guardianKnownProposalIds.add(proposal.id);

    return proposal;
  }

  /** Drafts `transaction` as its typed `create*Proposal` method would, without sending it. */
  private draftFor(transaction: CheckableTransaction): Promise<ProposalDraft> {
    switch (transaction.type) {
      case 'p2id':
        return this.draftP2id(
          transaction.recipientId,
          transaction.faucetId,
          transaction.amount,
          transaction.options,
        );
      case 'addSigner':
        return this.draftAddSigner(transaction.newSigner, transaction.options);
      case 'removeSigner':
        return this.draftRemoveSigner(transaction.signer, transaction.options);
      case 'changeThreshold':
        return this.draftChangeThreshold(transaction.newThreshold, transaction.options);
      case 'updateProcedureThreshold':
        return this.draftUpdateProcedureThreshold(
          transaction.procedure,
          transaction.threshold,
          transaction.options,
        );
      case 'consumeNotes':
        return this.draftConsumeNotes(transaction.noteIds, transaction.options);
      case 'custom':
        return this.draftCustom(
          transaction.transactionRequestBytes,
          transaction.proposalType,
          transaction.options,
        );
      default: {
        const unreachable: never = transaction;
        throw new Error(`Unknown transaction ${JSON.stringify(unreachable)}`);
      }
    }
  }

  /**
   * Ask Guardian to prove and submit a threshold-met proposal. Resolves once the request is
   * accepted; {@link executionStatus} reports the outcome. The proposal must have been created
   * by a `guardian_executable` client and be held by this one: a proposal it does not hold
   * throws `ProposalNotHeldLocallyError` without contacting Guardian, as does one whose
   * metadata failed verification against its signed summary; an unchecked one is verified
   * first. A `switch_guardian` proposal must be executed locally and throws
   * `LocalExecutionRequiredError`; GUARDIAN refusing a proposal for local execution throws the
   * same error. A private-note P2ID executed by GUARDIAN reaches its recipient through
   * {@link exportP2idNoteToBytes}, as one executed by this client does.
   *
   * GUARDIAN executes a proposal only once its stored copy carries a threshold of approvals.
   * Approvals collected off channel (an imported, offline-signed proposal) exist only in this
   * client, so the held proposal's verified approvals are relayed to GUARDIAN first, as
   * {@link executeProposal} relays them before its acknowledgement.
   *
   * A request for a proposal whose request is still under way shares that request's outcome, so
   * one request's refusal never rolls back a transaction another request may be executing.
   */
  async requestGuardianExecution(proposalId: string): Promise<ProposalExecution> {
    const key = normalizeHexWord(proposalId);
    const underWay = this.executionRequests.get(key);
    if (underWay !== undefined) {
      return underWay;
    }
    const request = this.startGuardianExecution(proposalId).finally(() => this.executionRequests.delete(key));
    this.executionRequests.set(key, request);
    return request;
  }

  private async startGuardianExecution(proposalId: string): Promise<ProposalExecution> {
    const proposal = this.getLocalProposal(proposalId);
    if (proposal?.verification.status === 'unchecked') {
      await this.syncChain();
      await this.verifyProposalMetadataBinding(proposal).catch(() => undefined);
    }
    assertGuardianMayExecute(proposalId, proposal);
    const normalizedProposalId = normalizeHexWord(proposalId);
    const approvals = (await this.holdsRecordedExecution(proposal))
      ? []
      : this.approvalsUnderStoredSchemes(
          new ProposalSignatures(
            proposal.signatures,
            this.signerCommitments,
            `Invalid proposal signatures for ${proposalId}`,
          ).entries(),
        );
    return refusingExecutionWith(proposalId, this.relayThenRequestExecution(
      proposalId,
      normalizedProposalId,
      approvals,
      proposal,
    ));
  }

  /**
   * Whether this client recorded the proposal's transaction as pending. Its approvals were relayed
   * before the recording, and the account already reflects its changes, so a retry relays nothing.
   */
  private async holdsRecordedExecution(proposal: Proposal): Promise<boolean> {
    return this.pendingExecutions.holdsVerified(proposal.id, proposal.metadata).catch(() => false);
  }

  private async relayThenRequestExecution(
    proposalId: string,
    normalizedProposalId: string,
    approvals: ProposalSignatureEntry[],
    proposal: Proposal,
  ): Promise<ProposalExecution> {
    let stored: DeltaObject | undefined;
    if (approvals.length > 0) {
      stored = await this.guardian.getDeltaProposal(this._accountId, normalizedProposalId);
      await this.relayCollectedApprovals(normalizedProposalId, approvals, stored);
    }
    const readPinnedBase = async () =>
      (stored ?? (await this.guardian.getDeltaProposal(this._accountId, normalizedProposalId))).prevCommitment;
    const recordedTransactionId = await this.recordPendingExecution(proposalId, proposal, readPinnedBase);
    const previousAttempt = await this.takeAttemptBeforeRequest(proposalId, recordedTransactionId);
    let execution: ProposalExecution;
    try {
      execution = await this.guardian.executeDeltaProposal(this._accountId, proposalId);
    } catch (error) {
      const failure = await this.failedRequestError(proposalId, recordedTransactionId, error);
      if (isConclusiveRefusal(error)) {
        await this.pendingExecutions.keepAttempt(proposalId, previousAttempt).catch((keeping: unknown) =>
          console.warn(`Keeping the requested attempt of ${proposalId} failed`, keeping),
        );
      }
      throw failure;
    }
    await this.pendingExecutions.keepAttempt(proposalId, execution.attempt).catch((error: unknown) =>
      console.warn(`Keeping the requested attempt of ${proposalId} failed`, error),
    );
    return execution;
  }

  /**
   * Forgets the attempt kept for `proposalId` before a request is sent and returns it. When it
   * cannot be forgotten no request is sent, so the transaction this request recorded is rolled back.
   */
  private async takeAttemptBeforeRequest(
    proposalId: string,
    recordedTransactionId: string | null,
  ): Promise<number | null> {
    try {
      return await this.pendingExecutions.takeAttempt(proposalId);
    } catch (error) {
      if (recordedTransactionId !== null) {
        await this.rollBackRecordedExecution(proposalId, recordedTransactionId);
      }
      throw error;
    }
  }

  /**
   * The error of an execution request that failed. A refusal GUARDIAN answered, other than a busy
   * one, proves the request started nothing, so the transaction it recorded is rolled back and the
   * refusal is thrown. Any other failure may have started the execution, and a pending transaction
   * an earlier request left may still land: the pending transaction stays and the request throws
   * {@link GuardianExecutionInDoubtError}.
   */
  private async failedRequestError(
    proposalId: string,
    recordedTransactionId: string | null,
    requestError: unknown,
  ): Promise<unknown> {
    if (isConclusiveRefusal(requestError) && recordedTransactionId !== null) {
      await this.rollBackRecordedExecution(proposalId, recordedTransactionId);
      return requestError;
    }
    return this.inDoubt(proposalId, recordedTransactionId, requestError);
  }

  private async inDoubt(
    proposalId: string,
    recordedTransactionId: string | null,
    requestError: unknown,
  ): Promise<unknown> {
    const pendingTransactionId =
      recordedTransactionId ?? (await this.pendingExecutionTransactionId(proposalId).catch(() => null));
    return pendingTransactionId === null
      ? requestError
      : new GuardianExecutionInDoubtError({
          proposalId,
          pendingTransactionId,
          cause: executionRefusal(proposalId, requestError),
        });
  }

  private async rollBackFailedExecution(
    proposalId: string,
    execution: ProposalExecution,
    awaitRequest: RequestAwait,
  ): Promise<void> {
    await this.discardFailedAttempt(proposalId, execution, awaitRequest).catch((rollback) =>
      console.warn(`Rolling back the pending transaction of ${proposalId} failed`, rollback),
    );
  }

  private async rollBackRecordedExecution(proposalId: string, transactionId: string): Promise<void> {
    await this.queuePendingChange(async () => {
      try {
        return await this.pendingExecutions.discardRecorded(proposalId, transactionId);
      } finally {
        await this.refreshConfigAfterPendingChange();
      }
    }).catch((rollback) => console.warn(`Rolling back the pending transaction of ${proposalId} failed`, rollback));
  }

  /** {@link PendingGuardianExecutions.queue} for this client's account. */
  private queuePendingChange<T>(change: () => Promise<T>): Promise<T> {
    return this.pendingExecutions.queue(change);
  }

  /** Re-reads the account and signer config after a pending transaction changed the store. */
  private async refreshConfigAfterPendingChange(): Promise<void> {
    await this.refreshConfigFromStore().catch((error) =>
      console.warn('Reloading the account after a pending transaction change failed', error),
    );
  }

  /**
   * Records the proposal's transaction as pending in the Miden store before GUARDIAN executes
   * it, so its account and note changes are local and a sync commits it. Returns its ID, or
   * `null` when it records nothing. Recording is not required for the execution, so a failure
   * to record, such as an unreachable Miden node, is logged and the request goes on without it.
   * Recordings and discards run one at a time, so concurrent requests each see the account the
   * one before left and the same transaction is never recorded twice.
   */
  private async recordPendingExecution(
    proposalId: string,
    proposal: Proposal,
    readPinnedBase: () => Promise<string>,
  ): Promise<string | null> {
    const recording = this.queuePendingChange(async () => {
      const account = await this.readStoreAccount();
      if (account === null) {
        return null;
      }
      const recorded = await this.pendingExecutions
        .record(proposalId, proposal, account, readPinnedBase)
        .catch(async (error: unknown) => {
          if (error instanceof UnkeptPendingTransactionError) {
            await this.refreshConfigAfterPendingChange();
          }
          throw error;
        });
      if (recorded !== null) {
        await this.refreshConfigAfterPendingChange();
      }
      return recorded;
    });
    try {
      return await recording;
    } catch (error) {
      const pending = error instanceof UnkeptPendingTransactionError ? error.transactionId : null;
      console.warn(
        `Recording the pending transaction of ${proposalId} failed; requesting its execution with what it left pending`,
        { error, pending },
      );
      return pending;
    }
  }

  /**
   * The ID of the pending transaction this client recorded in its Miden store for a proposal
   * when it asked GUARDIAN to execute it, or `null` when the store holds none: nothing was
   * recorded, or it has since been committed or discarded. Track the transaction with it as
   * with one this client submitted, for example with `midenClient.transactions.waitFor`.
   */
  async pendingExecutionTransactionId(proposalId: string): Promise<string | null> {
    const record = await this.pendingExecutions.find(proposalId);
    return record === undefined ? null : normalizeHexWord(record.id().toHex());
  }

  /**
   * Rolls back the pending transaction this client recorded for a proposal when it asked GUARDIAN
   * to execute it, restoring the account and releasing its notes, and returns whether the store
   * held one, whatever GUARDIAN reports: call it once the app knows the transaction cannot land.
   * On a `failed` execution, call {@link discardFailedExecution} instead, which rolls back only for
   * the attempt this client requested. A failure to roll back is thrown.
   */
  async discardPendingExecution(proposalId: string): Promise<boolean> {
    return this.queuePendingChange(async () => {
      try {
        return await this.pendingExecutions.discard(proposalId);
      } finally {
        await this.refreshConfigAfterPendingChange();
      }
    });
  }

  /**
   * Rolls back the pending transaction recorded for a proposal once GUARDIAN reports `failed` for
   * the attempt this client last requested or a later one, and returns whether it did, as
   * {@link waitForGuardianExecution} does. Pass the execution {@link executionStatus} returned. Any
   * other execution leaves the transaction: a failure of an earlier attempt, or one when no attempt
   * is known (the request's answer never arrived, or GUARDIAN does not report attempts), says
   * nothing about the attempt the transaction may still land with. A failure to roll back is
   * thrown.
   */
  async discardFailedExecution(execution: ProposalExecution): Promise<boolean> {
    return this.discardFailedAttempt(execution.proposalId, execution);
  }

  /**
   * {@link PendingGuardianExecutions.discardFailed} once the request for the proposal still under
   * way, if any, settled: it may start the attempt the transaction lands with. `awaitRequest`
   * reports whether it settled; while it has not, the transaction is kept.
   */
  private async discardFailedAttempt(
    proposalId: string,
    execution: ProposalExecution,
    awaitRequest: RequestAwait = awaitWholeRequest,
  ): Promise<boolean> {
    const request = this.executionRequests.get(normalizeHexWord(proposalId));
    if (request !== undefined && !(await awaitRequest(request))) {
      return false;
    }
    return this.queuePendingChange(async () => {
      try {
        return await this.pendingExecutions.discardFailed(proposalId, execution);
      } finally {
        await this.refreshConfigAfterPendingChange();
      }
    });
  }

  /** The latest Guardian execution of a proposal. */
  async executionStatus(proposalId: string): Promise<ProposalExecution> {
    return refusingWith(this.guardian.getDeltaProposalExecution(this._accountId, proposalId));
  }

  /** The account's in-flight Guardian execution, or `null`. */
  async currentExecution(): Promise<ProposalExecution | null> {
    return refusingWith(this.guardian.getCurrentExecution(this._accountId));
  }

  /**
   * Wait for a requested Guardian execution to finish and resolve with it once `committed` or
   * `failed`. On `failed` it rolls back the proposal's pending transaction when the failed attempt
   * is the one this client last requested or a later one, as {@link discardFailedExecution} does:
   * GUARDIAN reports a failure only once that attempt's transaction cannot land. A failure of an
   * earlier attempt, or one when no attempt is known, keeps the transaction: request the execution
   * again, which reports its attempt, or call {@link discardPendingExecution} once the app knows it
   * cannot land. A request for the proposal this client still has under way may start a later
   * attempt, so a rollback waits for it, and the transaction is kept when it is still under way at
   * the deadline. Status reads that fail with a retryable or transport error are retried; any
   * other error is thrown. Past `options.deadlineMs` it throws `GuardianExecutionWaitTimeoutError`.
   * It never requests execution, so call {@link requestGuardianExecution} first.
   */
  async waitForGuardianExecution(proposalId: string, options: ExecutionWaitOptions = {}): Promise<ProposalExecution> {
    const wait = new ExecutionWait(proposalId, options);
    const runtime = startWaitRuntime();
    const execution = await wait.run(() => this.guardian.getDeltaProposalExecution(this._accountId, proposalId), runtime);
    if (execution.state === 'failed') {
      await this.rollBackFailedExecution(proposalId, execution, async (request) => {
        const settled = await runtime.within(wait.remainingMs(runtime), request.catch(() => undefined));
        return settled.kind === 'settled';
      });
    }
    return execution;
  }

  /**
   * Create an "add signer" proposal.
   *
   * Every current approver keeps the scheme the account stores for it. A bare
   * commitment adds the new signer under this signer's scheme; a
   * {@link SignerSpec} sets its scheme, which may differ from this signer's
   * and the other approvers' (a mixed Falcon and ECDSA account needs a
   * GUARDIAN with per-signer schemes, issue #563).
   *
   * @param newSigner - Commitment of the new signer (hex), or a {@link SignerSpec}
   * @param options - Optional settings: `nonce`, `newThreshold` (defaults to
   *   current threshold)
   */
  async createAddSignerProposal(
    newSigner: SignerInput,
    options: CreateSignerProposalOptions = {},
    ...legacyArgs: never[]
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftAddSigner(newSigner, options, legacyArgs), builtHere(options));
  }

  private async draftAddSigner(
    newSigner: SignerInput,
    options: CreateSignerProposalOptions = {},
    legacyArgs: never[] = [],
  ): Promise<ProposalDraft> {
    await this.refreshConfigFromStore();
    assertProposalOptionsBag('createAddSignerProposal', options, legacyArgs);
    this.assertKeySchemeMatches();
    const newSignerSpec = this.newSignerSpec(newSigner);
    const newCommitment = newSignerSpec.commitment;
    const targetThreshold = options.newThreshold ?? this.threshold;
    const targetSigners = [...this.signers, newSignerSpec];
    // What `update_signers_and_threshold` rejects on-chain, and what the auth
    // procedure asserts on every transaction after the update, checked before
    // any signature is collected.
    validateMultisigConfig({
      threshold: targetThreshold,
      signerCommitments: targetSigners,
      guardianCommitment: this.guardianCommitment,
    });
    this.warnOnOverrideDilution(targetSigners.length);

    const { request, salt } = await buildUpdateSignersTransactionRequest(
      this.midenClient,
      targetThreshold,
      targetSigners,
      this.proposalRequestOptions(options),
    );

    const proposalLabel = await this.resolveProposalLabel('createAddSignerProposal', options);
    const transactionRequest = await attachmentFor(this.executionMode, () => request.serialize());
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'add_signer',
      targetThreshold,
      ...this.targetSignersMetadata(targetSigners),
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('add_signer'),
      description: `Add signer ${newCommitment.slice(0, 10)}...`,
    };

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  /**
   * Create a "remove signer" proposal by executing the update_signers script to summary.
   *
   * @param signerToRemove - Commitment of the signer to remove (hex)
   * @param options - Optional settings: `nonce`, `newThreshold` (defaults to
   *   min of current threshold and new signer count)
   */
  async createRemoveSignerProposal(
    signerToRemove: string,
    options: CreateSignerProposalOptions = {},
    ...legacyArgs: never[]
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftRemoveSigner(signerToRemove, options, legacyArgs), builtHere(options));
  }

  private async draftRemoveSigner(
    signerToRemove: string,
    options: CreateSignerProposalOptions = {},
    legacyArgs: never[] = [],
  ): Promise<ProposalDraft> {
    await this.refreshConfigFromStore();
    assertProposalOptionsBag('createRemoveSignerProposal', options, legacyArgs);
    this.assertKeySchemeMatches();
    const normalizedRemove = normalizeHexWord(signerToRemove);
    const targetSigners = this.signers.filter(
      (signer) => normalizeHexWord(signer.commitment) !== normalizedRemove
    );
    if (targetSigners.length === this.signers.length) {
      throw new Error(`Signer ${signerToRemove} is not in the current signer list`);
    }

    if (targetSigners.length === 0) {
      throw new Error('Cannot remove the last signer');
    }

    const targetThreshold = options.newThreshold ?? Math.min(this.threshold, targetSigners.length);

    if (targetThreshold < 1 || targetThreshold > targetSigners.length) {
      throw new Error(
        `Invalid threshold ${targetThreshold}. Must be between 1 and ${targetSigners.length}`
      );
    }

    const { request, salt } = await buildUpdateSignersTransactionRequest(
      this.midenClient,
      targetThreshold,
      targetSigners,
      this.proposalRequestOptions(options),
    );

    const proposalLabel = await this.resolveProposalLabel('createRemoveSignerProposal', options);
    const transactionRequest = await attachmentFor(this.executionMode, () => request.serialize());
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'remove_signer',
      targetThreshold,
      ...this.targetSignersMetadata(targetSigners),
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('remove_signer'),
      description: `Remove signer ${signerToRemove.slice(0, 10)}...`,
    };

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  /**
   * Create a "change threshold" proposal.
   *
   * @param newThreshold - The new threshold value
   * @param options - Optional settings: `nonce`
   */
  async createChangeThresholdProposal(
    newThreshold: number,
    options: CreateProposalOptions = {},
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftChangeThreshold(newThreshold, options), builtHere(options));
  }

  private async draftChangeThreshold(
    newThreshold: number,
    options: CreateProposalOptions = {},
  ): Promise<ProposalDraft> {
    await this.refreshConfigFromStore();
    assertProposalOptionsBag('createChangeThresholdProposal', options);
    this.assertKeySchemeMatches();
    if (newThreshold < 1 || newThreshold > this.signerCommitments.length) {
      throw new Error(
        `Invalid threshold ${newThreshold}. Must be between 1 and ${this.signerCommitments.length}`
      );
    }

    if (newThreshold === this.threshold) {
      throw new Error('New threshold is the same as current threshold');
    }

    const { request, salt } = await buildUpdateSignersTransactionRequest(
      this.midenClient,
      newThreshold,
      this.signers,
      this.proposalRequestOptions(options),
    );

    const proposalLabel = await this.resolveProposalLabel('createChangeThresholdProposal', options);
    const transactionRequest = await attachmentFor(this.executionMode, () => request.serialize());
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'change_threshold',
      targetThreshold: newThreshold,
      ...this.targetSignersMetadata(this.signers),
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('change_threshold'),
      description: `Change threshold from ${this.threshold} to ${newThreshold}`,
    };

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  async createUpdateProcedureThresholdProposal(
    targetProcedure: ProcedureName,
    targetThreshold: number,
    options: CreateProposalOptions = {},
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftUpdateProcedureThreshold(targetProcedure, targetThreshold, options), builtHere(options));
  }

  private async draftUpdateProcedureThreshold(
    targetProcedure: ProcedureName,
    targetThreshold: number,
    options: CreateProposalOptions = {},
  ): Promise<ProposalDraft> {
    await this.refreshConfigFromStore();
    assertProposalOptionsBag('createUpdateProcedureThresholdProposal', options);
    this.assertKeySchemeMatches();
    if (targetThreshold < 0 || targetThreshold > this.signerCommitments.length) {
      throw new Error(
        `Invalid threshold ${targetThreshold}. Must be between 0 and ${this.signerCommitments.length}`
      );
    }

    const currentOverride = this.procedureThresholds.get(targetProcedure);
    if (targetThreshold === 0 && currentOverride === undefined) {
      throw new Error(`Procedure ${targetProcedure} does not have an override to clear`);
    }

    if (currentOverride !== undefined && currentOverride === targetThreshold) {
      throw new Error(
        `Procedure ${targetProcedure} already has threshold override ${targetThreshold}`
      );
    }

    const { request, salt } = await buildUpdateProcedureThresholdTransactionRequest(
      this.midenClient,
      targetProcedure,
      targetThreshold,
      this.proposalRequestOptions(options),
    );

    const proposalLabel = await this.resolveProposalLabel('createUpdateProcedureThresholdProposal', options);
    const transactionRequest = await attachmentFor(this.executionMode, () => request.serialize());
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);
    const action = targetThreshold === 0
      ? `Clear threshold override for ${targetProcedure}`
      : `Set ${targetProcedure} threshold override to ${targetThreshold}`;

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'update_procedure_threshold',
      targetProcedure,
      targetThreshold,
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('update_procedure_threshold'),
      description: action,
    };

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  /**
   * Create a "switch GUARDIAN" proposal to change the GUARDIAN provider.
   *
   * A switch is always executed locally, so it is built with `self_executed` bounds in every
   * execution mode: no default approval window, no transaction expiration and no stored
   * transaction request. An explicit `approvalExpirationDelta` still applies.
   *
   * @param newGuardianEndpoint - The new GUARDIAN server endpoint URL
   * @param newGuardianPubkey - The new GUARDIAN server's public key commitment (hex)
   * @param options - Optional settings: `nonce`
   */
  async createSwitchGuardianProposal(
    newGuardianEndpoint: string,
    newGuardianPubkey: string,
    options: CreateProposalOptions = {},
  ): Promise<Proposal> {
    assertProposalOptionsBag('createSwitchGuardianProposal', options);
    await this.refreshConfigFromStore();
    this.assertKeySchemeMatches();
    const { summaryBase64, metadata } = await this.buildSwitchGuardianSummary(
      newGuardianEndpoint,
      newGuardianPubkey,
      options.approvalExpirationDelta,
    );

    // SwitchGuardian is a regular delta proposal; push it to GUARDIAN so
    // sign/execute (which fetch from GUARDIAN) can find it. To leave an
    // unreachable GUARDIAN, use createSwitchGuardianProposalOffline instead.
    const proposalLabel = await this.resolveProposalLabel('createSwitchGuardianProposal', options);
    return this.pushDraft(
      { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest: undefined },
      builtHere(options),
    );
  }

  /**
   * Shared build step for both switch-GUARDIAN creation paths: verify the new
   * endpoint's `/pubkey` commitment, then execute the update-guardian request
   * for its summary and metadata with `self_executed` bounds. Kept in one place so the online
   * and offline proposals for the same operation can never drift apart.
   */
  private async buildSwitchGuardianSummary(
    newGuardianEndpoint: string,
    newGuardianPubkey: string,
    approvalExpirationDelta: number | undefined,
  ): Promise<{
    summaryBase64: string;
    metadata: ProposalMetadata;
  }> {
    // What `auth_tx_guarded_multisig` asserts after a guardian rotation, checked
    // before any signature is collected.
    validateMultisigConfig({
      threshold: this.threshold,
      signerCommitments: [...this.signerCommitments],
      guardianCommitment: newGuardianPubkey,
    });
    await this.verifyGuardianEndpointCommitment(newGuardianEndpoint, newGuardianPubkey);

    // The account keeps its GUARDIAN scheme across the rotation, whatever this
    // signer's scheme is.
    const { request, salt } = await buildUpdateGuardianTransactionRequest(
      this.midenClient,
      newGuardianPubkey,
      {
        accountId: this._accountId,
        signatureScheme: this.guardianScheme,
        ...this.proposalBounds('self_executed', approvalExpirationDelta),
      },
    );

    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'switch_guardian',
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('switch_guardian'),
      newGuardianPubkey,
      newGuardianEndpoint,
      description: `Switch GUARDIAN to ${newGuardianEndpoint}`,
    };

    return { summaryBase64, metadata };
  }

  /**
   * Create a "switch GUARDIAN" proposal fully offline — nothing is pushed to
   * the current GUARDIAN, so an account can leave an unreachable operator
   * (issue #433; mirrors the Rust `create_proposal_offline`).
   *
   * The transaction summary is built and signed locally, the proposal is
   * cached for `signProposalOffline` / `executeProposal`, and the returned
   * `ExportedProposal` (which already includes the proposer's signature) can
   * be `JSON.stringify`-ed and shared with cosigners for `importProposal`.
   *
   * Only switch-GUARDIAN proposals can be created offline: every other
   * proposal type requires a GUARDIAN acknowledgment at execution, so a
   * proposal the GUARDIAN never saw could collect signatures but never
   * execute. The new endpoint must be reachable — its `/pubkey` commitment
   * is verified before anything is built or signed.
   *
   * Note: executeProposal's best-effort canonicalization push cannot reach a
   * proposal the current GUARDIAN never received, so even if that GUARDIAN is
   * back up at execution time it keeps serving the account until background
   * reconciliation (issue #305) — same outcome as executing while it is down.
   *
   * The proposal is always self-executed, whatever this client's execution
   * mode: it never reaches GUARDIAN, so it carries no stored request and
   * neither Guardian-executable bound.
   *
   * @param newGuardianEndpoint - The new GUARDIAN server endpoint URL
   * @param newGuardianPubkey - The new GUARDIAN server's public key commitment (hex)
   * @param options - Optional settings: `nonce`
   */
  async createSwitchGuardianProposalOffline(
    newGuardianEndpoint: string,
    newGuardianPubkey: string,
    options: CreateProposalOptions = {},
  ): Promise<ExportedProposal> {
    assertProposalOptionsBag('createSwitchGuardianProposalOffline', options);

    // Sync with the Miden node and refresh the cached account/config before
    // building (mirrors the Rust `sync_network_only`): with no GUARDIAN push
    // to reject a stale delta at creation, a summary built from stale local
    // state — or a readiness threshold read from stale config — would only
    // fail at execution, after the whole side-channel cosigning ceremony.
    const synced = await this.syncNetworkOnly();
    // After the refresh, so the scheme checked is the one the account stores.
    this.assertKeySchemeMatches();
    const proposalNonce = await this.resolveProposalNonce(
      'createSwitchGuardianProposalOffline',
      options,
      [],
      synced,
    );

    const { summaryBase64, metadata } = await this.buildSwitchGuardianSummary(
      newGuardianEndpoint,
      newGuardianPubkey,
      options.approvalExpirationDelta,
    );

    const exported: ExportedProposal = {
      accountId: this._accountId,
      nonce: proposalNonce,
      commitment: computeCommitmentFromTxSummary(summaryBase64),
      txSummaryBase64: summaryBase64,
      signatures: [],
      metadata,
    };

    // Reuse the cosigner-side machinery end to end: importProposal validates
    // and caches exactly as it would on a cosigner's client, and
    // signProposalOffline adds the proposer's signature and re-exports.
    const proposal = await this.importProposal(JSON.stringify(exported));
    const signedJson = await this.signProposalOffline(proposal.id);
    return JSON.parse(signedJson) as ExportedProposal;
  }

  /**
   * Create a "consume notes" proposal to consume notes sent to the multisig account.
   *
   * @param noteIds - IDs of the notes to consume (hex strings)
   * @param options - Optional settings: `nonce`
   */
  async createConsumeNotesProposal(
    noteIds: string[],
    options: CreateProposalOptions = {},
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftConsumeNotes(noteIds, options), builtHere(options));
  }

  private async draftConsumeNotes(
    noteIds: string[],
    options: CreateProposalOptions = {},
  ): Promise<ProposalDraft> {
    assertProposalOptionsBag('createConsumeNotesProposal', options);
    if (noteIds.length === 0) {
      throw new Error('At least one note ID is required');
    }

    // Fetch notes locally (proposer has them per FR-012); embed for v2 verification.
    const fetchedNotes: Note[] = [];
    for (const noteIdHex of noteIds) {
      const inputNoteRecord = await this.midenClient.notes.get(noteIdHex);
      if (!inputNoteRecord) {
        throw new LegacyConsumeNotesNoteMissingError(noteIdHex);
      }
      fetchedNotes.push(inputNoteRecord.toNote());
    }
    // Canonical consumption mode is authenticated (issue #409): the summary this
    // proposal signs must be the one every cosigner's rebuild reproduces, so
    // the notes are authenticated here first, before the summary is derived.
    await this.ensureNotesAuthenticated(fetchedNotes);
    await this.refreshConfigFromStore();
    this.assertKeySchemeMatches();
    const proposalLabel = await this.resolveProposalLabel('createConsumeNotesProposal', options);
    const embeddedNotes = fetchedNotes.map((n) => noteToBase64(n));

    const { request, salt } =
      this.executionMode === 'guardian_executable'
        ? await buildPinnedConsumeNotesTransactionRequest(
            this.midenClient,
            fetchedNotes,
            this.proposalRequestOptions(options),
          )
        : await buildConsumeNotesTransactionRequestFromNotes(
            this.midenClient,
            fetchedNotes,
            this.proposalRequestOptions(options),
          );

    const transactionRequest = await attachmentFor(this.executionMode, () => request.serialize());
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'consume_notes',
      noteIds,
      metadataVersion: CONSUME_NOTES_METADATA_VERSION_V2,
      notes: embeddedNotes,
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('consume_notes'),
      description: `Consume ${noteIds.length} note(s)`,
    };

    // FR-011: enforce metadata size cap on the wire-encoded form (what GUARDIAN
    // actually persists), matching the Rust side which measures
    // `ProposalMetadataPayload`. Sizing the local in-memory `metadata` would
    // miss codec divergence.
    const encoded = ProposalMetadataCodec.toGuardian(metadata);
    const metadataSize = new TextEncoder().encode(JSON.stringify(encoded)).length;
    if (metadataSize > MAX_CONSUME_NOTES_METADATA_BYTES) {
      throw new ConsumeNotesMetadataOversizeError(MAX_CONSUME_NOTES_METADATA_BYTES, metadataSize);
    }

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  /**
   * Create a P2ID proposal to send funds to another account.
   *
   * @param recipientId - Account ID of the recipient (hex string)
   * @param faucetId - Faucet/token account ID (hex string)
   * @param amount - Amount to send
   * @param options - Optional settings: `nonce`; `noteType` selects the created
   *   note's visibility (defaults to `NoteType.Public`, issue #322);
   *   `reclaimHeight`/`timelockHeight` build a P2IDE note (issue #366)
   */
  async createP2idProposal(
    recipientId: string,
    faucetId: string,
    amount: bigint,
    options: CreateP2idProposalOptions = {},
    ...legacyArgs: never[]
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftP2id(recipientId, faucetId, amount, options, legacyArgs), builtHere(options));
  }

  private async draftP2id(
    recipientId: string,
    faucetId: string,
    amount: bigint,
    options: CreateP2idProposalOptions = {},
    legacyArgs: never[] = [],
  ): Promise<ProposalDraft> {
    await this.refreshConfigFromStore();
    assertProposalOptionsBag('createP2idProposal', options, legacyArgs);
    this.assertKeySchemeMatches();
    if (amount <= 0n) {
      throw new Error('Amount must be greater than 0');
    }

    // Forward everything but the nonce and the signing choice, so a note option added to
    // CreateP2idProposalOptions can't be silently dropped before the builder.
    const { nonce: _nonce, signOnCreate: _signOnCreate, ...noteOptions } = options;
    const { request, salt } = await buildP2idTransactionRequest(
      this.midenClient,
      this._accountId,
      recipientId,
      faucetId,
      amount,
      { ...noteOptions, ...this.proposalBounds(this.executionMode, noteOptions.approvalExpirationDelta) },
    );

    const proposalLabel = await this.resolveProposalLabel('createP2idProposal', options);
    const transactionRequest = await attachmentFor(this.executionMode, () => request.serialize());
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'p2id',
      saltHex: salt.toHex(),
      requiredSignatures: this.getEffectiveThreshold('p2id'),
      recipientId,
      faucetId,
      amount: amount.toString(),
      // Omitted for public notes so the wire shape matches pre-#322 proposals.
      noteType: p2idNoteTypeToMetadata(options.noteType),
      // Omitted when absent so plain-P2ID payloads keep the pre-#366 wire shape.
      reclaimHeight: options.reclaimHeight,
      timelockHeight: options.timelockHeight,
      description: `Send ${amount} of asset ${faucetId.slice(0, 10)}... to ${recipientId.slice(0, 10)}...`,
    };

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  /**
   * Get notes that can be consumed by this multisig account.
   *
   * Returns the notes the Miden client's last sync screened as consumable by
   * this account right now; block-locked notes are left out.
   */
  async getConsumableNotes(): Promise<ConsumableNote[]> {
    const records = await this.midenClient.notes.listAvailable({ account: this._accountId });

    const notes: ConsumableNote[] = [];
    for (const inputNote of records) {
      // Miden 0.15: InputNoteRecord.id() is `NoteId | undefined`; skip id-less records.
      const id = inputNote.id();
      if (id === undefined) {
        continue;
      }
      const assets: NoteAsset[] = inputNote
        .details()
        .assets()
        .fungibleAssets()
        .map((asset) => ({ faucetId: asset.faucetId().toString(), amount: asset.amount() }));
      notes.push({ id: id.toString(), assets });
    }

    return notes;
  }

  /**
   * Export a note created by this multisig account as serialized note-file
   * bytes for out-of-band delivery.
   *
   * A private note publishes only its commitment on chain, so the recipient
   * can never learn its contents via sync; the sender must hand them the
   * bytes produced here, which they load with {@link importNoteFromBytes}.
   *
   * The note must be an output note of this client (created by a transaction
   * this client executed); a P2ID proposal's note is exported with
   * {@link exportP2idNoteToBytes} whoever executed it. When the note's on-chain inclusion proof is
   * already known (after a post-commit sync) the full note with proof is
   * exported; otherwise the note details are exported and the importer's
   * client tracks the note until it commits on chain.
   *
   * @param noteId - ID of the note to export (hex string)
   * @returns Serialized note file bytes
   */
  async exportNoteToBytes(noteId: string): Promise<Uint8Array> {
    const trimmedNoteId = noteId.trim();

    let record: OutputNoteRecord | undefined;
    try {
      [record] = await this.midenClient.notes.listSent({ ids: [trimmedNoteId] });
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      throw new Error(
        `Output note ${trimmedNoteId} not found in the local store; only notes created by this client can be exported: ${detail}`,
      );
    }
    if (!record) {
      throw new Error(
        `Output note ${trimmedNoteId} not found in the local store; only notes created by this client can be exported`,
      );
    }

    const format = record.inclusionProof()
      ? NoteExportFormat.Full
      : NoteExportFormat.Details;
    const noteFile = await this.midenClient.notes.export(trimmedNoteId, { format });
    return noteFile.serialize();
  }

  /**
   * Export a note created by this multisig account as a note file downloaded
   * by the browser. Browser-only convenience over
   * {@link exportNoteToBytes}; use that method directly in non-DOM
   * environments.
   *
   * @param noteId - ID of the note to export (hex string)
   * @param filename - Download filename; defaults to `note_<id>.mno`
   */
  async exportNoteToFile(noteId: string, filename?: string): Promise<void> {
    if (typeof document === 'undefined') {
      throw new Error('exportNoteToFile requires a browser environment; use exportNoteToBytes instead');
    }

    const trimmedNoteId = noteId.trim();
    const noteBytes = await this.exportNoteToBytes(trimmedNoteId);

    const blob = new Blob([noteBytes as BlobPart], { type: 'application/octet-stream' });
    const url = URL.createObjectURL(blob);
    try {
      const anchor = document.createElement('a');
      anchor.href = url;
      anchor.download = filename ?? `note_${trimmedNoteId}.mno`;
      anchor.click();
    } finally {
      URL.revokeObjectURL(url);
    }
  }

  /**
   * Import a note file received out-of-band so the note can be
   * consumed by this multisig account.
   *
   * Sync the Miden client with the network afterwards so the note's on-chain
   * commitment is tracked and the note shows up in {@link getConsumableNotes};
   * it can then be consumed via {@link createConsumeNotesProposal}.
   *
   * @param noteBytes - Serialized note file bytes produced by
   *   {@link exportNoteToBytes}
   * @returns The note ID when the file carries one, or the note's details
   *   commitment for a details-only file
   */
  async importNoteFromBytes(noteBytes: Uint8Array): Promise<string> {
    let noteFile: NoteFile;
    try {
      noteFile = NoteFile.deserialize(noteBytes);
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      throw new Error(`failed to decode note file: ${detail}`);
    }

    return this.midenClient.notes.import(noteFile);
  }

  /**
   * Import a note file received out-of-band from a browser
   * `File`/`Blob` (e.g. a file-input selection). See
   * {@link importNoteFromBytes} for the returned identifier semantics.
   */
  async importNoteFromFile(file: Blob): Promise<string> {
    const noteBytes = new Uint8Array(await file.arrayBuffer());
    return this.importNoteFromBytes(noteBytes);
  }

  /**
   * Proposal-import strategy of {@link recoverNotes}: import the notes
   * embedded in the given v2 consume-notes proposals into the local Miden
   * store, reusing this client's Miden RPC endpoint and retry
   * configuration.
   */
  /**
   * Puts the local store in the canonical (authenticated) consumption mode
   * for `notes`, fetching missing inclusion proofs from this client's Miden
   * node; see {@link ensureNotesAuthenticated}.
   */
  private async ensureNotesAuthenticated(notes: readonly Note[]): Promise<void> {
    await ensureNotesAuthenticated(this.midenClient, notes, {
      midenRpcEndpoint: this.getMidenRpcEndpoint(),
      rpc: { retry: { maxAttempts: this.rpcConfig.maxAttempts } },
    });
  }

  private async importNotesFromProposals(
    proposals: ReadonlyArray<Pick<Proposal, 'id' | 'metadata'>>,
    cancelled?: () => boolean,
  ): Promise<NoteImportOutcome[]> {
    return importNotesFromProposalsStandalone(this.midenClient, proposals, {
      midenRpcEndpoint: this.getMidenRpcEndpoint(),
      rpc: { retry: { maxAttempts: this.rpcConfig.maxAttempts } },
      cancelled,
    });
  }

  /**
   * Public-backfill strategy of {@link recoverNotes}: scan a historical
   * block range for public notes addressed at this account's standard note
   * tag and import them with their on-chain inclusion proofs, reusing this
   * client's Miden RPC endpoint and retry configuration.
   */
  private async backfillPublicNotesByTag(
    options: { fromBlock?: number; toBlock?: number } = {},
  ): Promise<PublicBackfillReport> {
    return backfillPublicNotesByTagStandalone(this.midenClient, {
      accountId: this._accountId,
      midenRpcEndpoint: this.getMidenRpcEndpoint(),
      rpc: { retry: { maxAttempts: this.rpcConfig.maxAttempts } },
      ...(options.fromBlock !== undefined ? { fromBlock: options.fromBlock } : {}),
      ...(options.toBlock !== undefined ? { toBlock: options.toBlock } : {}),
    });
  }

  /**
   * Run the note-recovery strategies as a single wallet-facing flow,
   * typically right after key-based recovery loaded the account — the TS
   * counterpart of the Rust SDK's `MultisigClient::recover_notes`.
   *
   * By default every strategy runs — the private-note transport backlog
   * drain, the proposal-embedded note import, and the historical
   * public-note backfill over the whole chain — followed by a normal sync
   * (chain sync plus GUARDIAN state sync) that verifies whatever was
   * imported. Pass {@link RecoverNotesOptions} to choose strategies, bound
   * the backfill's block range, or skip the final sync.
   *
   * No strategy failure aborts the flow: each primitive already reports
   * per-note and per-source problems instead of throwing, and a strategy
   * that cannot run at all (GUARDIAN unreachable while listing proposals,
   * chain tip unresolvable, a broken local store) becomes a
   * `RecoveryStepProblem` entry in the report while the remaining
   * strategies still run. The flow is idempotent — rerunning re-imports
   * nothing that already arrived — so a report with `retryable: true` can
   * simply be retried. Throws only for an inverted backfill range.
   */
  async recoverNotes(options: RecoverNotesOptions = {}): Promise<NoteRecoveryReport> {
    return runNoteRecovery(options, this.buildNoteRecoverySteps(options));
  }

  /**
   * The strategy implementations {@link recoverNotes} hands to
   * `runNoteRecovery`. The optional `cancelled` token is the pre-switch
   * import's cooperative cancellation: `runNoteRecovery` checks it before
   * starting each step, and the proposal-import step threads it into its
   * listing and import loops so they stop at their next checkpoint too.
   */
  private buildNoteRecoverySteps(
    options: RecoverNotesOptions,
    cancelled?: () => boolean,
  ): NoteRecoverySteps {
    return {
      transportDrain: () => drainPrivateNoteBacklog(this.midenClient),
      proposalImport: async () => {
        // The lenient listing isolates per-proposal parse/binding failures
        // as skip reasons, so one corrupt proposal cannot block recovering
        // notes from the healthy ones; those skips surface as `invalid`
        // outcomes alongside the per-note ones.
        const { proposals, skipped } = await this.syncProposalsIsolatingFailures(cancelled);
        const outcomes: NoteImportOutcome[] = skipped.map(({ identifier, reason }) => ({
          identifier,
          source: 'proposal',
          status: 'invalid',
          reason,
        }));
        throwIfCancelled(cancelled);
        outcomes.push(...(await this.importNotesFromProposals(proposals, cancelled)));
        return outcomes;
      },
      publicBackfill: async () => {
        // Importing a proof into a store that has never seen the chain
        // fails, and neither key-based recovery nor `load()` syncs on its
        // own — so sync the chain state first. Incremental, so cheap when
        // the store is already synced.
        try {
          await this.midenClient.syncChain();
        } catch (error) {
          throw new Error(
            `failed to sync the chain state the backfill imports against: ${
              error instanceof Error ? error.message : String(error)
            }`,
          );
        }
        return this.backfillPublicNotesByTag({
          ...(options.fromBlock !== undefined ? { fromBlock: options.fromBlock } : {}),
          ...(options.toBlock !== undefined ? { toBlock: options.toBlock } : {}),
        });
      },
      sync: async () => {
        // Parity with the Rust flow's `sync()`: the transport fetch plus the
        // chain sync (`MidenClient.sync()` runs both, fail-fast), then the
        // GUARDIAN state sync.
        await this.midenClient.sync();
        await this.syncState();
      },
    };
  }

  /**
   * Import the notes embedded in the old GUARDIAN's pending consume-notes
   * proposals while they are still reachable: pending proposals do not
   * survive a guardian switch, making them the one recovery source
   * {@link recoverNotes} loses once the client repoints (issue #417).
   *
   * Run automatically by {@link executeProposal} on the switch path, before
   * the switch transaction executes; call it yourself before repointing a
   * client by hand via {@link setGuardianClient}. Best-effort by contract:
   * problems are warned, never thrown, and the flow runs under a timeout
   * with cooperative cancellation plus a bounded settle grace, so a hung
   * old GUARDIAN can neither block the switch nor overlap it on the shared
   * client. Returns the recovery report, or `undefined` when the flow could
   * not run or timed out. Mirror of the Rust SDK's
   * `preserve_pre_switch_proposal_notes`; full rationale and semantics in
   * "Preserving Notes Across a Guardian Switch" (docs/MULTISIG_SDK.md).
   */
  async preservePreSwitchProposalNotes(): Promise<NoteRecoveryReport | undefined> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let graceTimer: ReturnType<typeof setTimeout> | undefined;
    let timedOut = false;
    try {
      const cancelled = () => timedOut;
      const flow = runNoteRecovery(
        GUARDIAN_SWITCH_RECOVERY_OPTIONS,
        this.buildNoteRecoverySteps(GUARDIAN_SWITCH_RECOVERY_OPTIONS, cancelled),
        cancelled,
      );
      const outcome = await Promise.race([
        flow,
        new Promise<typeof PRE_SWITCH_IMPORT_TIMED_OUT>((resolve) => {
          timer = setTimeout(() => {
            timedOut = true;
            resolve(PRE_SWITCH_IMPORT_TIMED_OUT);
          }, PRE_SWITCH_IMPORT_TIMEOUT_MS);
        }),
      ]);
      if (outcome === PRE_SWITCH_IMPORT_TIMED_OUT) {
        console.warn(
          `Pre-switch proposal-note import timed out after ${PRE_SWITCH_IMPORT_TIMEOUT_MS}ms ` +
            'and was cancelled; notes embedded in pending proposals may be ' +
            'unrecoverable after the GUARDIAN switch',
        );
        // The token stops all new work; give the one uninterruptible
        // in-flight operation a bounded grace to settle. The result is
        // unobserved, and a rejection must not go unhandled.
        await Promise.race([
          flow.catch(() => {}),
          new Promise<void>((resolve) => {
            graceTimer = setTimeout(resolve, PRE_SWITCH_SETTLE_GRACE_MS);
          }),
        ]);
        return undefined;
      }
      for (const problem of outcome.problems) {
        console.warn(
          `Pre-switch proposal-note import step '${problem.step}' did not finish; ` +
            'notes embedded in pending proposals may be unrecoverable after the ' +
            'GUARDIAN switch',
          problem.reason,
        );
      }
      // Per-note failures never reach `problems` — and this is the last
      // moment the notes are reachable, so "retryable" cannot help: the
      // source is gone once the client repoints. They must be observable now.
      for (const noteOutcome of outcome.proposalImport ?? []) {
        if (noteOutcome.status === 'invalid' || noteOutcome.status === 'failed') {
          console.warn(
            `Pre-switch import could not preserve embedded note ${noteOutcome.identifier} ` +
              `(${noteOutcome.status}); it may be unrecoverable after the GUARDIAN switch`,
            noteOutcome.reason,
          );
        }
      }
      return outcome;
    } catch (error) {
      // runNoteRecovery only throws for caller errors (inverted backfill
      // range, never passed here), but the switch must survive anything.
      console.warn(
        'Pre-switch proposal-note import could not run; notes embedded in pending ' +
          'proposals may be unrecoverable after the GUARDIAN switch',
        error,
      );
      return undefined;
    } finally {
      if (timer !== undefined) {
        clearTimeout(timer);
      }
      if (graceTimer !== undefined) {
        clearTimeout(graceTimer);
      }
    }
  }

  /**
   * Compute the ID of the note a P2ID proposal will create when executed.
   *
   * The P2ID note is rebuilt deterministically from the proposal salt, so the
   * ID is known ahead of execution. To deliver a private P2ID to its recipient,
   * export it with {@link exportP2idNoteToBytes}, which works whoever executed
   * the proposal.
   */
  async getP2idNoteId(proposal: Proposal): Promise<string> {
    return this.rebuildP2idNote(proposal, 'getP2idNoteId').id().toString();
  }

  /**
   * Export the note a P2ID proposal creates as note-file bytes for out-of-band
   * delivery to its recipient, who loads them with {@link importNoteFromBytes}.
   *
   * This is how a private P2ID reaches its recipient. The note is rebuilt from
   * the proposal, so it works whoever executed the proposal: this client, or
   * GUARDIAN, after which no client holds the note in its store. The rebuilt
   * note must be one the summary the proposal id commits to creates. Once the
   * node has the note's inclusion proof the file carries the note with that
   * proof; before then it carries the note's details and tag, and the
   * importer's client tracks the note from the block the summary binds until
   * it commits on chain.
   *
   * GUARDIAN deletes a proposal once its transaction is canonical, so keep the
   * proposal, or its offline export, from before it is executed.
   *
   * @param proposal - A P2ID proposal held by this client
   * @returns Serialized note file bytes
   */
  async exportP2idNoteToBytes(proposal: Proposal): Promise<Uint8Array> {
    const summary = TransactionSummary.deserialize(base64ToUint8Array(proposal.txSummary));
    const summaryCommitment = normalizeHexWord(summary.toCommitment().toHex());
    if (summaryCommitment !== normalizeHexWord(proposal.id)) {
      throw new Error(`Proposal ${proposal.id} carries a summary committing to ${summaryCommitment}`);
    }
    const note = this.rebuildP2idNote(proposal, 'exportP2idNoteToBytes');
    const noteId = note.id().toString();
    const created = summary
      .outputNotes()
      .notes()
      .some((outputNote) => outputNote.id().toString() === noteId);
    if (!created) {
      throw new Error(
        `Proposal ${proposal.id} metadata rebuilds note ${noteId}, which its signed transaction does not create`,
      );
    }

    const rpcClient = new RpcClient(new Endpoint(this.getMidenRpcEndpoint()));
    const [fetched] = await retryRpcRead(() => rpcClient.getNotesById([note.id()]), this.rpcConfig);
    const noteFile = fetched
      ? NoteFile.fromInputNote(InputNote.authenticated(note, fetched.inclusionProof))
      : NoteFile.fromExpectedNote(
          new NoteDetails(note.assets(), note.recipient()),
          note.metadata().tag(),
          summaryBoundBlockNum(summary),
        );
    return noteFile.serialize();
  }

  /**
   * Export the note a P2ID proposal creates as a note file downloaded by the
   * browser. Browser-only convenience over {@link exportP2idNoteToBytes}; use
   * that method directly in non-DOM environments.
   *
   * @param proposal - A P2ID proposal held by this client
   * @param filename - Download name, `note_<noteId>.mno` by default
   */
  async exportP2idNoteToFile(proposal: Proposal, filename?: string): Promise<void> {
    if (typeof document === 'undefined') {
      throw new Error('exportP2idNoteToFile requires a browser environment; use exportP2idNoteToBytes instead');
    }

    const noteBytes = await this.exportP2idNoteToBytes(proposal);
    const noteId = await this.getP2idNoteId(proposal);

    const blob = new Blob([noteBytes as BlobPart], { type: 'application/octet-stream' });
    const url = URL.createObjectURL(blob);
    try {
      const anchor = document.createElement('a');
      anchor.href = url;
      anchor.download = filename ?? `note_${noteId}.mno`;
      anchor.click();
    } finally {
      URL.revokeObjectURL(url);
    }
  }

  private rebuildP2idNote(proposal: Proposal, caller: string): Note {
    const metadata = proposal.metadata;
    if (
      metadata.proposalType !== 'p2id' ||
      !metadata.recipientId ||
      !metadata.faucetId ||
      !metadata.amount ||
      !metadata.saltHex
    ) {
      throw new Error(`${caller} requires a P2ID proposal with recipient, faucet, amount, and salt metadata`);
    }

    // Validate before deriving. Unlike the rebuild paths there is no commitment check
    // downstream of this note id -- it goes straight out to a recipient — so a salt that
    // silently padded to the zero word would produce a plausible id for a note that does
    // not exist, with nothing to catch it.
    this.requireProposalSaltHex(proposal.id, metadata);

    return buildP2idNoteFromMetadata(
      this._accountId,
      metadata.recipientId,
      metadata.faucetId,
      BigInt(metadata.amount),
      parseP2idNoteType(metadata.noteType),
      metadata.saltHex,
      { reclaimHeight: metadata.reclaimHeight, timelockHeight: metadata.timelockHeight },
    );
  }

  /**
   * Sign a proposal.
   *
   * The proposalId is the tx_summary commitment hex, which is what gets signed.
   * This matches the Rust client behavior where proposal.id == tx_summary.to_commitment().
   *
  * @param proposalId - The proposal commitment/ID (this is also what gets signed)
  */
  /**
   * Request abandonment of a pending canonicalization candidate whose
   * transaction will never land on-chain (issue #319) — e.g. after an
   * approved transaction died client-side (RPC submit failure, prover
   * timeout, crash).
   *
   * Records an abandon *intent* on GUARDIAN: the account stays locked
   * until the guardian's canonicalization worker confirms over a short
   * quarantine (typically well under a minute) that the transaction did
   * not land, then releases the account. Poll {@link abandonStatus} with
   * the returned `commitment` for the resolution.
   *
   * `nonce` pins the exact candidate to release; it is the nonce the
   * proposal was pushed with. `proposalId` names the proposal whose
   * transaction is abandoned: a GUARDIAN execution can archive its delta
   * and take the nonce, and the abandon then still answers for this
   * proposal's transaction. Retries are idempotent and preserve the
   * original request timestamp. Refused with `GUARDIAN_CANDIDATE_LANDED`
   * (409) when the transaction actually landed.
   */
  async abandonCandidate(nonce: number, proposalId: string): Promise<AbandonCandidateResponse> {
    return this.guardian.abandonCandidate(this._accountId, nonce, proposalId);
  }

  /**
   * Poll the resolution of an abandon request made with
   * {@link abandonCandidate}: `'waiting'` while the quarantine runs,
   * `'landed'` if the transaction landed after all, `'abandoned'` once
   * the account is released, `'unexpected'` for any state no abandon
   * flow produces. `commitment` is the one {@link abandonCandidate}
   * returned: once another delta canonicalizes at the nonce the abandoned
   * transaction can no longer land, which reports `'abandoned'`.
   */
  async abandonStatus(nonce: number, commitment: string): Promise<AbandonStatus> {
    return this.guardian.abandonStatus(this._accountId, nonce, commitment);
  }

  /**
   * Fetch one page of this account's canonical delta history
   * from GUARDIAN (issue #413), newest-first by nonce, with decoded
   * input/output note summaries. Pass `options.cursor` from a previous
   * page's `nextCursor` to resume; an absent `nextCursor` means the
   * feed is exhausted. Served while the account is paused. Only
   * transactions pushed through GUARDIAN appear — history of
   * transactions executed elsewhere is not visible to it.
   */
  async deltaHistory(options: HistoryOptions = {}): Promise<HistoryPage> {
    return this.guardian.getDeltaHistory(this._accountId, options);
  }

  async signProposal(proposalId: string): Promise<Proposal> {
    const normalizedProposalId = normalizeHexWord(proposalId);
    // Verification re-executes the proposal at the store's sync height.
    await this.syncChain();
    await this.refreshConfigFromStore();
    const existingProposal = await this.getProposalForSigning(proposalId, normalizedProposalId);
    if (!existingProposal) {
      throw new Error(`Proposal not found: ${proposalId}`);
    }
    this.proposalFactory().assertAccountId(existingProposal.accountId);
    const proposal = existingProposal;

    const commitmentToSign = await this.verifyProposalMetadataBinding(proposal);
    await this.refreshConfigFromStore();
    this.assertKeySchemeMatches();
    const factory = this.proposalFactory();
    const signature: ProposalSignature = await buildGuardianSignatureFromSigner(
      this.signer,
      commitmentToSign,
    );

    const signedDelta = await this.guardian.signDeltaProposal({
      accountId: this._accountId,
      commitment: normalizedProposalId,
      signature,
    });

    const signedProposal = factory.fromDelta(
      signedDelta,
      normalizedProposalId,
      proposal.metadata,
      proposal.signatures,
    );
    await this.verifyProposalMetadataBinding(signedProposal);
    await this.refreshConfigFromStore();
    const settled = {
      ...this.proposalFactory().fromDelta(
        signedDelta,
        normalizedProposalId,
        proposal.metadata,
        proposal.signatures,
      ),
      verification: signedProposal.verification,
    };

    this.proposals.set(settled.id, settled);
    this.guardianKnownProposalIds.add(settled.id);

    return settled;
  }

  private async getProposalForSigning(
    proposalId: string,
    normalizedProposalId: string,
  ): Promise<Proposal | undefined> {
    const cachedProposal = this.proposals.get(proposalId);
    if (cachedProposal) {
      return cachedProposal;
    }

    await this.syncProposals();
    return this.proposals.get(proposalId) ?? this.proposals.get(normalizedProposalId);
  }

  /**
   * Builds the final, fully signed request for a ready proposal, for a caller
   * that proves and submits it with its own pipeline. The request declares the
   * block its summary binds, so execute it at the chain tip, without an
   * anchor, on a client synced to at least that block.
   */
  async createTransactionProposalRequest(proposalId: string): Promise<TransactionRequest> {
    const { finalRequest } = await this.prepareProposalExecution(proposalId);
    return finalRequest;
  }

  /**
   * Execute a proposal that has enough signatures.
   *
   * @param proposalId - The proposal commitment/ID
   */
  async executeProposal(proposalId: string): Promise<void> {
    const { metadata, finalRequest, proposal, executedBase, servedSwitch, approvals } =
      await this.prepareProposalExecution(proposalId);

    if (metadata.proposalType === 'switch_guardian') {
      // #417: import notes embedded in pending proposals from the old
      // GUARDIAN. Must run before the switch executes and repoints;
      // best-effort and bounded — see preservePreSwitchProposalNotes.
      await this.preservePreSwitchProposalNotes();
    }

    // Execute at the chain tip. The request declares the block the signed
    // summary binds, so the summary the cosigners signed reproduces there.
    await this.submitAtTip(finalRequest);

    if (metadata.proposalType === 'switch_guardian') {
      if (!metadata.newGuardianEndpoint || !metadata.newGuardianPubkey) {
        throw new Error('Switch GUARDIAN proposal metadata is incomplete after execution');
      }

      // Canonicalize the executed delta on the pre-switch GUARDIAN (clears the
      // pending proposal). Must run before `this.guardian` is repointed below.
      // Best-effort: an unreachable old GUARDIAN must not block the switch, so
      // errors are swallowed (mirrors the Rust execute path, which names the
      // state it executed on and sends the summary it holds; GUARDIAN assigns
      // the status). The pre-switch GUARDIAN acknowledges the delta only when
      // its stored proposal carries a threshold of approvals (issue #524), so
      // approvals collected off channel are relayed to it first. A switch it
      // never stored (one created offline) cannot be relayed to, so that
      // GUARDIAN refuses the push and releases the account through its
      // release sweep instead. A failed relay still leaves the push to be
      // tried: the stored proposal may already carry a threshold.
      if (servedSwitch) {
        try {
          await this.relayCollectedApprovals(normalizeHexWord(proposal.id), approvals, servedSwitch);
        } catch (error) {
          console.warn(
            'Relaying collected approvals to the pre-switch GUARDIAN failed; pushing the ' +
              'switch delta with the approvals it already holds',
            error,
          );
        }
      }
      try {
        await this.guardian.pushDelta({
          accountId: this._accountId,
          nonce: proposal.nonce,
          prevCommitment: executedBase,
          deltaPayload: { data: proposal.txSummary },
          status: { status: 'candidate', timestamp: new Date().toISOString() },
        });
      } catch (error) {
        // Best-effort — see above — but the failure must be visible: a
        // silently lost push leaves the pre-switch GUARDIAN serving this
        // account (split-brain, issue #305) with nothing to diagnose by.
        console.warn(
          'SwitchGuardian delta push to the pre-switch GUARDIAN failed; it ' +
            'will keep serving this account until reconciliation',
          error,
        );
      }

      try {
        const updatedAccount = await this.syncNetworkOnly();
        if (!updatedAccount) {
          throw new Error(
            `Updated account ${this._accountId} is missing from local client`
          );
        }

        const updatedStateBase64 = uint8ArrayToBase64(updatedAccount.serialize());
        await this.leaveGuardianSession();
        const nextGuardian = new GuardianHttpClient(metadata.newGuardianEndpoint);
        this.setGuardianClient(nextGuardian);
        this.guardianPublicKey = metadata.newGuardianPubkey;

        await this.waitForOnChainState(normalizeHexWord(updatedAccount.to_commitment().toHex()));
        await this.registerOnGuardian(updatedStateBase64);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        // The cause keeps a typed refusal reachable, such as a GUARDIAN up to
        // 0.18.3 refusing a mixed-scheme account.
        throw new Error(
          `Transaction executed successfully but failed to register on new GUARDIAN: ${message}`,
          { cause: error },
        );
      }
    }

    this.proposals.set(proposal.id, { ...proposal, status: 'finalized' });
  }

  /**
   * Submit an integration-built transaction (advice already injected). Mirrors
   * the Rust `submit_transaction`; used by the custom proposal producer flow
   * after `prepareCustomExecution` rebuilds its request with the returned advice.
   * The transaction is executed at the chain tip, so the request has to declare
   * the block its auth args bind (`feeAwareTransactionRequestBuilder` does).
   */
  async submitTransaction(proposalId: string, request: TransactionRequest): Promise<void> {
    const normalizedProposalId = normalizeHexWord(proposalId);
    await this.syncChain();
    await this.refreshConfigFromStore();
    const delta = await this.guardian.getDeltaProposal(this._accountId, normalizedProposalId);
    const existing = this.getLocalProposal(proposalId);
    // Parsed for its id check: a proposal GUARDIAN does not serve, or whose id
    // is not its summary's commitment, is not submitted (as in the Rust SDK).
    this.proposalFactory().fromDelta(
      delta,
      normalizedProposalId,
      existing?.metadata,
      existing?.signatures ?? [],
    );
    await this.submitAtTip(request);
  }

  /**
   * Executes `request` at the chain tip, then proves, submits and applies it,
   * syncing first when this client is still below the block the request binds.
   */
  private async submitAtTip(request: TransactionRequest): Promise<void> {
    await prepareTipExecution(this.midenClient, request, () => this.syncChain());
    await this.proverWorkflow.submit(AccountId.fromHex(this._accountId), request);
  }

  /**
   * Brings the Miden client to the chain tip before a proposal is re-executed:
   * an execution loads foreign accounts, the fee faucet among them, at the
   * store's sync height, which a node prunes about 50 blocks later.
   */
  private async syncChain(): Promise<void> {
    await retryRpcRead(() => this.midenClient.syncChain(), this.rpcConfig);
  }

  /**
   * {@link syncToBoundBlock} with this client's RPC retry policy. A listing
   * passes its own `syncChain` so it syncs at most once for all its proposals.
   */
  private async syncToBoundBlock(
    boundBlockNum: number,
    syncChain: () => Promise<void> = () => this.syncChain(),
  ): Promise<void> {
    await syncToBoundBlock(this.midenClient, boundBlockNum, syncChain);
  }

  /**
   * Create a proposal from a producer-built transaction the SDK does not model.
   * `transactionRequestBytes` is a serialized TransactionRequest;
   * `proposalType` is a free-form, non-empty label that must not collide with a
   * built-in type. The integration keeps its own recipe to execute later via
   * `prepareCustomExecution`.
   */
  async createCustomProposal(
    transactionRequestBytes: Uint8Array,
    proposalType: string,
    options: CreateProposalOptions = {},
  ): Promise<Proposal> {
    return this.pushDraft(await this.draftCustom(transactionRequestBytes, proposalType, options), builtHere(options));
  }

  private async draftCustom(
    transactionRequestBytes: Uint8Array,
    proposalType: string,
    options: CreateProposalOptions = {},
  ): Promise<ProposalDraft> {
    await this.refreshConfigFromStore();
    assertProposalOptionsBag('createCustomProposal', options);
    this.assertKeySchemeMatches();
    const label = proposalType.trim().toLowerCase();
    if (label.length === 0) {
      throw new Error('proposalType must not be empty');
    }
    if (!/^[a-z0-9_]+$/.test(label)) {
      throw new Error(
        `proposalType '${label}' must be lowercase snake_case ([a-z0-9_]): no spaces, hyphens, or other characters`,
      );
    }
    if (BUILTIN_PROPOSAL_TYPES.has(label)) {
      throw new Error(
        `'${label}' is a built-in proposal type; use the typed proposal API instead`,
      );
    }

    const request = deserializeTransactionRequest(transactionRequestBytes);
    const proposalLabel = await this.resolveProposalLabel('createCustomProposal', options);
    const transactionRequest = await attachmentFor(this.executionMode, () => transactionRequestBytes);
    const { summaryBase64, boundBlockNum } = await this.deriveProposalSummary(request);

    const metadata: ProposalMetadata = {
      boundBlockNum,
      proposalType: 'custom',
      description: '',
      rawProposalType: label,
      requiredSignatures: this.getEffectiveThreshold('custom'),
    };

    return { ...proposalLabel, txSummaryBase64: summaryBase64, metadata, transactionRequest };
  }

  /**
   * Assemble the validated execution advice (cosigner signatures + GUARDIAN
   * acknowledgment) for a ready custom proposal, so an integration can rebuild
   * its transaction with its own recipe and submit.
   *
   * `transactionRequestBytes` is the serialized transaction request; it is used only to verify
   * (binding check) that it reproduces the signed commitment, before the
   * acknowledgment is requested. Returns the advice the integration folds into
   * its rebuilt transaction (`builder.extendAdviceMap(advice)`).
   */
  async prepareCustomExecution(
    proposalId: string,
    transactionRequestBytes: Uint8Array,
  ): Promise<AdviceMap> {
    const normalizedProposalId = normalizeHexWord(proposalId);
    // The binding probe re-executes the producer's request at the store's sync height.
    await this.syncChain();
    const storeAccount = await this.getStoreAccount();
    this.adoptConfigFromAccount(storeAccount);
    const localCommitment = normalizeHexWord(storeAccount.to_commitment().toHex());
    const delta = await this.guardian.getDeltaProposal(this._accountId, normalizedProposalId);
    const existing = this.getLocalProposal(proposalId);
    const proposal = this.proposalFactory().fromDelta(
      delta,
      normalizedProposalId,
      existing?.metadata,
      existing?.signatures ?? [],
    );

    if (proposal.metadata.proposalType !== 'custom') {
      throw new Error(
        'prepareCustomExecution is only for custom proposals; use executeProposal for built-in types',
      );
    }

    const effectiveThreshold = this.getEffectiveThreshold('custom');
    const signaturesForExecution = this.approvalsUnderStoredSchemes(
      new ProposalSignatures(
        proposal.signatures,
        this.signerCommitments,
        `Invalid proposal signatures for ${proposalId}`,
      ).entries(),
    );
    if (signaturesForExecution.length < effectiveThreshold) {
      throw new Error(
        `Proposal is not ready for execution: have ${signaturesForExecution.length} of ${effectiveThreshold} required signatures.`,
      );
    }
    assertExecutesOnPinnedBase(proposalId, localCommitment, delta.prevCommitment);

    const txSummary = TransactionSummary.deserialize(
      base64ToUint8Array(delta.deltaPayload.txSummary.data),
    );
    this.requireProposalBoundBlockNum(proposal.id, proposal.metadata, txSummary);
    const signedCommitmentHex = normalizeHexWord(txSummary.toCommitment().toHex());

    const bindingRequest = deserializeTransactionRequest(transactionRequestBytes);

    const derived = await executeForSummaryAtTip(this.midenClient, this._accountId, bindingRequest);
    const derivedCommitmentHex = normalizeHexWord(derived.toCommitment().toHex());
    if (derivedCommitmentHex !== signedCommitmentHex) {
      throw new Error(
        `Custom proposal binding mismatch: expected ${signedCommitmentHex}, got ${derivedCommitmentHex}`,
      );
    }

    await this.assertApprovalNotExpired(proposalId, txSummary);

    return this.assembleCustomAdvice(
      proposalId,
      signaturesForExecution,
      signedCommitmentHex,
      delta,
    );
  }

  /**
   * The approvals made under the scheme the account stores for their signer.
   * The auth procedure verifies an approver under that scheme alone, and
   * GUARDIAN's push gate counts nothing else, so an approval under the other
   * scheme is skipped rather than counted toward the threshold or passed as
   * advice. The Rust SDK's `collect_signature_advice` (#549) does the same.
   */
  private approvalsUnderStoredSchemes(
    approvals: ProposalSignatureEntry[],
  ): ProposalSignatureEntry[] {
    return approvals.filter((approval) => {
      const scheme = storedSchemeOf(this.signers, approval.signerId);
      if (scheme === approval.signature.scheme) {
        return true;
      }
      console.warn(
        `skipping the approval of ${approval.signerId}: it is made under ` +
          `'${approval.signature.scheme}', but the account stores the signer under ` +
          `'${scheme ?? 'no scheme'}'`,
      );
      return false;
    });
  }

  private buildCosignerAdviceEntry(
    cosignerSig: ProposalSignatureEntry,
    signerCommitment: Word,
    txCommitmentHex: string,
  ): { key: Word; values: Felt[] } {
    const approval = cosignerSig.signature;
    const txCommitment = Word.fromHex(txCommitmentHex);
    if (approval.scheme === 'ecdsa' && approval.messageFormat === 'eip712') {
      if (!approval.publicKey) {
        throw new Error(`ECDSA proposal signature for ${cosignerSig.signerId} is missing publicKey`);
      }
      return buildEip712SignatureAdviceEntry(
        signerCommitment,
        txCommitment,
        approval.signature,
        approval.publicKey,
      );
    }

    const signature = Signature.deserialize(
      signatureHexToBytes(approval.signature, approval.scheme),
    );
    if (approval.scheme === 'ecdsa' && approval.publicKey) {
      assertEcdsaSignatureRecoverable(approval.signature, txCommitmentHex, approval.publicKey);
    }
    return buildSignatureAdviceEntry(signerCommitment, txCommitment, signature);
  }

  private async assembleCustomAdvice(
    proposalId: string,
    signaturesForExecution: ProposalSignatureEntry[],
    normalizedTxCommitmentHex: string,
    delta: DeltaObject,
  ): Promise<AdviceMap> {
    const normalizedSignerCommitments = new Set(
      this.signerCommitments.map((commitment) => normalizeHexWord(commitment)),
    );
    const adviceMap = new AdviceMap();
    const adviceMapKeys = new Set<string>();
    const createTxCommitmentWord = (): Word => Word.fromHex(normalizedTxCommitmentHex);

    for (const cosignerSig of signaturesForExecution) {
      let signerCommitmentHex = normalizeHexWord(cosignerSig.signerId);
      const ecdsaPublicKey =
        cosignerSig.signature.scheme === 'ecdsa' ? cosignerSig.signature.publicKey : undefined;

      if (cosignerSig.signature.scheme === 'ecdsa') {
        if (!ecdsaPublicKey) {
          throw new Error(
            `ECDSA proposal signature for ${signerCommitmentHex} is missing publicKey`,
          );
        }
        const derivedCommitment = tryComputeEcdsaCommitmentHex(ecdsaPublicKey);
        if (derivedCommitment && derivedCommitment !== signerCommitmentHex) {
          if (!normalizedSignerCommitments.has(derivedCommitment)) {
            throw new Error(
              `ECDSA public key commitment mismatch: derived commitment ${derivedCommitment} is not in signerCommitments.`,
            );
          }
          signerCommitmentHex = derivedCommitment;
        }
      }

      const signerCommitment = Word.fromHex(signerCommitmentHex);
      const { key, values } = this.buildCosignerAdviceEntry(
        cosignerSig, signerCommitment, normalizedTxCommitmentHex,
      );
      const keyHex = normalizeHexWord(key.toHex());
      if (adviceMapKeys.has(keyHex)) {
        throw new Error(`Duplicate advice-map key detected for proposal ${proposalId}`);
      }
      adviceMapKeys.add(keyHex);
      adviceMap.insert(key, new FeltArray(values));
    }

    await this.relayCollectedApprovals(normalizeHexWord(proposalId), signaturesForExecution, delta);
    const executionDelta = { ...delta, deltaPayload: delta.deltaPayload.txSummary };
    const pushResult = await this.guardian.pushDelta(executionDelta);
    const ackSigHex = pushResult.ackSig;
    if (!ackSigHex) {
      throw new Error('GUARDIAN did not return acknowledgment signature');
    }

    const guardianCommitment = Word.fromHex(normalizeHexWord(this.guardianCommitment));
    const ackScheme = (pushResult.ackScheme as 'ecdsa' | 'falcon') || this.guardianScheme;
    const ackPubkey = pushResult.ackPubkey || this.guardianPublicKey;
    if (ackScheme === 'ecdsa' && !ackPubkey) {
      throw new Error('GUARDIAN acknowledgment is missing ECDSA public key');
    }
    if (ackScheme === 'ecdsa' && ackPubkey) {
      const derivedCommitment = tryComputeEcdsaCommitmentHex(ackPubkey);
      if (derivedCommitment && derivedCommitment !== normalizeHexWord(this.guardianCommitment)) {
        throw new Error('GUARDIAN public key commitment mismatch');
      }
    }
    const ackSigBytes = signatureHexToBytes(ackSigHex, ackScheme);
    const ackSignature = Signature.deserialize(ackSigBytes);
    if (ackScheme === 'ecdsa' && ackPubkey) {
      assertEcdsaSignatureRecoverable(ackSigHex, normalizedTxCommitmentHex, ackPubkey);
    }
    const { key: ackKey, values: ackValues } = buildSignatureAdviceEntry(
      guardianCommitment,
      createTxCommitmentWord(),
      ackSignature,
    );
    const ackKeyHex = normalizeHexWord(ackKey.toHex());
    if (adviceMapKeys.has(ackKeyHex)) {
      throw new Error(
        `Duplicate advice-map key detected for GUARDIAN acknowledgment in proposal ${proposalId}`,
      );
    }
    adviceMapKeys.add(ackKeyHex);
    adviceMap.insert(ackKey, new FeltArray(ackValues));

    return adviceMap;
  }

  private getLocalProposal(proposalId: string): Proposal | undefined {
    const normalizedProposalId = normalizeHexWord(proposalId);
    return this.proposals.get(proposalId) ?? this.proposals.get(normalizedProposalId);
  }

  /**
   * Relay locally collected approvals (signatures imported from an exported
   * proposal document and verified into this client's cache) to GUARDIAN's
   * stored proposal. GUARDIAN acknowledges a multisig delta only when its
   * stored proposal carries a threshold of verified approvals (issue #524),
   * and off-channel approvals exist only in the document, so each one the
   * server does not yet hold is relayed through the signing endpoint before
   * the acknowledgement push. The endpoint credits an approval to the
   * cosigner its signature cryptographically verifies for, so any configured
   * signer may relay; an approval GUARDIAN already holds answers
   * `proposal_already_signed` and is skipped. A refusal with
   * `invalid_proposal_signature` is skipped too: a server without the gate
   * accepts only the caller's own approval and acknowledges the push without
   * the rest, and a server with it does not count the refused approval, so
   * the push itself reports a missing threshold.
   */
  private async relayCollectedApprovals(
    proposalId: string,
    signatures: ProposalSignatureEntry[],
    delta: DeltaObject,
  ): Promise<void> {
    const alreadyHeld = new Set(
      delta.status.status === 'pending'
        ? delta.status.cosignerSigs.map((sig) => normalizeHexWord(sig.signerId))
        : [],
    );
    // The caller's own approval goes first: a server that credits every
    // approval to the request signer (before 0.18.1) then refuses the rest
    // as already signed instead of storing them under the caller.
    const caller = normalizeHexWord(this.signer.commitment);
    const ordered = [
      ...signatures.filter((entry) => normalizeHexWord(entry.signerId) === caller),
      ...signatures.filter((entry) => normalizeHexWord(entry.signerId) !== caller),
    ];
    for (const entry of ordered) {
      if (alreadyHeld.has(normalizeHexWord(entry.signerId))) {
        continue;
      }
      try {
        const stored = await this.guardian.signDeltaProposal({
          accountId: this._accountId,
          commitment: proposalId,
          signature: entry.signature,
        });
        assertApprovalCreditedToItsSigner(stored, entry);
      } catch (error) {
        if (error instanceof GuardianHttpError && error.code === 'proposal_already_signed') {
          continue;
        }
        if (error instanceof GuardianHttpError && error.code === 'invalid_proposal_signature') {
          console.warn(
            `GUARDIAN refused the relayed approval of ${entry.signerId}; a server without the ` +
              'multisig push gate accepts only your own approval, otherwise the push reports ' +
              'a missing threshold',
            error,
          );
          continue;
        }
        throw error;
      }
    }
  }

  /**
   * The returned request declares the block the signed summary binds, and
   * executes at the chain tip.
   */
  private async prepareProposalExecution(proposalId: string): Promise<{
    finalRequest: TransactionRequest;
    metadata: ProposalMetadata;
    proposal: Proposal;
    /** The account state the request was built on: this client's record. */
    executedBase: string;
    /**
     * A switch_guardian proposal as the pre-switch GUARDIAN serves it, or
     * `undefined` for another type or when that GUARDIAN does not serve it.
     */
    servedSwitch: DeltaObject | undefined;
    /** The verified approvals the request carries. */
    approvals: ProposalSignatureEntry[];
  }> {
    const proposal = this.getLocalProposal(proposalId);
    if (!proposal) {
      throw new Error(`Proposal not found: ${proposalId}`);
    }

    this.proposalFactory().assertAccountId(proposal.accountId);
    // Verification and execution run at the store's sync height.
    await this.syncChain();
    await this.verifyProposalMetadataBinding(proposal);
    const storeAccount = await this.getStoreAccount();
    this.adoptConfigFromAccount(storeAccount);
    const localCommitment = normalizeHexWord(storeAccount.to_commitment().toHex());

    const metadata = proposal.metadata;
    // Reject custom proposals before any advice assembly or GUARDIAN ack push:
    // the SDK cannot rebuild an opaque custom transaction, and the rejection
    // must stay side-effect free (mirrors the Rust early guard in execute_proposal).
    if (metadata.proposalType === 'custom') {
      throw new Error(
        'Cannot execute a custom proposal via executeProposal; use prepareCustomExecution to ' +
          'get the cosigner + GUARDIAN advice, then submitTransaction with your rebuilt request (issue #266).',
      );
    }
    // The final rebuild resolves a signer update's targets against the
    // approvers just adopted. Resolve them here too, so a scheme refusal comes
    // before the approvals are relayed and the delta is pushed.
    if (
      metadata.proposalType === 'add_signer' ||
      metadata.proposalType === 'remove_signer' ||
      metadata.proposalType === 'change_threshold'
    ) {
      resolveTargetSigners(
        metadata.targetSignerCommitments,
        metadata.targetSignerSchemes,
        this.signers,
      );
    }
    const effectiveThreshold = this.getEffectiveThreshold(metadata.proposalType);
    const signatureContext = `Invalid proposal signatures for ${proposalId}`;
    const signaturesForExecution = this.approvalsUnderStoredSchemes(
      new ProposalSignatures(
        proposal.signatures,
        this.signerCommitments,
        signatureContext,
      ).entries(),
    );

    if (signaturesForExecution.length < effectiveThreshold) {
      throw new Error('Proposal is not ready for execution. Still pending signatures.');
    }

    const isSwitchGuardian = metadata.proposalType === 'switch_guardian';
    const normalizedProposalId = normalizeHexWord(proposal.id);

    let txSummaryBase64: string;
    let delta: DeltaObject | undefined;

    if (isSwitchGuardian) {
      txSummaryBase64 = proposal.txSummary;
      delta = await this.servedSwitchProposal(normalizedProposalId);
    } else {
      delta = await this.guardian.getDeltaProposal(this._accountId, normalizedProposalId);
      txSummaryBase64 = delta.deltaPayload.txSummary.data;
    }
    const executedBase = delta
      ? assertExecutesOnPinnedBase(proposalId, localCommitment, delta.prevCommitment)
      : localCommitment;

    const txSummaryBytes = base64ToUint8Array(txSummaryBase64);
    const txSummary = TransactionSummary.deserialize(txSummaryBytes);
    const saltHex = this.requireProposalSaltHex(proposalId, metadata);
    const txCommitmentHex = txSummary.toCommitment().toHex();
    const normalizedTxCommitmentHex = normalizeHexWord(txCommitmentHex);

    // This summary was re-fetched from GUARDIAN, not taken from the verified proposal:
    // `ensureProposalCommitmentMatchesSummary` pins the CACHED `proposal.txSummary` to the
    // id, and nothing pinned this one. It goes on to key the advice map and drive the
    // rebuild, so an unrelated summary served here would have signatures collected against
    // one transaction and advice assembled for another. On an ECDSA roster the
    // recoverability check would notice; on a Falcon roster nothing else compares them.
    if (normalizedTxCommitmentHex !== normalizeHexWord(proposalId)) {
      throw new Error(
        `Proposal ${proposalId} tx_summary commitment ${normalizedTxCommitmentHex} ` +
          'does not match the proposal id it belongs to',
      );
    }

    await this.assertApprovalNotExpired(proposalId, txSummary);

    const normalizedSignerCommitments = new Set(
      this.signerCommitments.map((commitment) => normalizeHexWord(commitment)),
    );
    const adviceMap = new AdviceMap();
    const adviceMapKeys = new Set<string>();
    const createTxCommitmentWord = (): Word => Word.fromHex(normalizedTxCommitmentHex);

    for (const cosignerSig of signaturesForExecution) {
      let signerCommitmentHex = normalizeHexWord(cosignerSig.signerId);
      const ecdsaPublicKey =
        cosignerSig.signature.scheme === 'ecdsa'
          ? cosignerSig.signature.publicKey
          : undefined;

      if (cosignerSig.signature.scheme === 'ecdsa') {
        if (!ecdsaPublicKey) {
          throw new Error(
            `ECDSA proposal signature for ${signerCommitmentHex} is missing publicKey`,
          );
        }

        const derivedCommitment = tryComputeEcdsaCommitmentHex(ecdsaPublicKey);
        if (derivedCommitment && derivedCommitment !== signerCommitmentHex) {
          if (!normalizedSignerCommitments.has(derivedCommitment)) {
            throw new Error(
              `ECDSA public key commitment mismatch: derived commitment ${derivedCommitment} is not in signerCommitments.`,
            );
          }
          signerCommitmentHex = derivedCommitment;
        }
      }

      const signerCommitment = Word.fromHex(signerCommitmentHex);
      const { key, values } = this.buildCosignerAdviceEntry(
        cosignerSig, signerCommitment, normalizedTxCommitmentHex,
      );
      const keyHex = normalizeHexWord(key.toHex());
      if (adviceMapKeys.has(keyHex)) {
        throw new Error(`Duplicate advice-map key detected for proposal ${proposalId}`);
      }
      adviceMapKeys.add(keyHex);
      adviceMap.insert(key, new FeltArray(values));
    }

    if (!isSwitchGuardian && delta) {
      await this.relayCollectedApprovals(normalizedProposalId, signaturesForExecution, delta);
      const executionDelta = {
        ...delta,
        deltaPayload: delta.deltaPayload.txSummary,
      };

      const pushResult = await this.guardian.pushDelta(executionDelta);
      const ackSigHex = pushResult.ackSig;
      if (!ackSigHex) {
        throw new Error('GUARDIAN did not return acknowledgment signature');
      }

      const guardianCommitment = Word.fromHex(normalizeHexWord(this.guardianCommitment));
      const ackScheme = (pushResult.ackScheme as 'ecdsa' | 'falcon') || this.guardianScheme;
      const ackPubkey = pushResult.ackPubkey || this.guardianPublicKey;
      if (ackScheme === 'ecdsa' && !ackPubkey) {
        throw new Error('GUARDIAN acknowledgment is missing ECDSA public key');
      }
      if (ackScheme === 'ecdsa' && ackPubkey) {
        const derivedCommitment = tryComputeEcdsaCommitmentHex(ackPubkey);
        if (derivedCommitment && derivedCommitment !== normalizeHexWord(this.guardianCommitment)) {
          throw new Error('GUARDIAN public key commitment mismatch');
        }
      }
      const ackSigBytes = signatureHexToBytes(ackSigHex, ackScheme);
      const ackSignature = Signature.deserialize(ackSigBytes);
      if (ackScheme === 'ecdsa' && ackPubkey) {
        assertEcdsaSignatureRecoverable(ackSigHex, normalizedTxCommitmentHex, ackPubkey);
      }
      const { key: ackKey, values: ackValues } = buildSignatureAdviceEntry(
        guardianCommitment,
        createTxCommitmentWord(),
        ackSignature,
      );
      const ackKeyHex = normalizeHexWord(ackKey.toHex());
      if (adviceMapKeys.has(ackKeyHex)) {
        throw new Error(`Duplicate advice-map key detected for GUARDIAN acknowledgment in proposal ${proposalId}`);
      }
      adviceMapKeys.add(ackKeyHex);
      adviceMap.insert(ackKey, new FeltArray(ackValues));
    }

    if (metadata.proposalType === 'switch_guardian') {
      await this.verifyGuardianEndpointCommitment(metadata.newGuardianEndpoint, metadata.newGuardianPubkey);
    }

    const binding = proposalRequestBinding(
      txSummary,
      this.requireProposalBoundBlockNum(proposalId, metadata, txSummary),
      saltHex,
    );
    // A switch_guardian proposal is verified without a rebuild, so this may be
    // the first time this client needs the chain at the bound block.
    await this.syncToBoundBlock(binding.boundBlockNum);
    const finalRequest = await this.buildTransactionRequestFromMetadata(
      metadata,
      binding,
      adviceMap,
    );
    return {
      finalRequest,
      metadata,
      proposal,
      executedBase,
      servedSwitch: isSwitchGuardian ? delta : undefined,
      approvals: signaturesForExecution,
    };
  }

  /**
   * A switch_guardian proposal as the pre-switch GUARDIAN serves it, so the
   * state it pinned the proposal to is checked as for every other type, or
   * `undefined` when that GUARDIAN does not serve it. Not holding the
   * proposal (one made offline) is the designed offline case. Any other
   * failure, whether the GUARDIAN is unreachable or answers with an error
   * (an authentication failure, a paused or released account, rate limiting,
   * a server fault), is warned about. In every one of those cases the switch
   * then executes from its cached summary without the check: rotating away
   * from a GUARDIAN that is down or refusing service is what the switch
   * exists for, so that GUARDIAN cannot be what blocks it.
   */
  private async servedSwitchProposal(normalizedProposalId: string): Promise<DeltaObject | undefined> {
    try {
      return await this.guardian.getDeltaProposal(this._accountId, normalizedProposalId);
    } catch (error) {
      if (error instanceof GuardianHttpError && error.code === 'proposal_not_found') {
        return undefined;
      }
      console.warn(
        'The pre-switch GUARDIAN did not serve the switch proposal; executing it without ' +
          'checking the state it was pinned to',
        error,
      );
      return undefined;
    }
  }

  /**
   * Export a proposal for offline signing
   */
  async exportProposal(proposalId: string): Promise<ExportedProposal> {
    const delta = await this.guardian.getDeltaProposal(this._accountId, proposalId);
    const existingProposal = this.proposals.get(proposalId);
    const proposal = this.proposalFactory().fromDelta(
      delta,
      proposalId,
      existingProposal?.metadata,
      existingProposal?.signatures ?? [],
    );

    const signatures =
      delta.status.status === 'pending'
        ? delta.status.cosignerSigs.map((s) => ({
            commitment: s.signerId,
            signatureHex: s.signature.signature,
            scheme: s.signature.scheme,
            publicKey: s.signature.scheme === 'ecdsa' ? s.signature.publicKey : undefined,
            ...(s.signature.scheme === 'ecdsa' && s.signature.messageFormat
              ? { messageFormat: s.signature.messageFormat } : {}),
            timestamp: s.timestamp,
          }))
        : [];

    return {
      accountId: delta.accountId,
      nonce: delta.nonce,
      commitment: proposalId,
      txSummaryBase64: delta.deltaPayload.txSummary.data,
      signatures,
      metadata: proposal.metadata,
    };
  }

  /**
   * Export a proposal to JSON for side-channel sharing.
   *
   * @param proposalId - The proposal commitment/ID
   * @returns JSON string that can be shared and imported by other signers
   */
  exportProposalToJson(proposalId: string): string {
    const proposal = this.proposals.get(proposalId);
    if (!proposal) {
      throw new Error(`Proposal not found in local cache: ${proposalId}`);
    }

    const exported: ExportedProposal = {
      accountId: proposal.accountId,
      nonce: proposal.nonce,
      commitment: proposal.id,
      txSummaryBase64: proposal.txSummary,
      signatures: proposal.signatures.map((s) => ({
        commitment: s.signerId,
        signatureHex: s.signature.signature,
        scheme: s.signature.scheme,
        publicKey: s.signature.scheme === 'ecdsa' ? s.signature.publicKey : undefined,
        ...(s.signature.scheme === 'ecdsa' && s.signature.messageFormat
          ? { messageFormat: s.signature.messageFormat } : {}),
        timestamp: s.timestamp,
      })),
      metadata: proposal.metadata,
    };

    return JSON.stringify(exported, null, 2);
  }

  /**
   * Import a proposal from JSON (exported via exportProposalToJson).
   *
   * @param json - JSON string from exportProposalToJson
   * @returns The imported proposal
   */
  async importProposal(json: string): Promise<Proposal> {
    const exported: ExportedProposal = JSON.parse(json);
    if (!exported.accountId || !exported.txSummaryBase64 || !exported.commitment || !exported.metadata) {
      throw new Error('Invalid proposal JSON: missing required fields');
    }

    // Verification re-executes every built-in type at the store's sync height.
    if (exported.metadata.proposalType !== 'custom') {
      await this.syncChain();
    }
    await this.refreshConfigFromStore();
    const verified = this.proposalFactory().fromExported(exported);
    await this.verifyProposalMetadataBinding(verified);
    await this.refreshConfigFromStore();
    const proposal = {
      ...this.proposalFactory().fromExported(exported),
      verification: verified.verification,
    };
    this.proposals.set(proposal.id, proposal);

    return proposal;
  }

  /**
   * Sign an imported proposal and return updated JSON for sharing..
   *
   * @param proposalId - The proposal commitment/ID
   * @returns Updated JSON string with the new signature included
   */
  async signProposalOffline(proposalId: string): Promise<string> {
    const normalizedProposalId = normalizeHexWord(proposalId);
    const proposal = this.proposals.get(proposalId) ?? this.proposals.get(normalizedProposalId);
    if (!proposal) {
      throw new Error(`Proposal not found: ${proposalId}`);
    }
    this.proposalFactory().assertAccountId(proposal.accountId);
    // Verification re-executes every built-in type at the store's sync height.
    if (proposal.metadata?.proposalType !== 'custom') {
      await this.syncChain();
    }
    const commitmentToSign = await this.verifyProposalMetadataBinding(proposal);
    await this.refreshConfigFromStore();
    this.assertKeySchemeMatches();

    const localSignatureContext = `Invalid local proposal signatures for ${proposalId}`;
    const existingSignatures = new ProposalSignatures(
      proposal.signatures,
      this.signerCommitments,
      localSignatureContext,
    );
    let signerCommitment: string;
    try {
      signerCommitment = normalizeSignerCommitment(this.signer.commitment);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      throw new Error(`Invalid local signer commitment: ${message}`);
    }

    // Check if already signed
    const alreadySigned = existingSignatures.hasSigner(signerCommitment);
    if (alreadySigned) {
      throw new Error('You have already signed this proposal');
    }

    // Sign the commitment
    const signature = await buildGuardianSignatureFromSigner(this.signer, commitmentToSign);

    // Add signature to local proposal
    const signatures = [
      ...existingSignatures.entries(),
      {
        signerId: signerCommitment,
        signature,
        timestamp: new Date().toISOString(),
      },
    ];
    const canonicalizedSignatures = new ProposalSignatures(
      signatures,
      this.signerCommitments,
      localSignatureContext,
    ).entries();
    const proposalType = proposal.metadata?.proposalType;
    const signaturesRequired = proposalType
      ? this.getEffectiveThreshold(proposalType)
      : this.threshold;
    // A fresh object rather than an in-place write: a sync that snapshotted
    // the cache before this signature tells the two apart by identity.
    this.proposals.set(proposal.id, {
      ...proposal,
      signatures: canonicalizedSignatures,
      status: canonicalizedSignatures.length >= signaturesRequired ? 'ready' : 'pending',
    });

    // Return updated JSON
    return this.exportProposalToJson(proposal.id);
  }

  private ensureProposalCommitmentMatchesSummary(proposal: Proposal): string {
    const proposalId = normalizeHexWord(proposal.id);
    const txSummaryCommitment = normalizeHexWord(
      computeCommitmentFromTxSummary(proposal.txSummary)
    );
    if (proposalId !== txSummaryCommitment) {
      throw new Error(
        `Invalid proposal: id ${proposal.id} does not match tx_summary commitment ${txSummaryCommitment}`
      );
    }
    return txSummaryCommitment;
  }

  /**
   * Verifies that a proposal's metadata reconstructs its signed summary
   * commitment and records the outcome in {@link Proposal.verification}:
   * `verified`, or `failed` with the message and whether the failure looked
   * transient. Rethrows the failure so strict callers keep failing closed
   * while `syncProposals` keeps going with the outcome recorded.
   */
  private async verifyProposalMetadataBinding(
    proposal: Proposal,
    syncChain?: () => Promise<void>,
  ): Promise<string> {
    try {
      const commitment = await this.checkProposalMetadataBinding(proposal, syncChain);
      proposal.verification = { status: 'verified' };
      return commitment;
    } catch (error) {
      proposal.verification = {
        status: 'failed',
        retryable: isTransientRpcError(error) || isStaleChainError(error),
        message: error instanceof Error ? error.message : String(error),
      };
      throw error;
    }
  }

  private async checkProposalMetadataBinding(
    proposal: Proposal,
    syncChain?: () => Promise<void>,
  ): Promise<string> {
    const txSummaryCommitment = this.ensureProposalCommitmentMatchesSummary(proposal);
    const summary = TransactionSummary.deserialize(base64ToUint8Array(proposal.txSummary));
    const boundBlockNum = this.requireProposalBoundBlockNum(proposal.id, proposal.metadata, summary);

    if (proposal.metadata.proposalType === 'custom') {
      // Custom proposals have no per-type reconstruction recipe; the id and
      // bound-block checks above are the only available integrity guarantee
      // for an opaque proposal.
      return txSummaryCommitment;
    }

    // The salt check needs no re-execution, so it runs for every built-in
    // type, switch_guardian included (as in the Rust SDK).
    const binding = proposalRequestBinding(
      summary,
      boundBlockNum,
      this.requireProposalSaltHex(proposal.id, proposal.metadata),
    );
    if (summarySaltHex(summary) !== binding.saltHex) {
      throw new Error(
        `Invalid proposal: metadata salt does not match the salt bound into the tx_summary for ${proposal.id}`,
      );
    }

    if (proposal.metadata.proposalType === 'switch_guardian') {
      // Re-execution would mutate the WASM account twice. The proposal ID,
      // the salt above and the guardian endpoint commitment provide the
      // binding checks for this type.
      return txSummaryCommitment;
    }

    if (await this.holdsRecordedExecution(proposal)) {
      return txSummaryCommitment;
    }

    // The rebuild reads the chain's fee faucet from the synced protocol
    // configuration and executes at the tip, so the store has to have synced
    // to the block the summary binds; a cosigner that has only just loaded
    // the account has not.
    await this.syncToBoundBlock(binding.boundBlockNum, syncChain);

    // A consume-notes summary commits to *authenticated* consumption (see
    // ensureNotesAuthenticated), which miden-client decides from this store
    // alone. Put the store in that mode before the rebuild, or a cosigner
    // that never held these notes reproduces a different commitment.
    if (
      proposal.metadata.proposalType === 'consume_notes' &&
      proposal.metadata.metadataVersion === CONSUME_NOTES_METADATA_VERSION_V2
    ) {
      await this.ensureNotesAuthenticated(decodeEmbeddedConsumeNotes(proposal.metadata));
    }

    const request = await this.buildTransactionRequestFromMetadata(proposal.metadata, binding);
    const reconstructed = await executeForSummaryAtTip(this.midenClient, this._accountId, request);
    const reconstructedCommitment = normalizeHexWord(reconstructed.toCommitment().toHex());

    if (reconstructedCommitment !== txSummaryCommitment) {
      throw new Error(`Invalid proposal: metadata does not match tx_summary for ${proposal.id}`);
    }

    return txSummaryCommitment;
  }

  /**
   * Reads a proposal's salt. Throws when absent, because there is nothing to fall
   * back to.
   *
   * The salt goes into the request's multisig auth args and the summary binds it in
   * its user params, so `summarySalt(summary)` reads the value the cosigners signed
   * over. It is not a substitute for this field: a request has to be rebuilt before
   * any summary exists, and a proposal GUARDIAN serves may pair a summary with
   * metadata that names another salt, which the binding check reports by name.
   */
  private requireProposalSaltHex(proposalId: string, metadata: ProposalMetadata): string {
    const saltHex: unknown = metadata.saltHex;

    if (saltHex === undefined || saltHex === null || saltHex === '') {
      throw new Error(
        `Proposal ${proposalId} has no salt; its request cannot be rebuilt without the ` +
          'salt its auth args and signed summary bind',
      );
    }

    // GUARDIAN serves this field and the response is cast, not parsed, so everything
    // below is untrusted input. A truthiness test is not enough: `normalizeHexWord`
    // left-pads, so `'0x'` and `'0X'` are truthy and pad to the ZERO word -- a salt
    // nobody chose, which rebuilds a different request and reports itself as a summary
    // mismatch. A non-string throws out of the hex helpers instead, and an unbounded
    // string is a logging hazard the error type already guards against.
    if (typeof saltHex !== 'string') {
      throw new ProposalSaltMalformedError({
        proposalId,
        saltHex,
        reason: `expected a hex string, got ${typeof saltHex}`,
      });
    }
    const digits = saltHex.replace(/^0[xX]/, '');
    if (digits.length === 0 || digits.length > MAX_SALT_HEX_DIGITS || !/^[0-9a-fA-F]+$/.test(digits)) {
      throw new ProposalSaltMalformedError({
        proposalId,
        saltHex,
        reason:
          digits.length === 0
            ? 'a hex prefix with no digits is the zero word, not a salt'
            : `expected 1 to ${MAX_SALT_HEX_DIGITS} hex digits`,
      });
    }

    return saltHex;
  }

  /**
   * The block a proposal's signed summary binds, read from the summary as the
   * Rust SDK does.
   *
   * GUARDIAN serves `boundBlockNum` unsigned and the response is cast, not
   * parsed. An absent value, from a proposal a 0.18.0 client made, is accepted;
   * a legacy `chainAnchor` is not read. A present value has to be a block
   * number equal to the summary's, for every proposal type, so a wrong one is
   * refused by name before anything executes or is signed.
   *
   * @throws BoundBlockMismatchError when the served value names another block.
   */
  private requireProposalBoundBlockNum(
    proposalId: string,
    metadata: ProposalMetadata,
    summary: TransactionSummary,
  ): number {
    const declared = this.servedBoundBlockNum(proposalId, metadata);
    const boundBlockNum = summaryBoundBlockNum(summary);
    if (declared !== undefined && declared !== boundBlockNum) {
      throw new BoundBlockMismatchError({
        proposalId,
        declaredBoundBlockNum: declared,
        boundBlockNum,
      });
    }
    return boundBlockNum;
  }

  /** The served `boundBlockNum`, `undefined` when absent; throws when malformed. */
  private servedBoundBlockNum(proposalId: string, metadata: ProposalMetadata): number | undefined {
    const boundBlockNum: unknown = metadata.boundBlockNum;
    if (boundBlockNum === undefined || boundBlockNum === null) {
      return undefined;
    }
    if (
      typeof boundBlockNum !== 'number' ||
      !Number.isInteger(boundBlockNum) ||
      boundBlockNum < 0 ||
      boundBlockNum > MAX_BLOCK_NUM
    ) {
      throw new Error(
        `Proposal ${proposalId} has a malformed boundBlockNum '${String(boundBlockNum)}': ` +
          `expected an integer between 0 and ${MAX_BLOCK_NUM}`,
      );
    }
    return boundBlockNum;
  }

  /**
   * An expired approval aborts in the auth procedure only at execution.
   * The summary carries the deadline, so callers check it against the sync
   * height before assembling advice or requesting the GUARDIAN ack.
   */
  private async assertApprovalNotExpired(
    proposalId: string,
    summary: TransactionSummary,
  ): Promise<void> {
    const expirationBlockNum = summaryApprovalExpirationBlockNum(summary);
    if (expirationBlockNum === undefined) {
      return;
    }
    const syncHeight = await this.midenClient.getSyncHeight();
    if (syncHeight >= expirationBlockNum) {
      throw new Error(
        `Proposal ${proposalId} approval expired at block ${expirationBlockNum}; the chain is at ` +
          `block ${syncHeight}, so the collected signatures no longer authorize it`,
      );
    }
  }

  /**
   * Rebuilds a proposal's request from its metadata under `binding`, so the
   * summary it produces is the one the cosigners signed.
   */
  private async buildTransactionRequestFromMetadata(
    metadata: ProposalMetadata,
    binding: ProposalRequestBinding,
    signatureAdviceMap?: AdviceMap,
  ): Promise<TransactionRequest> {
    // The builders read `.toHex()` and allocate their own Word, so this handle
    // stays ours; without the release it leaks once per rebuild.
    const salt = Word.fromHex(binding.saltHex);
    try {
      return await this.buildTransactionRequestWithOptions(metadata, {
        accountId: this._accountId,
        boundBlockNum: binding.boundBlockNum,
        approvalExpirationDelta: binding.approvalExpirationDelta,
        transactionExpirationDelta: binding.transactionExpirationDelta,
        salt,
        signatureAdviceMap,
        signatureScheme: this.signer.scheme,
      });
    } finally {
      salt.free?.();
    }
  }

  private async buildTransactionRequestWithOptions(
    metadata: ProposalMetadata,
    requestOptions: MultisigRequestOptions,
  ): Promise<TransactionRequest> {
    switch (metadata.proposalType) {
      case 'add_signer':
      case 'remove_signer':
      case 'change_threshold': {
        // Against the approvers the account stores now, which the on-chain
        // update rewrites: a target that would change a kept approver's scheme
        // is refused before anything is signed or executed.
        const targetSigners = resolveTargetSigners(
          metadata.targetSignerCommitments,
          metadata.targetSignerSchemes,
          this.signers,
        );
        const { request } = await buildUpdateSignersTransactionRequest(
          this.midenClient,
          metadata.targetThreshold,
          targetSigners,
          requestOptions,
        );
        return request;
      }
      case 'switch_guardian': {
        // The proposal carries no scheme; every cosigner rebuilds it under the
        // GUARDIAN scheme the account stores, as its proposer built it.
        const { request } = await buildUpdateGuardianTransactionRequest(
          this.midenClient,
          metadata.newGuardianPubkey,
          { ...requestOptions, signatureScheme: this.guardianScheme },
        );
        return request;
      }
      case 'update_procedure_threshold': {
        const { request } = await buildUpdateProcedureThresholdTransactionRequest(
          this.midenClient,
          metadata.targetProcedure,
          metadata.targetThreshold,
          requestOptions,
        );
        return request;
      }
      case 'consume_notes': {
        // v1/v2 dispatch for issue #229 / FR-009.
        const version = metadata.metadataVersion;
        if (version === CONSUME_NOTES_METADATA_VERSION_V2) {
          const decoded = decodeEmbeddedConsumeNotes(metadata);
          const { request } = await buildConsumeNotesTransactionRequestFromNotes(
            this.midenClient,
            decoded,
            requestOptions,
          );
          return request;
        }
        if (version === undefined || version === 1) {
          if (!LEGACY_CONSUME_NOTES_ENABLED) {
            // Preserve explicit `1` vs absent so the error tells the
            // operator which legacy shape was rejected.
            throw new UnsupportedMetadataVersionError(version);
          }
          const { request } = await buildConsumeNotesTransactionRequest(
            this.midenClient,
            metadata.noteIds,
            requestOptions,
          );
          return request;
        }
        throw new UnsupportedMetadataVersionError(version);
      }
      case 'p2id': {
        const { request } = await buildP2idTransactionRequest(
          this.midenClient,
          this._accountId,
          metadata.recipientId,
          metadata.faucetId,
          BigInt(metadata.amount),
          {
            ...requestOptions,
            noteType: parseP2idNoteType(metadata.noteType),
            reclaimHeight: metadata.reclaimHeight,
            timelockHeight: metadata.timelockHeight,
          },
        );
        return request;
      }
      case 'custom':
        throw new Error(
          `Cannot build a transaction for a custom proposal type: ${metadata.rawProposalType ?? 'custom'}`,
        );
    }
  }

}

/**
 * Decodes a v2 `consume_notes` proposal's embedded notes, asserting each one
 * is the note its declared id names (spec 006 FR-007).
 */
function decodeEmbeddedConsumeNotes(metadata: ConsumeNotesProposalMetadata): Note[] {
  const embedded = metadata.notes ?? [];
  const noteIds = metadata.noteIds ?? [];
  if (embedded.length !== noteIds.length) {
    throw new NoteBindingMismatchError(
      `consume_notes v2: notes.length=${embedded.length} does not match noteIds.length=${noteIds.length}`,
    );
  }
  const decoded: Note[] = [];
  for (let i = 0; i < embedded.length; i++) {
    const note = noteFromBase64(embedded[i], Note);
    // Normalize both sides; matches the file's other hex comparisons.
    const embeddedId = normalizeHexWord(note.id().toString());
    const declaredId = normalizeHexWord(noteIds[i]);
    if (embeddedId !== declaredId) {
      throw new NoteBindingMismatchError(
        `consume_notes v2: notes[${i}] id ${embeddedId} != noteIds[${i}] ${declaredId}`,
      );
    }
    decoded.push(note);
  }
  return decoded;
}
