//! Transactions of proposals that GUARDIAN executes, recorded as pending in the client's Miden
//! store so their account and note changes, private output notes included, are local before the
//! transaction lands and a sync commits them. The store is the only record of them, so they can be
//! rolled back after a restart.

use std::collections::BTreeSet;

use guardian_client::{ExecutionState, ProposalExecution};
use miden_client::store::TransactionFilter;
use miden_client::transaction::{TransactionRecord, TransactionStatus};
use miden_protocol::Word;
use miden_protocol::block::BlockNumber;
use miden_protocol::transaction::TransactionSummary;

use super::MultisigClient;
use crate::error::{MultisigError, Result};
use crate::local_execution::HeldTransaction;
use crate::transaction::summary_approval_expiration_block_num;

/// What identifies the pending transaction a summary records: its notes and its approval
/// expiration, which the store keeps as the transaction's expiration block.
struct PendingTransactionMatch {
    output_notes_commitment: Word,
    input_note_nullifiers: BTreeSet<Word>,
    expiration_block_num: Option<BlockNumber>,
}

impl PendingTransactionMatch {
    fn of(summary: &TransactionSummary) -> Self {
        Self {
            output_notes_commitment: summary.output_notes().commitment(),
            input_note_nullifiers: summary
                .input_notes()
                .iter()
                .map(|note| note.note().nullifier().as_word())
                .collect(),
            expiration_block_num: summary_approval_expiration_block_num(summary),
        }
    }

    fn matches(&self, record: &TransactionRecord) -> bool {
        let details = &record.details;
        matches!(record.status, TransactionStatus::Pending)
            && Some(details.expiration_block_num) == self.expiration_block_num
            && details.output_notes.commitment() == self.output_notes_commitment
            && details
                .input_note_nullifiers
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                == self.input_note_nullifiers
    }
}

impl MultisigClient {
    /// Records a held proposal's transaction as pending, unless the store's account already
    /// reflects it or the store does not hold the account, and returns whether it did.
    pub(super) async fn record_pending_execution(
        &mut self,
        transaction: &HeldTransaction,
    ) -> Result<bool> {
        let account_id = self.require_account()?.id();
        let account = self
            .miden_client
            .get_account(account_id)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context("failed to read the account", error)
            })?;
        let Some(account) = account else {
            return Ok(false);
        };
        if account.nonce().as_canonical_u64() >= transaction.nonce {
            return Ok(false);
        }
        self.miden_client
            .insert_pending_transaction(&transaction.tx_summary)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to record the transaction as pending",
                    error,
                )
            })?;
        Ok(true)
    }

    /// Rolls back the pending transaction of a held proposal, if the store holds one.
    pub(super) async fn discard_pending_execution(
        &mut self,
        transaction: &HeldTransaction,
    ) -> Result<bool> {
        let account_id = self.require_account()?.id();
        let target = PendingTransactionMatch::of(&transaction.tx_summary);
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
        let Some(record) = uncommitted
            .iter()
            .find(|record| record.details.account_id == account_id && target.matches(record))
        else {
            return Ok(false);
        };
        self.miden_client
            .discard_pending_transaction(record.id)
            .await
            .map_err(|error| {
                MultisigError::miden_client_with_context(
                    "failed to discard the pending transaction",
                    error,
                )
            })
    }

    /// Rolls back the transaction of an execution that failed before it committed to a delta
    /// nonce, so it cannot land. One that failed after may still land, so it stays pending until
    /// a sync commits it or it expires.
    pub(super) async fn settle_pending_execution(
        &mut self,
        transaction: &HeldTransaction,
        execution: &ProposalExecution,
    ) -> Result<()> {
        if execution.state == ExecutionState::Failed && execution.delta_nonce.is_none() {
            self.discard_pending_execution(transaction).await?;
        }
        Ok(())
    }
}
