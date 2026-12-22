//! Which proposals a client must execute itself, even when GUARDIAN executes its proposals.

use std::collections::HashMap;
use std::fmt;

use miden_protocol::account::AccountId;
use miden_protocol::transaction::TransactionSummary;

use crate::error::{MultisigError, Result};
use crate::proposal::{Proposal, TransactionType};

/// Why a proposal must be executed by a client rather than by GUARDIAN: local execution does
/// client-side work that GUARDIAN execution skips.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocalExecutionReason {
    /// The executing client finishes a GUARDIAN switch: it verifies the new endpoint, registers
    /// the account there and repoints itself.
    SwitchGuardian,
}

impl LocalExecutionReason {
    /// Why a proposal of `transaction_type` must be executed locally, or `None` when GUARDIAN can
    /// execute it.
    pub fn of(transaction_type: &TransactionType) -> Option<Self> {
        match transaction_type {
            TransactionType::SwitchGuardian { .. } => Some(Self::SwitchGuardian),
            TransactionType::P2ID { .. }
            | TransactionType::ConsumeNotes { .. }
            | TransactionType::AddCosigner { .. }
            | TransactionType::RemoveCosigner { .. }
            | TransactionType::UpdateProcedureThreshold { .. }
            | TransactionType::UpdateSigners { .. }
            | TransactionType::Custom => None,
        }
    }

    /// The stable identifier: `switch_guardian`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SwitchGuardian => "switch_guardian",
        }
    }

    /// The reason a stable identifier names, or `None` for one this version does not know.
    pub fn parse(identifier: &str) -> Option<Self> {
        match identifier {
            "switch_guardian" => Some(Self::SwitchGuardian),
            _ => None,
        }
    }

    /// A human-readable explanation.
    pub fn description(self) -> &'static str {
        match self {
            Self::SwitchGuardian => "a GUARDIAN switch is finished by the client that executes it",
        }
    }
}

impl fmt::Display for LocalExecutionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A proposal this client has listed, fetched, signed, created or imported: why it must be
/// executed locally, if it must, and the summary its signers signed.
#[derive(Debug)]
struct HeldProposal {
    local_execution: Option<LocalExecutionReason>,
    tx_summary: TransactionSummary,
}

/// The proposals this client holds, keyed by account and proposal id. A proposal id fixes its
/// transaction, so an entry never goes stale: a proposal executed or deleted since is refused by
/// GUARDIAN itself.
#[derive(Debug, Default)]
pub(crate) struct KnownProposals {
    held: HashMap<(AccountId, String), HeldProposal>,
}

impl KnownProposals {
    fn key(account_id: AccountId, proposal_id: &str) -> (AccountId, String) {
        (
            account_id,
            proposal_id.trim_start_matches("0x").to_ascii_lowercase(),
        )
    }

    pub(crate) fn record(&mut self, account_id: AccountId, proposal: &Proposal) {
        self.insert(
            account_id,
            &proposal.id,
            &proposal.transaction_type,
            &proposal.tx_summary,
        );
    }

    pub(crate) fn insert(
        &mut self,
        account_id: AccountId,
        proposal_id: &str,
        transaction_type: &TransactionType,
        tx_summary: &TransactionSummary,
    ) {
        self.held.insert(
            Self::key(account_id, proposal_id),
            HeldProposal {
                local_execution: LocalExecutionReason::of(transaction_type),
                tx_summary: tx_summary.clone(),
            },
        );
    }

    /// Admits a GUARDIAN execution of a proposal this client holds, and returns the summary its
    /// signers signed. A proposal it does not hold is refused: the client cannot tell whether
    /// GUARDIAN may execute it.
    pub(crate) fn admit(
        &self,
        account_id: AccountId,
        proposal_id: &str,
    ) -> Result<&TransactionSummary> {
        match self.held.get(&Self::key(account_id, proposal_id)) {
            Some(HeldProposal {
                local_execution: Some(reason),
                ..
            }) => Err(MultisigError::LocalExecutionRequired {
                proposal_id: proposal_id.to_string(),
                reason: *reason,
            }),
            Some(held) => Ok(&held.tx_summary),
            None => Err(MultisigError::ProposalNotHeldLocally {
                proposal_id: proposal_id.to_string(),
            }),
        }
    }
}
