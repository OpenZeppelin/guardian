//! Main MultisigClient implementation.
//!
//! This module provides the [`MultisigClient`] type for interacting with multisig accounts.
//! The implementation is split across submodules for better organization:
//!
//! - `account` - Account lifecycle operations (create, pull, push, sync)
//! - `proposals` - Proposal workflow (list, sign, execute, propose)
//! - `offline` - Offline proposal operations
//! - `notes` - Note filtering and listing
//! - `recovery` - Recovery primitives (transport backlog drain)
//! - `io` - Export/import functionality
//! - `session` - Guardian sessions (delegated signer)
//! - `proposal_note_import` - Recovery primitive: proposal-embedded note import
//! - `public_note_backfill` - Recovery primitive: historical public-note backfill by tag
//! - `helpers` - Internal GUARDIAN client helpers

#[cfg(test)]
mod abandoned_sync_tests;
mod account;
#[cfg(test)]
mod anchor_binding_tests;
#[cfg(test)]
mod canonical_nonce_sync_tests;
mod delta_history;
#[cfg(test)]
mod endpoint_scheme_tests;
#[cfg(test)]
mod execution_mode_tests;
mod expected_execution;
mod guardian_execution;
mod helpers;
mod io;
#[cfg(test)]
mod mixed_scheme_tests;
mod note_recovery;
mod notes;
mod offline;
mod proposal_note_import;
mod proposals;
mod public_note_backfill;
mod recovery;
#[cfg(test)]
mod registration_tests;
mod session;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod switch_recovery_tests;
#[cfg(test)]
pub(crate) mod test_support;
pub use delta_history::{
    HistoryAssetKind, HistoryDecodeSection, HistoryDecodeWarning, HistoryEntry, HistoryEntryStatus,
    HistoryNote, HistoryNoteAsset, HistoryNoteTag, HistoryNoteVisibility, HistoryPage,
};
pub use expected_execution::{ExecutionTracking, RequestedExecution, UntrackedExecution};
pub use guardian_execution::ExecutionWaitOptions;
pub use note_recovery::{
    NoteRecoveryOptions, NoteRecoveryReport, RecoveryStep, RecoveryStepProblem,
};
pub use proposal_note_import::{NoteImportOutcome, NoteImportSource, NoteImportStatus};
pub use proposals::{AbandonRequest, AbandonRequestState, AbandonStatus, Policy};
pub use public_note_backfill::{BlockRange, PublicBackfillOptions, PublicBackfillReport};
pub use recovery::{TransportRecoveryReport, TransportRecoveryStatus};

use crate::transaction::ProposalExecutionMode;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use guardian_client::{GetStateResponse, SessionSlot};
use miden_client::rpc::Endpoint;
use miden_client::store::Store;
use miden_client::transaction::TransactionRequest;
use miden_protocol::Word;
use miden_protocol::account::AccountId;
use miden_protocol::block::BlockNumber;
use miden_standards::account::auth::MultisigAuthArgs;

use crate::MidenSdkClient;
use crate::account::MultisigAccount;
use crate::builder::MultisigClientBuilder;
use crate::error::{MultisigError, Result};
use crate::export::ExportedProposal;
use crate::keystore::KeyManager;
use crate::local_execution::KnownProposals;
use crate::proposal::Proposal;
use crate::prover::ProverConfig;
use crate::rpc::RpcConfig;

pub use notes::{ConsumableNote, NoteFilter};

/// Result of a proposal creation attempt.
///
/// When creating a proposal, it may either succeed online (via GUARDIAN) or
/// fall back to offline mode if GUARDIAN is unavailable.
#[derive(Debug)]
pub enum ProposalResult {
    /// Proposal successfully created on GUARDIAN and ready for cosigners to sign.
    Online(Box<Proposal>),
    /// Offline proposal created when GUARDIAN is unavailable (`SwitchGuardian` transactions only).
    Offline(Box<ExportedProposal>),
}

/// Result of explicit local-vs-on-chain account state verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateVerificationResult {
    /// Account ID that was verified.
    pub account_id: AccountId,
    /// Local account commitment hex (with 0x prefix).
    pub local_commitment_hex: String,
    /// On-chain account commitment hex (with 0x prefix).
    pub on_chain_commitment_hex: String,
}

/// Main client for interacting with multisig accounts.
///
/// This client manages a single multisig account connected to a GUARDIAN server,
/// providing a high-level API for creating and managing multisig accounts,
/// proposals, and transactions.
///
/// # Example
///
/// ```ignore
/// use miden_multisig_client::MultisigClient;
/// use miden_client::rpc::Endpoint;
///
///
/// let mut client = MultisigClient::builder()
///     .miden_endpoint(Endpoint::new("http://localhost:57291"))
///     .guardian_endpoint("http://localhost:50051")
///     .data_dir("/tmp/multisig")
///     .generate_key()
///     .build()
///     .await?;
///
///
/// let account = client.create_account(2, vec![signer1, signer2]).await?;
/// ```
pub struct MultisigClient {
    pub(crate) miden_client: MidenSdkClient,
    /// The store `miden_client` was built on, for the client-owned settings
    /// the public settings API does not reach (the note-transport cursors).
    pub(crate) miden_store: Arc<dyn Store>,
    /// The file `miden_store` lives in. A rollback replaces the store and
    /// leaves this file in place, so its path is logged.
    pub(crate) miden_store_path: PathBuf,
    /// Stores a rollback or reset replaced, newest first. A fresh store cannot
    /// take over output-note records, so exporting a note this session created
    /// before the replacement reads it from here.
    pub(crate) replaced_stores: Vec<Arc<dyn Store>>,
    pub(crate) key_manager: Arc<dyn KeyManager>,
    /// Guardian server endpoint.
    pub(crate) guardian_endpoint: String,
    /// The multisig account managed by this client.
    pub(crate) account: Option<MultisigAccount>,
    /// Account directory for miden-client storage (for recovery).
    pub(crate) account_dir: PathBuf,
    /// Miden node endpoint (for recovery).
    pub(crate) miden_endpoint: Endpoint,
    /// Note transport endpoint override (for recovery).
    pub(crate) note_transport_endpoint: Option<String>,
    /// Node client for direct commitment reads, built once so its channel is
    /// reused across reads.
    node_rpc_client: Arc<dyn miden_client::rpc::NodeRpcClient>,
    /// Prover selection and retry configuration (for recovery).
    pub(crate) prover_config: ProverConfig,
    /// Node RPC timeout and read-retry configuration (for recovery).
    pub(crate) rpc_config: RpcConfig,
    /// Whether proposals this client creates can be executed by Guardian.
    pub(crate) execution_mode: ProposalExecutionMode,
    /// The proposals this client has seen, consulted before asking GUARDIAN to execute one.
    pub(crate) known_proposals: KnownProposals,
    /// The Guardian session every per-operation client shares.
    pub(crate) guardian_session: SessionSlot,
    /// The last transaction this client wrote to the store without a
    /// miden-client record, kept for the session as the store is.
    pub(crate) untracked_submission: Option<UntrackedSubmission>,
}

/// A submitted transaction whose post-state execution wrote to the store
/// itself (`rebuilds_local_state_from_delta`), so miden-client holds no record
/// of it and cannot tell when the node drops it. Sync rolls a dropped one back
/// for membership and threshold changes and for a switch that keeps the
/// endpoint. A switch to a new endpoint registers the unlanded state on the new
/// GUARDIAN, whose head then equals local, so it is not rolled back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UntrackedSubmission {
    pub(crate) commitment: Word,
    pub(crate) submission_height: BlockNumber,
    pub(crate) expiration_block_num: BlockNumber,
}

impl UntrackedSubmission {
    /// Whether miden-client would have discarded this transaction by
    /// `sync_height` had it held a record: expired, or still unconfirmed
    /// [`TX_DISCARD_DELTA`](crate::builder::TX_DISCARD_DELTA) blocks after
    /// submission (miden-client `apply_sync_height_update`).
    pub(crate) fn dropped_at(&self, sync_height: BlockNumber) -> bool {
        self.expired_at(sync_height)
            || self.submission_height
                < sync_height
                    .checked_sub(crate::builder::TX_DISCARD_DELTA)
                    .unwrap_or_default()
    }

    /// Whether the transaction expired by `sync_height`, which proves no
    /// later block can include it. Only a proposal created with
    /// `ProposalOptions::approval_expiration_delta` carries an expiration.
    pub(crate) fn expired_at(&self, sync_height: BlockNumber) -> bool {
        self.expiration_block_num <= sync_height
    }
}

impl MultisigClient {
    /// Creates a new MultisigClientBuilder.
    pub fn builder() -> MultisigClientBuilder {
        MultisigClientBuilder::new()
    }

    /// Creates a new MultisigClient (internal use, prefer builder).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        miden_client: MidenSdkClient,
        miden_store: Arc<dyn Store>,
        miden_store_path: PathBuf,
        key_manager: Arc<dyn KeyManager>,
        guardian_endpoint: String,
        account_dir: PathBuf,
        miden_endpoint: Endpoint,
        note_transport_endpoint: Option<String>,
        prover_config: ProverConfig,
        rpc_config: RpcConfig,
    ) -> Self {
        let node_rpc_client =
            crate::builder::configured_node_rpc_client(&miden_endpoint, &rpc_config);
        Self {
            miden_client,
            miden_store,
            miden_store_path,
            replaced_stores: Vec::new(),
            key_manager,
            guardian_endpoint,
            account: None,
            account_dir,
            miden_endpoint,
            note_transport_endpoint,
            node_rpc_client,
            prover_config,
            rpc_config,
            execution_mode: ProposalExecutionMode::SelfExecuted,
            known_proposals: KnownProposals::default(),
            guardian_session: SessionSlot::default(),
            untracked_submission: None,
        }
    }

    /// Whether proposals this client creates can be executed by Guardian.
    pub fn execution_mode(&self) -> ProposalExecutionMode {
        self.execution_mode
    }

    /// The multisig auth args a request this client's account executes has to
    /// carry. A custom proposal meant for Guardian execution needs a non-zero
    /// `approval_expiration_delta`, and its script SHOULD apply
    /// [`GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA`](crate::GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA)
    /// so the transaction's outcome stays within Guardian's resolution horizon. Producers of custom proposals (issue #266) build them here, then
    /// attach them with [`crate::TransactionRequestBuilderExt`]. `bound_block_num`
    /// left out binds the store's sync height, which a fresh proposal wants:
    /// [`sync`](Self::sync) first, then build, then
    /// [`propose_custom_transaction`](Self::propose_custom_transaction), which
    /// derives the summary at the chain tip. A rebuild passes the block the
    /// proposal's summary binds. The fee conversion info names the fee faucet
    /// of the protocol configuration the last sync delivered.
    pub async fn multisig_auth_args(
        &self,
        salt: Word,
        bound_block_num: Option<BlockNumber>,
        approval_expiration_delta: Option<NonZeroU32>,
    ) -> Result<MultisigAuthArgs> {
        match bound_block_num {
            Some(bound_block_num) => crate::transaction::multisig_auth_args(
                crate::transaction::synced_fee_faucet_id(&self.miden_client).await?,
                bound_block_num,
                salt,
                approval_expiration_delta,
            ),
            None => {
                crate::transaction::proposer_auth_args(
                    &self.miden_client,
                    salt,
                    approval_expiration_delta,
                )
                .await
            }
        }
    }

    /// Binds the max fee the cosigners of a custom proposal sign into `request`, whose
    /// multisig auth args are `auth_args`: it executes the request at the chain tip to
    /// estimate its fee and returns it with the estimate plus
    /// [`PROPOSAL_FEE_MARGIN_PERCENT`](crate::PROPOSAL_FEE_MARGIN_PERCENT) set as the max
    /// fee. The typed proposal builders do this themselves. A rebuild for execution binds
    /// the fee the proposal's summary signed instead, with
    /// `MultisigAuthArgs::with_max_fee_from_summary`.
    pub async fn bind_max_fee(
        &mut self,
        request: TransactionRequest,
        auth_args: &MultisigAuthArgs,
    ) -> Result<TransactionRequest> {
        let account_id = self.require_account()?.id();
        let (request, _) = crate::transaction::summary_with_max_fee(
            &mut self.miden_client,
            account_id,
            request,
            auth_args,
        )
        .await?;
        Ok(request)
    }

    pub(crate) fn node_rpc_client(&self) -> Arc<dyn miden_client::rpc::NodeRpcClient> {
        Arc::clone(&self.node_rpc_client)
    }

    /// Swaps the node RPC client for a mock, so offline tests can drive the
    /// success paths of node-backed primitives.
    #[cfg(test)]
    pub(crate) fn set_node_rpc_client(
        &mut self,
        client: Arc<dyn miden_client::rpc::NodeRpcClient>,
    ) {
        self.node_rpc_client = client;
    }

    /// Returns the GUARDIAN endpoint.
    pub fn guardian_endpoint(&self) -> &str {
        &self.guardian_endpoint
    }

    /// Returns the current account, if any.
    pub fn account(&self) -> Option<&MultisigAccount> {
        self.account.as_ref()
    }

    /// Returns the current account ID, if any.
    pub fn account_id(&self) -> Option<AccountId> {
        self.account.as_ref().map(|a| a.id())
    }

    /// Returns true if an account is loaded.
    pub fn has_account(&self) -> bool {
        self.account.is_some()
    }

    /// Returns the user's public key commitment as a Word.
    pub fn user_commitment(&self) -> Word {
        self.key_manager.commitment()
    }

    /// Returns the user's public key commitment as a hex string.
    pub fn user_commitment_hex(&self) -> String {
        self.key_manager.commitment_hex()
    }

    /// Returns a reference to the key manager.
    pub fn key_manager(&self) -> &dyn KeyManager {
        self.key_manager.as_ref()
    }

    /// Recover the set of accounts the configured signer authorizes by
    /// querying GUARDIAN's `/state/lookup` endpoint and fetching state for
    /// each match. Mirrors `MultisigClient.recoverByKey` in the TS SDK.
    /// Returns an empty list when no account on the configured GUARDIAN
    /// authorizes this commitment (distinct from "wrong key", which fails
    /// authentication first).
    pub async fn recover_by_key(&self) -> Result<Vec<RecoveredAccount>> {
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let commitment_hex = self.user_commitment_hex();

        let lookup = guardian_client
            .lookup_account_by_key_commitment(&commitment_hex)
            .await
            .map_err(|e| MultisigError::GuardianServer(format!("lookup failed: {}", e)))?;

        let mut recovered = Vec::with_capacity(lookup.accounts.len());
        for entry in lookup.accounts {
            let account_id = AccountId::from_hex(&entry.account_id).map_err(|e| {
                MultisigError::InvalidConfig(format!(
                    "GUARDIAN returned non-AccountId hex '{}': {}",
                    entry.account_id, e
                ))
            })?;
            let state = guardian_client.get_state(&account_id).await.map_err(|e| {
                MultisigError::GuardianServer(format!(
                    "get_state failed for {}: {}",
                    entry.account_id, e
                ))
            })?;
            recovered.push(RecoveredAccount {
                account_id: entry.account_id,
                state,
            });
        }
        Ok(recovered)
    }
}

/// One match returned by [`MultisigClient::recover_by_key`]. Pairs the
/// discovered `account_id` with the current state response so callers do not
/// need to do a second round-trip per account.
#[derive(Debug, Clone)]
pub struct RecoveredAccount {
    pub account_id: String,
    pub state: GetStateResponse,
}
