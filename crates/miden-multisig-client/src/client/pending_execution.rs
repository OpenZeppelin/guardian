//! Transactions of proposals that GUARDIAN executes, recorded as pending in the client's Miden
//! store so their account and note changes, private output notes included, are local before the
//! transaction lands and a sync commits them. Each record's transaction ID is kept in the store's
//! settings under its proposal, so a record is found and rolled back by that ID: the transactions
//! of competing proposals can share their notes and expiration, and only the ID tells them apart.
//! Mirrors the TypeScript SDK's `PendingGuardianExecutions`.

use guardian_client::{ExecutionState, ProposalExecution};
use miden_client::store::TransactionFilter;
use miden_client::transaction::TransactionStatus;
use miden_protocol::account::AccountId;
use miden_protocol::transaction::TransactionId;

use super::MultisigClient;
use crate::error::{MultisigError, Result};
use crate::local_execution::HeldTransaction;

/// The settings key under which the metadata fingerprint of a recorded proposal is kept.
fn verified_metadata_key(execution_key: &str) -> String {
    format!("{execution_key}/metadata")
}

/// The settings key under which the attempt GUARDIAN reported for the last request is kept.
fn requested_attempt_key(execution_key: &str) -> String {
    format!("{execution_key}/attempt")
}

/// A recording that failed. `pending` names the transaction it left pending in the store, when
/// neither its ID could be kept nor the transaction rolled back.
#[derive(Debug)]
pub(super) struct RecordingFailure {
    pub(super) error: Box<MultisigError>,
    pub(super) pending: Option<TransactionId>,
}

impl From<MultisigError> for RecordingFailure {
    fn from(error: MultisigError) -> Self {
        Self {
            error: Box::new(error),
            pending: None,
        }
    }
}

/// The settings key under which the transaction ID recorded for a proposal is kept.
pub(super) fn pending_execution_key(account_id: AccountId, proposal_id: &str) -> String {
    format!(
        "guardian-pending-execution/{}/{}",
        account_id.to_hex().to_lowercase(),
        proposal_id.trim_start_matches("0x").to_ascii_lowercase()
    )
}

impl MultisigClient {
    /// Records a held proposal's transaction as pending and returns its ID, or `None` when it
    /// does not. It records only when the store's account is at the state GUARDIAN pinned the
    /// proposal to: on any other state the summary would not apply as executed, and the client
    /// catches up on its next sync instead. A transaction whose ID cannot be kept is rolled back,
    /// since nothing could find it again by its proposal; when that rollback fails too, the
    /// failure names the transaction left pending, so the request can settle it.
    pub(super) async fn record_pending_execution(
        &mut self,
        proposal_id: &str,
        transaction: &HeldTransaction,
    ) -> std::result::Result<Option<TransactionId>, RecordingFailure> {
        let account_id = self.require_account()?.id();
        let account = self
            .miden_client
            .get_account(account_id)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context("failed to read the account", error)
            })?;
        let Some(account) = account else {
            return Ok(None);
        };
        if account.nonce().as_canonical_u64() >= transaction.nonce {
            return Ok(None);
        }
        if account.to_commitment() != self.get_pinned_base(&account_id, proposal_id).await? {
            return Ok(None);
        }
        let id = self
            .miden_client
            .insert_pending_transaction(&transaction.tx_summary)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to record the transaction as pending",
                    error,
                )
            })?;
        let kept = self
            .miden_client
            .set_setting(pending_execution_key(account_id, proposal_id), id)
            .await;
        if let Err(error) = kept {
            return Err(self.unkept_recording(id, error).await);
        }
        self.keep_verified_metadata(account_id, proposal_id, transaction)
            .await;
        self.refresh_cached_account_logged().await;
        Ok(Some(id))
    }

    /// Rolls back a pending transaction whose ID could not be kept. When the rollback fails, the
    /// failure names the transaction, which stays pending.
    async fn unkept_recording(
        &mut self,
        id: TransactionId,
        error: miden_client::ClientError,
    ) -> RecordingFailure {
        match self.miden_client.discard_pending_transaction(id).await {
            Ok(_) => MultisigError::miden_client_with_context(
                "failed to keep the pending transaction's ID, so it was rolled back",
                error,
            )
            .into(),
            Err(rollback) => {
                self.refresh_cached_account_logged().await;
                RecordingFailure {
                    error: Box::new(MultisigError::miden_client_with_context(
                        format!(
                            "failed to keep the pending transaction's ID, and rolling it back failed: {rollback}"
                        ),
                        error,
                    )),
                    pending: Some(id),
                }
            }
        }
    }

    /// Keeps the fingerprint of the metadata the recorded proposal was verified with. Without it
    /// the proposal is only verified again by rebuilding it, so a failure is logged.
    async fn keep_verified_metadata(
        &mut self,
        account_id: AccountId,
        proposal_id: &str,
        transaction: &HeldTransaction,
    ) {
        let key = verified_metadata_key(&pending_execution_key(account_id, proposal_id));
        if let Err(error) = self
            .miden_client
            .set_setting(key, transaction.metadata_fingerprint.clone())
            .await
        {
            tracing::warn!(proposal_id, %error, "keeping the verified metadata failed");
        }
    }

    /// Whether a pending transaction is recorded for the proposal and its metadata is the one the
    /// proposal was verified with when it was recorded. While it is, the proposal counts as
    /// verified: the recorded transaction moved the account past the state it is rebuilt on.
    pub(super) async fn holds_verified_execution(
        &self,
        proposal_id: &str,
        metadata_fingerprint: &str,
    ) -> bool {
        let Ok(account) = self.require_account() else {
            return false;
        };
        let key = verified_metadata_key(&pending_execution_key(account.id(), proposal_id));
        let verified = self.miden_client.get_setting::<String>(key).await;
        matches!(verified, Ok(Some(ref kept)) if kept == metadata_fingerprint)
            && matches!(
                self.pending_execution_transaction_id(proposal_id).await,
                Ok(Some(_))
            )
    }

    /// The ID of the pending transaction this client recorded in its Miden store for a proposal
    /// it asked GUARDIAN to execute, or `None` when the store holds none: nothing was recorded,
    /// or it has since been committed or discarded. Track the transaction with it as with one
    /// this client submitted. Mirrors the TypeScript SDK's `pendingExecutionTransactionId`.
    pub async fn pending_execution_transaction_id(
        &self,
        proposal_id: &str,
    ) -> Result<Option<TransactionId>> {
        let account_id = self.require_account()?.id();
        let key = pending_execution_key(account_id, proposal_id);
        let Some(id) = self
            .miden_client
            .get_setting::<TransactionId>(key.clone())
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to read the pending transaction's ID",
                    error,
                )
            })?
        else {
            return Ok(None);
        };
        let uncommitted = self
            .miden_client
            .get_transactions(TransactionFilter::Uncommitted)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to read pending transactions",
                    error,
                )
            })?;
        let pending = uncommitted
            .iter()
            .any(|record| record.id == id && matches!(record.status, TransactionStatus::Pending));
        if pending {
            return Ok(Some(id));
        }
        self.forget_pending_execution(key).await?;
        Ok(None)
    }

    /// Rolls back the pending transaction this client recorded for a proposal when it asked
    /// GUARDIAN to execute it, restoring the account and releasing its notes, and returns whether
    /// the store held one, whatever GUARDIAN reports: call it once the app knows the transaction
    /// cannot land. On a `failed` execution, call
    /// [`discard_failed_execution`](Self::discard_failed_execution) instead, which rolls back only
    /// for the attempt this client requested. Mirrors the TypeScript SDK's
    /// `discardPendingExecution`.
    pub async fn discard_pending_execution(&mut self, proposal_id: &str) -> Result<bool> {
        let Some(id) = self.pending_execution_transaction_id(proposal_id).await? else {
            return Ok(false);
        };
        let discarded = self
            .miden_client
            .discard_pending_transaction(id)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to discard the pending transaction",
                    error,
                )
            })?;
        self.refresh_cached_account_logged().await;
        let account_id = self.require_account()?.id();
        self.forget_pending_execution(pending_execution_key(account_id, proposal_id))
            .await?;
        Ok(discarded)
    }

    /// Rolls back the pending transaction a request recorded, by its ID, and forgets its proposal's
    /// key while the key still names it.
    pub(super) async fn discard_recorded_execution(
        &mut self,
        proposal_id: &str,
        id: TransactionId,
    ) -> Result<bool> {
        let discarded = self
            .miden_client
            .discard_pending_transaction(id)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to discard the pending transaction",
                    error,
                )
            })?;
        self.refresh_cached_account_logged().await;
        let key = pending_execution_key(self.require_account()?.id(), proposal_id);
        let kept = self
            .miden_client
            .get_setting::<TransactionId>(key.clone())
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to read the pending transaction's ID",
                    error,
                )
            })?;
        if kept == Some(id) {
            self.forget_pending_execution(key).await?;
        }
        Ok(discarded)
    }

    /// Forgets the attempt kept for a proposal before a request whose answer may never arrive, so
    /// a failure of an earlier attempt is never taken for one of the attempt it starts or joins,
    /// and returns it, for a request that provably started nothing to keep again. Fails when the
    /// attempt cannot be forgotten: a request sent while it is still kept could have its answer
    /// lost, and a failure of the kept attempt would then roll back a transaction the new one may
    /// still land.
    pub(super) async fn take_requested_attempt(&self, proposal_id: &str) -> Result<Option<u32>> {
        let account = self.require_account()?;
        let key = requested_attempt_key(&pending_execution_key(account.id(), proposal_id));
        let kept = self
            .miden_client
            .get_setting::<u32>(key.clone())
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to read the requested attempt",
                    error,
                )
            })?;
        if kept.is_some() {
            self.miden_client
                .remove_setting(key)
                .await
                .map_err(|error| {
                    MultisigError::miden_client_with_context(
                        "failed to forget the requested attempt",
                        error,
                    )
                })?;
        }
        Ok(kept)
    }

    /// Keeps the attempt GUARDIAN reported for a request while a pending transaction is recorded
    /// for the proposal.
    pub(super) async fn keep_requested_attempt(&self, proposal_id: &str, attempt: Option<u32>) {
        let Some(attempt) = attempt else {
            return;
        };
        if !matches!(
            self.pending_execution_transaction_id(proposal_id).await,
            Ok(Some(_))
        ) {
            return;
        }
        let Ok(account) = self.require_account() else {
            return;
        };
        let key = requested_attempt_key(&pending_execution_key(account.id(), proposal_id));
        if let Err(error) = self.miden_client.set_setting(key, attempt).await {
            tracing::warn!(proposal_id, %error, "keeping the requested attempt failed");
        }
    }

    /// Rolls back the pending transaction recorded for a proposal once GUARDIAN reports `failed`
    /// for the attempt this client last requested or a later one, and returns whether it did, as
    /// [`wait_for_guardian_execution`](Self::wait_for_guardian_execution) does. Pass the execution
    /// [`execution_status`](Self::execution_status) returned. Any other execution leaves the
    /// transaction: a failure of an earlier attempt, or one when no attempt is known (the
    /// request's answer never arrived, or GUARDIAN does not report attempts), says nothing about
    /// the attempt the transaction may still land with. Mirrors the TypeScript SDK's
    /// `discardFailedExecution`.
    pub async fn discard_failed_execution(
        &mut self,
        execution: &ProposalExecution,
    ) -> Result<bool> {
        let proposal_id = execution.proposal_id.clone();
        self.discard_failed_attempt(&proposal_id, execution).await
    }

    /// [`discard_failed_execution`](Self::discard_failed_execution) for `proposal_id`'s execution.
    pub(super) async fn discard_failed_attempt(
        &mut self,
        proposal_id: &str,
        execution: &ProposalExecution,
    ) -> Result<bool> {
        if execution.state != ExecutionState::Failed {
            return Ok(false);
        }
        let account_id = self.require_account()?.id();
        let key = requested_attempt_key(&pending_execution_key(account_id, proposal_id));
        let requested = self
            .miden_client
            .get_setting::<u32>(key)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to read the requested attempt",
                    error,
                )
            })?;
        match (requested, execution.attempt) {
            (Some(requested), Some(failed)) if failed >= requested => {
                self.discard_pending_execution(proposal_id).await
            }
            _ => Ok(false),
        }
    }

    async fn refresh_cached_account_logged(&mut self) {
        if let Err(error) = self.refresh_cached_account_from_store().await {
            tracing::warn!(%error, "reloading the account after a pending transaction change failed");
        }
    }

    async fn forget_pending_execution(&self, key: String) -> Result<()> {
        let _ = self
            .miden_client
            .remove_setting(verified_metadata_key(&key))
            .await;
        let _ = self
            .miden_client
            .remove_setting(requested_attempt_key(&key))
            .await;
        self.miden_client
            .remove_setting(key)
            .await
            .map(|_| ())
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to forget the pending transaction's ID",
                    error,
                )
            })
    }
}
