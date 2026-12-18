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
import { EcdsaFormat } from '../utils/ecdsa.js';
import { secp256k1 } from '@noble/curves/secp256k1';
import { keccak_256 } from '@noble/hashes/sha3.js';

// The mocked SDK gives the generator point's key the signer commitment C and
// every other key another one; `cold` makes it fail as an uninitialized SDK does.
const sdk = vi.hoisted(() => ({
  cold: false,
  G: '0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798',
  C: '0x' + '12'.repeat(32),
}));

vi.mock('@miden-sdk/miden-sdk', () => ({
  PublicKey: {
    deserialize: vi.fn((bytes: Uint8Array) => {
      if (sdk.cold) throw new Error('the Miden SDK is not initialized');
      const key = Buffer.from(bytes.slice(1)).toString('hex');
      return { toCommitment: () => ({ toHex: () => (key === sdk.G ? sdk.C : '0x' + 'ee'.repeat(32)) }) };
    }),
  },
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
const C = sdk.C;
// A raw Falcon signature is 1524 bytes, an ECDSA one 64 or 65 (r||s||v).
const SIG = '0x' + 'ab'.repeat(1524);
/** A real ECDSA signature over `messageHex` as the kernel hashes it; private key 1 has the public key G. */
function ecdsaSign(messageHex: string, privateKey = 1n): { compact: string; v: number } {
  const message = Uint8Array.from(Buffer.from(messageHex.replace(/^0x/, ''), 'hex'));
  const signature = secp256k1.sign(keccak_256(message), privateKey);
  return { compact: '0x' + signature.toCompactHex(), v: signature.recovery };
}
const BY_G = ecdsaSign(DIGEST);
const withV = (compact: string, v: number) => compact + v.toString(16).padStart(2, '0');
const ECDSA_SIG = withV(BY_G.compact, BY_G.v);

/** The same signature with the high S, n - s, and the other recovery byte: what a non-normalizing wallet may send. */
function highS(compact: string, v: number): string {
  const r = compact.slice(2, 66);
  const s = BigInt('0x' + compact.slice(66));
  return withV('0x' + r + (secp256k1.CURVE.n - s).toString(16).padStart(64, '0'), v ^ 1);
}

/** A real signature by G whose r starts with 0x01, found over successive proposal commitments. */
function signatureWithRStartingWithTagValue(): { commitment: string; signature: string } {
  for (let i = 0; ; i += 1) {
    const commitment = '0x' + i.toString(16).padStart(64, '0');
    const signature = ecdsaSign(commitment);
    if (signature.compact.startsWith('0x01')) return { commitment, signature: withV(signature.compact, signature.v) };
  }
}
const PAYLOAD = { toBytes: () => new Uint8Array([1, 2, 3, 4]) } as never;
const GRANT = {
  signerCommitment: '0x' + '11'.repeat(32),
  sessionPublicKey: '0x02' + '22'.repeat(32),
  origin: 'https://app.example',
  issuedAt: 1_700_000_000,
  expiresAt: 1_700_003_600,
  guardianCommitment: '0x' + '33'.repeat(32),
  network: 'testnet',
};

function wallet(reply: Partial<WalletCosignature> = {}) {
  const cosignature = (signedCommitment: string): WalletCosignature => ({
    signature: reply.scheme === 'ecdsa' ? ECDSA_SIG : SIG,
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
  beforeEach(() => {
    vi.clearAllMocks();
    sdk.cold = false;
  });

  it('authenticates an account request by naming it, not by sending a raw word', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, C, 'falcon', undefined, undefined, {
      guardianEndpoint: 'https://guardian.example',
    });

    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(SIG);

    expect(w.requestGuardianAuth).toHaveBeenCalledWith({
      version: 1,
      kind: 'accountRequest',
      guardianEndpoint: 'https://guardian.example',
      signerCommitment: C,
      accountId: ACCOUNT,
      timestamp: 1_700_000_000,
      requestPayload: new Uint8Array([1, 2, 3, 4]),
      digest: DIGEST,
    });
    expect(w.signBytes).not.toHaveBeenCalled();
  });

  it('authenticates a request without a payload as an account request too', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, C, 'falcon');
    await signer.signAccountIdWithTimestamp(ACCOUNT, 1_700_000_000);
    expect(w.requestGuardianAuth).toHaveBeenCalledWith({
      version: 1,
      kind: 'accountRequest',
      signerCommitment: C,
      accountId: ACCOUNT,
      timestamp: 1_700_000_000,
      digest: DIGEST,
    });
  });

  it('names a lookup, a session grant and a revoke-all for what they are', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, C, 'falcon');
    const key = '0x' + '44'.repeat(32);

    await signer.signLookupMessage(key, 1_700_000_000_000);
    await signer.signSessionGrant(GRANT);
    await signer.signSessionRevokeAll(key, 1_700_000_000_001);

    expect(w.requestGuardianAuth.mock.calls.map(([request]) => request)).toEqual([
      { version: 1, kind: 'lookup', signerCommitment: C, keyCommitment: key, timestampMs: 1_700_000_000_000, digest: DIGEST },
      { version: 1, kind: 'sessionGrant', signerCommitment: C, grant: GRANT, digest: DIGEST },
      // The commitment hashed into the digest, which is the one whose sessions end.
      { version: 1, kind: 'sessionRevokeAll', signerCommitment: key, timestampMs: 1_700_000_000_001, digest: DIGEST },
    ]);
    expect(w.signBytes).not.toHaveBeenCalled();
  });

  it('approves a proposal by handing the wallet its transaction summary', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, C, 'falcon', undefined, undefined, {
      guardianEndpoint: 'https://guardian.example',
    });
    const commitment = '0x' + 'cc'.repeat(32);

    const signature = await signer.signProposal!({ commitment, txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT });

    expect(signature).toBe(SIG);
    expect(w.requestProposalApproval).toHaveBeenCalledWith({
      version: 1,
      txSummary: 'c3VtbWFyeQ==',
      commitment,
      multisigAccountId: ACCOUNT,
      guardianEndpoint: 'https://guardian.example',
      signerCommitment: C,
    });
    expect(w.signBytes).not.toHaveBeenCalled();
  });

  it('refuses to sign a bare proposal commitment: such a wallet signs only what it can show', async () => {
    const signer = new MidenWalletSigner(wallet(), C, 'falcon');
    await expect(signer.signCommitment('0x' + 'cc'.repeat(32))).rejects.toThrow(
      'MidenWalletSigner: this wallet approves a proposal only with its transaction summary',
    );
  });

  it('rejects a signature over anything but the digest it asked for', async () => {
    const signer = new MidenWalletSigner(wallet({ signedCommitment: '0x' + 'ee'.repeat(32) }), C, 'falcon');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet signed 0x' + 'ee'.repeat(32) + ', not the requested ' + DIGEST,
    );
    await expect(
      signer.signProposal!({ commitment: '0x' + 'cc'.repeat(32), txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT }),
    ).rejects.toThrow('not the requested 0x' + 'cc'.repeat(32));
  });

  it('accepts the signed commitment in any hex spelling', async () => {
    const signer = new MidenWalletSigner(wallet({ signedCommitment: 'BB'.repeat(32) }), C, 'falcon');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(SIG);
  });

  it('rejects a signature made with the other scheme', async () => {
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa' }), C, 'falcon');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet signed with ecdsa but this signer is configured for falcon; select ecdsa.',
    );
  });

  it('takes the ECDSA public key the wallet returns, so none has to be recovered', async () => {
    // The secp256k1 generator point, compressed.
    const publicKey = '0x0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798';
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey }), C, 'ecdsa');
    await signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD);
    expect(signer.publicKey).toBe(publicKey);
  });

  it('rejects an ECDSA reply whose public key is not a key', async () => {
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: '0x1234' }), C, 'ecdsa');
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
    const signer = new MidenWalletSigner(w, C, 'ecdsa', local);
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe('0xlocalsig');
    expect(w.requestGuardianAuth).not.toHaveBeenCalled();
  });

  it('keeps signing raw words for a wallet without the dedicated requests', async () => {
    const plain = { signBytes: vi.fn().mockResolvedValue(new Uint8Array([0x00, 0x01, 0x02])) };
    const signer = new MidenWalletSigner(plain, C, 'falcon');
    await signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD);
    await signer.signCommitment('0x' + 'cc'.repeat(32));
    expect(plain.signBytes).toHaveBeenCalledTimes(2);
    expect(signer.signProposal).toBeUndefined();
  });
});

describe('MidenWalletSigner dedicated requests: the signature the wallet returns', () => {
  beforeEach(() => vi.clearAllMocks());

  const authAndProposal = (signer: MidenWalletSigner) => [
    signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD),
    signer.signProposal!({ commitment: '0x' + 'cc'.repeat(32), txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT }),
  ];

  it('rejects a signature that is not hex, from either request', async () => {
    const signer = new MidenWalletSigner(wallet({ signature: 'xyz' }), C, 'falcon');
    for (const request of authAndProposal(signer)) {
      await expect(request).rejects.toThrow('MidenWalletSigner: the wallet returned a signature that is not hex.');
    }
  });

  it('rejects a Falcon signature of the wrong length', async () => {
    const signer = new MidenWalletSigner(wallet({ signature: '0x' + 'ab'.repeat(1523) }), C, 'falcon');
    for (const request of authAndProposal(signer)) {
      await expect(request).rejects.toThrow(
        'MidenWalletSigner: the wallet returned a 1523-byte falcon signature; expected 1524 bytes.',
      );
    }
  });

  it('rejects a Falcon signature that still carries the scheme tag byte', async () => {
    const signer = new MidenWalletSigner(wallet({ signature: '0x02' + 'ab'.repeat(1524) }), C, 'falcon');
    for (const request of authAndProposal(signer)) {
      await expect(request).rejects.toThrow(
        'MidenWalletSigner: the wallet returned the falcon signature with its leading scheme tag byte; return the raw signature without it.',
      );
    }
  });

  it('rejects an ECDSA signature that still carries the scheme tag byte', async () => {
    const G = '0x0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798';
    for (const signature of ['0x01' + '11'.repeat(64) + '01', '0x01' + '11'.repeat(63) + '7f']) {
      const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature }), C, 'ecdsa', undefined, G);
      await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
        'MidenWalletSigner: the wallet returned the ecdsa signature with its leading scheme tag byte; return the raw signature without it.',
      );
    }
  });

  it('rejects an ECDSA signature of the wrong length or with a bad recovery byte', async () => {
    const G = '0x0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798';
    const ecdsa = (signature: string) =>
      new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature }), C, 'ecdsa', undefined, G);
    await expect(ecdsa('0x' + '11'.repeat(63)).signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet returned a 63-byte ecdsa signature; expected 64 or 65 bytes.',
    );
    await expect(ecdsa('0x' + '11'.repeat(64) + '05').signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet returned an ECDSA recovery byte of 5; expected 0/1 or 27/28.',
    );
  });

  it('accepts the signature in any hex spelling and returns it as 0x-prefixed lowercase hex', async () => {
    const signer = new MidenWalletSigner(wallet({ signature: 'AB'.repeat(1524) }), C, 'falcon');
    for (const request of authAndProposal(signer)) {
      await expect(request).resolves.toBe(SIG);
    }
  });

  it('accepts a 65-byte ECDSA signature whose r starts with the ECDSA tag value', async () => {
    const G = '0x' + sdk.G;
    const { commitment, signature: tagLike } = signatureWithRStartingWithTagValue();
    const keyed = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature: tagLike }), C, 'ecdsa', undefined, G);
    await expect(keyed.signProposal!({ commitment, txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT })).resolves.toBe(tagLike);
    const keyless = new MidenWalletSigner(wallet({ scheme: 'ecdsa', signature: '0x01' + '22'.repeat(63) + '1b' }), C, 'ecdsa');
    await expect(keyless.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe('0x01' + '22'.repeat(63) + '00');
  });

  it('checks a 65-byte answer against the key it carries, fixing a recovery byte that names the other point', async () => {
    const G = '0x' + sdk.G;
    const answer = (signature: string) =>
      new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature }), C, 'ecdsa').signRequest(
        ACCOUNT,
        1_700_000_000,
        PAYLOAD,
      );
    await expect(answer(withV(BY_G.compact, BY_G.v ^ 1))).resolves.toBe(ECDSA_SIG);
    const byOther = ecdsaSign(DIGEST, 2n);
    await expect(answer(withV(byOther.compact, byOther.v))).rejects.toThrow(
      "MidenWalletSigner: the wallet's ECDSA signature recovers to another key than this signer's.",
    );
  });

  it('knows its key from a delegate signer when the wallet returns none', async () => {
    const G = '0x' + sdk.G;
    const local: Signer = {
      commitment: C,
      publicKey: G,
      scheme: 'ecdsa',
      signAccountIdWithTimestamp: vi.fn(),
      signCommitment: vi.fn(),
    };
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', signature: BY_G.compact }), C, 'ecdsa', local);
    await expect(
      signer.signProposal!({ commitment: DIGEST, txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT }),
    ).resolves.toBe(ECDSA_SIG);
  });

  it('returns a high-S ECDSA signature in its low-S form', async () => {
    const G = '0x' + sdk.G;
    const keyed = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature: highS(BY_G.compact, BY_G.v) }), C, 'ecdsa');
    await expect(keyed.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
    const keyless = new MidenWalletSigner(wallet({ scheme: 'ecdsa', signature: highS(BY_G.compact, BY_G.v) }), C, 'ecdsa');
    await expect(keyless.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
    const sixtyFour = new MidenWalletSigner(
      wallet({ scheme: 'ecdsa', publicKey: G, signature: highS(BY_G.compact, BY_G.v).slice(0, -2) }),
      C,
      'ecdsa',
    );
    await expect(sixtyFour.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
  });

  it('turns an Ethereum-style recovery byte into the 0/1 Guardian reads', async () => {
    const G = '0x' + sdk.G;
    const signature = BY_G.compact + (BY_G.v + 27).toString(16);
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature }), C, 'ecdsa');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
  });

  it('adds the recovery byte to a 64-byte signature from the key it knows', async () => {
    const G = '0x' + sdk.G;
    const fromAnswer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature: BY_G.compact }), C, 'ecdsa');
    await expect(fromAnswer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
    const explicit = new MidenWalletSigner(wallet({ scheme: 'ecdsa', signature: BY_G.compact }), C, 'ecdsa', undefined, G);
    await expect(explicit.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
  });

  it('rejects a 64-byte signature that no recovery byte ties to the key it knows', async () => {
    const G = '0x' + sdk.G;
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G, signature: ecdsaSign(DIGEST, 2n).compact }), C, 'ecdsa');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      "MidenWalletSigner: the wallet's 64-byte ECDSA signature does not recover to this signer's key with either recovery byte.",
    );
  });

  it('rejects a keyless 64-byte answer when it knows no key, naming the missing recovery byte', async () => {
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', signature: BY_G.compact }), C, 'ecdsa');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet returned a 64-byte ECDSA signature without its recovery byte and no public key; ' +
        'Guardian needs the 65-byte r||s||v form, so the wallet must return that or its publicKey.',
    );
  });

  it('checks a keyless answer against the key the signer already knows', async () => {
    const G = '0x' + sdk.G;
    const w = wallet({ scheme: 'ecdsa', publicKey: G });
    const signer = new MidenWalletSigner(w, C, 'ecdsa');
    await signer.signRequest(ACCOUNT, 1_700_000_000, PAYLOAD);
    const keyless = (signature: string) =>
      w.requestGuardianAuth.mockImplementationOnce(async (request) => ({
        signature,
        scheme: 'ecdsa',
        signedCommitment: request.digest,
      }));

    keyless(ECDSA_SIG);
    await expect(signer.signRequest(ACCOUNT, 1_700_000_001, PAYLOAD)).resolves.toBe(ECDSA_SIG);
    const byOther = ecdsaSign(DIGEST, 2n);
    keyless(byOther.compact + byOther.v.toString(16).padStart(2, '0'));
    await expect(signer.signRequest(ACCOUNT, 1_700_000_002, PAYLOAD)).rejects.toThrow(
      "MidenWalletSigner: the wallet's ECDSA signature recovers to another key than this signer's.",
    );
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

describe('MidenWalletSigner dedicated requests: inputs and answers', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sdk.cold = false;
  });
  const G = '0x0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798';

  it('sends commitments as 0x-prefixed lowercase 32-byte hex and account ids as 0x-prefixed lowercase hex', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, 'AB'.repeat(16), 'falcon', undefined, undefined, {
      guardianEndpoint: 'https://guardian.example',
    });
    await signer.signRequest('0xAA' + 'aa'.repeat(14), 1_700_000_000_000, PAYLOAD);
    await signer.signLookupMessage('CD'.repeat(32), 1_700_000_000_000);
    await signer.signProposal!({ commitment: 'EF'.repeat(32), txSummary: 'c3VtbWFyeQ==', accountId: 'AA'.repeat(15) });

    const [auth, lookup] = w.requestGuardianAuth.mock.calls.map(([request]) => request);
    expect(auth).toMatchObject({ signerCommitment: '0x' + '00'.repeat(16) + 'ab'.repeat(16), accountId: '0x' + 'aa'.repeat(15) });
    expect(lookup).toMatchObject({ keyCommitment: '0x' + 'cd'.repeat(32) });
    expect(w.requestProposalApproval.mock.calls[0][0]).toMatchObject({
      commitment: '0x' + 'ef'.repeat(32),
      multisigAccountId: '0x' + 'aa'.repeat(15),
      signerCommitment: '0x' + '00'.repeat(16) + 'ab'.repeat(16),
    });
  });

  it('leaves a Bech32 account id as it is', async () => {
    // Through the proposal request: an auth request digests the account id with
    // AccountId.fromHex, which the real SDK refuses for a Bech32 address.
    const w = wallet();
    const signer = new MidenWalletSigner(w, C, 'falcon');
    await signer.signProposal!({ commitment: '0x' + 'cc'.repeat(32), txSummary: 'c3VtbWFyeQ==', accountId: 'mtst1qpzv4s7r9xd' });
    expect(w.requestProposalApproval.mock.calls[0][0]).toMatchObject({ multisigAccountId: 'mtst1qpzv4s7r9xd' });
  });

  it('names the Guardian each request goes to, so a signer shared by two clients names each one', async () => {
    const w = wallet();
    const signer = new MidenWalletSigner(w, C, 'falcon', undefined, undefined, {
      guardianEndpoint: 'https://configured.example',
    });
    const proposal = { commitment: '0x' + 'cc'.repeat(32), txSummary: 'c3VtbWFyeQ==', accountId: ACCOUNT };

    await signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD, { guardianEndpoint: 'https://a.example' });
    await signer.signLookupMessage('0x' + 'dd'.repeat(32), 1_700_000_000_001, { guardianEndpoint: 'https://b.example' });
    await signer.signSessionGrant(GRANT, { guardianEndpoint: 'https://a.example' });
    await signer.signSessionRevokeAll(C, 1_700_000_000_002, { guardianEndpoint: 'https://b.example' });
    await signer.signAccountIdWithTimestamp(ACCOUNT, 1_700_000_000_003);
    await signer.signProposal!({ ...proposal, guardianEndpoint: 'https://b.example' });
    await signer.signProposal!(proposal);

    expect(w.requestGuardianAuth.mock.calls.map(([request]) => request.guardianEndpoint)).toEqual([
      'https://a.example',
      'https://b.example',
      'https://a.example',
      'https://b.example',
      // Without a client's word, the endpoint the signer was built with.
      'https://configured.example',
    ]);
    expect(w.requestProposalApproval.mock.calls.map(([request]) => request.guardianEndpoint)).toEqual([
      'https://b.example',
      'https://configured.example',
    ]);
  });

  it('forwards a client endpoint only in a form the wallet accepts, else the configured one, else none', async () => {
    const endpointFor = async (clientEndpoint: string, guardianEndpoint?: string) => {
      const w = wallet();
      const signer = new MidenWalletSigner(w, C, 'falcon', undefined, undefined, { guardianEndpoint });
      await signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD, { guardianEndpoint: clientEndpoint });
      return w.requestGuardianAuth.mock.calls[0][0].guardianEndpoint;
    };

    expect(await endpointFor('http://localhost:3000/')).toBe('http://localhost:3000');
    expect(await endpointFor('http://127.0.0.1:3000')).toBe('http://127.0.0.1:3000');
    expect(await endpointFor('http://[::1]:3000')).toBe('http://[::1]:3000');
    expect(await endpointFor('https://guardian.example/api/')).toBe('https://guardian.example/api');
    for (const refused of [
      '/guardian',
      'http://guardian.internal:3000',
      'https://user:secret@guardian.example',
      'https://guardian.example/?network=testnet',
      'https://guardian.example/#top',
      'ftp://guardian.example',
    ]) {
      expect(await endpointFor(refused)).toBeUndefined();
      expect(await endpointFor(refused, 'https://configured.example')).toBe('https://configured.example');
    }
  });

  it('resolves a relative client endpoint against the page it runs in', async () => {
    vi.stubGlobal('location', { href: 'https://app.example/wallet/page' });
    try {
      const w = wallet();
      const signer = new MidenWalletSigner(w, C, 'falcon');
      await signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD, { guardianEndpoint: '/guardian' });
      expect(w.requestGuardianAuth.mock.calls[0][0].guardianEndpoint).toBe('https://app.example/guardian');
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('omits an empty or blank Guardian endpoint instead of forwarding it', async () => {
    for (const guardianEndpoint of ['', '   ']) {
      const w = wallet();
      const signer = new MidenWalletSigner(w, C, 'falcon', undefined, undefined, { guardianEndpoint });
      await signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD);
      expect(w.requestGuardianAuth.mock.calls[0][0]).not.toHaveProperty('guardianEndpoint');
    }
  });

  it('recovers the ECDSA key from the signature when the wallet returns none', async () => {
    const message = new Uint8Array(32).fill(7);
    const recovered = G;
    const recover = vi.spyOn(EcdsaFormat, 'recoverCompressedPublicKeyHex').mockReturnValue(recovered);
    const signed = '0x' + Buffer.from(message).toString('hex');
    const signer = new MidenWalletSigner(
      wallet({ scheme: 'ecdsa', signedCommitment: signed, signature: ECDSA_SIG }),
      C,
      'ecdsa',
    );
    // The mocked SDK digests every request to DIGEST, so request exactly what the wallet signed.
    const signerWithDigest = signer as unknown as { signAuth: (w: unknown, r: unknown) => Promise<string> };
    await signerWithDigest.signAuth(
      { toHex: () => signed, toFelts: () => [] },
      { kind: 'sessionRevokeAll', timestampMs: 1 },
    );
    expect(signer.publicKey).toBe(G);
    expect(recover).toHaveBeenCalledWith(message, Uint8Array.from(Buffer.from(ECDSA_SIG.slice(2), 'hex')));
    recover.mockRestore();
  });

  it('keeps no ECDSA key from the wallet when it does not match the commitment', async () => {
    const other = '0x02' + 'c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5';
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: other }), C, 'ecdsa');
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD)).rejects.toThrow('does not match the signer commitment');
    expect(() => signer.publicKey).toThrow('not available yet');
  });

  it('refuses a wallet ECDSA key it cannot check against the commitment yet, and keeps none', async () => {
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: G }), C, 'ecdsa');
    sdk.cold = true;
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: could not compute a commitment for the ECDSA public key',
    );
    sdk.cold = false;
    expect(() => signer.publicKey).toThrow('not available yet');
  });

  it('rejects an answer whose ECDSA key differs from the key an earlier answer carried', async () => {
    const other = '0x02' + 'c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5';
    const w = wallet({ scheme: 'ecdsa', publicKey: G });
    const signer = new MidenWalletSigner(w, C, 'ecdsa');
    await signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD);
    w.requestGuardianAuth.mockImplementationOnce(async (request) => ({
      signature: ECDSA_SIG,
      scheme: 'ecdsa',
      publicKey: other,
      signedCommitment: request.digest,
    }));
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000_001, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet signed with another ECDSA key than the one it signed with before.',
    );
    expect(signer.publicKey).toBe(G);
  });

  it('rejects a wallet key that differs from the key the signer was given', async () => {
    const other = '0x02' + 'c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5';
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: other }), C, 'ecdsa', undefined, G);
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD)).rejects.toThrow(
      'MidenWalletSigner: the wallet signed with another ECDSA key than the one this signer was given.',
    );
  });

  it('accepts the wallet key when it is the key the signer was given, in any encoding', async () => {
    const uncompressed = EcdsaFormat.validatePublicKeyHex(G) ? G : G;
    const signer = new MidenWalletSigner(wallet({ scheme: 'ecdsa', publicKey: uncompressed.toUpperCase().replace('0X', '0x') }), C, 'ecdsa', undefined, G);
    await expect(signer.signRequest(ACCOUNT, 1_700_000_000_000, PAYLOAD)).resolves.toBe(ECDSA_SIG);
  });
});
