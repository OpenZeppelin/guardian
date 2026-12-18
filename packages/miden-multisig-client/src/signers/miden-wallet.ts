import type { ProposalToSign, RequestAuthPayload, SessionGrantFields, SignContext } from '@openzeppelin/guardian-client';
import type { Signer, SignatureScheme } from '../types.js';
import { AuthDigest } from '../utils/digest.js';
import { EcdsaFormat } from '../utils/ecdsa.js';
import { bytesToHex, hexToBytes, normalizeHexWord } from '../utils/encoding.js';
import { lookupAuthDigest } from '../lookupAuth.js';
import { sessionGrantDigest, sessionRevokeAllDigest } from '../session/grant.js';
import {
  authSchemeId,
  ECDSA_AUTH_SCHEME_ID,
  FALCON_AUTH_SCHEME_ID,
  tryComputeEcdsaCommitmentHex,
} from '../utils/signature.js';
import { wordToBytes, wordToHex } from '../utils/word.js';
import { secp256k1 } from '@noble/curves/secp256k1';

export interface WalletSigningContext {
  /**
   * Sign `data` with the wallet's key.
   *
   * `signBytes` MUST return the signature in the Miden SDK's serialized form: a
   * 1-byte scheme tag followed by the raw signature. The signer always strips that
   * leading tag byte, exactly as the SDK's own `EcdsaSigner`/`FalconSigner` do with
   * `Signature.serialize()`.
   *
   * For an ECDSA (secp256k1/keccak) signer constructed WITHOUT an explicit public
   * key and without a `localAuthSigner`, the raw signature MUST carry the recovery
   * byte — the 65-byte `r||s||v` form (66 bytes including the tag) — so the public
   * key can be recovered from it. A 64-byte signature with no recovery byte cannot
   * be recovered, and the signer fails closed when `publicKey` is read.
   */
  signBytes(data: Uint8Array, kind: 'word' | 'signingInputs'): Promise<Uint8Array>;

  /**
   * Ask the wallet to authenticate to a Guardian with a request it can read
   * and show, instead of a raw word. A wallet that refuses raw words (it must
   * not sign what it cannot display) offers this. When present, every Guardian
   * authentication this signer produces goes through it and `signBytes` is not
   * used for them.
   */
  requestGuardianAuth?(request: WalletGuardianAuthRequest): Promise<WalletCosignature>;

  /**
   * Ask the wallet to approve a multisig proposal from its transaction
   * summary, which the wallet deserializes, shows and commits to itself. When
   * present, proposals are approved only through it: this signer then refuses
   * {@link MidenWalletSigner.signCommitment}, which has no summary to show.
   */
  requestProposalApproval?(request: WalletProposalApprovalRequest): Promise<WalletCosignature>;
}

/** What every dedicated Guardian authentication request carries. */
interface WalletGuardianAuthBase {
  version: 1;
  /**
   * The Guardian the request goes to: the base URL of the `GuardianHttpClient`
   * (or multisig) that asked for it, made absolute, when it is `https://` or
   * loopback `http://` without credentials, query or fragment; else the
   * signer's `guardianEndpoint` option. Left out when neither applies.
   */
  guardianEndpoint?: string;
  /** Hex commitment of the key the wallet is asked to sign with. */
  signerCommitment: string;
  /**
   * Hex digest this signer computed for the request. The wallet recomputes it
   * from the fields; this value lets it detect a mismatch, and the signer
   * requires the wallet to report having signed exactly it.
   */
  digest: string;
}

/**
 * A Guardian authentication the wallet is asked to sign, named for what it is.
 *
 * - `accountRequest` authenticates one request for one account. `timestamp` is
 *   Unix milliseconds. `requestPayload` holds the canonical request bytes
 *   (`RequestAuthPayload.toBytes()`) and gives the digest
 *   `AuthDigest.fromRequest`; `GuardianHttpClient` always sends it, a GET
 *   included (it signs the query object). When it is absent, the digest is the
 *   older four-element `AuthDigest.fromAccountIdWithTimestamp` layout, which
 *   differs from an empty payload and which Guardian's server does not accept
 *   for HTTP requests.
 * - `lookup` finds the accounts of a key; `timestampMs` is Unix milliseconds.
 * - `sessionGrant` and `sessionRevokeAll` start and end delegated sessions. For
 *   `sessionRevokeAll`, `signerCommitment` is the commitment whose sessions end,
 *   the one in the digest.
 *
 * Commitments and digests are sent as `0x` + lowercase 32-byte hex, a hex
 * account id as `0x` + lowercase hex.
 */
export type WalletGuardianAuthRequest = WalletGuardianAuthBase &
  (
    | { kind: 'accountRequest'; accountId: string; timestamp: number; requestPayload?: Uint8Array }
    | { kind: 'lookup'; keyCommitment: string; timestampMs: number }
    | { kind: 'sessionGrant'; grant: SessionGrantFields }
    | { kind: 'sessionRevokeAll'; timestampMs: number }
  );

/** A multisig proposal the wallet is asked to approve. */
export interface WalletProposalApprovalRequest {
  version: 1;
  /** Base64 of the serialized `TransactionSummary`. */
  txSummary: string;
  /** Hex commitment of that summary, as this signer computed it. */
  commitment: string;
  /** Hex id of the multisig account the proposal belongs to. */
  multisigAccountId: string;
  /** The Guardian this signer talks to, as in {@link WalletGuardianAuthRequest}. */
  guardianEndpoint?: string;
  /** Hex commitment of the key the wallet is asked to sign with. */
  signerCommitment: string;
}

/** The wallet's answer to a dedicated request. */
export interface WalletCosignature {
  /**
   * Hex of the raw signature, without the SDK's leading scheme tag byte:
   * 1524 bytes for Falcon, 64 or 65 (`r||s||v`) for ECDSA. Anything else is
   * rejected. The signer returns ECDSA as Guardian needs it: 65 bytes, low S,
   * with the `v` (0/1) that recovers to the signer's key.
   */
  signature: string;
  scheme: SignatureScheme;
  /** Hex ECDSA public key (33 or 65 bytes); required to be the signer's key when present. */
  publicKey?: string;
  /** Hex commitment the wallet signed. Must be the one that was requested. */
  signedCommitment: string;
}

/** Settings of a {@link MidenWalletSigner} beyond its key. */
export interface MidenWalletSignerOptions {
  /**
   * The Guardian to name to the wallet when a request comes without one (a
   * direct call) or with a client endpoint a wallet would not accept (a
   * relative proxy path outside a page, a non-loopback `http://` host). A
   * request from a `GuardianHttpClient` otherwise names that client's endpoint.
   */
  guardianEndpoint?: string;
}

export class MidenWalletSigner implements Signer {
  readonly commitment: string;
  readonly scheme: SignatureScheme;
  private readonly wallet: WalletSigningContext;
  private readonly localAuthSigner: Signer | null;
  private readonly explicitPublicKey: string | null;
  private resolvedPublicKey: string | null;
  private lastSignedMessage: Uint8Array | null = null;
  private lastSignature: Uint8Array | null = null;
  /** The Guardian named when the caller does not say which one a request goes to. */
  private readonly configuredEndpoint: string | undefined;
  /**
   * Approve a proposal from its transaction summary. Defined only for a wallet
   * that offers {@link WalletSigningContext.requestProposalApproval}, so the
   * multisig client hands the summary over exactly when the wallet can use it.
   */
  readonly signProposal?: (proposal: ProposalToSign) => Promise<string>;

  constructor(
    wallet: WalletSigningContext,
    commitment: string,
    scheme: SignatureScheme,
    localAuthSigner?: Signer,
    publicKey?: string,
    options: MidenWalletSignerOptions = {},
  ) {
    this.wallet = wallet;
    this.commitment = commitment;
    this.scheme = scheme;
    this.localAuthSigner = localAuthSigner ?? null;
    this.configuredEndpoint = nonBlank(options.guardianEndpoint);
    const requestProposalApproval = wallet.requestProposalApproval?.bind(wallet);
    if (requestProposalApproval) {
      this.signProposal = async (proposal) =>
        this.acceptCosignature(
          await requestProposalApproval({
            version: 1,
            txSummary: proposal.txSummary,
            commitment: normalizeHexWord(proposal.commitment),
            multisigAccountId: normalizeAccountId(proposal.accountId),
            ...this.endpointField(proposal.guardianEndpoint),
            signerCommitment: normalizeHexWord(this.commitment),
          }),
          proposal.commitment,
        );
    }

    if (scheme === 'ecdsa') {
      this.explicitPublicKey = publicKey == null ? null : validateEcdsaPublicKeyHex(publicKey);
      this.resolvedPublicKey = null;
    } else {
      this.explicitPublicKey = null;
      this.resolvedPublicKey = publicKey ?? localAuthSigner?.publicKey ?? commitment;
    }
  }

  /**
   * The signer's public key.
   *
   * Returns immediately for Falcon. For ECDSA the key is resolved from one of
   * three sources — an explicit key, a delegate `localAuthSigner`, or recovery
   * from a signature the signer has already produced — and every source is
   * verified against {@link commitment} via the same `Poseidon2(publicKey) ==
   * commitment` invariant the transaction kernel enforces. Reading `publicKey`
   * before any source is available, or when the resolved key does not match the
   * commitment, throws: a loud sign-time failure instead of an opaque kernel
   * assertion ("invalid public key commitment") at execute time.
   */
  get publicKey(): string {
    if (this.resolvedPublicKey !== null) {
      return this.resolvedPublicKey;
    }

    if (this.explicitPublicKey !== null) {
      return this.verifyAndCache(this.explicitPublicKey, false);
    }

    if (this.localAuthSigner !== null) {
      return this.verifyAndCache(validateEcdsaPublicKeyHex(this.localAuthSigner.publicKey), false);
    }

    if (this.lastSignature === null || this.lastSignedMessage === null) {
      throw new Error(
        'MidenWalletSigner: ECDSA public key is not available yet — produce a signature first, ' +
          'or pass `publicKey` to the constructor.',
      );
    }

    const recovered = EcdsaFormat.recoverCompressedPublicKeyHex(
      this.lastSignedMessage,
      this.lastSignature,
    );
    return this.verifyAndCache(recovered, true);
  }

  /**
   * Verify an already point-validated ECDSA public-key candidate against
   * {@link commitment} and cache it on success.
   *
   * A mismatching commitment is always rejected. `requireCommitment` distinguishes
   * the paths where a signature already exists — recovery and a key a wallet's
   * dedicated answer carried, where the SDK must be initialized and an
   * uncomputable commitment is an error — from the explicit/delegate paths, where a caller may read `publicKey` before the SDK is
   * initialized. In that cold-SDK case the commitment cannot be computed yet, so
   * the candidate is returned WITHOUT being cached and verification is re-attempted
   * on the next read (once the SDK is up, as it always is in the guardian flow).
   */
  private verifyAndCache(candidate: string, requireCommitment: boolean): string {
    const candidateCommitment = tryComputeEcdsaCommitmentHex(candidate);
    if (candidateCommitment === null) {
      if (requireCommitment) {
        throw new Error(
          'MidenWalletSigner: could not compute a commitment for the ECDSA public key ' +
            '(is the Miden SDK initialized?).',
        );
      }
      return candidate;
    }
    if (candidateCommitment !== normalizeHexWord(this.commitment)) {
      throw new Error(
        'MidenWalletSigner: the ECDSA public key does not match the signer commitment.',
      );
    }

    this.resolvedPublicKey = candidate;
    return candidate;
  }

  /**
   * The delegate `localAuthSigner` signs request auth, session grants and
   * revoke-all, so Guardian must read its signatures in its format.
   */
  get requestAuthFormat(): 'eip712' | undefined {
    return this.localAuthSigner?.requestAuthFormat;
  }

  async signAccountIdWithTimestamp(accountId: string, timestamp: number, context?: SignContext): Promise<string> {
    if (this.localAuthSigner) {
      return this.localAuthSigner.signAccountIdWithTimestamp(accountId, timestamp, context);
    }
    const word = AuthDigest.fromAccountIdWithTimestamp(accountId, timestamp);
    return this.signAuth(word, { kind: 'accountRequest', accountId: normalizeAccountId(accountId), timestamp }, context);
  }

  async signRequest(
    accountId: string,
    timestamp: number,
    requestPayload: RequestAuthPayload,
    context?: SignContext,
  ): Promise<string> {
    if (this.localAuthSigner?.signRequest) {
      return this.localAuthSigner.signRequest(accountId, timestamp, requestPayload, context);
    }
    return this.signAuth(AuthDigest.fromRequest(accountId, timestamp, requestPayload), {
      kind: 'accountRequest',
      accountId: normalizeAccountId(accountId),
      timestamp,
      requestPayload: requestPayload.toBytes(),
    }, context);
  }

  async signCommitment(commitmentHex: string): Promise<string> {
    if (this.signProposal) {
      throw new Error(
        'MidenWalletSigner: this wallet approves a proposal only with its transaction summary; ' +
          'use signProposal.',
      );
    }
    const word = AuthDigest.fromCommitmentHex(commitmentHex);
    return this.signWord(word);
  }

  /**
   * Sign a `LookupAuthMessage` digest for the `/state/lookup` endpoint.
   * Account-less; used directly by `recoverByKey`.
   */
  async signLookupMessage(keyCommitmentHex: string, timestampMs: number, context?: SignContext): Promise<string> {
    if (this.localAuthSigner?.signLookupMessage) {
      return this.localAuthSigner.signLookupMessage(keyCommitmentHex, timestampMs, context);
    }
    const digest = lookupAuthDigest(timestampMs, keyCommitmentHex);
    return this.signAuth(digest, { kind: 'lookup', keyCommitment: normalizeHexWord(keyCommitmentHex), timestampMs }, context);
  }

  /**
   * Sign a session grant. Follows the same signer as request
   * authentication, so the session acts for the key Guardian already knows.
   */
  async signSessionGrant(grant: SessionGrantFields, context?: SignContext): Promise<string> {
    if (this.localAuthSigner?.signSessionGrant) {
      return this.localAuthSigner.signSessionGrant(grant, context);
    }
    return this.signAuth(sessionGrantDigest(grant), { kind: 'sessionGrant', grant }, context);
  }

  /** Sign a session revoke-all with the same signer as request authentication. */
  async signSessionRevokeAll(signerCommitment: string, timestampMs: number, context?: SignContext): Promise<string> {
    if (this.localAuthSigner?.signSessionRevokeAll) {
      return this.localAuthSigner.signSessionRevokeAll(signerCommitment, timestampMs, context);
    }
    // The request names the commitment the digest commits to: the one whose sessions end.
    return this.signAuth(sessionRevokeAllDigest(signerCommitment, timestampMs), {
      kind: 'sessionRevokeAll',
      signerCommitment: normalizeHexWord(signerCommitment),
      timestampMs,
    }, context);
  }

  /**
   * Sign a Guardian authentication digest: through the wallet's dedicated
   * request when it offers one, as a raw word otherwise.
   */
  private async signAuth(word: AuthWord, request: AuthRequestFields, context?: SignContext): Promise<string> {
    const requestGuardianAuth = this.wallet.requestGuardianAuth?.bind(this.wallet);
    if (!requestGuardianAuth) return this.signWord(word);
    const digest = normalizeHexWord(wordToHex(word as never));
    return this.acceptCosignature(
      await requestGuardianAuth({
        version: 1,
        ...this.endpointField(context?.guardianEndpoint),
        signerCommitment: normalizeHexWord(this.commitment),
        ...request,
        digest,
      } as WalletGuardianAuthRequest),
      digest,
    );
  }

  /**
   * The Guardian a request names: the one the caller says it goes to (a
   * `GuardianHttpClient` always says), made absolute, when it has a form a
   * wallet shows; else the one the signer was built with; else none. One
   * signer can serve several clients, so it keeps no current Guardian.
   */
  private endpointField(requestEndpoint: string | undefined): { guardianEndpoint?: string } {
    const endpoint = showableEndpoint(requestEndpoint) ?? this.configuredEndpoint;
    return endpoint === undefined ? {} : { guardianEndpoint: endpoint };
  }

  /**
   * Take the signature out of a dedicated request's answer, after checking the
   * wallet signed the commitment that was requested, with this signer's scheme
   * and, for ECDSA, with this signer's key.
   */
  private acceptCosignature(cosignature: WalletCosignature, requestedCommitment: string): string {
    if (cosignature.scheme !== this.scheme) {
      throw new Error(
        `MidenWalletSigner: the wallet signed with ${cosignature.scheme} but this signer is ` +
          `configured for ${this.scheme}; select ${cosignature.scheme}.`,
      );
    }
    const signed = normalizeHexWord(cosignature.signedCommitment);
    const requested = normalizeHexWord(requestedCommitment);
    if (signed !== requested) {
      throw new Error(`MidenWalletSigner: the wallet signed ${signed}, not the requested ${requested}.`);
    }
    const signature = rawWalletSignatureHex(this.scheme, cosignature.signature);
    return this.scheme === 'ecdsa' ? this.acceptEcdsaSignature(cosignature.publicKey, signature, signed) : signature;
  }

  /**
   * Check an ECDSA answer and return its signature in the form Guardian and
   * the kernel read: 65 bytes `r||s||v`, low S, with the `v` that recovers to
   * the signer's key.
   *
   * The key the wallet returned is checked against a key the signer was given
   * (explicit or its delegate's), a key kept before and the commitment, and
   * kept only once it passed. A high S becomes `n - s` with the other `v`.
   * When the signer knows its key (the answer's or one above), the signature
   * must recover to it: a missing recovery byte is added and a wrong one
   * flipped, and a signature that recovers to it with neither is refused.
   * When it knows none, a 64-byte signature is refused, and a 65-byte one is
   * kept with the signed commitment so the key is recovered from them, as on
   * the `signBytes` path.
   */
  private acceptEcdsaSignature(publicKey: string | undefined, signature: string, signedCommitment: string): string {
    const knownKey = publicKey === undefined ? this.knownEcdsaKey() : this.acceptWalletEcdsaKey(publicKey);
    // Word.serialize(): the bytes the wallet signs, and the hex of the commitment.
    const message = hexToBytes(signedCommitment);
    const bytes = hexToBytes(signature);
    const { compact, flipped } = lowS(bytes.slice(0, 64));

    if (knownKey === null) {
      if (bytes.length === 64) {
        throw new Error(
          'MidenWalletSigner: the wallet returned a 64-byte ECDSA signature without its recovery byte and no public key; ' +
            'Guardian needs the 65-byte r||s||v form, so the wallet must return that or its publicKey.',
        );
      }
      const normalized = new Uint8Array([...compact, bytes[64] ^ (flipped ? 1 : 0)]);
      this.lastSignedMessage = message;
      this.lastSignature = normalized;
      return bytesToHex(normalized);
    }

    const given = bytes.length === 65 ? bytes[64] ^ (flipped ? 1 : 0) : 0;
    for (const v of [given, given ^ 1]) {
      const candidate = new Uint8Array([...compact, v]);
      if (recoversTo(message, candidate, knownKey)) return bytesToHex(candidate);
    }
    throw new Error(
      bytes.length === 64
        ? "MidenWalletSigner: the wallet's 64-byte ECDSA signature does not recover to this signer's key with either recovery byte."
        : "MidenWalletSigner: the wallet's ECDSA signature recovers to another key than this signer's.",
    );
  }

  /** The ECDSA key this signer was given (explicit or its delegate's), else one kept before. */
  private knownEcdsaKey(): string | null {
    return this.givenEcdsaKey() ?? this.resolvedPublicKey;
  }

  private givenEcdsaKey(): string | null {
    if (this.explicitPublicKey !== null) return this.explicitPublicKey;
    return this.localAuthSigner === null ? null : validateEcdsaPublicKeyHex(this.localAuthSigner.publicKey);
  }

  /**
   * The key a wallet's answer carried, once it is the key the signer was
   * given, the key kept before, and matches the commitment. A commitment the
   * SDK cannot compute yet fails the request instead of keeping an unchecked key.
   */
  private acceptWalletEcdsaKey(publicKey: string): string {
    const candidate = validateEcdsaPublicKeyHex(publicKey);
    const given = this.givenEcdsaKey();
    if (given !== null) {
      if (candidate.toLowerCase() !== given.toLowerCase()) {
        throw new Error('MidenWalletSigner: the wallet signed with another ECDSA key than the one this signer was given.');
      }
      return given;
    }
    if (this.resolvedPublicKey !== null && candidate.toLowerCase() !== this.resolvedPublicKey.toLowerCase()) {
      throw new Error(
        'MidenWalletSigner: the wallet signed with another ECDSA key than the one it signed with before.',
      );
    }
    return this.verifyAndCache(candidate, true);
  }

  private async signWord(word: { toFelts: () => Array<{ asInt: () => bigint }> }): Promise<string> {
    const bytes = wordToBytes(word);
    const signatureBytes = await this.wallet.signBytes(bytes, 'word');
    assertSchemeTag(this.scheme, signatureBytes);
    const rawSignature = signatureBytes.slice(1);
    if (
      this.scheme === 'ecdsa' &&
      this.explicitPublicKey === null &&
      this.localAuthSigner === null
    ) {
      this.lastSignedMessage = bytes;
      this.lastSignature = rawSignature;
    }
    return bytesToHex(rawSignature);
  }
}

type AuthWord = { toFelts: () => Array<{ asInt: () => bigint }> };

/** An empty or blank endpoint is not one: it is left out of the requests. */
function nonBlank(endpoint: string | undefined): string | undefined {
  return endpoint?.trim() || undefined;
}

const LOOPBACK_HOSTS = ['localhost', '127.0.0.1', '[::1]'];

/**
 * A client's base URL as a wallet is shown it, or `undefined` when it has no
 * such form. A relative base (a proxy path) is resolved against the page when
 * there is one. The result must be `https://`, or `http://` on a loopback
 * host, without credentials, query or fragment, the rule Bread enforces; it
 * is given without a trailing slash.
 */
function showableEndpoint(endpoint: string | undefined): string | undefined {
  const given = nonBlank(endpoint);
  if (given === undefined || /[?#]/.test(given)) return undefined;
  let url: URL;
  try {
    const base = (globalThis as { location?: { href?: string } }).location?.href;
    url = base === undefined ? new URL(given) : new URL(given, base);
  } catch {
    return undefined;
  }
  const secure = url.protocol === 'https:' || (url.protocol === 'http:' && LOOPBACK_HOSTS.includes(url.hostname));
  if (!secure || url.username !== '' || url.password !== '' || url.search !== '' || url.hash !== '') {
    return undefined;
  }
  return url.origin + url.pathname.replace(/\/+$/, '');
}

/** A hex account id as `0x` + lowercase hex; anything else (a Bech32 address) as given. */
function normalizeAccountId(accountId: string): string {
  const trimmed = accountId.trim();
  return /^(0x)?[0-9a-f]+$/i.test(trimmed) ? `0x${trimmed.replace(/^0x/i, '').toLowerCase()}` : trimmed;
}

/** The fields that name one kind of Guardian authentication; the signer adds the rest. */
type AuthRequestFields =
  | { kind: 'accountRequest'; accountId: string; timestamp: number; requestPayload?: Uint8Array }
  | { kind: 'lookup'; keyCommitment: string; timestampMs: number }
  | { kind: 'sessionGrant'; grant: SessionGrantFields }
  | { kind: 'sessionRevokeAll'; signerCommitment: string; timestampMs: number };

/**
 * Reject a wallet signature whose scheme tag names the other scheme.
 *
 * A wallet that exposes only a key commitment gives no scheme, so the signer's
 * scheme can be wrong. Failing here names the mismatch instead of letting
 * Guardian reject an undecodable signature.
 */
function assertSchemeTag(scheme: SignatureScheme, signatureBytes: Uint8Array): void {
  const tag = signatureBytes[0];
  const walletScheme: SignatureScheme | null =
    tag === ECDSA_AUTH_SCHEME_ID ? 'ecdsa' : tag === FALCON_AUTH_SCHEME_ID ? 'falcon' : null;
  if (walletScheme !== null && walletScheme !== scheme) {
    throw new Error(
      `MidenWalletSigner: the wallet signed with ${walletScheme} (${signatureBytes.length} bytes) ` +
        `but this signer is configured for ${scheme}; select ${walletScheme}.`,
    );
  }
}

/**
 * `r||s` with a low S: miden-crypto verifies only low-S ECDSA signatures. A
 * high S becomes `n - s`, which recovers with the other recovery byte.
 */
function lowS(compact: Uint8Array): { compact: Uint8Array; flipped: boolean } {
  const n = secp256k1.CURVE.n;
  const s = BigInt(bytesToHex(compact.slice(32, 64)));
  if (s <= n >> 1n) return { compact, flipped: false };
  return { compact: new Uint8Array([...compact.slice(0, 32), ...hexToBytes((n - s).toString(16).padStart(64, '0'))]), flipped: true };
}

/** Whether a 65-byte `r||s||v` signature over `message` recovers to `publicKey`. */
function recoversTo(message: Uint8Array, signature: Uint8Array, publicKey: string): boolean {
  try {
    return (
      EcdsaFormat.recoverCompressedPublicKeyHex(message, signature).toLowerCase() ===
      EcdsaFormat.compressPublicKey(publicKey).toLowerCase()
    );
  } catch {
    return false;
  }
}

/** Raw signature lengths in bytes, without the SDK's scheme tag byte. */
const FALCON_RAW_SIGNATURE_BYTES = 1524;
const ECDSA_RAW_SIGNATURE_BYTES = [64, 65];

/**
 * Check the signature a dedicated request's answer carries and return it as
 * `0x` + lowercase hex: hex, the scheme's raw length, and no leading scheme
 * tag byte (a wallet that reuses its `signBytes` output would send one, and
 * Guardian would read the tag as part of the signature). A 65-byte ECDSA
 * signature must end in a recovery byte; an Ethereum-style 27/28 becomes the
 * 0/1 Guardian reads.
 *
 * Only a length one past the raw one says a tag is present (1525 Falcon, 66
 * ECDSA bytes), plus a 65-byte ECDSA signature whose last byte is no recovery
 * byte: a tagged 64-byte one. A 65-byte signature whose `r` merely starts with
 * 0x01 is a valid signature.
 */
function rawWalletSignatureHex(scheme: SignatureScheme, signature: string): string {
  const clean = signature.trim().replace(/^0x/i, '').toLowerCase();
  if (!/^([0-9a-f]{2})+$/.test(clean)) {
    throw new Error('MidenWalletSigner: the wallet returned a signature that is not hex.');
  }
  const bytes = hexToBytes(clean);
  const tag = authSchemeId(scheme);
  const expected = scheme === 'falcon' ? [FALCON_RAW_SIGNATURE_BYTES] : ECDSA_RAW_SIGNATURE_BYTES;
  const recoveryByte = bytes[bytes.length - 1];
  const validRecoveryByte = [0, 1, 27, 28].includes(recoveryByte);
  const tagged =
    bytes[0] === tag &&
    (scheme === 'falcon'
      ? bytes.length === FALCON_RAW_SIGNATURE_BYTES + 1
      : bytes.length === 66 || (bytes.length === 65 && !validRecoveryByte));
  if (tagged) {
    throw new Error(
      `MidenWalletSigner: the wallet returned the ${scheme} signature with its leading scheme tag byte; ` +
        'return the raw signature without it.',
    );
  }
  if (!expected.includes(bytes.length)) {
    throw new Error(
      `MidenWalletSigner: the wallet returned a ${bytes.length}-byte ${scheme} signature; ` +
        `expected ${expected.join(' or ')} bytes.`,
    );
  }
  if (scheme === 'ecdsa' && bytes.length === 65 && !validRecoveryByte) {
    throw new Error(
      `MidenWalletSigner: the wallet returned an ECDSA recovery byte of ${recoveryByte}; expected 0/1 or 27/28.`,
    );
  }
  return scheme === 'ecdsa' && bytes.length === 65 ? EcdsaFormat.normalizeRecoveryByte(`0x${clean}`) : `0x${clean}`;
}

/**
 * Validate an ECDSA public key and return its compressed (33-byte) form.
 *
 * The key must be a 33-/65-byte hex key AND a real secp256k1 curve point; a
 * malformed or off-curve key throws immediately (SDK-independent) rather than
 * degrading to the commitment or surfacing as an opaque kernel assertion at
 * execute time. Mirrors the format handling ParaSigner does for explicit keys.
 */
function validateEcdsaPublicKeyHex(publicKey: string): string {
  if (!EcdsaFormat.validatePublicKeyHex(publicKey)) {
    throw new Error(
      'MidenWalletSigner: invalid ECDSA public key (expected a 33- or 65-byte hex key); ' +
        'refusing to fall back to the commitment.',
    );
  }
  const compressed = EcdsaFormat.compressPublicKey(publicKey);
  if (!EcdsaFormat.isValidPublicKeyPoint(compressed)) {
    throw new Error(
      'MidenWalletSigner: invalid ECDSA public key (not a valid secp256k1 point); ' +
        'refusing to fall back to the commitment.',
    );
  }
  return compressed;
}
