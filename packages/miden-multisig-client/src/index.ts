/**
 * @openzeppelin/miden-multisig-client
 *
 * TypeScript SDK for Miden multisig accounts with Guardian integration.
 *
 * @example
 * ```typescript
 * import {
 *   MultisigClient,
 *   FalconSigner,
 * } from '@openzeppelin/miden-multisig-client';
 * import { MidenClient, AuthSecretKey } from '@miden-sdk/miden-sdk';
 *
 * const midenClient = await MidenClient.createDevnet({ useWorker: false });
 * const secretKey = AuthSecretKey.rpoFalconWithRNG(undefined);
 *
 * // Store in miden-sdk's keystore
 * await midenClient.keystore.insert(secretKey.publicKey(), secretKey);
 *
 * // Create a signer
 * const signer = new FalconSigner(secretKey);
 *
 * // Create multisig client. Both endpoints are required; midenRpcEndpoint
 * // must point at the same network as the injected MidenClient.
 * const client = new MultisigClient(midenClient, {
 *   guardianEndpoint: 'http://localhost:3000',
 *   midenRpcEndpoint: 'https://rpc.devnet.miden.io',
 *   prover: {
 *     url: 'https://prover.example',
 *     retry: { maxAttempts: 4 },
 *   },
 * });
 *
 * // Get GUARDIAN's ACK commitment for the account's signature scheme
 * const { commitment: guardianCommitment } = await client.guardianClient.getPubkey(signer.scheme);
 *
 * // Create multisig account
 * const config = { threshold: 2, signerCommitments: [signer.commitment, ...], guardianCommitment };
 * const multisig = await client.create(config, signer);
 *
 * // Register on GUARDIAN and work with proposals
 * await multisig.registerOnGuardian();
 * await multisig.syncProposals();
 * ```
 */

export {
  MultisigClient,
  type MultisigClientConfig,
  type RecoveredAccount,
} from './client.js';
export type {
  TransportRecoveryReport,
  TransportRecoveryStatus,
} from './recovery/transportDrain.js';
export type { ProverConfig, ProverRetryPolicy } from './prover/config.js';
export type { RpcConfig, RpcRetryPolicy } from './rpc/config.js';
export { lookupAuthDigest } from './lookupAuth.js';
export {
  SESSION_GRANT_SCOPE,
  describeSessionGrant,
  sessionGrantDigest,
  sessionLogoutDigest,
  sessionRevokeAllDigest,
} from './session/grant.js';
export {
  GuardianSession,
  IndexedDbSessionKeyStore,
  type GuardianSessionOptions,
  WebCryptoSessionKey,
  type SessionKeyStore,
  type StoredSessionKey,
} from './session/key.js';
export {
  GuardianSessionsUnsupportedError,
  SessionGrantDeclinedError,
  endGuardianSession,
  resumeGuardianSession,
  revokeAllGuardianSessions,
  startGuardianSession,
  type StartSessionOptions,
} from './session/manager.js';
export {
  Multisig,
  type AccountState,
  type SyncStateResult,
  type CreateProposalOptions,
  type CreateSignerProposalOptions,
  type CreateP2idProposalOptions,
  type CheckableTransaction,
} from './multisig.js';
export { AccountInspector, type DetectedMultisigConfig, type VaultBalance } from './inspector.js';
export {
  ChainBehindBoundBlockError,
  executeForSummaryAtTip,
  summaryApprovalExpirationBlockNum,
  summaryBoundBlockNum,
  summarySalt,
  buildUpdateSignersTransactionRequest,
  buildUpdateProcedureThresholdTransactionRequest,
  buildUpdateGuardianTransactionRequest,
  buildConsumeNotesTransactionRequest,
  buildConsumeNotesTransactionRequestFromNotes,
  buildP2idTransactionRequest,
  requestBoundBlockNum,
  requestSaltHex,
  MAX_APPROVAL_EXPIRATION_DELTA,
  parseP2idNoteType,
  p2idNoteTypeToMetadata,
  type P2idTransactionOptions,
  type P2ideHeightOptions,
} from './transaction.js';
// Commitment derivation for hand-rolled export/import flows (issue #433):
// the proposal id is the tx summary's commitment, recomputed from the
// serialized summary exactly as import verification does. Returns normalized
// hex, directly comparable to `ExportedProposal.commitment` / `Proposal.id`.
export { computeCommitmentFromTxSummary } from './multisig/helpers.js';
export type {
  MultisigRequestOptions,
  SignatureOptions,
} from './transaction/options.js';

export { GuardianHttpClient, GuardianHttpError } from '@openzeppelin/guardian-client';
export type { CheckProposalResult, GuardianErrorMeta, ModuleRefusal, Policy } from '@openzeppelin/guardian-client';
// Typed error-code vocabulary (issue #318): branch on GuardianErrorCode,
// never on message text; unknown wire codes surface via rawCode.
export {
  GUARDIAN_ERROR_CODES,
  isGuardianErrorCode,
  normalizeGuardianErrorCode,
} from '@openzeppelin/guardian-client';
export type { GuardianErrorCode } from '@openzeppelin/guardian-client';
export {
  EXECUTION_FAILURE_CODES,
  EXECUTION_STATES,
  EXPIRATION_BOUNDS,
  FOREIGN_ACCOUNT_UNAVAILABLE_REASONS,
  REQUEST_INVALID_REASONS,
  isTerminalExecutionState,
} from '@openzeppelin/guardian-client';
export {
  DEFAULT_EXECUTION_WAIT_OPTIONS,
  GuardianExecutionRefusedError,
  GuardianExecutionWaitTimeoutError,
  LocalExecutionRequiredError,
  ProposalNotHeldLocallyError,
  describeLocalExecutionReason,
  localExecutionReason,
  type ExecutionWaitOptions,
  type LocalExecutionReason,
} from './multisig/guardianExecution.js';
export { GuardianExecutionInDoubtError } from './multisig/executionDoubt.js';
export type {
  ExecutionFailure,
  ExecutionFailureCode,
  ExecutionState,
  ExpirationBound,
  ForeignAccountUnavailableReason,
  ProposalExecution,
  RequestInvalidReason,
  TransactionRequestEnvelope,
} from '@openzeppelin/guardian-client';
export {
  GUARDIAN_EXECUTABLE_APPROVAL_EXPIRATION_DELTA,
  GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA,
} from './transaction/expiration.js';
export type { ProposalExecutionMode } from './transaction/expiration.js';
export type {
  HistoryDecodeSection,
  HistoryDecodeWarning,
  HistoryEntry,
  HistoryEntryStatus,
  HistoryNote,
  HistoryNoteAsset,
  HistoryNoteTag,
  HistoryNoteVisibility,
  HistoryOptions,
  HistoryPage,
} from '@openzeppelin/guardian-client';

// Codeless transport-failure classification (feature 009, User Story 3).
export { isLikelyNetworkError, toUserFacingError } from './connectivity.js';
export type { ConnectivityCategory, UserFacingError } from './connectivity.js';

// The wallet-facing recovery flow (`Multisig.recoverNotes`) and its report
// types. The individual strategies are internal — the flow is the one entry
// point, so callers cannot accidentally skip the required context (tracked
// account, synced store) or the final verifying sync.
export type {
  NoteImportOutcome,
  NoteImportSource,
  NoteImportStatus,
} from './recovery/proposalNoteImport.js';
export type { BlockRange, PublicBackfillReport } from './recovery/publicNoteBackfill.js';
export type {
  NoteRecoveryReport,
  RecoverNotesOptions,
  RecoveryStep,
  RecoveryStepProblem,
} from './recovery/recoverNotes.js';

export {
  FalconSigner,
  EcdsaSigner,
  Eip712Signer,
  LedgerSigner,
  ParaSigner,
  MidenWalletSigner,
  type ParaSigningContext,
  type Eip1193SignerProvider,
  type MidenWalletSignerOptions,
  type WalletCosignature,
  type WalletGuardianAuthRequest,
  type WalletProposalApprovalRequest,
  type WalletSigningContext,
} from './signer.js';
export { PublicKeyFormat } from './utils/key.js';
export { EcdsaFormat } from './utils/ecdsa.js';
export { tryComputeEcdsaCommitmentHex } from './utils/signature.js';

export {
  createMultisigAccount,
  validateMultisigConfig,
  buildMultisigStorageSlots,
  buildGuardianStorageSlots,
  storageLayoutBuilder,
  StorageLayoutBuilder,
  resolveSignerSpecs,
  SignerSchemeMismatchError,
  KeySchemeMismatchError,
  GuardianMixedSchemesUnsupportedError,
  type SignerSchemeChange,
  type SignerSchemeErrorCode,
} from './account/index.js';

export {
  CONSUME_NOTES_METADATA_VERSION_V2,
  MAX_CONSUME_NOTES_METADATA_BYTES,
  isConsumeNotesV1,
  isConsumeNotesV2,
  isProposalActionable,
  type ProposalVerification,
  isP2idNoteVisibility,
  type P2idNoteVisibility,
  MAX_P2IDE_BLOCK_HEIGHT,
  parseP2ideHeight,
} from './types/proposal.js';

export {
  LEGACY_CONSUME_NOTES_ENABLED,
} from './multisig/config.js';

export {
  type ConsumeNotesErrorCode,
  NoteBindingMismatchError,
  UnsupportedMetadataVersionError,
  ConsumeNotesMetadataOversizeError,
  LegacyConsumeNotesNoteMissingError,
  ConsumeNoteNotAuthenticatedError,
} from './multisig/consumeNotesErrors.js';

export {
  type AuthArgErrorCode,
  BoundBlockMismatchError,
  BoundBlockNotDeclaredError,
  MultisigAuthArgsMissingError,
  ProposalSaltMalformedError,
  TransactionSummaryLayoutError,
} from './multisig/authArgErrors.js';

export {
  noteToBase64,
  noteFromBase64,
} from './utils/encoding.js';

export {
  PROCEDURE_ROOTS,
  getProcedureRoot,
  isProcedureName,
  getProcedureNames,
  type ProcedureName,
} from './procedures.js';

export type {
  // Account types
  MultisigAccountState,
  MultisigConfig,
  CreateAccountResult,
  ProcedureThreshold,
  SignerSpec,
  SignerInput,

  // Proposal types
  Proposal,
  ProposalStatus,
  ProposalSignatureEntry,
  ProposalMetadata,
  ProposalType,
  ExportedProposal,
  ExportedTransactionProposal,
  SignTransactionProposalParams,
  TransactionProposal,
  TransactionProposalSignature,
  TransactionProposalStatus,

  // Transaction types
  TransactionType,

  // Note types
  ConsumableNote,
  NoteAsset,

  // Signature types
  FalconSignature,
  Signer,
  SignatureScheme,

  // GUARDIAN API types
  AuthConfig,
  DeltaObject,
  DeltaStatus,
  StateObject,
  CosignerSignature,

  // Request/Response types
  ConfigureRequest,
  ConfigureResponse,
  DeltaProposalRequest,
  DeltaProposalResponse,
  ProposalsResponse,
  PubkeyResponse,
  SignProposalRequest,
} from './types.js';
