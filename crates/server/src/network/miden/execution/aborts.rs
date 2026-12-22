//! Failure causes read from the MASM assertion a transaction aborted on. Upstream exports its
//! error constants only for testing, so the messages are pinned here and checked against those
//! constants in tests.

use miden_processor::ProcessorError;
use miden_processor::operation::OperationError;
use miden_protocol::Felt;
use miden_protocol::assembly::mast::error_code_from_msg;
use miden_tx::TransactionExecutorError;

pub(super) const APPROVAL_EXPIRED: &str =
    "the multisig approval expired at or before the transaction reference block";
pub(super) const FEE_INSUFFICIENT_BALANCE: &str =
    "native account vault holds less of the fee asset than the fee to pay";
pub(super) const FEE_EXCEEDS_MAX_FEE: &str =
    "the transaction fee and the sponsored fees exceed the max fee";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Abort {
    ApprovalExpired,
    FeeInsufficientBalance,
    FeeExceedsMaxFee,
}

impl Abort {
    pub(super) fn of(error: &TransactionExecutorError) -> Option<Self> {
        let TransactionExecutorError::TransactionProgramExecutionFailed(error) = error else {
            return None;
        };
        let ProcessorError::Operation(OperationError::FailedAssertion { err_code, .. }) =
            error.kind()
        else {
            return None;
        };
        [
            Self::ApprovalExpired,
            Self::FeeInsufficientBalance,
            Self::FeeExceedsMaxFee,
        ]
        .into_iter()
        .find(|abort| abort.code() == *err_code)
    }

    fn code(self) -> Felt {
        error_code_from_msg(match self {
            Self::ApprovalExpired => APPROVAL_EXPIRED,
            Self::FeeInsufficientBalance => FEE_INSUFFICIENT_BALANCE,
            Self::FeeExceedsMaxFee => FEE_EXCEEDS_MAX_FEE,
        })
    }
}
