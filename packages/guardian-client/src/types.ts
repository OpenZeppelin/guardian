import type { SessionOperation, WriteSequencer } from './session-request.js';
import type { TransactionRequestEnvelope } from './request-envelope.js';

import type { RequestAuthPayload } from './auth-request.js';
import type { ServerExecutionCapability } from './execution.js';

export interface Signer {
  readonly commitment: string;
  readonly publicKey: string;
  readonly scheme: SignatureScheme;
  /** Selects EIP-712 request authentication; absent keeps the raw signature path. */
  readonly requestAuthFormat?: 'eip712';
  /** Tags an ECDSA proposal approval as an EIP-712 transaction-summary signature. */
  readonly proposalMessageFormat?: 'eip712';
  signAccountIdWithTimestamp(
    accountId: string,
    timestamp: number,
    context?: SignContext
  ): Promise<string> | string;
  signRequest?(
    accountId: string,
    timestamp: number,
    requestPayload: RequestAuthPayload,
    context?: SignContext
  ): Promise<string> | string;
  signCommitment(commitmentHex: string): Promise<string> | string;

  /**
   * Approve a proposal with its transaction summary in hand, for signers that
   * show the transaction before they sign (a wallet that refuses a bare
   * commitment). The result is a signature over `commitment`, exactly as
   * {@link signCommitment} returns it. Optional: when absent, proposals are
   * approved through {@link signCommitment}.
   */
  signProposal?(proposal: ProposalToSign): Promise<string> | string;

  /**
   * Sign the lookup-bound digest for `/state/lookup`. The implementation
   * Raw signers sign `LookupAuthMessage::to_word(timestamp_ms, key_commitment)`;
   * EIP-712 signers sign that hash as `GuardianLookup(bytes32 lookupHash)`.
   * Both are domain-separated from `AuthRequestMessage`. The canonical implementation
   * lives in `@openzeppelin/miden-multisig-client/lookupAuth.ts`; this
   * zero-dependency package does not pull in the Miden SDK to compute it.
   *
   * Optional: signers that do not implement it cause the HTTP client to
   * throw a clear error rather than send a signature the server will reject.
   */
  signLookupMessage?(
    keyCommitmentHex: string,
    timestampMs: number,
    context?: SignContext
  ): Promise<string> | string;

  /**
   * Sign a session grant once, authorizing a delegated signer to sign
   * per-account requests. Raw signers sign the grant's Eidos digest; EIP-712
   * signers sign readable `GuardianSession` typed data. The canonical
   * implementation lives in `@openzeppelin/miden-multisig-client`.
   */
  signSessionGrant?(grant: SessionGrantFields, context?: SignContext): Promise<string> | string;

  /**
   * Sign the account-less revoke-all message for `POST /session/revoke-all`,
   * which ends every session of this signer on the Guardian. Raw signers sign
   * its Eidos digest; EIP-712 signers sign `GuardianSessionRevokeAll` typed data.
   */
  signSessionRevokeAll?(
    signerCommitment: string,
    timestampMs: number,
    context?: SignContext
  ): Promise<string> | string;
}

/**
 * What the caller of a signer knows about the request being signed. A signer
 * may show it; it is not part of what is signed. One signer can serve several
 * GUARDIAN clients, so this travels with each request instead of living on
 * the signer.
 */
export interface SignContext {
  /** Base URL of the GUARDIAN the signed request goes to. */
  guardianEndpoint?: string;
}

/** A proposal as a signer that shows it before signing receives it. */
export interface ProposalToSign {
  /** Hex commitment of the transaction summary: the proposal id, and what is signed. */
  commitment: string;
  /** Base64 of the serialized `TransactionSummary`. */
  txSummary: string;
  /** Hex id of the multisig account the proposal belongs to. */
  accountId: string;
  /** Base URL of the GUARDIAN the approval goes to, when the caller has one. */
  guardianEndpoint?: string;
}

/**
 * Fields of a session grant, as the wallet signs and displays them. The scope
 * is fixed in v1 (every account the signer cosigns on this Guardian) and is
 * not a field.
 */
export interface SessionGrantFields {
  /** Hex commitment of the wallet key that signs the grant. */
  signerCommitment: string;
  /** Hex SEC1-compressed P-256 delegated-signer public key (33 bytes). */
  sessionPublicKey: string;
  /**
   * The website asking for the session, e.g. `https://app.example`; empty
   * outside a browser. The wallet displays it so the user sees who asks;
   * Guardian does not check it against requests.
   */
  origin: string;
  /** Unix seconds. */
  issuedAt: number;
  /** Unix seconds. */
  expiresAt: number;
  /** This Guardian's ACK key commitment for the wallet's scheme (`GET /pubkey`). */
  guardianCommitment: string;
  /** `environment` from `GET /status`. */
  network: string;
}

/**
 * Why a client stopped using a session:
 * - `logout`: the app ended it with `revokeSession` or `revokeAllSessions`
 *   (the multisig SDK also logs out a session it replaces); do not start a
 *   new one in response;
 * - `expired`: it reached its expiry;
 * - `revoked`: Guardian answered `session_revoked` (logout or revoke-all
 *   elsewhere);
 * - `rejected`: Guardian no longer accepts it (`authentication_failed`, e.g.
 *   after a restart forgot it or the Guardian key was rotated).
 */
export type SessionEndReason = 'logout' | 'expired' | 'revoked' | 'rejected';

/**
 * Signs session-eligible requests on behalf of a wallet after a session grant
 * was registered. Requests carry `x-auth-format: session-v2`.
 */
export interface SessionRequestSigner {
  /** Hex SEC1-compressed P-256 session public key, sent as `x-pubkey`. */
  readonly publicKey: string;
  /**
   * Commitment of the wallet that granted the session. The client only uses
   * the session while that wallet is its signer.
   */
  readonly signerCommitment: string;
  /** Unix seconds. */
  readonly expiresAt: number;
  /**
   * The next request timestamp (Unix ms) for `accountId`: strictly increasing
   * per account for this session, never more than a second ahead of the
   * clock, and jumped near that limit when `afterReplay` (see
   * `SessionTimestamps`).
   */
  nextTimestamp(accountId: string, afterReplay: boolean): Promise<number>;
  /** Orders this session's writes per account; shared by every client using it. */
  readonly writeSequencer: WriteSequencer;
  /**
   * Sign the version 2 envelope (see `sessionRequestEnvelope`) of this
   * request over HTTP as `operation`.
   */
  signRequest(
    operation: SessionOperation,
    accountId: string,
    timestamp: number,
    requestPayload: RequestAuthPayload
  ): Promise<string> | string;
  /** Sign the account-less `SessionLogoutMessage` for `POST /session/logout`. */
  signLogout(timestampMs: number): Promise<string> | string;
  /** Called once when the client stops using the session. */
  onEnded?(reason: SessionEndReason): void;
}

export interface CreateSessionRequest {
  scheme: SignatureScheme;
  /** `eip712` for EIP-712 wallet signatures; omitted for raw signatures. */
  authFormat?: 'eip712';
  /** Wallet public key; required for ECDSA. */
  publicKey?: string;
  signature: string;
  grant: SessionGrantFields;
}

/** How a Guardian expects session requests to be signed. */
export interface SessionRequestPolicy {
  /**
   * The session request envelope version; this client signs 2, under which
   * each signed session read is admitted once, within 60 s of server time,
   * except the canonical nonce poll, accepted every time within 60 s behind
   * and 30 s ahead.
   */
  requestAuthVersion: number;
}

export interface CreateSessionResponse extends SessionRequestPolicy {
  signerCommitment: string;
  /** RFC 3339 UTC. */
  expiresAt: string;
}

/** Session parameters a Guardian advertises on `GET /status`. */
export interface SessionsStatus extends Partial<SessionRequestPolicy> {
  /** Grants may expire at most this many seconds after registration. */
  maxTtlSeconds: number;
}

export interface FalconSignature {
  scheme: 'falcon';
  signature: string;
}

export interface EcdsaSignature {
  scheme: 'ecdsa';
  signature: string;
  publicKey?: string;
  messageFormat?: 'eip712';
}

export type ProposalSignature = FalconSignature | EcdsaSignature;

export type SignatureScheme = 'falcon' | 'ecdsa';

/** One cosigner of a {@link AuthConfig} `Miden` auth and the scheme Guardian verifies its signatures under. */
export interface MidenCosignerConfig {
  commitment: string;
  scheme: SignatureScheme;
}

export type AuthConfig =
  | {
      MidenFalconRpo: {
        cosigner_commitments: string[];
      };
    }
  | {
      MidenEcdsa: {
        cosigner_commitments: string[];
      };
    }
  /**
   * Cosigners that each carry their own scheme, and the GUARDIAN's scheme
   * (issue #563). Send it only for an account whose cosigners and GUARDIAN
   * do not all share one scheme; servers before #563 reject it, and the
   * single-scheme variants keep serving the accounts that do.
   */
  | {
      Miden: {
        cosigners: MidenCosignerConfig[];
        guardian_scheme: SignatureScheme;
      };
    };

export interface CosignerSignature {
  signerId: string;
  signature: ProposalSignature;
  timestamp: string;
}

export type DeltaStatus =
  | { status: 'pending'; timestamp: string; proposerId: string; cosignerSigs: CosignerSignature[] }
  | { status: 'candidate'; timestamp: string }
  | { status: 'canonical'; timestamp: string }
  /** Candidate the Guardian gave up verifying (retry exhaustion, a
   * confirmed-diverged observation, or an orphaned position in the
   * account's candidate queue after its predecessor was parked) but
   * kept for background reconciliation (issue #345 / #17); promoted to
   * `canonical` if the chain ever shows it landed, dropped after a
   * server-side TTL otherwise. */
  | {
      status: 'retained';
      timestamp: string;
      reason?: 'retry_exhausted' | 'diverged' | 'orphaned';
    }
  | { status: 'discarded'; timestamp: string; reason?: string };

export type ProposalType =
  | 'add_signer'
  | 'remove_signer'
  | 'change_threshold'
  | 'update_procedure_threshold'
  | 'switch_guardian'
  | 'consume_notes'
  | 'p2id'
  | 'custom'
  // Arbitrary server-defined proposal labels (issue #266); known literals are
  // kept for autocomplete while `(string & {})` admits any custom label.
  | (string & {});

export interface ProposalMetadata {
  proposalType?: ProposalType;
  targetThreshold?: number;
  requiredSignatures?: number;
  signerCommitments?: string[];
  /**
   * Target signer schemes (`"falcon"` / `"ecdsa"`), index-aligned with
   * `signerCommitments`, for an update-signers proposal whose signers do not
   * all share one scheme (issue #563). Absent => every target signer keeps the
   * proposer's scheme. GUARDIAN stores the proposer's values as sent, so a
   * consumer validates them, as it validates the rest of the metadata against
   * the transaction summary, before relying on them.
   */
  signerSchemes?: string[];
  targetProcedure?: string;
  salt?: string;
  description?: string;
  newGuardianPubkey?: string;
  newGuardianEndpoint?: string;
  noteIds?: string[];
  /** consume_notes metadata version (issue #229). Absent => v1. */
  consumeNotesMetadataVersion?: number;
  /** v2 embedded notes (base64), index-aligned with `noteIds`. */
  consumeNotesNotes?: string[];
  recipientId?: string;
  faucetId?: string;
  amount?: string;
  /** P2ID note visibility, "public" or "private" (issue #322). Absent => public. */
  noteType?: string;
  /**
   * The block the proposal's transaction summary binds. Not signed: the
   * multisig SDKs read the block from the summary and refuse a proposal whose
   * value disagrees, so a wrong value can deny a proposal but never get a
   * wrong one accepted.
   */
  boundBlockNum?: number;
  /** Legacy: the base64 Miden `ChainAnchor` 0.18 clients wrote instead of `boundBlockNum`. */
  chainAnchor?: string;
  /** P2IDE reclaim block height (issue #366). Presence of either height means a P2IDE note. */
  reclaimHeight?: number;
  /** P2IDE timelock block height (issue #366). */
  timelockHeight?: number;
}

export interface DeltaObject {
  accountId: string;
  nonce: number;
  prevCommitment: string;
  newCommitment?: string;
  deltaPayload: {
    txSummary: { data: string };
    signatures: Array<{ signerId: string; signature: ProposalSignature }>;
    metadata?: ProposalMetadata;
    /** The request a Guardian-executable proposal stores. Absent on a self-executed one. */
    transactionRequest?: TransactionRequestEnvelope;
  };
  ackSig?: string;
  ackPubkey?: string;
  ackScheme?: string;
  status: DeltaStatus;
}

export interface ExecutionDelta {
  accountId: string;
  nonce: number;
  prevCommitment: string;
  newCommitment?: string;
  deltaPayload: { data: string };
  ackSig?: string;
  status: DeltaStatus;
}

export interface StateObject {
  accountId: string;
  commitment: string;
  stateJson: { data: string };
  createdAt: string;
  updatedAt: string;
  /** `falcon` or `ecdsa` when the account's cosigners and GUARDIAN share that scheme, `mixed` when they do not. */
  authScheme?: string;
}

/** A queued candidate the queue tail replays (`GET /state/tail`). */
export interface QueuedCandidate {
  /** The account nonce the candidate's transaction leaves the account at. */
  nonce: number;
  /** The state it builds on: the canonical state for the oldest, the previous candidate's `newCommitment` after it. */
  prevCommitment: string;
  /** The state it leaves the account at. */
  newCommitment: string;
}

/**
 * The queue tail (`GET /state/tail`, issue #517): the state a new delta or
 * proposal must build on while the account's candidate queue holds
 * candidates, and the candidates that lead to it.
 */
export interface StateTail {
  /**
   * The canonical state with every queued candidate applied, shaped as
   * `getState` returns a state; the canonical state itself when nothing is
   * queued. Not on chain until the queued candidates land.
   */
  state: StateObject;
  /**
   * The queued candidates, oldest first: the first builds on the canonical
   * state, each later one on the one before it, and the last one's
   * `newCommitment` is the tail's commitment. Empty when nothing is queued.
   */
  queue: QueuedCandidate[];
  /**
   * Whether the queue takes a delta or proposal built on this tail now.
   * False while the queue is full (at the default depth of 1, whenever
   * anything is queued), while the tail changes the account's signers or
   * guardian key, or while its newest candidate was queued by a server before
   * 0.19.0 under a label other than its nonce: a submission on the tail then
   * gets `conflict_pending_delta`, so wait for the queue to drain and read
   * again. True holds only at this read: the tail can move before the push,
   * and the account's status and the proposal limits still apply.
   */
  acceptsSubmissions: boolean;
}

/**
 * Head of the latest canonical state (`GET /state/nonce`): the account
 * nonce carried by the state GUARDIAN holds as canonical and that state's
 * commitment, without the state blob. A client can skip `getState` when
 * `nonce` is below its local account nonce, or equal to it with the same
 * `commitment`; an equal nonce at a different commitment means the local
 * account diverged from GUARDIAN, so it fetches the state.
 */
export interface CanonicalNonce {
  accountId: string;
  nonce: number;
  commitment: string;
}

export interface ConfigureRequest {
  accountId: string;
  auth: AuthConfig;
  initialState: { data: string; accountId: string };
}

export interface ConfigureResponse {
  success: boolean;
  message: string;
  ackPubkey?: string;
  ackCommitment?: string;
}

export interface PubkeyResponse {
  commitment: string;
  pubkey?: string;
}

export interface StatusResponse {
  status: string;
  version: string;
  gitCommit: string;
  environment: string;
  startedAt: string;
  uptimeSeconds: number;
  /**
   * Whether the server accepts Guardian execution requests. Absent on a Guardian that predates
   * Guardian execution: it does not offer it.
   */
  execution?: ServerExecutionCapability;
  /** Present on every Guardian that accepts session grants; absent on older servers. */
  sessions?: SessionsStatus;
}

export interface DeltaProposalRequest {
  accountId: string;
  nonce: number;
  deltaPayload: {
    txSummary: { data: string };
    signatures: Array<{ signerId: string; signature: ProposalSignature }>;
    metadata?: ProposalMetadata;
    /** The request a Guardian-executable proposal stores. Omit for a self-executed one. */
    transactionRequest?: TransactionRequestEnvelope;
    /**
     * Commitment of the state the summary was built on (issue #517). GUARDIAN
     * 0.19.0 and later record the proposal only when it is the queue tail,
     * refusing a base another queued candidate claimed with
     * `conflict_pending_delta` and an unknown one with `commitment_mismatch`.
     * Omit it to be judged by the nonce alone; earlier servers store it with
     * the payload and ignore it.
     */
    baseCommitment?: string;
  };
}

export interface DeltaProposalResponse {
  delta: DeltaObject;
  commitment: string;
}

/**
 * The answer of a proposal check that passed: the Guardian's policy modules
 * would let the proposal be created. A refusal is thrown as the same error
 * creation returns.
 */
export interface CheckProposalResult {
  allowed: true;
  /** False when a module that opts out of checks was skipped. */
  complete: boolean;
}

/** A policy the Guardian applies to the account, as far as its operator discloses it. */
export interface Policy {
  moduleId: string;
  /** Where it runs, for example `before_proposal_created`. */
  hooks: string[];
  description: string;
  /** The rule's parameters, where disclosed. */
  params?: Record<string, unknown>;
  /** This account's own stricter layer on the rule, where disclosed. */
  accountLayer?: Record<string, unknown>;
}

export interface ProposalsResponse {
  proposals: DeltaObject[];
}

export interface SignProposalRequest {
  accountId: string;
  commitment: string;
  signature: ProposalSignature;
}

export interface AbandonCandidateResponse {
  accountId: string;
  nonce: number;
  /**
   * `'pending'` while the guardian's worker still has to resolve the
   * abandon intent (the account stays locked until then); `'abandoned'`
   * once the delta is discarded as client-abandoned and the account
   * released; `'retained'` when the worker had already stopped
   * verifying the candidate and released the account — unlocked, but
   * the on-chain outcome is still uncertain: background reconciliation
   * may promote the delta until its retention TTL expires.
   */
  state: 'pending' | 'abandoned' | 'retained';
  /**
   * RFC 3339 UTC timestamp of the recorded abandon request. Retries
   * return the original timestamp; absent once resolved.
   */
  abandonRequestedAt?: string;
  /**
   * The abandoned delta's `new_commitment`. Another delta can later take
   * the same nonce (a Guardian execution archives the abandoned one), so
   * pass this to `abandonStatus` to poll for this delta.
   */
  commitment: string;
}

/**
 * Resolution of an abandon request, as observed via the delta feed.
 * `'retained'` means the account slot is released but the on-chain
 * outcome is still uncertain — "unlocked but unresolved", never to be
 * read as "the transaction did not land". When another delta has taken
 * the nonce, `'abandoned'` means it is canonical (the abandoned
 * transaction can no longer land) and `'waiting'` that it is still a
 * candidate.
 */
export type AbandonStatus = 'waiting' | 'landed' | 'abandoned' | 'retained' | 'unexpected';

export interface PushDeltaResponse {
  accountId: string;
  nonce: number;
  newCommitment?: string;
  ackSig?: string;
  ackPubkey?: string;
  ackScheme?: string;
}

/**
 * Single match in a `/state/lookup` response. Wrapped in its own type so the
 * shape can be extended (role tags, per-account metadata) in a forward-
 * compatible way — additive server fields will not break existing clients.
 */
export interface LookupAccount {
  accountId: string;
}

/** Response shape for `lookupAccountByKeyCommitment`. */
export interface LookupResponse {
  accounts: LookupAccount[];
}

/** Note classification decoded from the on-chain note script. */
export type HistoryNoteTag = 'p2id' | 'p2ide' | 'pswap' | 'mint' | 'burn' | 'custom';

/** On-chain note visibility from the note metadata. */
export type HistoryNoteVisibility = 'public' | 'private';

/** Which section of the persisted payload failed to decode. */
export type HistoryDecodeSection =
  | 'tx_summary'
  | 'metadata'
  | 'input_notes'
  | 'output_notes'
  | 'vault'
  | 'storage';

/**
 * Delta lifecycle status of a history entry. Only `canonical` is
 * emitted today; the set widens if the feed gains a status filter.
 */
export type HistoryEntryStatus = 'canonical';

/**
 * One decoded asset inside a history note. `amount` is a base-10
 * string for fungible assets, absent for non-fungible ones.
 */
export interface HistoryNoteAsset {
  assetId: string;
  kind: 'fungible' | 'non_fungible';
  amount?: string;
}

/**
 * One decoded note attached to a history entry. `sender` / `recipient`
 * are account IDs when the note script exposes them.
 */
export interface HistoryNote {
  noteId: string;
  tag: HistoryNoteTag;
  /** On-chain visibility from the note metadata. */
  noteType: HistoryNoteVisibility;
  assets: HistoryNoteAsset[];
  sender?: string;
  recipient?: string;
}

/**
 * Why a history entry's note sections are empty: the persisted payload
 * could not be decoded server-side (schema drift). The entry itself is
 * still returned.
 */
export interface HistoryDecodeWarning {
  section: HistoryDecodeSection;
  reason: string;
}

/** One canonical transaction in an account's history (issue #413). */
export interface HistoryEntry {
  nonce: number;
  /** Delta lifecycle status; always `canonical` today. */
  status: HistoryEntryStatus;
  /** RFC 3339 UTC timestamp at which the delta became canonical. */
  timestamp: string;
  /**
   * Account commitment after this transaction; `undefined` when the
   * stored row predates commitment recording.
   */
  newCommitment?: string;
  inputNotes: HistoryNote[];
  outputNotes: HistoryNote[];
  decodeWarnings: HistoryDecodeWarning[];
}

/** One page of canonical delta history, newest-first by nonce. */
export interface HistoryPage {
  entries: HistoryEntry[];
  /** Opaque resume token; `undefined` when the feed is exhausted. */
  nextCursor?: string;
}

/** Options for `getDeltaHistory`. */
export interface HistoryOptions {
  /** Page size in `[1, 500]`; server default 50 when omitted. */
  limit?: number;
  /** Opaque `nextCursor` from a previous page. */
  cursor?: string;
}
