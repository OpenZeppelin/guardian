//! Projectors that derive structured wire fields from a decoded
//! [`TransactionSummary`]. Used at push time by `build_metadata` and
//! at read time by [`decode_full`] for the detail endpoint.

use miden_protocol::account::AccountId;
use miden_protocol::asset::Asset;
use miden_protocol::note::Note;
use miden_protocol::note::NoteMetadata;
use miden_protocol::note::NoteType as MidenNoteType;
use miden_protocol::note::PartialNote;
use miden_protocol::transaction::{RawOutputNote, TransactionSummary};
use miden_standards::note::{P2idNoteStorage, P2ideNoteStorage, StandardNote};

use super::{
    AssetKind, AssetSummary, CounterpartyDirection, CounterpartySummary, DecodeWarning,
    DecodedNote, NoteCounts, NoteTag, NoteVisibility, StorageChange, VaultChange,
};

pub fn project_note_counts(summary: &TransactionSummary) -> NoteCounts {
    NoteCounts {
        input: summary.input_notes().num_notes() as u32,
        output: summary.output_notes().num_notes() as u32,
    }
}

/// Walk every output note and collect `(assets, counterparty)` for the
/// listing summary. Every asset on every output note is included so
/// multi-asset transactions are represented faithfully. Counterparty is
/// left `None` for single-key pushes; the multisig path overrides it
/// from `proposal.recipient_id` upstream in `build_metadata`.
pub fn project_assets_and_counterparty_from_output_notes(
    summary: &TransactionSummary,
) -> (Vec<AssetSummary>, Option<CounterpartySummary>) {
    let outputs = summary.output_notes();
    let assets: Vec<AssetSummary> = outputs
        .iter()
        .flat_map(|note| {
            note.assets()
                .iter()
                .map(|asset| asset_summary_from_note_asset(asset, false))
                .collect::<Vec<_>>()
        })
        .collect();
    (assets, None)
}

/// Walk every input note and collect `(assets, counterparty)` for
/// consumption-style transactions. Every asset on every input note is
/// included. The first input note's original sender becomes the
/// counterparty with direction `in`.
pub fn project_assets_and_counterparty_from_input_notes(
    summary: &TransactionSummary,
) -> (Vec<AssetSummary>, Option<CounterpartySummary>) {
    let inputs = summary.input_notes();
    let assets: Vec<AssetSummary> = inputs
        .iter()
        .flat_map(|input_note| {
            input_note
                .note()
                .assets()
                .iter()
                .map(|asset| asset_summary_from_note_asset(asset, true))
                .collect::<Vec<_>>()
        })
        .collect();
    let counterparty = inputs.iter().next().map(|input_note| CounterpartySummary {
        account_id: account_id_hex(input_note.note().metadata().sender()),
        direction: CounterpartyDirection::In,
    });
    (assets, counterparty)
}

/// Return shape for [`decode_full`]: the five per-section vectors
/// projected from a persisted `TransactionSummary` in fixed order:
/// `(input_notes, output_notes, vault_changes, storage_changes, warnings)`.
pub type DecodedFullSections = (
    Vec<DecodedNote>,
    Vec<DecodedNote>,
    Vec<VaultChange>,
    Vec<StorageChange>,
    Vec<DecodeWarning>,
);

/// Decode the full detail-view projection from a persisted
/// `TransactionSummary`. Storage changes carry only `after`; `before`
/// would require reading storage at `prev_commitment`. MAST scripts
/// are not exposed.
pub fn decode_full(summary: &TransactionSummary) -> DecodedFullSections {
    let warnings: Vec<DecodeWarning> = Vec::new();

    let input_notes: Vec<DecodedNote> = summary
        .input_notes()
        .iter()
        .map(|input_note| decoded_note_from_full_note(input_note.note()))
        .collect();

    let output_notes: Vec<DecodedNote> = summary
        .output_notes()
        .iter()
        .map(decoded_note_from_raw_output)
        .collect();

    let account_delta = summary.account_delta();
    let vault_changes = project_vault_changes(account_delta);
    let storage_changes = project_storage_changes(account_delta);

    (
        input_notes,
        output_notes,
        vault_changes,
        storage_changes,
        warnings,
    )
}

fn decoded_note_from_raw_output(raw: &RawOutputNote) -> DecodedNote {
    match raw {
        RawOutputNote::Full(note) => decoded_note_from_full_note(note),
        RawOutputNote::Partial(partial) => decoded_note_from_partial_note(partial),
    }
}

fn decoded_note_from_full_note(note: &Note) -> DecodedNote {
    let (sender, recipient) = project_parties_from_note(note);
    DecodedNote {
        note_id: note.id().to_hex(),
        tag: classify_note_tag(note),
        note_type: note_visibility(note.metadata()),
        assets: note.assets().iter().map(decoded_asset_from).collect(),
        sender,
        recipient,
    }
}

fn decoded_note_from_partial_note(partial: &PartialNote) -> DecodedNote {
    DecodedNote {
        note_id: partial.id().to_hex(),
        tag: NoteTag::Custom,
        note_type: note_visibility(partial.metadata()),
        assets: partial.assets().iter().map(decoded_asset_from).collect(),
        sender: Some(account_id_hex(partial.metadata().sender())),
        recipient: None,
    }
}

fn note_visibility(metadata: &NoteMetadata) -> NoteVisibility {
    match metadata.note_type() {
        MidenNoteType::Public => NoteVisibility::Public,
        MidenNoteType::Private => NoteVisibility::Private,
    }
}

fn classify_note_tag(note: &Note) -> NoteTag {
    match StandardNote::from_script(note.script()) {
        Some(StandardNote::P2ID) => NoteTag::P2id,
        Some(StandardNote::P2IDE) => NoteTag::P2ide,
        Some(StandardNote::SWAP) => NoteTag::Pswap,
        Some(StandardNote::PSWAP) => NoteTag::Pswap,
        Some(StandardNote::MINT) => NoteTag::Mint,
        Some(StandardNote::BURN) => NoteTag::Burn,
        Some(StandardNote::CONSTANT_FEE_POLICY_CONFIG)
        | Some(StandardNote::FAUCET_POLICY_CONFIG)
        | Some(StandardNote::FAUCET_METADATA_CONFIG)
        | Some(StandardNote::MIN_BURN_AMOUNT_CONFIG)
        | Some(StandardNote::ALLOWLIST_CONFIG)
        | Some(StandardNote::BLOCKLIST_CONFIG)
        | Some(StandardNote::PAUSE_CONFIG)
        | Some(StandardNote::OWNER_CONFIG)
        | Some(StandardNote::AUTHORITY_CONFIG)
        | Some(StandardNote::ENCRYPTED_ASSETS_ISSUER_KEY_CONFIG)
        | Some(StandardNote::SUPPLY_RESTRICTION_CONFIG)
        | Some(StandardNote::RBAC_CONFIG)
        | Some(StandardNote::NETWORK_ACCOUNT_CONFIG)
        | Some(StandardNote::UPGRADE)
        | Some(StandardNote::FEE_SPONSORSHIP)
        | Some(StandardNote::ESCROW)
        | Some(StandardNote::MINT_ON_PAYMENT)
        | Some(StandardNote::TX_FEE) => NoteTag::Custom,
        None => NoteTag::Custom,
    }
}

fn project_parties_from_note(note: &Note) -> (Option<String>, Option<String>) {
    let sender = Some(account_id_hex(note.metadata().sender()));
    let recipient = recipient_account_from_note(note);
    (sender, recipient)
}

fn recipient_account_from_note(note: &Note) -> Option<String> {
    match StandardNote::from_script(note.script())? {
        StandardNote::P2ID => P2idNoteStorage::try_from(note.storage().items())
            .ok()
            .map(|storage| account_id_hex(storage.target())),
        StandardNote::P2IDE => P2ideNoteStorage::try_from(note.storage().items())
            .ok()
            .map(|storage| account_id_hex(storage.target())),
        _ => None,
    }
}

fn asset_summary_from_note_asset(asset: &Asset, consumed: bool) -> AssetSummary {
    match asset.as_fungible() {
        Some(a) => {
            let magnitude = a.amount();
            let signed = if consumed {
                format!("+{magnitude}")
            } else {
                format!("-{magnitude}")
            };
            AssetSummary {
                asset_id: a.faucet_id().to_hex(),
                kind: AssetKind::Fungible,
                amount: Some(signed),
            }
        }
        None => AssetSummary {
            asset_id: asset.faucet_id().to_hex(),
            kind: AssetKind::NonFungible,
            amount: None,
        },
    }
}

fn account_id_hex(account_id: AccountId) -> String {
    account_id.to_hex()
}

fn decoded_asset_from(asset: &Asset) -> super::DecodedAsset {
    match asset.as_fungible() {
        Some(a) => super::DecodedAsset {
            asset_id: a.faucet_id().to_hex(),
            kind: AssetKind::Fungible,
            amount: Some(a.amount().to_string()),
        },
        None => super::DecodedAsset {
            asset_id: asset.faucet_id().to_hex(),
            kind: AssetKind::NonFungible,
            amount: None,
        },
    }
}

fn project_vault_changes(delta: &miden_protocol::account::delta::AccountDelta) -> Vec<VaultChange> {
    use std::collections::BTreeMap;

    let vault = delta.vault();
    let mut out: Vec<VaultChange> = Vec::new();

    let mut fungible_net: BTreeMap<String, i128> = BTreeMap::new();
    for asset in vault.added_assets() {
        if let Some(a) = asset.as_fungible() {
            *fungible_net.entry(a.faucet_id().to_hex()).or_insert(0) += a.amount().as_u64() as i128;
        }
    }
    for asset in vault.removed_assets() {
        if let Some(a) = asset.as_fungible() {
            *fungible_net.entry(a.faucet_id().to_hex()).or_insert(0) -= a.amount().as_u64() as i128;
        }
    }
    for (asset_id, net) in fungible_net {
        if net == 0 {
            continue;
        }
        let change = if net > 0 {
            format!("+{net}")
        } else {
            format!("{net}")
        };
        out.push(VaultChange::Fungible { asset_id, change });
    }

    let mut nf_added: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut nf_removed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for asset in vault.added_assets() {
        if asset.is_non_fungible() {
            let faucet = asset.faucet_id().to_hex();
            let id = canonical_non_fungible_asset_id_hex(&asset);
            nf_added.entry(faucet).or_default().push(id);
        }
    }
    for asset in vault.removed_assets() {
        if asset.is_non_fungible() {
            let faucet = asset.faucet_id().to_hex();
            let id = canonical_non_fungible_asset_id_hex(&asset);
            nf_removed.entry(faucet).or_default().push(id);
        }
    }
    let mut nf_faucets: std::collections::BTreeSet<String> = Default::default();
    nf_faucets.extend(nf_added.keys().cloned());
    nf_faucets.extend(nf_removed.keys().cloned());
    for faucet in nf_faucets {
        out.push(VaultChange::NonFungible {
            asset_id: faucet.clone(),
            added: nf_added.remove(&faucet).unwrap_or_default(),
            removed: nf_removed.remove(&faucet).unwrap_or_default(),
        });
    }

    out
}

fn canonical_non_fungible_asset_id_hex(asset: &Asset) -> String {
    format!("0x{}", hex::encode(asset.to_id_word().as_bytes()))
}

fn project_storage_changes(
    delta: &miden_protocol::account::delta::AccountDelta,
) -> Vec<StorageChange> {
    let storage = delta.storage();
    let mut out: Vec<StorageChange> = storage
        .values()
        .map(|(slot_name, value_patch)| StorageChange {
            slot_name: slot_name.as_str().to_string(),
            key: None,
            before: None,
            after: value_patch
                .value()
                .map(|word| format!("0x{}", hex::encode(word.as_bytes()))),
        })
        .collect();
    for (slot_name, map_patch) in storage.maps() {
        let Some(entries) = map_patch.entries() else {
            out.push(StorageChange {
                slot_name: slot_name.as_str().to_string(),
                key: None,
                before: None,
                after: None,
            });
            continue;
        };
        for (map_key, word) in entries.as_map() {
            out.push(StorageChange {
                slot_name: slot_name.as_str().to_string(),
                key: Some(format!("0x{}", hex::encode(map_key.as_bytes()))),
                before: None,
                after: (!word.is_empty()).then(|| format!("0x{}", hex::encode(word.as_bytes()))),
            });
        }
    }
    out
}

#[cfg(all(test, not(any(feature = "integration", feature = "e2e"))))]
mod tests {
    use super::*;
    use miden_protocol::account::AccountCodePatch;
    use miden_protocol::account::AccountId;
    use miden_protocol::account::delta::{
        AccountDelta, AccountVaultDelta, AssetDelta, AssetDeltaOperation,
    };
    use miden_protocol::asset::{FungibleAsset, NonFungibleAsset};
    use miden_protocol::crypto::rand::EidosRandomCoin;
    use miden_protocol::note::NoteType;
    use miden_protocol::transaction::InputNote;
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionSummary, TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word, ZERO};
    use miden_standards::note::P2idNote;

    const CONSUMER: &str = "0x2e2e2e2e2e2e2e012e2e2e2e2e2e2e";
    const NOTE_SENDER: &str = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
    const FAUCET: &str = "0x3f3f3f3e3f3f3f013f3f3f3f3f3f3f";

    fn summary_with_consumed_p2id_note() -> TransactionSummary {
        let sender = AccountId::from_hex(NOTE_SENDER).expect("sender");
        let consumer = AccountId::from_hex(CONSUMER).expect("consumer");
        let faucet = AccountId::from_hex(FAUCET).expect("faucet");
        let asset: miden_protocol::asset::Asset = FungibleAsset::new(faucet, 100_000_000)
            .expect("fungible asset")
            .into();
        let mut rng = EidosRandomCoin::new(Word::from([1u32, 2, 3, 4]));
        let note = miden_protocol::note::Note::from(
            P2idNote::builder()
                .sender(sender)
                .target(consumer)
                .assets(vec![asset])
                .note_type(NoteType::Public)
                .generate_serial_number(&mut rng)
                .build()
                .expect("p2id note"),
        );
        let input = InputNote::unauthenticated(note);
        let delta = AccountDelta::new(
            consumer,
            miden_protocol::account::AccountStoragePatch::default(),
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::ZERO,
        )
        .expect("account delta");
        TransactionSummary::new(
            delta,
            InputNotes::new(vec![input]).expect("input notes"),
            RawOutputNotes::new(Vec::new()).expect("output notes"),
            miden_protocol::transaction::TransactionCodePatch::default(),
            miden_protocol::block::BlockNumber::from(0),
            Word::from([ZERO; 4]),
            0,
            TransactionSummaryUserParams::new([ZERO; 6]),
            miden_protocol::transaction::TransactionLogs::default(),
        )
    }

    #[test]
    fn project_input_notes_surfaces_consumed_assets_and_sender_counterparty() {
        let summary = summary_with_consumed_p2id_note();
        let (assets, counterparty) = project_assets_and_counterparty_from_input_notes(&summary);
        assert_eq!(assets.len(), 1);
        let asset = &assets[0];
        assert_eq!(asset.kind, AssetKind::Fungible);
        assert_eq!(asset.asset_id, FAUCET);
        assert_eq!(asset.amount.as_deref(), Some("+100000000"));
        let cp = counterparty.expect("counterparty");
        assert_eq!(cp.account_id, NOTE_SENDER);
        assert_eq!(cp.direction, CounterpartyDirection::In);
    }

    #[test]
    fn decode_full_classifies_p2id_input_note_tag_and_parties() {
        let summary = summary_with_consumed_p2id_note();
        let (inputs, outputs, _, storage, warnings) = decode_full(&summary);
        assert!(warnings.is_empty());
        assert_eq!(inputs.len(), 1);
        assert!(outputs.is_empty());
        assert!(storage.is_empty());
        assert_eq!(inputs[0].tag, NoteTag::P2id);
        assert_eq!(inputs[0].sender.as_deref(), Some(NOTE_SENDER));
        assert_eq!(inputs[0].recipient.as_deref(), Some(CONSUMER));
        assert_eq!(inputs[0].assets[0].amount.as_deref(), Some("100000000"));
    }

    #[test]
    fn storage_change_json_omits_before_when_unpopulated() {
        let change = StorageChange {
            slot_name: "miden::standards::auth::multisig::threshold_config".to_string(),
            key: None,
            before: None,
            after: Some("0x0200".to_string()),
        };
        let json = serde_json::to_value(&change).expect("serializable");
        assert!(json.get("before").is_none());
        assert!(json.get("key").is_none());
        assert_eq!(json.get("after").and_then(|v| v.as_str()), Some("0x0200"));
    }

    #[test]
    fn project_storage_changes_emits_one_entry_per_map_key() {
        use miden_protocol::account::{
            AccountStoragePatch, StorageMapKey, StorageMapPatch, StorageSlotName, StorageSlotPatch,
        };

        let proc_root =
            Word::parse("0x6d30df4312a2c44ec842db1bee227cc045396ca91e2c47d756dcb607f2bf5f89")
                .expect("proc root");
        let threshold_word = Word::from([Felt::new_unchecked(1), ZERO, ZERO, ZERO]);

        let map_patch =
            StorageMapPatch::from_iters([], [(StorageMapKey::new(proc_root), threshold_word)]);

        let slot_name =
            StorageSlotName::new("miden::standards::auth::multisig::procedure_thresholds").unwrap();
        let storage =
            AccountStoragePatch::from_raw([(slot_name, StorageSlotPatch::Map(map_patch))].into())
                .expect("storage patch");
        let delta = AccountDelta::new(
            AccountId::from_hex(CONSUMER).expect("acct"),
            storage,
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::new_unchecked(1),
        )
        .expect("delta");

        let changes = project_storage_changes(&delta);
        assert_eq!(changes.len(), 1);
        let c = &changes[0];
        assert_eq!(
            c.slot_name,
            "miden::standards::auth::multisig::procedure_thresholds"
        );
        assert_eq!(
            c.key.as_deref(),
            Some("0x6d30df4312a2c44ec842db1bee227cc045396ca91e2c47d756dcb607f2bf5f89")
        );
        assert!(c.after.is_some());
    }

    #[test]
    fn project_storage_changes_represents_cleared_map_entry_as_removal() {
        use miden_protocol::account::{
            AccountStoragePatch, StorageMapKey, StorageMapPatch, StorageSlotName, StorageSlotPatch,
        };

        let proc_root =
            Word::parse("0x6d30df4312a2c44ec842db1bee227cc045396ca91e2c47d756dcb607f2bf5f89")
                .expect("proc root");
        let no_updates: [(StorageMapKey, Word); 0] = [];

        let map_patch = StorageMapPatch::from_iters([StorageMapKey::new(proc_root)], no_updates);

        let slot_name =
            StorageSlotName::new("miden::standards::auth::multisig::procedure_thresholds").unwrap();
        let storage =
            AccountStoragePatch::from_raw([(slot_name, StorageSlotPatch::Map(map_patch))].into())
                .expect("storage patch");
        let delta = AccountDelta::new(
            AccountId::from_hex(CONSUMER).expect("acct"),
            storage,
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::new_unchecked(1),
        )
        .expect("delta");

        let changes = project_storage_changes(&delta);
        assert_eq!(changes.len(), 1);
        let c = &changes[0];
        assert_eq!(
            c.key.as_deref(),
            Some("0x6d30df4312a2c44ec842db1bee227cc045396ca91e2c47d756dcb607f2bf5f89")
        );
        assert!(c.after.is_none());
    }

    #[test]
    fn project_vault_changes_uses_canonical_non_fungible_asset_id() {
        let account_id = AccountId::from_hex(CONSUMER).expect("acct");
        let asset = NonFungibleAsset::mock(b"guardian-dashboard-canonical-id");
        assert!(
            asset.is_non_fungible(),
            "mock should create a non-fungible asset"
        );
        let faucet_id = asset.faucet_id().to_hex();
        let vault = AccountVaultDelta::new([AssetDelta::new(AssetDeltaOperation::Add, asset)])
            .expect("asset delta");
        let delta = AccountDelta::new(
            account_id,
            miden_protocol::account::AccountStoragePatch::default(),
            vault,
            AccountCodePatch::default(),
            Felt::ONE,
        )
        .expect("account delta");

        let changes = project_vault_changes(&delta);

        assert_eq!(
            changes,
            vec![VaultChange::NonFungible {
                asset_id: faucet_id,
                added: vec![
                    "0x83051948af32d4608b43b92c16ad0c0301ef000000dd000011ca0000000000bc"
                        .to_string(),
                ],
                removed: Vec::new(),
            }]
        );
    }
}
