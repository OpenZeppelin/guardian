//! The transaction of a proposal that GUARDIAN executes, saved as expected in the client's Miden
//! store. The store keeps it under the commitment of the signed summary, which is the proposal
//! id, reserves its input notes and leaves the account unchanged. A sync finds the transaction
//! in a block, keeps it under its real ID and derives the account's new state from the summary
//! and the fee the transaction logged.

use guardian_client::ProposalExecution;
use miden_client::ClientError;
use miden_client::store::TransactionFilter;
use miden_client::transaction::{
    DelegatedTransaction, TransactionId, TransactionStatus, TransactionSummary,
};

use super::MultisigClient;
use crate::error::{MultisigError, Result};
use crate::keystore::word_from_hex;

/// A GUARDIAN execution this client requested, and whether its Miden store expects the
/// transaction.
#[derive(Debug, Clone)]
pub struct RequestedExecution {
    pub execution: ProposalExecution,
    pub tracking: ExecutionTracking,
}

/// Whether the client's Miden store expects the transaction of a requested GUARDIAN execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionTracking {
    /// The store expects the transaction under `transaction_id`, the commitment of the signed
    /// summary. The account awaits it: it starts no other transaction until this one commits,
    /// expires or is no longer expected.
    Expected { transaction_id: TransactionId },
    /// The store does not expect the transaction. The client learns its outcome from GUARDIAN
    /// on a later sync.
    Untracked(UntrackedExecution),
}

/// Why the client's Miden store does not expect the transaction of a GUARDIAN execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrackedExecution {
    /// The signed summary sets no approval expiration, so nothing bounds how long the account
    /// would await the transaction.
    NoApprovalExpiration,
    /// The store's account is not at the state GUARDIAN pinned the proposal to, so the
    /// transaction does not start from the state the store holds.
    AccountNotAtProposalBase,
}

impl MultisigClient {
    /// Saves the transaction of a held proposal as expected, before GUARDIAN is asked to
    /// execute it. Fails with
    /// [`AccountAwaitsTransaction`](MultisigError::AccountAwaitsTransaction) when the account
    /// already awaits the transaction of another proposal.
    pub(super) async fn expect_execution(
        &mut self,
        proposal_id: &str,
        tx_summary: &TransactionSummary,
    ) -> Result<ExecutionTracking> {
        let Ok(transaction) = DelegatedTransaction::from_multisig_summary(tx_summary.clone())
        else {
            return Ok(ExecutionTracking::Untracked(
                UntrackedExecution::NoApprovalExpiration,
            ));
        };
        if !self.store_is_at_proposal_base(proposal_id).await? {
            return Ok(ExecutionTracking::Untracked(
                UntrackedExecution::AccountNotAtProposalBase,
            ));
        }
        self.miden_client
            .save_delegated_transaction(&transaction)
            .await
            .map(|transaction_id| ExecutionTracking::Expected { transaction_id })
            .map_err(|error| match error {
                ClientError::AccountAwaitsTransaction {
                    account_id,
                    transaction_id,
                } => MultisigError::AccountAwaitsTransaction {
                    account_id,
                    transaction_id,
                },
                error => MultisigError::miden_client_with_context(
                    "failed to save the transaction as expected",
                    error,
                ),
            })
    }

    async fn store_is_at_proposal_base(&mut self, proposal_id: &str) -> Result<bool> {
        let account_id = self.require_account()?.id();
        let stored = self
            .miden_client
            .get_account(account_id)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context("failed to read the account", error)
            })?;
        let Some(stored) = stored else {
            return Ok(false);
        };
        let pinned_base = self.get_pinned_base(&account_id, proposal_id).await?;
        Ok(stored.to_commitment() == pinned_base)
    }

    /// The ID the client's Miden store expects a proposal's transaction under, or `None` when
    /// it expects none: no execution was requested by this client, or the transaction has
    /// since committed, expired or stopped being expected. The ID is the commitment of the
    /// signed summary; a transaction found in a block is kept under its real ID instead.
    pub async fn expected_execution_transaction_id(
        &self,
        proposal_id: &str,
    ) -> Result<Option<TransactionId>> {
        let transaction_id = provisional_transaction_id(proposal_id)?;
        let records = self
            .miden_client
            .get_transactions(TransactionFilter::Ids(vec![transaction_id]))
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to read the expected transaction",
                    error,
                )
            })?;
        Ok(records
            .iter()
            .any(|record| record.status == TransactionStatus::Expected)
            .then_some(transaction_id))
    }

    /// Stops expecting the transaction of a proposal this client asked GUARDIAN to execute, and
    /// returns whether the store expected one. The store marks the transaction stale: the
    /// account no longer awaits it and its input notes are free. A stale transaction that
    /// lands after all is still committed by a sync, so stopping early loses nothing.
    pub async fn stop_expecting_execution(&mut self, proposal_id: &str) -> Result<bool> {
        let Some(transaction_id) = self.expected_execution_transaction_id(proposal_id).await?
        else {
            return Ok(false);
        };
        self.miden_client
            .mark_transactions_stale(&[transaction_id])
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to stop expecting the transaction",
                    error,
                )
            })?;
        Ok(true)
    }

    /// [`stop_expecting_execution`](Self::stop_expecting_execution) for a caller that already
    /// reports another outcome: a failure is logged, and the transaction stays expected until
    /// its approval expires.
    pub(super) async fn stop_expecting_execution_logged(&mut self, proposal_id: &str) {
        if let Err(error) = self.stop_expecting_execution(proposal_id).await {
            tracing::warn!(
                proposal_id,
                %error,
                "Failed to stop expecting the transaction of a GUARDIAN execution; the account \
                 awaits it until its approval expires"
            );
        }
    }
}

/// The ID a proposal's transaction is expected under: the commitment of its signed summary,
/// which is the proposal id.
fn provisional_transaction_id(proposal_id: &str) -> Result<TransactionId> {
    word_from_hex(proposal_id)
        .map(TransactionId::from_raw)
        .map_err(MultisigError::HexDecode)
}
