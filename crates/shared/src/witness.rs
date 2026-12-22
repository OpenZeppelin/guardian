//! A transaction witness a prover retry can be handed again.

use miden_protocol::transaction::{ProvableTransaction, TransactionEffects, TransactionWitness};
use miden_protocol::utils::serde::Serializable;
use miden_protocol::vm::ExecutionWitness;

/// The witness of a transaction, kept so that each proving attempt gets its own copy. A prover
/// consumes the witness and the execution witness cannot be cloned, so it is kept serialized.
pub struct ReplayableWitness {
    effects: TransactionEffects,
    execution_witness: Vec<u8>,
}

impl ReplayableWitness {
    pub fn new(witness: TransactionWitness) -> Self {
        let (effects, execution_witness) = witness.into_parts();
        Self {
            effects,
            execution_witness: execution_witness.to_bytes(),
        }
    }

    pub fn of(provable: &ProvableTransaction) -> Self {
        Self {
            effects: TransactionEffects::from(provable.executed_transaction().clone()),
            execution_witness: provable.witness().to_bytes(),
        }
    }

    /// A fresh copy of the witness.
    pub fn witness(&self) -> Result<TransactionWitness, String> {
        let execution_witness = ExecutionWitness::read_from_bytes(&self.execution_witness)
            .map_err(|e| format!("failed to restore the execution witness: {e}"))?;
        TransactionWitness::new(self.effects.clone(), execution_witness)
            .map_err(|e| format!("failed to restore the transaction witness: {e}"))
    }
}
