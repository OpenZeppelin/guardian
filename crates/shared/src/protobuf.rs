//! Protobuf encoding of the protocol values Guardian stores and exchanges, in the canonical
//! messages of `miden-objects`.

use miden_objects::{DecodeMessageExt, proto};
use miden_protocol::account::Account;
use miden_protocol::transaction::TransactionSummary;
use prost::Message;

/// A protocol value with a canonical `miden-objects` message.
pub trait ProtocolMessage: Sized {
    /// The canonical protobuf encoding of the value.
    fn encode(&self) -> Vec<u8>;

    /// Decodes the canonical protobuf encoding and checks every constraint of the value.
    fn decode(bytes: &[u8]) -> Result<Self, String>;
}

impl ProtocolMessage for Account {
    fn encode(&self) -> Vec<u8> {
        proto::account::Account::from(self).encode_to_vec()
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        proto::account::Account::decode(bytes)
            .map_err(|e| e.to_string())?
            .decode_and_verify()
            .map_err(|e| e.to_string())
    }
}

impl ProtocolMessage for TransactionSummary {
    fn encode(&self) -> Vec<u8> {
        proto::transaction::TransactionSummary::from(self).encode_to_vec()
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        proto::transaction::TransactionSummary::decode(bytes)
            .map_err(|e| e.to_string())?
            .decode_and_verify()
            .map_err(|e| e.to_string())
    }
}
