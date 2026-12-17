import { describe, it, expect, vi, beforeEach } from 'vitest';
import { MidenWalletSigner } from './miden-wallet.js';
import type {
  WalletCosignature,
  WalletGuardianAuthRequest,
  WalletProposalApprovalRequest,
  WalletSigningContext,
} from './miden-wallet.js';
import type { Signer } from '../types.js';
import { buildGuardianSignatureFromSigner } from '../multisig/signing.js';

vi.mock('@miden-sdk/miden-sdk', () => ({
  Word: {
    fromHex: vi.fn((hex: string) => ({
      toHex: () => hex,
      toFelts: () => [
        { asInt: () => 1n },
        { asInt: () => 2n },
        { asInt: () => 3n },
        { asInt: () => 4n },
      ],
    })),
  },
  AccountId: {
    fromHex: vi.fn(() => ({
      prefix: () => ({ asInt: () => BigInt(1) }),
      suffix: () => ({ asInt: () => BigInt(2) }),
    })),
  },
  Felt: vi.fn().mockImplementation(function (v: bigint) {
    return { value: v };
  }),
  FeltArray: vi.fn().mockImplementation(function (arr: any[]) {
    return arr;
  }),
  Rpo256: {
    hashElements: vi.fn().mockReturnValue({
      toHex: () => '0x' + 'bb'.repeat(32),
      toFelts: () => [
        { asInt: () => 10n },
        { asInt: () => 20n },
        { asInt: () => 30n },
        { asInt: () => 40n },
      ],
    }),
  },
}));


// The mocked SDK hashes everything to this word, so it is the digest of every request.
const DIGEST = '0x' + 'bb'.repeat(32);
const ACCOUNT = '0x' + 'aa'.repeat(15);
const PAYLOAD = { toBytes: () => new Uint8Array([1, 2, 3, 4]) } as never;
const GRANT = {
  signerCommitment: '0x' + '11'.repeat(32),
  sessionPublicKey: '0x02' + '22'.repeat(32),
  origin: 'https://app.example',
  issuedAt: 1_700_000_000,
  expiresAt: 1_700_003_600,
  guardianCommitment: '0x' + '33'.repeat(32),
  environment: 'testnet',
} as never;

function wallet(reply: Partial<WalletCosignature> = {}) {
  const cosignature = (signedCommitment: string): WalletCosignature => ({
    signature: '0x' + 'ab'.repeat(8),
    scheme: 'falcon',
    signedCommitment,
    ...reply,
  });
  return {
    signBytes: vi.fn(),
    requestGuardianAuth: vi.fn(async (request: WalletGuardianAuthRequest) => cosignature(request.digest)),
    requestProposalApproval: vi.fn(async (request: WalletProposalApprovalRequest) => cosignature(request.commitment)),
  } satisfies WalletSigningContext;
}

describe('MidenWalletSigner with a wallet that offers dedicated requests', () => {
  beforeEach(() => vi.clearAllMocks());

  it('authenticates an account request by naming it, not by sending a raw word', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, '0xcommitment', 'falcon', undefined, undefined, {
      guardianEndpoint: 'https://guardian.example',
    });

    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe('0x' + 'ab'.repeat(8));

    expect(w.requestGuardianAuth).toHaveBeenCalledWith({
      version: 1,
      kind: 'accountRequest',
      guardianEndpoint: 'https://guardian.example',
      signerCommitment: '0xcommitment',
      accountId: ACCOUNT,
      timestamp: 1_700_000_000,
      requestPayload: new Uint8Array([1, 2, 3, 4]),
      digest: DIGEST,
    });
    expect(w.signBytes).not.toHaveBeenCalled();
  });

  it('authenticates a request without a payload as an account request too', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, '0xcommitment', 'falcon');
    await signer.signAccountIdWithTimestamp(ACCOUNT, 1_700_000_000);
    expect(w.requestGuardianAuth).toHaveBeenCalledWith({
      version: 1,
      kind: 'accountRequest',
      signerCommitment: '0xcommitment',
      accountId: ACCOUNT,
      timestamp: 1_700_000_000,
      digest: DIGEST,
    });
  });

  it('names a lookup, a session grant and a revoke-all for what they are', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, '0xcommitment', 'falcon');
    const key = '0x' + '44'.repeat(32);

    await signer.signLookupMessage(key, 1_700_000_000_000);
    await signer.signSessionGrant(GRANT);
    await signer.signSessionRevokeAll(key, 1_700_000_000_001);

    expect(w.requestGuardianAuth.mock.calls.map(([request]) => request)).toEqual([
      { version: 1, kind: 'lookup', signerCommitment: '0xcommitment', keyCommitment: key, timestampMs: 1_700_000_000_000, digest: DIGEST },
      { version: 1, kind: 'sessionGrant', signerCommitment: '0xcommitment', grant: GRANT, digest: DIGEST },
      { version: 1, kind: 'sessionRevokeAll', signerCommitment: '0xcommitment', timestampMs: 1_700_000_000_001, digest: DIGEST },
    ]);
    expect(w.signBytes).not.toHaveBeenCalled();
  });

  it('approves a proposal by handing the wallet its transaction summary', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, '0xcommitment', 'falcon', undefined, undefined, {
      guardianEndpoint: 'https://guardian.example',
    });
    const commitment = '0x' + 'cc'.repeat(32);

    const signature = await signer.signProposal!({ commitment, txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT });

    expect(signature).toBe('0x' + 'ab'.repeat(8));
    expect(w.requestProposalApproval).toHaveBeenCalledWith({
      version: 1,
      txSummary: 'c3VtbWFyeQ==',
      commitment,
      multisigAccountId: ACCOUNT,
      guardianEndpoint: 'https://guardian.example',
      signerCommitment: '0xcommitment',
    });
    expect(w.signBytes).not.toHaveBeenCalled();
  });

  it('refuses to sign a bare proposal commitment: such a wallet signs only what it can show', async () => {
    const signer = new MidenWalletSigner(wallet(), '0xcommitment', 'falcon');
    await expect(signer.signCommitment('0x' + 'cc'.repeat(32))).rejects.toThrow(
      'MidenWalletSigner: this wallet approves a proposal only with its transaction summary',
    );
  });

  it('rejects a signature over anything but the digest it asked for', async () => {
    const signer = new MidenWalletSigner(wallet({ signedCommitment: '0x' + 'ee'.repeat(32) }), '0xcommitment', 'falcon');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet signed 0x' + 'ee'.repeat(32) + ', not the requested ' + DIGEST,
    );
    await expect(
      signer.signProposal!({ commitment: '0x' + 'cc'.repeat(32), txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT }),
    ).rejects.toThrow('not the requested 0x' + 'cc'.repeat(32));
  });

  it('accepts the signed commitment in any hex spelling', async () => {
    const signer = new MidenWalletSigner(wallet({ signedCommitment: 'BB'.repeat(32) }), '0xcommitment', 'falcon');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe('0x' + 'ab'.repeat(8));
  });

  it('rejects a signature made with the other scheme', async () => {
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa' }), '0xcommitment', 'falcon');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet signed with ecdsa but this signer is configured for falcon; select ecdsa.',
    );
  });

  it('takes the ECDSA public key the wallet returns, so none has to be recovered', async () => {
    // The secp256k1 generator point, compressed.
    const publicKey = '0x0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798';
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey }), '0xcommitment', 'ecdsa');
    await signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD);
    expect(signer.publicKey).toBe(publicKey);
  });

  it('rejects an ECDSA reply whose public key is not a key', async () => {
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: '0x1234' }), '0xcommitment', 'ecdsa');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow('invalid ECDSA public key');
  });

  it('still lets a delegate signer answer Guardian authentication', async () => {
    const w = wallet();
    const local: Signer = {
      commitment: '0xlocal',
      publicKey: '0xlocalpubkey',
      scheme: 'ecdsa',
      signAccountIdWithTimestamp: vi.fn().mockResolvedValue('0xlocalsig'),
      signRequest: vi.fn().mockResolvedValue('0xlocalsig'),
      signCommitment: vi.fn(),
    };
    const signer = new MidenWalletSigner(w, '0xcommitment', 'ecdsa', local);
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe('0xlocalsig');
    expect(w.requestGuardianAuth).not.toHaveBeenCalled();
  });

  it('keeps signing raw words for a wallet without the dedicated requests', async () => {
    const plain = { signBytes: vi.fn().mockResolvedValue(new Uint8Array([0x00, 0x01, 0x02])) };
    const signer = new MidenWalletSigner(plain, '0xcommitment', 'falcon');
    await signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD);
    await signer.signCommitment('0x' + 'cc'.repeat(32));
    expect(plain.signBytes).toHaveBeenCalledTimes(2);
    expect(signer.signProposal).toBeUndefined();
  });
});

describe('buildGuardianSignatureFromSigner', () => {
  const proposal = { txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT };
  const base = { commitment: '0xsigner', publicKey: '0xsigner', scheme: 'falcon' as const, signAccountIdWithTimestamp: vi.fn() };

  it('hands the transaction summary to a signer that asks for it', async () => {
    const signer: Signer = { ...base, signCommitment: vi.fn(), signProposal: vi.fn().mockResolvedValue('0xfromsummary') };
    await expect(buildGuardianSignatureFromSigner(signer, '0xc', proposal)).resolves.toEqual({ scheme: 'falcon', signature: '0xfromsummary' });
    expect(signer.signProposal).toHaveBeenCalledWith({ commitment: '0xc', ...proposal });
    expect(signer.signCommitment).not.toHaveBeenCalled();
  });

  it('signs the commitment with every other signer', async () => {
    const signer: Signer = { ...base, signCommitment: vi.fn().mockResolvedValue('0xfromcommitment') };
    await expect(buildGuardianSignatureFromSigner(signer, '0xc', proposal)).resolves.toEqual({ scheme: 'falcon', signature: '0xfromcommitment' });
  });
});
