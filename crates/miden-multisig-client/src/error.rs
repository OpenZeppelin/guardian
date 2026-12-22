//! Error types for the multisig client SDK.

use miden_client::rpc::{GrpcError, RpcError};
use miden_protocol::Word;
use miden_protocol::account::AccountId;
use miden_protocol::block::BlockNumber;
use miden_protocol::note::NoteId;
use thiserror::Error;

/// Result type alias for multisig operations.
pub type Result<T> = std::result::Result<T, MultisigError>;

/// Errors that can occur during multisig operations.
#[derive(Debug, Error)]
pub enum MultisigError {
    /// Account not found in local cache.
    #[error("account not found: {0}")]
    AccountNotFound(AccountId),

    /// Proposal not found.
    #[error("proposal not found: {0}")]
    ProposalNotFound(String),

    /// GUARDIAN connection error.
    #[error("GUARDIAN connection error: {0}")]
    GuardianConnection(String),

    /// GUARDIAN server returned an error.
    #[error("GUARDIAN server error: {0}")]
    GuardianServer(String),

    /// A GUARDIAN policy module refused the request, or GUARDIAN refused one too large for its
    /// modules to judge (`reason_code = request_too_large`). Final: retrying the same request
    /// gets the same answer.
    #[error("GUARDIAN policy {}denied the request: {reason_code}{}", module.as_deref().map(|module| format!("module {module} ")).unwrap_or_default(), layer.as_deref().map(|layer| format!(" ({layer} layer)")).unwrap_or_default())]
    ModuleDenied {
        /// Absent for a generic denial, which reports only `policy_denied`.
        module: Option<String>,
        reason_code: String,
        layer: Option<String>,
        /// The module's text for the requester, when the instance allows it.
        client_message: Option<String>,
    },

    /// A fail-closed GUARDIAN policy module could not decide, or GUARDIAN could not build the
    /// request a module judges. Retryable.
    /// `module` is absent for an instance whose denials are generic.
    #[error("a GUARDIAN policy module is unavailable; try again shortly")]
    ModuleUnavailable { module: Option<String> },

    /// GUARDIAN refused a Guardian-execution request with a stable code, such as
    /// `GUARDIAN_PROPOSAL_NOT_READY` or `GUARDIAN_EXECUTION_CONFLICT`. `retryable` is the
    /// server's `meta.retryable`; `retry_after` is the server's backoff hint, when it sent one;
    /// `blocking_proposal_id` names the proposal whose execution holds the account, on a
    /// conflict.
    #[error("GUARDIAN refused execution ({code}): {message}")]
    GuardianExecutionRefused {
        code: String,
        message: String,
        retryable: bool,
        retry_after: Option<std::time::Duration>,
        blocking_proposal_id: Option<String>,
    },

    /// GUARDIAN refused to store a new proposal with a stable code, such as
    /// `GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE` or `GUARDIAN_ACCOUNT_REQUEST_CAPACITY_EXCEEDED`.
    /// `retryable` is the server's `meta.retryable`; `retry_after` is the server's backoff hint,
    /// when it sent one. A push failure that carries no GUARDIAN code stays
    /// [`GuardianServer`](MultisigError::GuardianServer).
    #[error("GUARDIAN refused the proposal ({code}): {message}")]
    GuardianProposalRefused {
        code: String,
        message: String,
        retryable: bool,
        retry_after: Option<std::time::Duration>,
    },

    /// The proposal must be executed by a client, not by GUARDIAN; `reason` says why. Execute it
    /// with [`execute_proposal`](crate::MultisigClient::execute_proposal).
    #[error(
        "proposal {proposal_id} must be executed locally, not by GUARDIAN: {}",
        reason.description()
    )]
    LocalExecutionRequired {
        proposal_id: String,
        reason: crate::local_execution::LocalExecutionReason,
    },

    /// A GUARDIAN execution was requested for a proposal this client has not listed, fetched,
    /// signed or created, so it cannot tell whether GUARDIAN may execute it.
    #[error(
        "proposal {proposal_id} is not held by this client, so it cannot be checked before \
         GUARDIAN executes it: list proposals and request again"
    )]
    ProposalNotHeldLocally { proposal_id: String },

    /// The account already awaits the transaction of another GUARDIAN execution, so the
    /// client's Miden store cannot expect a second one from the same account state. Wait for
    /// that execution, or stop expecting its transaction with
    /// [`stop_expecting_execution`](crate::MultisigClient::stop_expecting_execution).
    /// `transaction_id` is the id of the proposal whose transaction is awaited.
    #[error(
        "account {account_id} awaits the transaction {transaction_id} of another GUARDIAN \
         execution: wait for it, or stop expecting it before requesting this one"
    )]
    AccountAwaitsTransaction {
        account_id: AccountId,
        transaction_id: miden_client::transaction::TransactionId,
    },

    /// [`wait_for_guardian_execution`](crate::MultisigClient::wait_for_guardian_execution)
    /// reached its deadline before the execution finished. `last_observed` is the last execution
    /// it read, if any read succeeded; the execution itself keeps running.
    #[error("GUARDIAN execution of proposal {proposal_id} did not finish within {deadline:?}")]
    GuardianExecutionWaitTimedOut {
        proposal_id: String,
        deadline: std::time::Duration,
        last_observed: Option<Box<guardian_client::ProposalExecution>>,
    },

    /// Miden client error.
    #[error("miden client error: {0}")]
    MidenClient(String),

    /// A proposal's `bound_block_num` names a block other than the one its
    /// signed summary binds. TypeScript custom producers rebuild at that
    /// number, so both SDKs refuse a wrong one by name.
    #[error(
        "proposal {proposal_id} declares bound_block_num {declared}, but its signed \
         transaction summary binds block {bound}"
    )]
    BoundBlockMismatch {
        proposal_id: String,
        declared: u32,
        bound: BlockNumber,
    },

    /// GUARDIAN pinned the proposal to an account state other than the one
    /// this client holds, so executing it here would run its transaction on
    /// a state its signers did not approve it for. Sync the account and
    /// retry, or create a new proposal if the account has moved past the
    /// pinned state.
    #[error(
        "proposal {proposal_id} was made for account state {pinned}, but this client's account \
         is at {local}: sync the account and retry, or create a new proposal if the account has \
         moved past that state"
    )]
    ProposalBaseMismatch {
        proposal_id: String,
        pinned: String,
        local: String,
    },

    /// A multisig request binds a block in its auth args without declaring it
    /// through `TransactionRequestBuilder::block_numbers`. A proposal executes
    /// at the chain tip, where the auth procedure can read the bound block only
    /// from the transaction's partial blockchain, so the request would fail in
    /// the VM once the chain moves past that block.
    #[error(
        "the transaction request binds block {bound_block_num} in its multisig auth args but \
         does not declare it, so it cannot execute at a later chain tip; attach the auth args \
         with TransactionRequestBuilderExt::multisig_auth_args or add \
         .block_numbers([{bound_block_num}])"
    )]
    BoundBlockNotDeclared { bound_block_num: BlockNumber },

    /// A custom transaction request sets no max fee in its multisig auth args on a chain
    /// that charges one. The auth procedure would then estimate the fee on every
    /// execution, so the summary would stop matching the one the cosigners signed as soon
    /// as the chain's fee changes.
    #[error(
        "the transaction request sets no max fee in its multisig auth args, and the chain \
         charges an estimated fee of {estimated_fee}; bind one with \
         MultisigClient::bind_max_fee before serializing the request"
    )]
    MaxFeeNotDeclared { estimated_fee: u64 },

    /// The Miden client synced, and its node still has not produced the block
    /// a proposal binds, so the proposal cannot execute at this client's tip
    /// yet. Worth retrying once the node catches up.
    #[error(
        "the Miden client synced to block {synced}, below block {bound_block_num} the proposal \
         binds; its node has not reached that block yet"
    )]
    ChainBehindBoundBlock {
        synced: BlockNumber,
        bound_block_num: BlockNumber,
    },

    /// Miden client error retaining the concrete source and its RPC status.
    #[error("miden client error: {message}")]
    MidenClientSource {
        message: String,
        #[source]
        source: Box<miden_client::ClientError>,
    },

    /// Direct Miden RPC error with call-site context, retaining the typed
    /// status.
    #[error("miden RPC error: {message}")]
    MidenRpcSource {
        message: String,
        #[source]
        source: Box<RpcError>,
    },

    /// Sync panicked due to corrupted local state (miden-client v0.12.x workaround).
    #[error("sync panicked (corrupted local state): {0}")]
    SyncPanicked(String),

    /// Transaction execution failed.
    #[error("transaction execution failed: {0}")]
    TransactionExecution(String),

    /// Transaction-stage Miden client failure retaining the typed source.
    /// Never used for retry decisions — execution stages run once — but the
    /// typed status survives for caller diagnostics.
    #[error("transaction execution failed: {message}")]
    TransactionExecutionSource {
        message: String,
        #[source]
        source: Box<miden_client::ClientError>,
    },

    /// Invalid configuration.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// Invalid custom transaction prover URL.
    #[error("invalid prover URL: {0}")]
    InvalidProverUrl(String),

    /// Signature error.
    #[error("signature error: {0}")]
    Signature(String),

    /// Serialization/deserialization error.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// A signer update would write an approver under another signature scheme
    /// than the one the account stores for it. The approver's key verifies
    /// only under its own scheme, so the update would lock it out. Raised for
    /// a proposal that names such a scheme, and for one that names none (any
    /// from before per-signer schemes) on an account whose kept approvers do
    /// not share one. The TypeScript SDK's counterpart is
    /// `SignerSchemeMismatchError` (`signer_scheme_mismatch`).
    #[error(
        "signer update would change the signature scheme of {}; an approver's key verifies \
         only under its own scheme",
        crate::signers::SignerSchemeChange::list(.changes)
    )]
    SignerSchemeMismatch {
        changes: Vec<crate::signers::SignerSchemeChange>,
    },

    /// The account stores this client's key under another signature scheme
    /// than the key's own, or under none it supports. Its approvals would not
    /// verify on chain, and GUARDIAN refuses them, so it neither proposes nor
    /// signs.
    #[error(
        "this client's {key} key {commitment} is stored on the account under {}; its approvals \
         cannot verify",
        .stored.map_or_else(|| "no supported scheme".to_string(), |scheme| format!("'{scheme}'"))
    )]
    KeySchemeMismatch {
        commitment: String,
        key: guardian_shared::SignatureScheme,
        stored: Option<guardian_shared::SignatureScheme>,
    },

    /// User is not a cosigner for this account.
    #[error("not a cosigner for this account")]
    NotCosigner,

    /// User has already signed this proposal.
    #[error("already signed this proposal")]
    AlreadySigned,

    /// Proposal does not have enough signatures for finalization.
    #[error("proposal not ready: need {required} signatures, have {collected}")]
    ProposalNotReady { required: usize, collected: usize },

    /// Signer not configured.
    #[error("signer not configured")]
    NoSigner,

    /// Missing required configuration.
    #[error("missing required configuration: {0}")]
    MissingConfig(String),

    /// Hex decoding error.
    #[error("hex decode error: {0}")]
    HexDecode(String),

    /// Account storage error.
    #[error("account storage error: {0}")]
    AccountStorage(String),

    /// The account's code was built from a different miden-standards contract
    /// version than the one this SDK pins, so the SDK's procedure roots do not
    /// apply to it.
    #[error(
        "unsupported contract version for account {account_id}: its code does not carry \
         this SDK's pinned guarded-multisig auth procedure; use the SDK release matching \
         the contract version the account was created with (see docs/MULTISIG_SDK.md, \
         \"Contract version pinning\")"
    )]
    UnsupportedContractVersion { account_id: AccountId },

    /// Transaction unexpected success (expected Unauthorized).
    #[error("transaction executed successfully when failure was expected")]
    UnexpectedSuccess,

    /// Retained for backward compatibility; no longer produced. Unmodeled
    /// proposal types now parse into `TransactionType::Custom` (issue #266), and
    /// build/execute failures surface as `UnsupportedTransactionType`.
    #[error("unknown transaction type: {0}")]
    UnknownTransactionType(String),

    /// A custom/unmodeled proposal type cannot be built or executed by the
    /// generic SDK (issue #266). It can still be parsed, signed, and exported.
    #[error("unsupported transaction type for this operation: {0}")]
    UnsupportedTransactionType(String),

    /// Invalid filter configuration.
    #[error("invalid filter: {0}")]
    InvalidFilter(String),

    /// Transaction type is not supported in offline mode without GUARDIAN.
    #[error("offline mode only supports SwitchGuardian transactions, got: {0}")]
    OfflineUnsupportedTransaction(String),

    /// consume_notes v2 metadata: embedded `notes` array does not match
    /// declared `note_ids` (length mismatch or per-index ID mismatch).
    #[error("consume_notes metadata note binding mismatch: {0}")]
    NoteBindingMismatch(String),

    /// consume_notes metadata has an unrecognized version, or is v1 on a
    /// cut-over build that no longer supports the legacy path.
    #[error("unsupported consume_notes metadata version: {found:?}")]
    UnsupportedMetadataVersion { found: Option<u32> },

    /// consume_notes v2 metadata exceeds the per-proposal size cap.
    #[error(
        "consume_notes metadata exceeds size limit: limit={limit} bytes, actual={actual} bytes"
    )]
    ConsumeNotesMetadataOversize { limit: usize, actual: usize },

    /// consume_notes v1 verification path: the cosigner's local Miden
    /// store does not contain the referenced note. Not reachable on v2.
    #[error("consume_notes legacy verification: note not found in local store: {note_id}")]
    LegacyConsumeNotesNoteMissing { note_id: NoteId },

    /// consume_notes: a note the proposal consumes could not be authenticated
    /// (its inclusion proof fetched from the node and imported into the local
    /// store). The signed summary commits to authenticated consumption, so
    /// an unauthenticated rebuild would never match it (issue #409).
    #[error("consume_notes: note {note_id} could not be authenticated: {reason}")]
    ConsumeNoteNotAuthenticated { note_id: NoteId, reason: String },

    /// consume_notes: a note of a Guardian-executable proposal has a script that holds only
    /// its root and is not from the standard library. Guardian executes from the stored
    /// request alone and holds no code registry, so it could not run the script.
    #[error(
        "consume_notes: note {note_id} carries only the root {script_root} of its script, which Guardian cannot execute"
    )]
    ConsumeNoteScriptCodeMissing { note_id: NoteId, script_root: Word },
}

impl MultisigError {
    /// Stable, machine-readable identifier for cross-SDK error parity
    /// per spec FR-021 / FR-022. Only consume_notes-feature errors are
    /// pinned here for now; broader taxonomy work is out of scope.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::NoteBindingMismatch(_) => Some("consume_notes_note_binding_mismatch"),
            Self::UnsupportedMetadataVersion { .. } => {
                Some("consume_notes_unsupported_metadata_version")
            }
            Self::ConsumeNotesMetadataOversize { .. } => Some("consume_notes_metadata_oversize"),
            Self::LegacyConsumeNotesNoteMissing { .. } => Some("consume_notes_legacy_note_missing"),
            Self::ConsumeNoteNotAuthenticated { .. } => {
                Some("consume_notes_note_not_authenticated")
            }
            Self::ConsumeNoteScriptCodeMissing { .. } => {
                Some("consume_notes_note_script_code_missing")
            }
            Self::MaxFeeNotDeclared { .. } => Some("max_fee_not_declared"),
            Self::UnsupportedTransactionType(_) => Some("unsupported_transaction_type"),
            Self::AccountAwaitsTransaction { .. } => Some("account_awaits_transaction"),
            _ => None,
        }
    }

    /// Wraps a Miden client failure with call-site context while retaining the
    /// typed source for classification. The message flattens the cause chain so
    /// a plain `Display` render still names the underlying failure.
    pub(crate) fn miden_client_with_context(
        context: impl AsRef<str>,
        err: miden_client::ClientError,
    ) -> Self {
        MultisigError::MidenClientSource {
            message: format!("{}: {}", context.as_ref(), error_chain(&err)),
            source: Box::new(err),
        }
    }

    /// Wraps a direct Miden RPC failure with call-site context while
    /// retaining the typed source for classification. The message flattens the
    /// cause chain so a plain `Display` render still names the gRPC status.
    pub(crate) fn miden_rpc_with_context(context: impl AsRef<str>, err: RpcError) -> Self {
        MultisigError::MidenRpcSource {
            message: format!("{}: {}", context.as_ref(), error_chain(&err)),
            source: Box::new(err),
        }
    }

    /// Wraps a transaction-stage Miden client failure with call-site context
    /// while retaining the typed source. The message flattens the cause chain
    /// so a plain `Display` render still names the underlying failure.
    pub(crate) fn transaction_execution_with_context(
        context: impl AsRef<str>,
        err: miden_client::ClientError,
    ) -> Self {
        MultisigError::TransactionExecutionSource {
            message: format!("{}: {}", context.as_ref(), error_chain(&err)),
            source: Box::new(err),
        }
    }

    /// Returns the typed gRPC failure kind when this error originated from a
    /// Miden RPC request.
    pub fn miden_rpc_kind(&self) -> Option<&GrpcError> {
        match self {
            Self::MidenClientSource { source, .. } => rpc_kind_from_client_error(source),
            Self::MidenRpcSource { source, .. } => rpc_kind(source),
            Self::TransactionExecutionSource { source, .. } => rpc_kind_from_client_error(source),
            _ => None,
        }
    }
}

fn rpc_kind_from_client_error(error: &miden_client::ClientError) -> Option<&GrpcError> {
    match error {
        miden_client::ClientError::RpcError(error) => rpc_kind(error),
        miden_client::ClientError::SubmissionOutcomeUnknown { source, .. } => rpc_kind(source),
        miden_client::ClientError::ApplyTransactionAfterSubmitFailed { source, .. } => {
            rpc_kind_from_client_error(source)
        }
        _ => None,
    }
}

pub(crate) fn rpc_kind(error: &RpcError) -> Option<&GrpcError> {
    match error {
        RpcError::RequestError { error_kind, .. } => Some(error_kind),
        _ => None,
    }
}

impl MultisigError {
    /// A GUARDIAN call failure with `context`; a policy module refusal keeps its typed variant.
    pub(crate) fn guardian(context: &str, err: guardian_client::ClientError) -> Self {
        if err.module_refusal().is_some() {
            Self::from(err)
        } else {
            Self::GuardianServer(format!("{context}: {err}"))
        }
    }
}

impl From<guardian_client::ClientError> for MultisigError {
    fn from(err: guardian_client::ClientError) -> Self {
        match err.module_refusal() {
            Some(guardian_client::ModuleRefusal::Denied {
                module,
                reason_code,
                layer,
                client_message,
            }) => MultisigError::ModuleDenied {
                module,
                reason_code,
                layer,
                client_message,
            },
            Some(guardian_client::ModuleRefusal::Unavailable { module }) => {
                MultisigError::ModuleUnavailable { module }
            }
            None => MultisigError::GuardianServer(err.to_string()),
        }
    }
}

impl MultisigError {
    /// A failed proposal push: [`GuardianProposalRefused`](MultisigError::GuardianProposalRefused)
    /// when GUARDIAN answered with a stable code, else
    /// [`GuardianServer`](MultisigError::GuardianServer).
    pub(crate) fn proposal_push(err: guardian_client::ClientError) -> Self {
        if err.module_refusal().is_some() {
            return Self::from(err);
        }
        match err.guardian_code() {
            Some(code) => MultisigError::GuardianProposalRefused {
                message: err.user_message().unwrap_or_else(|| err.to_string()),
                retryable: err.is_retryable(),
                retry_after: err.retry_after(),
                code,
            },
            None => MultisigError::GuardianServer(format!("failed to push proposal: {err}")),
        }
    }
}

/// Flattens an error's full `source()` chain into one string so callers see the underlying cause
/// (e.g. the gRPC status behind a terse "RPC error"), not just the outermost `Display`.
pub(crate) fn error_chain(err: &dyn std::error::Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

impl From<miden_client::ClientError> for MultisigError {
    fn from(err: miden_client::ClientError) -> Self {
        MultisigError::MidenClientSource {
            message: error_chain(&err),
            source: Box::new(err),
        }
    }
}

impl From<miden_client::transaction::TransactionRequestError> for MultisigError {
    fn from(err: miden_client::transaction::TransactionRequestError) -> Self {
        MultisigError::TransactionExecution(err.to_string())
    }
}

impl From<miden_client::transaction::TransactionExecutorError> for MultisigError {
    fn from(err: miden_client::transaction::TransactionExecutorError) -> Self {
        MultisigError::TransactionExecution(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use miden_client::rpc::RpcEndpoint;

    use super::*;

    pub(crate) fn request_error(kind: GrpcError) -> miden_client::ClientError {
        RpcError::RequestError {
            endpoint: RpcEndpoint::SyncChainMmr,
            error_kind: kind,
            endpoint_error: None,
            source: None,
        }
        .into()
    }

    fn guardian_status(
        code: tonic::Code,
        details: serde_json::Value,
    ) -> guardian_client::ClientError {
        tonic::Status::with_details(code, "refused", details.to_string().into_bytes().into()).into()
    }

    #[test]
    fn guardian_module_refusals_keep_module_and_reason() {
        let denied = MultisigError::from(guardian_status(
            tonic::Code::PermissionDenied,
            serde_json::json!({
                "code": "GUARDIAN_MODULE_DENIED",
                "message": "denied",
                "meta": { "retryable": false, "module": "caps", "reason_code": "amount_cap_exceeded" }
            }),
        ));
        assert!(matches!(
            denied,
            MultisigError::ModuleDenied { ref module, ref reason_code, .. }
                if module.as_deref() == Some("caps") && reason_code == "amount_cap_exceeded"
        ));

        let unavailable = MultisigError::from(guardian_status(
            tonic::Code::Unavailable,
            serde_json::json!({
                "code": "GUARDIAN_MODULE_UNAVAILABLE",
                "message": "unavailable",
                "meta": { "retryable": true, "module": "sanctions" }
            }),
        ));
        assert!(matches!(
            unavailable,
            MultisigError::ModuleUnavailable { ref module } if module.as_deref() == Some("sanctions")
        ));
    }

    #[test]
    fn a_proposal_push_keeps_a_module_refusal_typed_and_maps_other_refusals() {
        let denied = MultisigError::proposal_push(guardian_status(
            tonic::Code::PermissionDenied,
            serde_json::json!({
                "code": "GUARDIAN_MODULE_DENIED",
                "message": "denied",
                "meta": { "retryable": false, "module": "caps", "reason_code": "amount_cap_exceeded" }
            }),
        ));
        assert!(
            matches!(denied, MultisigError::ModuleDenied { ref reason_code, .. } if reason_code == "amount_cap_exceeded"),
            "{denied:?}"
        );

        let full = MultisigError::proposal_push(guardian_status(
            tonic::Code::InvalidArgument,
            serde_json::json!({
                "code": "GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE",
                "message": "too large",
                "meta": { "retryable": false }
            }),
        ));
        assert!(matches!(
            full,
            MultisigError::GuardianProposalRefused { .. }
        ));
    }

    #[test]
    fn miden_client_conversion_retains_typed_rpc_kind() {
        let error = MultisigError::from(request_error(GrpcError::ResourceExhausted));

        assert!(matches!(
            error.miden_rpc_kind(),
            Some(GrpcError::ResourceExhausted)
        ));
        assert!(error.to_string().contains("sync_chain_mmr"));
    }

    #[test]
    fn context_wrapper_keeps_call_site_detail_and_typed_source() {
        let error = MultisigError::miden_client_with_context(
            "failed to fetch on-chain commitment for account 0xabc",
            request_error(GrpcError::Unavailable),
        );

        assert!(error.to_string().contains("account 0xabc"));
        assert!(error.to_string().contains("sync_chain_mmr"));
        assert!(matches!(
            error.miden_rpc_kind(),
            Some(GrpcError::Unavailable)
        ));
    }

    #[test]
    fn errors_without_rpc_origin_have_no_rpc_kind() {
        assert!(
            MultisigError::GuardianServer("There's already a pending change".to_string())
                .miden_rpc_kind()
                .is_none()
        );
        assert!(
            MultisigError::MidenClient("account not found on chain".to_string())
                .miden_rpc_kind()
                .is_none()
        );
    }

    #[test]
    fn rpc_context_wrapper_keeps_call_site_detail_and_typed_source() {
        let error = MultisigError::miden_rpc_with_context(
            "failed to fetch on-chain commitment for account 0xabc",
            RpcError::RequestError {
                endpoint: RpcEndpoint::GetAccount,
                error_kind: GrpcError::ResourceExhausted,
                endpoint_error: None,
                source: None,
            },
        );

        assert!(error.to_string().contains("account 0xabc"));
        assert!(error.to_string().contains("get_account"));
        assert!(matches!(
            error.miden_rpc_kind(),
            Some(GrpcError::ResourceExhausted)
        ));
    }

    #[test]
    fn execution_context_wrapper_keeps_typed_source() {
        let error = MultisigError::transaction_execution_with_context(
            "transaction submission failed",
            request_error(GrpcError::Unavailable),
        );

        assert!(error.to_string().contains("transaction submission failed"));
        assert!(error.to_string().contains("sync_chain_mmr"));
        assert!(matches!(
            error.miden_rpc_kind(),
            Some(GrpcError::Unavailable)
        ));
    }

    #[test]
    fn a_coded_push_refusal_is_typed_with_its_code_and_retry_meta() {
        let error = MultisigError::proposal_push(guardian_status(
            tonic::Code::InvalidArgument,
            serde_json::json!({
                "code": "GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE",
                "message": "This transaction is too large for Guardian to store.",
                "meta": { "retryable": false }
            }),
        ));
        let MultisigError::GuardianProposalRefused {
            code,
            message,
            retryable,
            retry_after,
        } = error
        else {
            panic!("expected a typed proposal refusal, got {error:?}");
        };
        assert_eq!(code, "GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE");
        assert_eq!(
            message,
            "This transaction is too large for Guardian to store."
        );
        assert!(!retryable);
        assert_eq!(retry_after, None);
    }

    #[test]
    fn a_retryable_push_refusal_keeps_the_server_retry_hint() {
        let error = MultisigError::proposal_push(guardian_status(
            tonic::Code::ResourceExhausted,
            serde_json::json!({
                "code": "rate_limit_exceeded",
                "message": "Too many requests, please try again shortly.",
                "meta": { "retryable": true, "retry_after_secs": 7 }
            }),
        ));
        let MultisigError::GuardianProposalRefused {
            code,
            retryable,
            retry_after,
            ..
        } = error
        else {
            panic!("expected a typed proposal refusal, got {error:?}");
        };
        assert_eq!(code, "rate_limit_exceeded");
        assert!(retryable);
        assert_eq!(retry_after, Some(std::time::Duration::from_secs(7)));
    }

    #[test]
    fn a_push_failure_without_a_guardian_code_stays_a_server_error() {
        let error = MultisigError::proposal_push(guardian_client::ClientError::from(
            tonic::Status::unavailable("connection refused"),
        ));
        let MultisigError::GuardianServer(message) = error else {
            panic!("expected an untyped server error, got {error:?}");
        };
        assert!(message.starts_with("failed to push proposal: "));
    }
}
