//! Payload types for multisig transaction proposals.

use std::num::NonZeroU32;

use guardian_shared::request_envelope::TransactionRequestEnvelope;
use guardian_shared::{DeltaSignature, ProposalSignature, SignatureScheme, ToJson};
use miden_protocol::note::NoteType;
use miden_protocol::transaction::TransactionSummary;
use serde::{Deserialize, Serialize};

use crate::keystore::{KeyManager, proposal_public_key_hex};
use crate::procedures::ProcedureName;
use crate::proposal::P2ideHeights;
use crate::transaction::word_to_hex;

/// Metadata for multisig transaction proposals.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProposalMetadataPayload {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proposal_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_threshold: Option<u64>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signer_commitments: Vec<String>,

    /// Target signer schemes (`"falcon"` / `"ecdsa"`) of an update-signers
    /// proposal, index-aligned with `signer_commitments`. Absent => every
    /// target signer takes the scheme the account stores for the first
    /// approver the proposal keeps (the account's first approver when it keeps
    /// none): the proposer's scheme on a proposal from before per-signer
    /// schemes that rewrote no approver. This SDK omits it only when every
    /// target signer uses the proposer's scheme and that rule reads them back.
    /// Kept as sent, like `signer_commitments`, and parsed only when the
    /// proposal is rebuilt, so an unknown name fails that proposal's
    /// verification rather than every listing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signer_schemes: Vec<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub salt: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub faucet_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,

    /// P2ID note visibility, `"public"` or `"private"` (issue #322). Omitted
    /// for public notes so the pre-#322 wire shape stays byte-identical;
    /// absent => public.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,

    /// P2IDE reclaim block height (issue #366). Presence of either height
    /// means the proposal creates a P2IDE note; omitted when unset so
    /// plain-P2ID payloads keep the pre-#366 wire shape. `NonZeroU32`
    /// enforces the documented 1..=u32::MAX range at the serde boundary:
    /// a wire `0` ("no constraint" on-chain) fails deserialization instead
    /// of silently rebuilding an unconstrained note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_height: Option<NonZeroU32>,

    /// P2IDE timelock block height (issue #366).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timelock_height: Option<NonZeroU32>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_signatures: Option<u64>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_ids: Vec<String>,

    /// `consume_notes` metadata version (issue #229). Absent => v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consume_notes_metadata_version: Option<u32>,

    /// v2 embedded notes (base64), index-aligned with `note_ids`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consume_notes_notes: Vec<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_guardian_pubkey: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_guardian_endpoint: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_procedure: Option<String>,

    /// The block the proposal's transaction summary binds. Not signed: both
    /// SDKs read the block from the summary and refuse a value that disagrees,
    /// so a wrong one can deny a proposal, never get it accepted. Omitted when
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_block_num: Option<u32>,
}

/// Complete payload for a multisig transaction proposal.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProposalPayload {
    pub tx_summary: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signatures: Vec<DeltaSignature>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ProposalMetadataPayload>,
    /// The request a Guardian-executable proposal stores. Absent on a self-executed proposal, so
    /// its wire shape is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_request: Option<TransactionRequestEnvelope>,
    /// Commitment of the account state the summary was built on (issue #517).
    /// GUARDIAN 0.19.0 and later record the proposal only when this is the
    /// queue tail; earlier servers store it with the payload and ignore it.
    /// Absent, the proposal is judged by its nonce alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commitment: Option<String>,
}

impl ProposalPayload {
    /// Starts a payload for `tx_summary`, recording the block it binds as
    /// `bound_block_num`. Every metadata setter keeps that value.
    pub fn new(tx_summary: &TransactionSummary) -> Self {
        Self {
            tx_summary: tx_summary.to_json(),
            signatures: Vec::new(),
            metadata: Some(ProposalMetadataPayload {
                bound_block_num: Some(tx_summary.block_number().as_u32()),
                ..Default::default()
            }),
            transaction_request: None,
            base_commitment: None,
        }
    }

    /// Names `base` as the account state the summary was built on.
    pub fn with_base_commitment(mut self, base: miden_protocol::Word) -> Self {
        self.base_commitment = Some(word_to_hex(&base));
        self
    }

    /// Stores `request` with the proposal, when there is one to store.
    pub fn with_transaction_request(mut self, request: Option<TransactionRequestEnvelope>) -> Self {
        self.transaction_request = request;
        self
    }

    fn replace_metadata(mut self, metadata: ProposalMetadataPayload) -> Self {
        let bound_block_num = self.metadata.take().and_then(|m| m.bound_block_num);
        self.metadata = Some(ProposalMetadataPayload {
            bound_block_num,
            ..metadata
        });
        self
    }

    /// Adds the proposer's signature.
    pub fn with_signature(
        mut self,
        key_manager: &dyn KeyManager,
        message: miden_protocol::Word,
    ) -> Self {
        let signature_hex = key_manager.sign_word_hex(message);
        self.signatures.push(DeltaSignature {
            signer_id: key_manager.commitment_hex(),
            signature: ProposalSignature::from_scheme(
                key_manager.scheme(),
                signature_hex,
                proposal_public_key_hex(key_manager),
            ),
        });
        self
    }

    /// Sets the metadata for adding a signer.
    pub fn with_add_signer_metadata(
        self,
        new_threshold: u64,
        signer_commitments: Vec<String>,
        salt: String,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "add_signer".to_string(),
            target_threshold: Some(new_threshold),
            signer_commitments,
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Sets the metadata for removing a signer.
    pub fn with_remove_signer_metadata(
        self,
        new_threshold: u64,
        signer_commitments: Vec<String>,
        salt: String,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "remove_signer".to_string(),
            target_threshold: Some(new_threshold),
            signer_commitments,
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Sets the metadata for changing threshold.
    pub fn with_threshold_metadata(
        self,
        new_threshold: u64,
        signer_commitments: Vec<String>,
        salt: String,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "change_threshold".to_string(),
            target_threshold: Some(new_threshold),
            signer_commitments,
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Sets the metadata for P2ID payment transfers. `note_type` is written to
    /// the wire only when it is private, so public payloads keep the legacy
    /// shape (issue #322). The P2IDE heights are written only when set, so
    /// plain-P2ID payloads keep the pre-#366 wire shape (issue #366).
    pub fn with_payment_metadata(
        self,
        recipient_id: String,
        faucet_id: String,
        amount: u64,
        salt: String,
        note_type: NoteType,
        heights: P2ideHeights,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "p2id".to_string(),
            recipient_id: Some(recipient_id),
            faucet_id: Some(faucet_id),
            amount: Some(amount.to_string()),
            note_type: (note_type != NoteType::Public).then(|| note_type.to_string()),
            reclaim_height: heights.reclaim,
            timelock_height: heights.timelock,
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Legacy (v1) note consumption metadata. Prefer
    /// `with_note_consumption_metadata_v2` for new proposals (issue #229).
    pub fn with_note_consumption_metadata(self, note_ids: &[String], salt: String) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "consume_notes".to_string(),
            note_ids: note_ids.to_vec(),
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// v2 (self-contained) note consumption metadata. `notes_base64[i]`
    /// MUST correspond to `note_ids[i]`; the binding is reasserted at
    /// verify time (FR-007). Takes both vecs by value to skip a clone.
    pub fn with_note_consumption_metadata_v2(
        self,
        note_ids: Vec<String>,
        notes_base64: Vec<String>,
        salt: String,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "consume_notes".to_string(),
            note_ids,
            consume_notes_metadata_version: Some(2),
            consume_notes_notes: notes_base64,
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Sets the metadata for GUARDIAN update transactions.
    pub fn with_guardian_update_metadata(
        self,
        new_guardian_pubkey: String,
        new_guardian_endpoint: String,
        salt: String,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "switch_guardian".to_string(),
            new_guardian_pubkey: Some(new_guardian_pubkey),
            new_guardian_endpoint: Some(new_guardian_endpoint),
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Sets the metadata for procedure-threshold override updates.
    pub fn with_procedure_threshold_metadata(
        self,
        procedure: ProcedureName,
        new_threshold: u64,
        salt: String,
    ) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type: "update_procedure_threshold".to_string(),
            target_threshold: Some(new_threshold),
            target_procedure: Some(procedure.to_string()),
            salt: Some(salt),
            ..Default::default()
        })
    }

    /// Sets metadata for a custom (producer-supplied) proposal type whose
    /// transaction the SDK does not model (issue #266).
    pub fn with_custom_metadata(self, proposal_type: String) -> Self {
        self.replace_metadata(ProposalMetadataPayload {
            proposal_type,
            ..Default::default()
        })
    }

    /// Sets the target signer schemes of an update-signers proposal. Call it
    /// after the update-signers metadata setter, which resets them.
    pub fn with_signer_schemes(mut self, signer_schemes: &[SignatureScheme]) -> Self {
        let metadata = self
            .metadata
            .get_or_insert_with(ProposalMetadataPayload::default);
        metadata.signer_schemes = crate::signers::SignerSpec::names(signer_schemes);
        self
    }

    pub fn with_required_signatures(mut self, required_signatures: usize) -> Self {
        let metadata = self
            .metadata
            .get_or_insert_with(ProposalMetadataPayload::default);
        metadata.required_signatures = Some(required_signatures as u64);
        self
    }

    /// Converts to JSON value for sending to GUARDIAN.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("ProposalPayload should always serialize")
    }
}

#[cfg(test)]
mod tests {
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::account::{AccountCodePatch, AccountId, AccountStoragePatch};
    use miden_protocol::block::BlockNumber;
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionLogs, TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word};

    use super::*;

    fn summary_binding(block_num: u32) -> TransactionSummary {
        let account_id = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();
        let delta = AccountDelta::new(
            account_id,
            AccountStoragePatch::default(),
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::ZERO,
        )
        .unwrap();
        TransactionSummary::new(
            delta,
            InputNotes::new(Vec::new()).unwrap(),
            RawOutputNotes::new(Vec::new()).unwrap(),
            miden_protocol::transaction::TransactionCodePatch::default(),
            BlockNumber::from(block_num),
            Word::default(),
            0,
            TransactionSummaryUserParams::new([Felt::ZERO; 6]),
            TransactionLogs::default(),
        )
    }

    #[test]
    fn proposal_payload_serialization_includes_all_fields() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({"data": "test"}),
            signatures: vec![DeltaSignature {
                signer_id: "0xabc".to_string(),
                signature: ProposalSignature::Falcon {
                    signature: "0x123".to_string(),
                },
            }],
            metadata: Some(ProposalMetadataPayload {
                proposal_type: "add_signer".to_string(),
                target_threshold: Some(2),
                signer_commitments: vec!["0xabc".to_string(), "0xdef".to_string()],
                salt: Some("0x456".to_string()),
                ..Default::default()
            }),
            transaction_request: None,
            base_commitment: None,
        };

        let json = payload.to_json();

        assert!(json.get("tx_summary").is_some());
        assert!(json.get("signatures").is_some());
        assert!(json.get("metadata").is_some());

        let metadata = json.get("metadata").unwrap();
        assert_eq!(metadata.get("target_threshold").unwrap().as_u64(), Some(2));
        assert_eq!(
            metadata.get("proposal_type").unwrap().as_str(),
            Some("add_signer")
        );
    }

    #[test]
    fn with_add_signer_metadata_sets_fields() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_add_signer_metadata(
            3,
            vec!["0xabc".to_string(), "0xdef".to_string()],
            "0xsalt".to_string(),
        );

        let meta = payload.metadata.unwrap();
        assert_eq!(meta.proposal_type, "add_signer");
        assert_eq!(meta.target_threshold, Some(3));
        assert_eq!(meta.signer_commitments.len(), 2);
        assert_eq!(meta.salt, Some("0xsalt".to_string()));
    }

    #[test]
    fn with_remove_signer_metadata_sets_fields() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_remove_signer_metadata(2, vec!["0xabc".to_string()], "0xsalt".to_string());

        let meta = payload.metadata.unwrap();
        assert_eq!(meta.proposal_type, "remove_signer");
        assert_eq!(meta.target_threshold, Some(2));
    }

    /// The wire names match what GUARDIAN lifts into delta metadata and the
    /// TypeScript client's `signerSchemes`; a single-scheme proposal keeps the
    /// shape it had before per-signer schemes.
    #[test]
    fn signer_schemes_are_written_only_when_named() {
        let named = ProposalPayload::new(&summary_binding(3))
            .with_add_signer_metadata(
                2,
                vec!["0xabc".to_string(), "0xdef".to_string()],
                "0xsalt".to_string(),
            )
            .with_signer_schemes(&[SignatureScheme::Falcon, SignatureScheme::Ecdsa])
            .to_json();
        assert_eq!(
            named["metadata"]["signer_schemes"],
            serde_json::json!(["falcon", "ecdsa"])
        );

        let single = ProposalPayload::new(&summary_binding(3))
            .with_add_signer_metadata(2, vec!["0xabc".to_string()], "0xsalt".to_string())
            .with_signer_schemes(&[])
            .to_json();
        assert!(single["metadata"].get("signer_schemes").is_none());

        let parsed: ProposalPayload = serde_json::from_value(named).unwrap();
        assert_eq!(
            parsed.metadata.unwrap().signer_schemes,
            vec!["falcon", "ecdsa"]
        );
    }

    /// GUARDIAN stores `signer_schemes` as sent. A name the SDK does not know
    /// still parses here, so it fails only that proposal's rebuild.
    #[test]
    fn unknown_signer_scheme_still_parses() {
        let json = serde_json::json!({
            "tx_summary": {},
            "metadata": { "proposal_type": "add_signer", "signer_schemes": ["rsa"] }
        });
        let payload: ProposalPayload = serde_json::from_value(json).unwrap();
        assert_eq!(payload.metadata.unwrap().signer_schemes, vec!["rsa"]);
    }

    #[test]
    fn with_payment_metadata_sets_fields() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_payment_metadata(
            "0xrecipient".to_string(),
            "0xfaucet".to_string(),
            1000,
            "0xsalt".to_string(),
            NoteType::Public,
            P2ideHeights::default(),
        );

        let meta = payload.metadata.unwrap();
        assert_eq!(meta.proposal_type, "p2id");
        assert_eq!(meta.recipient_id, Some("0xrecipient".to_string()));
        assert_eq!(meta.faucet_id, Some("0xfaucet".to_string()));
        assert_eq!(meta.amount, Some("1000".to_string()));
        assert_eq!(meta.salt, Some("0xsalt".to_string()));
        assert_eq!(meta.note_type, None);
    }

    /// A public P2ID payload must keep the pre-#322 wire shape: no
    /// `note_type` key at all.
    #[test]
    fn with_payment_metadata_public_omits_note_type_on_wire() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_payment_metadata(
            "0xrecipient".to_string(),
            "0xfaucet".to_string(),
            1000,
            "0xsalt".to_string(),
            NoteType::Public,
            P2ideHeights::default(),
        );

        let json = serde_json::to_value(payload.metadata.unwrap()).unwrap();
        assert!(json.get("note_type").is_none());
    }

    #[test]
    fn with_payment_metadata_private_round_trips_note_type() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_payment_metadata(
            "0xrecipient".to_string(),
            "0xfaucet".to_string(),
            1000,
            "0xsalt".to_string(),
            NoteType::Private,
            P2ideHeights::default(),
        );

        let json = serde_json::to_string(&payload.metadata.unwrap()).unwrap();
        let parsed: ProposalMetadataPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.note_type, Some("private".to_string()));
    }

    /// Unset heights must be omitted on the wire so plain-P2ID payloads keep
    /// the pre-#366 shape (issue #366).
    #[test]
    fn with_payment_metadata_omits_unset_heights_on_wire() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_payment_metadata(
            "0xrecipient".to_string(),
            "0xfaucet".to_string(),
            1000,
            "0xsalt".to_string(),
            NoteType::Public,
            P2ideHeights::default(),
        );

        let json = serde_json::to_value(payload.metadata.unwrap()).unwrap();
        assert!(json.get("reclaim_height").is_none());
        assert!(json.get("timelock_height").is_none());
    }

    #[test]
    fn with_payment_metadata_round_trips_p2ide_heights() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_payment_metadata(
            "0xrecipient".to_string(),
            "0xfaucet".to_string(),
            1000,
            "0xsalt".to_string(),
            NoteType::Public,
            P2ideHeights {
                reclaim: NonZeroU32::new(12345),
                timelock: NonZeroU32::new(700),
            },
        );

        let json = serde_json::to_string(&payload.metadata.unwrap()).unwrap();
        let parsed: ProposalMetadataPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.reclaim_height, NonZeroU32::new(12345));
        assert_eq!(parsed.timelock_height, NonZeroU32::new(700));
    }

    /// A wire `0` height must fail at the serde boundary (issue #366):
    /// `0` encodes "no constraint" on-chain, so accepting it would
    /// silently rebuild an unconstrained note. `NonZeroU32` makes the
    /// value unrepresentable past this point.
    #[test]
    fn payment_metadata_rejects_zero_height_on_wire() {
        let json = r#"{"proposal_type":"p2id","reclaim_height":0}"#;
        let err = serde_json::from_str::<ProposalMetadataPayload>(json)
            .expect_err("zero reclaim_height must fail deserialization");
        assert!(
            err.to_string().contains("nonzero"),
            "unexpected error: {err}"
        );

        let json = r#"{"proposal_type":"p2id","timelock_height":0}"#;
        serde_json::from_str::<ProposalMetadataPayload>(json)
            .expect_err("zero timelock_height must fail deserialization");
    }

    #[test]
    fn with_note_consumption_metadata_sets_fields() {
        let note_ids = vec!["0xnote1".to_string(), "0xnote2".to_string()];
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_note_consumption_metadata(&note_ids, "0xsalt".to_string());

        let meta = payload.metadata.unwrap();
        assert_eq!(meta.proposal_type, "consume_notes");
        assert_eq!(meta.note_ids.len(), 2);
        assert_eq!(meta.note_ids[0], "0xnote1");
        assert_eq!(meta.salt, Some("0xsalt".to_string()));
    }

    #[test]
    fn with_guardian_update_metadata_sets_fields() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_guardian_update_metadata(
            "0xpubkey".to_string(),
            "http://new-guardian:50051".to_string(),
            "0xsalt".to_string(),
        );

        let meta = payload.metadata.unwrap();
        assert_eq!(meta.proposal_type, "switch_guardian");
        assert_eq!(meta.new_guardian_pubkey, Some("0xpubkey".to_string()));
        assert_eq!(
            meta.new_guardian_endpoint,
            Some("http://new-guardian:50051".to_string())
        );
        assert_eq!(meta.salt, Some("0xsalt".to_string()));
    }

    #[test]
    fn to_json_omits_empty_signatures() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        };

        let json = payload.to_json();
        assert!(json.get("signatures").is_none());
    }

    #[test]
    fn to_json_omits_none_metadata() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        };

        let json = payload.to_json();
        assert!(json.get("metadata").is_none());
    }

    #[test]
    fn metadata_serialization_omits_empty_fields() {
        let meta = ProposalMetadataPayload {
            proposal_type: "add_signer".to_string(),
            target_threshold: Some(2),
            ..Default::default()
        };

        let json = serde_json::to_value(&meta).unwrap();
        assert!(json.get("target_threshold").is_some());
        assert!(json.get("salt").is_none());
        assert!(json.get("recipient_id").is_none());
    }

    #[test]
    fn metadata_deserialization_handles_missing_fields() {
        let json = r#"{"proposal_type": "add_signer", "target_threshold": 2}"#;
        let meta: ProposalMetadataPayload = serde_json::from_str(json).unwrap();

        assert_eq!(meta.proposal_type, "add_signer");
        assert_eq!(meta.target_threshold, Some(2));
        assert!(meta.signer_commitments.is_empty());
        assert!(meta.salt.is_none());
    }

    /// The bound block rides the wire as `bound_block_num` and is omitted when
    /// unset, so payloads without it keep their shape.
    #[test]
    fn bound_block_num_round_trips_and_is_omitted_when_unset() {
        let payload = ProposalPayload::new(&summary_binding(42)).with_add_signer_metadata(
            2,
            vec!["0xabc".to_string()],
            "0xsalt".to_string(),
        );

        let json = serde_json::to_value(payload.metadata.as_ref().unwrap()).unwrap();
        assert_eq!(
            json.get("bound_block_num").and_then(|v| v.as_u64()),
            Some(42)
        );

        let parsed: ProposalMetadataPayload = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.bound_block_num, Some(42));

        let without = ProposalMetadataPayload {
            proposal_type: "add_signer".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_value(&without).unwrap();
        assert!(json.get("bound_block_num").is_none());
    }

    /// `new` records the bound block before any metadata setter runs, so a
    /// setter that replaced the metadata wholesale would drop it.
    #[test]
    fn every_metadata_setter_keeps_the_bound_block_num() {
        let bound = || ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: Some(ProposalMetadataPayload {
                bound_block_num: Some(42),
                ..Default::default()
            }),
            transaction_request: None,
            base_commitment: None,
        };
        let salt = || "0xsalt".to_string();
        let built = [
            bound().with_add_signer_metadata(2, vec![], salt()),
            bound().with_remove_signer_metadata(1, vec![], salt()),
            bound().with_threshold_metadata(1, vec![], salt()),
            bound().with_payment_metadata(
                "0xrecipient".to_string(),
                "0xfaucet".to_string(),
                1000,
                salt(),
                NoteType::Public,
                P2ideHeights::default(),
            ),
            bound().with_note_consumption_metadata(&["0xnote".to_string()], salt()),
            bound().with_note_consumption_metadata_v2(
                vec!["0xnote".to_string()],
                vec!["YmFzZTY0Tm90ZQ==".to_string()],
                salt(),
            ),
            bound().with_guardian_update_metadata(
                "0xpubkey".to_string(),
                "http://new-guardian:50051".to_string(),
                salt(),
            ),
            bound().with_procedure_threshold_metadata(ProcedureName::SendAsset, 1, salt()),
            bound().with_custom_metadata("b2agg".to_string()),
        ];
        for payload in built {
            let metadata = payload.metadata.expect("metadata");
            assert_eq!(
                metadata.bound_block_num,
                Some(42),
                "the setter dropped bound_block_num: {metadata:?}"
            );
        }
    }

    /// The shared wire sample parses into this type and serializes back
    /// unchanged, so this SDK and the TypeScript one agree on
    /// `bound_block_num`. A payload a 0.18.0 client wrote keeps parsing, and
    /// its `chain_anchor` is dropped.
    #[test]
    fn proposal_metadata_wire_fixture_round_trips() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../fixtures/miden-multisig-client/proposal-metadata-wire.json"
        ))
        .expect("fixture parses");

        let current = fixture["current"]["wire"].clone();
        let parsed: ProposalMetadataPayload =
            serde_json::from_value(current.clone()).expect("current wire parses");
        assert_eq!(serde_json::to_value(&parsed).unwrap(), current);

        let legacy = fixture["legacy"]["wire"].clone();
        let parsed: ProposalMetadataPayload =
            serde_json::from_value(legacy.clone()).expect("legacy wire parses");
        let mut without_anchor = legacy;
        without_anchor
            .as_object_mut()
            .expect("legacy wire is an object")
            .remove("chain_anchor");
        assert_eq!(serde_json::to_value(&parsed).unwrap(), without_anchor);

        let written = ProposalPayload::new(&summary_binding(
            u32::try_from(fixture["boundBlockNum"].as_u64().unwrap()).unwrap(),
        ))
        .with_custom_metadata("p2id".to_string());
        assert_eq!(
            serde_json::to_value(written.metadata.unwrap()).unwrap()["bound_block_num"],
            fixture["current"]["wire"]["bound_block_num"]
        );
    }

    // ---------- consume_notes metadata v1/v2 round-trip (issue #229) ----------

    /// v1 (legacy) consume_notes payload must round-trip without
    /// silently introducing a `consume_notes_metadata_version` field or
    /// a `consume_notes_notes` array on the wire — so the v1 wire shape
    /// remains byte-identical to the pre-feature shape (FR-003).
    #[test]
    fn consume_notes_v1_payload_omits_v2_fields_on_wire() {
        let meta = ProposalMetadataPayload {
            proposal_type: "consume_notes".to_string(),
            note_ids: vec!["0xabc".to_string()],
            salt: Some("0xsalt".to_string()),
            ..Default::default()
        };

        let json = serde_json::to_value(&meta).unwrap();
        assert!(json.get("consume_notes_metadata_version").is_none());
        assert!(json.get("consume_notes_notes").is_none());

        let parsed: ProposalMetadataPayload = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.proposal_type, "consume_notes");
        assert_eq!(parsed.note_ids, vec!["0xabc".to_string()]);
        assert!(parsed.consume_notes_metadata_version.is_none());
        assert!(parsed.consume_notes_notes.is_empty());
    }

    /// v2 consume_notes payload round-trips with the discriminator and
    /// embedded notes preserved (FR-001 / FR-002 wire support).
    #[test]
    fn consume_notes_v2_payload_round_trips() {
        let meta = ProposalMetadataPayload {
            proposal_type: "consume_notes".to_string(),
            note_ids: vec!["0xabc".to_string(), "0xdef".to_string()],
            consume_notes_metadata_version: Some(2),
            consume_notes_notes: vec![
                "YmFzZTY0Tm90ZTE=".to_string(),
                "YmFzZTY0Tm90ZTI=".to_string(),
            ],
            salt: Some("0xsalt".to_string()),
            ..Default::default()
        };

        let json = serde_json::to_string(&meta).unwrap();
        let parsed: ProposalMetadataPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.consume_notes_metadata_version, Some(2));
        assert_eq!(parsed.consume_notes_notes.len(), 2);
        assert_eq!(parsed.note_ids, meta.note_ids);
        assert_eq!(parsed.consume_notes_notes, meta.consume_notes_notes);
    }

    /// An unrecognized future metadata version deserializes successfully
    /// at the serde layer. Rejection happens at dispatch time per FR-009,
    /// not at parse time — so the parser stays forward-compatible.
    #[test]
    fn consume_notes_unknown_version_parses_at_serde_layer() {
        let json = r#"{"proposal_type":"consume_notes","note_ids":["0xabc"],"consume_notes_metadata_version":99}"#;
        let meta: ProposalMetadataPayload = serde_json::from_str(json).unwrap();
        assert_eq!(meta.consume_notes_metadata_version, Some(99));
    }

    /// `with_note_consumption_metadata_v2` is the creation-path builder
    /// that emits a v2-shape `consume_notes` proposal: discriminator
    /// `Some(2)`, embedded `notes` populated, and indexes aligned with
    /// the declared `note_ids` (binding asserted at verification time).
    #[test]
    fn with_note_consumption_metadata_v2_emits_v2_shape() {
        let payload = ProposalPayload {
            tx_summary: serde_json::json!({}),
            signatures: vec![],
            metadata: None,
            transaction_request: None,
            base_commitment: None,
        }
        .with_note_consumption_metadata_v2(
            vec!["0xabc".to_string()],
            vec!["YmFzZTY0Tm90ZQ==".to_string()],
            "0xsalt".to_string(),
        );

        let meta = payload.metadata.expect("metadata");
        assert_eq!(meta.proposal_type, "consume_notes");
        assert_eq!(meta.consume_notes_metadata_version, Some(2));
        assert_eq!(
            meta.consume_notes_notes,
            vec!["YmFzZTY0Tm90ZQ==".to_string()]
        );
        assert_eq!(meta.note_ids, vec!["0xabc".to_string()]);
    }
}
