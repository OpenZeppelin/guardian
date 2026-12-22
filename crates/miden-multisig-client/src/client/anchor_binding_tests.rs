//! Cross-height binding regression tests (issues #409 and #462), driven
//! against the in-process mock GUARDIAN gRPC server and a mock chain.
//!
//! Since protocol 0.17 a multisig summary binds the block its auth args name
//! (the bound block), not the block the transaction executes against. The
//! request declares that block, so every party reproduces the summary at its
//! own chain tip. Anchored re-execution, which the 0.16 line needed, loaded
//! foreign accounts (the fee faucet on every fee-paying transaction) at the
//! bound block, and a node serves that state only ~50 blocks back (#462).

use std::sync::Arc;

use guardian_client::GetDeltaProposalsResponse;
use guardian_client::testing::mocks::{MockGuardianService, start_mock_server};
use miden_protocol::Word;
use miden_protocol::note::NoteType;
use miden_protocol::transaction::RawOutputNote;

use super::test_support::{
    chain_with_notes, multisig_account, offline_client_parts_with_keystore,
    offline_client_parts_with_rpc, offline_client_with_node_parts, p2id_note_for,
    pending_proto_delta, registered_state, signer_specs,
};
use crate::account::MultisigAccount;
use crate::execution::build_final_transaction_request;
use crate::keystore::{GuardianKeyStore, KeyManager};
use crate::payload::ProposalPayload;
use crate::proposal::{SerializedNote, TransactionType};
use crate::transaction::{
    deserialize_transaction_request, execute_for_summary_at_tip, word_to_hex,
};

/// Issue #409: a cosigner on a fresh store, syncing at a later block than
/// the proposer, lists a pending proposal through the strict (signing-path)
/// listing. Binding verification reproduces the signed summary at the
/// cosigner's own tip because the rebuilt request binds, and declares, the
/// block the proposer bound; a request bound to the cosigner's own sync
/// height provably does not reproduce it.
#[tokio::test]
async fn cosigner_at_a_later_sync_height_verifies_a_pending_proposal_at_its_tip() {
    // The proposer, whose key is the account's one cosigner.
    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let guardian_commitment = Word::from([9u32, 9, 9, 9]);
    let account = multisig_account(signer_commitment, guardian_commitment, 47);

    // A private P2ID note for the account, committed on the mock chain. The
    // proposal embeds its bytes, so every verifier rebuilds the request from
    // the proposal alone (consume-notes v2).
    let note = p2id_note_for(&account, 7, NoteType::Private);
    let api = chain_with_notes(vec![RawOutputNote::Full(note.clone())]);

    let dir1 = tempfile::tempdir().unwrap();
    let (mut proposer, _store1) =
        offline_client_parts_with_keystore(dir1.path(), api.clone(), None, keystore.clone()).await;
    proposer.set_node_rpc_client(api.clone());
    proposer
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    proposer.account = Some(MultisigAccount::new(account.clone()));
    proposer.miden_client.sync_state().await.unwrap();

    // Proposal creation authenticates the notes before deriving the summary
    // (see `ProposalBuilder::draft_consume_notes`); mirror it here.
    let node_rpc = proposer.node_rpc_client();
    crate::transaction::ensure_notes_authenticated(
        &mut proposer.miden_client,
        &node_rpc,
        std::slice::from_ref(&note),
    )
    .await
    .unwrap();

    let salt = Word::from([5u32, 6, 7, 8]);
    let tx_type =
        TransactionType::consume_notes_v2(vec![note.id()], vec![SerializedNote::from_note(&note)]);
    let auth_args = proposer.multisig_auth_args(salt, None, None).await.unwrap();
    let tx_request = build_final_transaction_request(
        &proposer.miden_client,
        &tx_type,
        &MultisigAccount::new(account.clone()),
        &auth_args,
        Vec::new(),
        None,
        Some(&[]),
        None,
    )
    .await
    .unwrap();
    let tx_summary =
        execute_for_summary_at_tip(&mut proposer.miden_client, account.id(), tx_request)
            .await
            .unwrap();
    let proposal_id = word_to_hex(&tx_summary.to_commitment());
    let bound_height = tx_summary.block_number();

    let delta_payload = ProposalPayload::new(&tx_summary)
        .with_note_consumption_metadata_v2(
            vec![note.id().to_hex()],
            vec![SerializedNote::from_note(&note).into_inner()],
            word_to_hex(&salt),
        )
        .with_required_signatures(1)
        .to_json()
        .to_string();

    // Mock GUARDIAN serving the registered state and the pending proposal.
    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        proposals: vec![pending_proto_delta(
            &account,
            1,
            delta_payload,
            &word_to_hex(&signer_commitment),
        )],
    });

    // The chain moves on before the second signer shows up.
    api.advance_blocks(5);

    // The second signer: fresh store, has never seen this account, syncs at
    // the new tip, strictly past the block the proposal binds.
    let dir2 = tempfile::tempdir().unwrap();
    let (mut cosigner, _store2) = offline_client_with_node_parts(dir2.path(), api.clone()).await;
    cosigner
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    cosigner
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    cosigner.account = Some(MultisigAccount::new(account.clone()));
    cosigner.miden_client.sync_state().await.unwrap();
    let cosigner_height = cosigner.miden_client.get_sync_height().await.unwrap();
    assert!(
        cosigner_height > bound_height,
        "the cosigner must sync past the bound block ({bound_height}) to exercise the bug; \
         synced at {cosigner_height}"
    );

    // The strict listing verifies every proposal's binding — the very call
    // that failed for the second signer in #409.
    let proposals = cosigner
        .list_proposals()
        .await
        .expect("the tip re-execution reproduces the signed summary at any later sync height");
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    assert!(
        proposals[0].id.eq_ignore_ascii_case(&proposal_id),
        "listed {} but the proposer signed {proposal_id}",
        proposals[0].id
    );
    assert!(
        proposals[0].is_verified(),
        "the listing must have reproduced the signed summary at the tip: {:?}",
        proposals[0].verification
    );

    // Control: the same transaction bound to the cosigner's own sync height
    // yields a different commitment, so the listing reproduced the summary
    // because it rebuilt at the bound block, not because every block agrees.
    let auth_args = cosigner.multisig_auth_args(salt, None, None).await.unwrap();
    let tip_request = build_final_transaction_request(
        &cosigner.miden_client,
        &tx_type,
        &MultisigAccount::new(account.clone()),
        &auth_args,
        Vec::new(),
        None,
        Some(&[]),
        None,
    )
    .await
    .unwrap();
    let tip_summary =
        execute_for_summary_at_tip(&mut cosigner.miden_client, account.id(), tip_request)
            .await
            .unwrap();
    assert!(tip_summary.block_number() > bound_height);
    assert_ne!(
        word_to_hex(&tip_summary.to_commitment()),
        proposal_id,
        "a request bound to a later block must not reproduce the proposer's summary"
    );
}

/// The live shape of issue #409 on an anchored client: the proposer's store
/// held the public notes with their inclusion proofs (synced), so its signed
/// summary commits to *authenticated* consumption; a cosigner on a fresh
/// store holds nothing and, left to miden-client alone, would rebuild an
/// *unauthenticated* consumption whose summary differs. The rebuild now
/// authenticates the notes first, so the strict listing reproduces the
/// signed commitment and leaves the cosigner's store authenticated too.
#[tokio::test]
async fn fresh_cosigner_verifies_a_consume_proposal_whose_proposer_held_the_notes_with_proofs() {
    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let guardian_commitment = Word::from([9u32, 9, 9, 9]);
    let account = multisig_account(signer_commitment, guardian_commitment, 48);

    // Two PUBLIC notes committed on the mock chain.
    let notes = vec![
        p2id_note_for(&account, 11, NoteType::Public),
        p2id_note_for(&account, 12, NoteType::Public),
    ];
    let api = chain_with_notes(notes.iter().cloned().map(RawOutputNote::Full).collect());

    let dir1 = tempfile::tempdir().unwrap();
    let (mut proposer, _store1) =
        offline_client_parts_with_keystore(dir1.path(), api.clone(), None, keystore.clone()).await;
    proposer.set_node_rpc_client(api.clone());
    proposer
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    proposer.account = Some(MultisigAccount::new(account.clone()));
    proposer.miden_client.sync_state().await.unwrap();
    // The proposer holds the notes the way a synced wallet does: fetched from
    // the node with their inclusion proofs, i.e. authenticated.
    proposer
        .miden_client
        .import_notes(
            &notes
                .iter()
                .map(|n| miden_client::note::NoteFile::NoteId(n.id()))
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();
    for note in &notes {
        let record = proposer
            .miden_client
            .get_input_note(note.id())
            .await
            .unwrap()
            .expect("the proposer tracks the public note");
        assert!(
            record.is_authenticated(),
            "the proposer's note must carry its inclusion proof"
        );
    }

    let salt = Word::from([5u32, 6, 7, 8]);
    let tx_type = TransactionType::consume_notes_v2(
        notes.iter().map(miden_protocol::note::Note::id).collect(),
        notes.iter().map(SerializedNote::from_note).collect(),
    );
    let auth_args = proposer.multisig_auth_args(salt, None, None).await.unwrap();
    let tx_request = build_final_transaction_request(
        &proposer.miden_client,
        &tx_type,
        &MultisigAccount::new(account.clone()),
        &auth_args,
        Vec::new(),
        None,
        Some(&[]),
        None,
    )
    .await
    .unwrap();
    let tx_summary =
        execute_for_summary_at_tip(&mut proposer.miden_client, account.id(), tx_request)
            .await
            .unwrap();
    let proposal_id = word_to_hex(&tx_summary.to_commitment());

    let delta_payload = ProposalPayload::new(&tx_summary)
        .with_note_consumption_metadata_v2(
            notes.iter().map(|n| n.id().to_hex()).collect(),
            notes
                .iter()
                .map(|n| SerializedNote::from_note(n).into_inner())
                .collect(),
            word_to_hex(&salt),
        )
        .with_required_signatures(1)
        .to_json()
        .to_string();

    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        proposals: vec![pending_proto_delta(
            &account,
            1,
            delta_payload,
            &word_to_hex(&signer_commitment),
        )],
    });

    api.advance_blocks(3);

    // The cosigner: fresh store, never synced these notes (they predate its
    // tracking of the account), so it holds no record at all.
    let dir2 = tempfile::tempdir().unwrap();
    let (mut cosigner, _store2) = offline_client_with_node_parts(dir2.path(), api.clone()).await;
    cosigner
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    cosigner
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    cosigner.account = Some(MultisigAccount::new(account.clone()));
    cosigner.miden_client.sync_state().await.unwrap();
    for note in &notes {
        let record = cosigner
            .miden_client
            .get_input_note(note.id())
            .await
            .unwrap();
        assert!(
            record.is_none_or(|r| !r.is_authenticated()),
            "precondition: the cosigner must not already hold the note authenticated"
        );
    }

    let proposals = cosigner
        .list_proposals()
        .await
        .expect("the rebuild authenticates the notes first, so the summary reproduces");
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    assert!(proposals[0].id.eq_ignore_ascii_case(&proposal_id));
    assert!(
        proposals[0].is_verified(),
        "the listing must have reproduced the signed summary with authenticated notes: {:?}",
        proposals[0].verification
    );

    for note in &notes {
        let record = cosigner
            .miden_client
            .get_input_note(note.id())
            .await
            .unwrap()
            .expect("verification imported the note");
        assert!(
            record.is_authenticated(),
            "verification must leave the note authenticated, ready for execution"
        );
    }
}

/// `ensure_notes_authenticated` imports a note the store has never seen with
/// the node's inclusion proof, is a no-op (no node round trip) once the note
/// is authenticated, and refuses a note the chain does not know, naming it.
#[tokio::test]
async fn ensure_notes_authenticated_imports_committed_notes_and_refuses_uncommitted_ones() {
    let keystore = Arc::new(GuardianKeyStore::generate());
    let account = multisig_account(keystore.commitment(), Word::from([9u32, 9, 9, 9]), 49);
    let committed = p2id_note_for(&account, 21, NoteType::Private);
    let uncommitted = p2id_note_for(&account, 22, NoteType::Private);
    let api = chain_with_notes(vec![RawOutputNote::Full(committed.clone())]);

    let dir = tempfile::tempdir().unwrap();
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir.path(), api.clone(), None, keystore).await;
    client.set_node_rpc_client(api.clone());
    client.add_or_update_account(&account, true).await.unwrap();
    client.miden_client.sync_state().await.unwrap();
    assert!(
        client
            .miden_client
            .get_input_note(committed.id())
            .await
            .unwrap()
            .is_none(),
        "precondition: a private note is not discovered by syncing"
    );

    let node_rpc = client.node_rpc_client();
    crate::transaction::ensure_notes_authenticated(
        &mut client.miden_client,
        &node_rpc,
        std::slice::from_ref(&committed),
    )
    .await
    .expect("a committed note is authenticated from the node's proof");
    let record = client
        .miden_client
        .get_input_note(committed.id())
        .await
        .unwrap()
        .expect("the note was imported");
    assert!(
        record.is_authenticated(),
        "imported with its inclusion proof"
    );

    // Idempotent: nothing left to do, no node round trip.
    let calls_before = api.get_notes_by_id_call_count();
    crate::transaction::ensure_notes_authenticated(
        &mut client.miden_client,
        &node_rpc,
        std::slice::from_ref(&committed),
    )
    .await
    .unwrap();
    assert_eq!(api.get_notes_by_id_call_count(), calls_before);

    let err = crate::transaction::ensure_notes_authenticated(
        &mut client.miden_client,
        &node_rpc,
        std::slice::from_ref(&uncommitted),
    )
    .await
    .expect_err("a note the chain does not know cannot be authenticated");
    match err {
        crate::error::MultisigError::ConsumeNoteNotAuthenticated { note_id, reason } => {
            assert_eq!(note_id, uncommitted.id());
            assert!(reason.contains("not committed"), "reason: {reason}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

/// Issue #462: one proposal whose summary binding cannot be verified must
/// not hide the others. The strict listing returns it with
/// `verification_error` set and the healthy proposal untouched; signing the
/// unverifiable one still fails, because signing re-verifies. A signer
/// update is used so the case does not depend on any input-note handling.
#[tokio::test]
async fn listing_reports_an_unverifiable_proposal_instead_of_failing_the_whole_listing() {
    use crate::transaction::build_update_signers_transaction_request;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let guardian_commitment = Word::from([9u32, 9, 9, 9]);
    let account = multisig_account(signer_commitment, guardian_commitment, 50);
    let api = chain_with_notes(Vec::new());

    let dir = tempfile::tempdir().unwrap();
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir.path(), api.clone(), None, keystore.clone()).await;
    client.set_node_rpc_client(api.clone());
    client.add_or_update_account(&account, true).await.unwrap();
    client.account = Some(MultisigAccount::new(account.clone()));
    client.miden_client.sync_state().await.unwrap();

    // An add-cosigner proposal: the same signer set plus one, threshold kept.
    let new_cosigner = Word::from([7u32, 7, 7, 7]);
    let signers = vec![signer_commitment, new_cosigner];
    let signers_hex: Vec<String> = signers.iter().map(word_to_hex).collect();
    let salt = Word::from([5u32, 6, 7, 8]);
    let auth_args = client.multisig_auth_args(salt, None, None).await.unwrap();
    let (tx_request, _) = build_update_signers_transaction_request(
        1,
        &signer_specs(&signers, client.key_manager.scheme()),
        &auth_args,
        std::iter::empty(),
        None,
    )
    .unwrap();
    let tx_summary = execute_for_summary_at_tip(&mut client.miden_client, account.id(), tx_request)
        .await
        .unwrap();
    let good_id = word_to_hex(&tx_summary.to_commitment());
    let payload = |salt_hex: String| {
        ProposalPayload::new(&tx_summary)
            .with_add_signer_metadata(1, signers_hex.clone(), salt_hex)
            .with_required_signatures(1)
            .to_json()
            .to_string()
    };
    // The healthy proposal and a copy whose served salt is wrong. Since 0.17
    // the summary binds the salt itself, so the mismatch is caught by name
    // before any rebuild. Same summary bytes, so the same id — GUARDIAN never
    // serves that, so give it a distinct nonce to keep the two apart in the
    // listing.
    let good = pending_proto_delta(
        &account,
        1,
        payload(word_to_hex(&salt)),
        &word_to_hex(&signer_commitment),
    );
    let bad = pending_proto_delta(
        &account,
        2,
        payload(word_to_hex(&Word::from([1u32, 1, 1, 1]))),
        &word_to_hex(&signer_commitment),
    );

    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        proposals: vec![bad, good],
    });
    client
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();

    let proposals = client
        .list_proposals()
        .await
        .expect("an unverifiable proposal is reported, not fatal");
    assert_eq!(proposals.len(), 2, "proposals: {proposals:?}");
    let (unverifiable, verified): (Vec<_>, Vec<_>) =
        proposals.iter().partition(|p| !p.is_verified());
    assert_eq!(verified.len(), 1, "proposals: {proposals:?}");
    assert!(verified[0].id.eq_ignore_ascii_case(&good_id));
    assert_eq!(unverifiable.len(), 1);
    assert_eq!(unverifiable[0].nonce, 2);
    match &unverifiable[0].verification {
        crate::proposal::ProposalVerification::Failed { retryable, message } => {
            assert!(
                !retryable,
                "a tampered proposal is not worth retrying: {message}"
            );
            assert!(
                message.contains("metadata salt does not match the salt bound into its tx_summary"),
                "message: {message}"
            );
        }
        other => panic!("expected a failed verification, got {other:?}"),
    }
    assert!(!unverifiable[0].is_actionable());
}

/// Issue #462 review: the proposal `sign_proposal` returns is parsed from
/// GUARDIAN's fresh response, so it must be re-verified there, or it comes
/// back `Unchecked` and is never actionable even after the final signature.
#[tokio::test]
async fn sign_proposal_returns_a_verified_actionable_proposal_after_the_final_signature() {
    use crate::transaction::build_update_signers_transaction_request;
    use guardian_client::{GetDeltaProposalResponse, SignDeltaProposalResponse};

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let signer_hex = word_to_hex(&signer_commitment);
    let account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), 51);
    let api = chain_with_notes(Vec::new());

    let dir = tempfile::tempdir().unwrap();
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir.path(), api.clone(), None, keystore.clone()).await;
    client.set_node_rpc_client(api.clone());
    client.add_or_update_account(&account, true).await.unwrap();
    client.account = Some(MultisigAccount::new(account.clone()));
    client.miden_client.sync_state().await.unwrap();

    // A 1-of-1 add-cosigner proposal, served unsigned; the signer's own
    // signature is the final one.
    let new_cosigner = Word::from([7u32, 7, 7, 7]);
    let signers = vec![signer_commitment, new_cosigner];
    let signers_hex: Vec<String> = signers.iter().map(word_to_hex).collect();
    let salt = Word::from([5u32, 6, 7, 8]);
    let auth_args = client.multisig_auth_args(salt, None, None).await.unwrap();
    let (tx_request, _) = build_update_signers_transaction_request(
        1,
        &signer_specs(&signers, client.key_manager.scheme()),
        &auth_args,
        std::iter::empty(),
        None,
    )
    .unwrap();
    let tx_summary = execute_for_summary_at_tip(&mut client.miden_client, account.id(), tx_request)
        .await
        .unwrap();
    let proposal_id = word_to_hex(&tx_summary.to_commitment());
    let payload = ProposalPayload::new(&tx_summary)
        .with_add_signer_metadata(1, signers_hex.clone(), word_to_hex(&salt))
        .with_required_signatures(1);
    let unsigned = pending_proto_delta(&account, 1, payload.to_json().to_string(), &signer_hex);

    // What GUARDIAN hands back after accepting the signature: the same
    // payload carrying it, which meets the 1-of-1 threshold.
    let mut signed_payload = payload;
    signed_payload
        .signatures
        .push(guardian_shared::DeltaSignature {
            signer_id: signer_hex.clone(),
            signature: guardian_shared::ProposalSignature::Falcon {
                signature: client.key_manager.sign_word_hex(tx_summary.to_commitment()),
            },
        });
    let signed = pending_proto_delta(
        &account,
        1,
        signed_payload.to_json().to_string(),
        &signer_hex,
    );

    let service =
        MockGuardianService::default().with_sign_delta_proposal(Ok(SignDeltaProposalResponse {
            success: true,
            message: String::new(),
            delta: Some(signed),
        }));
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposal(GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(unsigned),
    });
    client
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();

    let updated = client.sign_proposal(&proposal_id).await.unwrap();
    assert!(
        updated.is_verified(),
        "the signed response must be re-verified, got {:?}",
        updated.verification
    );
    assert!(
        updated.status.is_ready(),
        "1-of-1 threshold met: {:?}",
        updated.status
    );
    assert!(updated.is_actionable());
}

/// The reported shape of issue #538: a producer builds a custom request at
/// block N, the chain moves on, and the proposer syncs past N before it
/// proposes. The proposal is created, cosigned, acknowledged by GUARDIAN with
/// a real key, and lands on chain. 0.18.0 refused it at creation with
/// `SummaryAnchorMismatch`: an anchor can only be captured at the proposer's
/// sync height, and the summary binds N.
#[tokio::test]
async fn custom_proposal_bound_to_an_older_block_lands_after_the_proposer_syncs_past_it() {
    use guardian_client::{
        DeltaObject as ProtoDeltaObject, GetDeltaProposalResponse, PushDeltaProposalResponse,
        PushDeltaResponse, SignDeltaProposalResponse,
    };
    use guardian_shared::{DeltaSignature, ProposalSignature, SignatureScheme};
    use miden_client::rpc::encryption::TransactionEncryptionKey;
    use miden_client::store::TransactionFilter;
    use miden_client::transaction::TransactionStatus;
    use miden_confidential_contracts::multisig_guardian::{
        MultisigGuardianBuilder, MultisigGuardianConfig,
    };
    use miden_protocol::crypto::dsa::eddsa_25519_sha512::SigningKey;

    use crate::procedures::ProcedureName;

    // 2-of-2, with a real GUARDIAN key so its acknowledgement verifies in the
    // auth procedure.
    let proposer_keys = Arc::new(GuardianKeyStore::generate());
    let cosigner_keys = Arc::new(GuardianKeyStore::generate());
    let guardian_keys = GuardianKeyStore::generate();
    let account = MultisigGuardianBuilder::new(
        MultisigGuardianConfig::new(
            2,
            vec![proposer_keys.commitment(), cosigner_keys.commitment()],
            guardian_keys.commitment(),
        )
        .with_signature_scheme(SignatureScheme::Falcon),
    )
    .with_seed([54; 32])
    .build()
    .expect("2-of-2 multisig account builds");
    let api = chain_with_notes(Vec::new());

    let proposer_dir = tempfile::tempdir().unwrap();
    let (mut proposer, _proposer_store) = offline_client_parts_with_keystore(
        proposer_dir.path(),
        api.clone(),
        None,
        proposer_keys.clone(),
    )
    .await;
    proposer.set_node_rpc_client(api.clone());
    proposer
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    proposer.account = Some(MultisigAccount::new(account.clone()));
    proposer.miden_client.sync_state().await.unwrap();

    // The producer builds at the proposer's sync height N.
    let bound_block = proposer.miden_client.get_sync_height().await.unwrap();
    let auth_args = proposer
        .multisig_auth_args(Word::from([5u32, 6, 7, 8]), None, None)
        .await
        .unwrap();
    let tx_type = TransactionType::UpdateProcedureThreshold {
        procedure: ProcedureName::SendAsset,
        new_threshold: 1,
    };
    let tx_request = build_final_transaction_request(
        &proposer.miden_client,
        &tx_type,
        &MultisigAccount::new(account.clone()),
        &auth_args,
        Vec::new(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let request_bytes = miden_client_proto::encode(&tx_request);
    let expected_summary =
        execute_for_summary_at_tip(&mut proposer.miden_client, account.id(), tx_request)
            .await
            .unwrap();
    assert_eq!(expected_summary.block_number(), bound_block);
    let commitment = expected_summary.to_commitment();
    let expected_id = word_to_hex(&commitment);
    let proposer_hex = word_to_hex(&proposer_keys.commitment());

    // What GUARDIAN serves once the cosigner has signed.
    let mut signed_payload = ProposalPayload::new(&expected_summary)
        .with_signature(proposer_keys.as_ref(), commitment)
        .with_custom_metadata("b2agg".to_string())
        .with_required_signatures(2);
    signed_payload.signatures.push(DeltaSignature {
        signer_id: cosigner_keys.commitment_hex(),
        signature: ProposalSignature::Falcon {
            signature: cosigner_keys.sign_word_hex(commitment),
        },
    });
    let signed_delta = pending_proto_delta(
        &account,
        1,
        signed_payload.to_json().to_string(),
        &proposer_hex,
    );

    let service = MockGuardianService::default()
        .with_push_delta_proposal(Ok(PushDeltaProposalResponse {
            success: true,
            message: String::new(),
            commitment: expected_id.clone(),
            delta: None,
        }))
        .with_sign_delta_proposal(Ok(SignDeltaProposalResponse {
            success: true,
            message: String::new(),
            delta: Some(signed_delta.clone()),
        }))
        .with_push_delta(Ok(PushDeltaResponse {
            success: true,
            message: String::new(),
            delta: Some(ProtoDeltaObject {
                ack_scheme: Some("falcon".to_string()),
                ..signed_delta.clone()
            }),
            ack_sig: Some(guardian_keys.sign_word_hex(commitment)),
        }));
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_pubkey(word_to_hex(&guardian_keys.commitment()));
    proposer
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();

    // The chain moves on and the proposer syncs past N before proposing.
    api.advance_blocks(3);
    proposer.miden_client.sync_state().await.unwrap();
    assert!(proposer.miden_client.get_sync_height().await.unwrap() > bound_block);

    let proposal = proposer
        .propose_custom_transaction(&request_bytes, "b2agg")
        .await
        .expect("a request bound to an older block is proposed at the tip");
    assert!(proposal.id.eq_ignore_ascii_case(&expected_id));
    assert_eq!(
        proposal.metadata.bound_block_num,
        Some(bound_block.as_u32()),
        "the proposal records the block the producer's request binds"
    );

    // A second client cosigns what the proposer pushed.
    let pushed = handle.pushed_proposals();
    assert_eq!(pushed.len(), 1, "one proposal pushed: {pushed:?}");
    let pushed_payload: serde_json::Value = serde_json::from_str(&pushed[0].delta_payload).unwrap();
    assert_eq!(
        pushed_payload["base_commitment"],
        serde_json::json!(word_to_hex(
            &proposer.require_account().unwrap().commitment()
        )),
        "a custom proposal names the state it was built on"
    );
    assert_eq!(
        pushed_payload["metadata"]["bound_block_num"].as_u64(),
        Some(u64::from(bound_block.as_u32())),
        "the pushed proposal names the block the producer's request binds"
    );
    handle.set_persistent_get_delta_proposal(GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(pending_proto_delta(
            &account,
            1,
            pushed[0].delta_payload.clone(),
            &proposer_hex,
        )),
    });
    let cosigner_dir = tempfile::tempdir().unwrap();
    let (mut cosigner, _cosigner_store) = offline_client_parts_with_keystore(
        cosigner_dir.path(),
        api.clone(),
        None,
        cosigner_keys.clone(),
    )
    .await;
    cosigner.set_node_rpc_client(api.clone());
    cosigner
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    cosigner.account = Some(MultisigAccount::new(account.clone()));
    cosigner
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    let signed = cosigner
        .sign_proposal(&expected_id)
        .await
        .expect("the cosigner signs");
    assert!(signed.status.is_ready(), "2-of-2 met: {:?}", signed.status);

    // A proposal GUARDIAN pinned to a state the producer does not hold is
    // refused before any acknowledgement is requested, as execute_proposal
    // refuses it.
    let foreign_base = word_to_hex(&Word::from([7u32, 7, 7, 7]));
    handle.set_persistent_get_delta_proposal(GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(ProtoDeltaObject {
            prev_commitment: foreign_base.clone(),
            ..signed_delta.clone()
        }),
    });
    let refused = proposer
        .prepare_custom_execution(&expected_id, &request_bytes)
        .await
        .expect_err("a proposal pinned to another state must not be prepared");
    assert!(
        matches!(
            &refused,
            crate::error::MultisigError::ProposalBaseMismatch { pinned, .. } if *pinned == foreign_base
        ),
        "unexpected error: {refused}"
    );
    assert!(
        !handle.calls().iter().any(|call| call == "push_delta"),
        "no acknowledgement is requested for a refused proposal"
    );

    // The producer assembles the advice, gets the GUARDIAN ack and submits.
    handle.set_persistent_get_delta_proposal(GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(signed_delta),
    });
    let advice = proposer
        .prepare_custom_execution(&expected_id, &request_bytes)
        .await
        .expect("the producer's request reproduces the signed summary");
    let mut final_request = deserialize_transaction_request(&request_bytes).unwrap();
    final_request.advice_map_mut().extend(advice);
    // Submission seals the transaction against the validators' encryption key,
    // which the mock RPC does not serve.
    proposer
        .miden_client
        .seed_transaction_encryption_key(TransactionEncryptionKey::new_unattested(
            b"issue-538".to_vec(),
            SigningKey::new().public_key(),
            Word::default(),
        ))
        .await
        .unwrap();
    let nonce_before = proposer
        .miden_client
        .get_account(account.id())
        .await
        .unwrap()
        .expect("the proposer holds the account")
        .nonce()
        .as_canonical_u64();
    proposer
        .submit_transaction(&expected_id, final_request)
        .await
        .expect("the transaction is submitted");

    api.prove_block();
    proposer.miden_client.sync_state().await.unwrap();
    let transactions = proposer
        .miden_client
        .get_transactions(TransactionFilter::All)
        .await
        .unwrap();
    assert!(
        transactions
            .iter()
            .any(|tx| matches!(tx.status, TransactionStatus::Committed { .. })),
        "the transaction must land on chain: {transactions:?}"
    );
    let nonce_after = proposer
        .miden_client
        .get_account(account.id())
        .await
        .unwrap()
        .expect("the proposer holds the account")
        .nonce()
        .as_canonical_u64();
    assert_eq!(nonce_after, nonce_before + 1);
}

/// A multisig account already deployed on a chain that charges a verification
/// fee, holding enough of the fee asset to pay it. Like devnet's, the chain's
/// fee faucet has transfer policies, so its account ID enables asset callbacks
/// and the kernel loads it as a foreign account whenever its asset moves, the
/// fee payment included.
fn fee_charging_chain_holding(
    account: &mut miden_protocol::account::Account,
) -> Arc<miden_client::testing::mock::MockRpcApi> {
    use miden_protocol::asset::FungibleAsset;
    use miden_standards::account::policies::MintPolicy;

    let mut builder = miden_client::testing::MockChain::builder();
    let fee_faucet = builder
        .add_existing_network_faucet(
            "FEE",
            1_000_000_000,
            account.id(),
            Some(1_000_000),
            MintPolicy::allow_all(),
            [],
        )
        .expect("fee faucet is added");
    assert!(
        fee_faucet.id().asset_callback_flag().is_enabled(),
        "the fee faucet must enable asset callbacks, as devnet's does"
    );

    account
        .vault_mut()
        .add_asset(
            FungibleAsset::new(fee_faucet.id(), 1_000_000)
                .expect("fee asset")
                .into(),
        )
        .expect("fee asset is added");
    // A new account is built with an empty vault, and nonce zero marks it
    // undeployed; the chain takes this one as deployed and funded.
    account
        .set_nonce(miden_protocol::Felt::ONE)
        .expect("nonce is set");
    builder
        .add_account(account.clone())
        .expect("account is added");

    let chain = builder
        .fee_faucet_id(fee_faucet.id())
        .verification_base_fee(500)
        .build()
        .expect("mock chain builds");
    let api = Arc::new(miden_client::testing::mock::MockRpcApi::new(chain));
    api.advance_blocks(4);
    api
}

/// Issue #462: a node serves account state only ~50 blocks back, and every
/// fee-paying transaction loads the chain's fee faucet as a foreign account.
/// Re-executing a proposal at its anchor loaded the faucet at the bound block,
/// so once the node pruned that block's state nobody could verify or execute
/// the proposal. At the tip the faucet loads at the tip, and the summary still
/// reproduces because the request declares the block it binds.
///
/// The client here last synced at the bound block itself, the proposer's
/// position after proposing. An execution runs at the store's sync height, so
/// the listing has to bring the store to the tip before it re-executes, or the
/// faucet would load at the pruned block all the same.
#[tokio::test]
async fn proposal_verifies_at_the_tip_after_the_node_prunes_its_bound_block_state() {
    use crate::transaction::build_update_signers_transaction_request;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let mut account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), 53);
    let api = fee_charging_chain_holding(&mut account);

    let dir = tempfile::tempdir().unwrap();
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir.path(), api.clone(), None, keystore.clone()).await;
    client.set_node_rpc_client(api.clone());
    client.add_or_update_account(&account, true).await.unwrap();
    client.account = Some(MultisigAccount::new(account.clone()));
    client.miden_client.sync_state().await.unwrap();

    // An add-cosigner proposal: the same signer set plus one, threshold kept.
    let signers = vec![signer_commitment, Word::from([7u32, 7, 7, 7])];
    let signers_hex: Vec<String> = signers.iter().map(word_to_hex).collect();
    let salt = Word::from([5u32, 6, 7, 8]);
    let auth_args = client.multisig_auth_args(salt, None, None).await.unwrap();
    let (tx_request, _) = build_update_signers_transaction_request(
        1,
        &signer_specs(&signers, client.key_manager.scheme()),
        &auth_args,
        std::iter::empty(),
        None,
    )
    .unwrap();
    let tx_summary = execute_for_summary_at_tip(&mut client.miden_client, account.id(), tx_request)
        .await
        .unwrap();
    let proposal_id = word_to_hex(&tx_summary.to_commitment());
    let bound_block = tx_summary.block_number();

    let payload = ProposalPayload::new(&tx_summary)
        .with_add_signer_metadata(1, signers_hex, word_to_hex(&salt))
        .with_required_signatures(1)
        .to_json()
        .to_string();
    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        // The account is deployed at nonce 1, so the proposal is for nonce 2.
        proposals: vec![pending_proto_delta(
            &account,
            2,
            payload,
            &word_to_hex(&signer_commitment),
        )],
    });
    client
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();

    // The chain moves on and the node prunes the bound block's account state,
    // the fee faucet's included. The client does not sync by itself.
    api.advance_blocks(5);
    api.prune_account_state_at(bound_block);
    assert_eq!(
        client.miden_client.get_sync_height().await.unwrap(),
        bound_block
    );

    // The strict listing re-derives the summary at the tip and verifies it.
    let proposals = client
        .list_proposals()
        .await
        .expect("the listing succeeds after the prune");
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    assert!(proposals[0].id.eq_ignore_ascii_case(&proposal_id));
    assert!(
        proposals[0].is_verified(),
        "the tip re-execution must reproduce the signed summary: {:?}",
        proposals[0].verification
    );
    assert!(
        client.miden_client.get_sync_height().await.unwrap() > bound_block,
        "the listing must have synced the store past the pruned block"
    );
}

/// A multisig summary reproduces only at a tip at or past its bound block. A
/// cosigner whose store is still below that block syncs once before the
/// re-execution instead of failing with "requested block N is after
/// transaction reference block M".
#[tokio::test]
async fn cosigner_below_the_bound_block_syncs_before_verifying() {
    use crate::transaction::build_update_signers_transaction_request;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), 54);
    let api = chain_with_notes(Vec::new());

    // The cosigner syncs first, then stops.
    let cosigner_dir = tempfile::tempdir().unwrap();
    let (mut cosigner, _cosigner_store) =
        offline_client_with_node_parts(cosigner_dir.path(), api.clone()).await;
    cosigner
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    cosigner.account = Some(MultisigAccount::new(account.clone()));
    cosigner.miden_client.sync_state().await.unwrap();
    let cosigner_height = cosigner.miden_client.get_sync_height().await.unwrap();

    // The chain moves on and the proposer builds at the new tip.
    api.advance_blocks(3);
    let proposer_dir = tempfile::tempdir().unwrap();
    let (mut proposer, _proposer_store) = offline_client_parts_with_keystore(
        proposer_dir.path(),
        api.clone(),
        None,
        keystore.clone(),
    )
    .await;
    proposer.set_node_rpc_client(api.clone());
    proposer
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    proposer.account = Some(MultisigAccount::new(account.clone()));
    proposer.miden_client.sync_state().await.unwrap();

    let signers = vec![signer_commitment, Word::from([7u32, 7, 7, 7])];
    let signers_hex: Vec<String> = signers.iter().map(word_to_hex).collect();
    let salt = Word::from([5u32, 6, 7, 8]);
    let auth_args = proposer.multisig_auth_args(salt, None, None).await.unwrap();
    let (tx_request, _) = build_update_signers_transaction_request(
        1,
        &signer_specs(&signers, proposer.key_manager.scheme()),
        &auth_args,
        std::iter::empty(),
        None,
    )
    .unwrap();
    let tx_summary =
        execute_for_summary_at_tip(&mut proposer.miden_client, account.id(), tx_request)
            .await
            .unwrap();
    let bound_block = tx_summary.block_number();
    assert!(
        bound_block > cosigner_height,
        "the proposal must bind a block the cosigner has not synced to ({bound_block} vs \
         {cosigner_height})"
    );

    let payload = ProposalPayload::new(&tx_summary)
        .with_add_signer_metadata(1, signers_hex, word_to_hex(&salt))
        .with_required_signatures(1)
        .to_json()
        .to_string();
    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        proposals: vec![pending_proto_delta(
            &account,
            1,
            payload,
            &word_to_hex(&signer_commitment),
        )],
    });
    cosigner
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();

    let proposals = cosigner
        .list_proposals()
        .await
        .expect("the cosigner syncs to the bound block and verifies");
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    assert!(
        proposals[0].is_verified(),
        "the cosigner must verify after syncing: {:?}",
        proposals[0].verification
    );
    assert!(cosigner.miden_client.get_sync_height().await.unwrap() >= bound_block);
}

/// A cosigner that has only just pulled the account has never synced its
/// Miden store, so it holds no block header to read the chain's fee faucet
/// from, and its sync height is below every bound block. Verification syncs
/// before it rebuilds the request rather than failing on the empty store.
#[tokio::test]
async fn cosigner_that_never_synced_verifies_after_syncing() {
    use crate::transaction::build_update_signers_transaction_request;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), 55);
    let api = chain_with_notes(Vec::new());

    let proposer_dir = tempfile::tempdir().unwrap();
    let (mut proposer, _proposer_store) = offline_client_parts_with_keystore(
        proposer_dir.path(),
        api.clone(),
        None,
        keystore.clone(),
    )
    .await;
    proposer.set_node_rpc_client(api.clone());
    proposer
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    proposer.account = Some(MultisigAccount::new(account.clone()));
    proposer.miden_client.sync_state().await.unwrap();

    let signers = vec![signer_commitment, Word::from([7u32, 7, 7, 7])];
    let signers_hex: Vec<String> = signers.iter().map(word_to_hex).collect();
    let salt = Word::from([5u32, 6, 7, 8]);
    let auth_args = proposer.multisig_auth_args(salt, None, None).await.unwrap();
    let (tx_request, _) = build_update_signers_transaction_request(
        1,
        &signer_specs(&signers, proposer.key_manager.scheme()),
        &auth_args,
        std::iter::empty(),
        None,
    )
    .unwrap();
    let tx_summary =
        execute_for_summary_at_tip(&mut proposer.miden_client, account.id(), tx_request)
            .await
            .unwrap();

    let payload = ProposalPayload::new(&tx_summary)
        .with_add_signer_metadata(1, signers_hex, word_to_hex(&salt))
        .with_required_signatures(1)
        .to_json()
        .to_string();
    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    handle.set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        proposals: vec![pending_proto_delta(
            &account,
            1,
            payload,
            &word_to_hex(&signer_commitment),
        )],
    });

    // The cosigner holds the account but has never synced.
    let cosigner_dir = tempfile::tempdir().unwrap();
    let (mut cosigner, _cosigner_store) =
        offline_client_with_node_parts(cosigner_dir.path(), api.clone()).await;
    cosigner
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    cosigner.account = Some(MultisigAccount::new(account.clone()));
    cosigner
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();

    let proposals = cosigner
        .list_proposals()
        .await
        .expect("the listing succeeds");
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    assert!(
        proposals[0].is_verified(),
        "a cosigner that never synced must sync and verify: {:?}",
        proposals[0].verification
    );
}

/// A listing client on a mock GUARDIAN and an update-procedure-threshold
/// summary bound to its sync height, for the tests below that serve a
/// hand-shaped payload.
struct ClientWithSummary {
    client: super::MultisigClient,
    _dir: tempfile::TempDir,
    api: Arc<miden_client::testing::mock::MockRpcApi>,
    rpc: Arc<SyncCountingRpc>,
    guardian: guardian_client::testing::mocks::MockGuardianHandle,
    account: miden_protocol::account::Account,
    signer_commitment: Word,
    tx_summary: miden_protocol::transaction::TransactionSummary,
    salt: Word,
}

async fn client_with_summary(seed: u8) -> ClientWithSummary {
    use crate::procedures::ProcedureName;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), seed);
    let api = chain_with_notes(Vec::new());
    let (mut client, dir, guardian, _, rpc) =
        client_on_mock_guardian(api.clone(), &account, keystore).await;

    let salt = Word::from([5u32, 6, 7, 8]);
    let auth_args = client.multisig_auth_args(salt, None, None).await.unwrap();
    let tx_type = TransactionType::UpdateProcedureThreshold {
        procedure: ProcedureName::SendAsset,
        new_threshold: 1,
    };
    let tx_request = build_final_transaction_request(
        &client.miden_client,
        &tx_type,
        &MultisigAccount::new(account.clone()),
        &auth_args,
        Vec::new(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let tx_summary = execute_for_summary_at_tip(&mut client.miden_client, account.id(), tx_request)
        .await
        .unwrap();
    ClientWithSummary {
        client,
        _dir: dir,
        api,
        rpc,
        guardian,
        account,
        signer_commitment,
        tx_summary,
        salt,
    }
}

/// Serves `payload` as the account's one pending proposal and lists it.
async fn list_served(
    setup: &mut ClientWithSummary,
    payload: serde_json::Value,
) -> Vec<crate::proposal::Proposal> {
    setup
        .guardian
        .set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
            success: true,
            message: String::new(),
            proposals: vec![pending_proto_delta(
                &setup.account,
                1,
                payload.to_string(),
                &word_to_hex(&setup.signer_commitment),
            )],
        });
    setup
        .client
        .list_proposals()
        .await
        .expect("the listing reports the proposal")
}

/// A `bound_block_num` that disagrees with the block the signed summary binds
/// is refused by name, as the TypeScript SDK refuses it. TypeScript custom
/// producers rebuild at that number, so a wrong one must not pass silently.
#[tokio::test]
async fn proposal_whose_bound_block_num_disagrees_with_its_summary_is_refused() {
    use crate::procedures::ProcedureName;

    let mut setup = client_with_summary(55).await;
    let bound_block = setup.tx_summary.block_number().as_u32();
    let mut payload = ProposalPayload::new(&setup.tx_summary)
        .with_procedure_threshold_metadata(ProcedureName::SendAsset, 1, word_to_hex(&setup.salt))
        .with_required_signatures(1)
        .to_json();
    payload["metadata"]["bound_block_num"] = serde_json::json!(bound_block + 1);

    let proposals = list_served(&mut setup, payload).await;
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    match &proposals[0].verification {
        crate::proposal::ProposalVerification::Failed { retryable, message } => {
            assert!(
                !retryable,
                "a wrong bound_block_num cannot clear on retry: {message}"
            );
            assert!(
                message.contains(&format!("bound_block_num {}", bound_block + 1))
                    && message.contains(&format!("binds block {bound_block}")),
                "the refusal must name both blocks: {message}"
            );
        }
        other => panic!("expected a failed verification, got {other:?}"),
    }
}

/// A proposal a 0.18.0 client made carries a `chain_anchor` and no
/// `bound_block_num`. It still verifies: the field is unknown now, and the
/// bound block is read from the signed summary.
#[tokio::test]
async fn proposal_made_by_a_0_18_client_still_verifies() {
    use crate::procedures::ProcedureName;

    let mut setup = client_with_summary(57).await;
    let mut payload = ProposalPayload::new(&setup.tx_summary)
        .with_procedure_threshold_metadata(ProcedureName::SendAsset, 1, word_to_hex(&setup.salt))
        .with_required_signatures(1)
        .to_json();
    let metadata = payload["metadata"].as_object_mut().unwrap();
    metadata.remove("bound_block_num");
    metadata.insert(
        "chain_anchor".to_string(),
        serde_json::json!("bW9jay1jaGFpbi1hbmNob3I="),
    );

    let proposals = list_served(&mut setup, payload).await;
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    assert!(
        proposals[0].is_verified(),
        "a legacy proposal must still verify: {:?}",
        proposals[0].verification
    );
}

/// A listing syncs the chain once before verifying, so a proposal bound to a
/// block the node has not produced yet fails as retryable at once instead of
/// costing another sync per proposal.
#[tokio::test]
async fn listing_syncs_the_chain_once_however_many_proposals_bind_blocks_above_the_tip() {
    use miden_protocol::block::BlockNumber;
    use miden_protocol::transaction::TransactionSummary;

    use crate::procedures::ProcedureName;

    let mut setup = client_with_summary(59).await;
    let tip = setup.api.get_chain_tip_block_num().as_u32();
    let summary = &setup.tx_summary;
    let proposals = [100u32, 200]
        .into_iter()
        .zip(1u64..)
        .map(|(ahead, nonce)| {
            let bound_ahead = TransactionSummary::new(
                summary.account_delta().clone(),
                summary.input_notes().clone(),
                summary.output_notes().clone(),
                summary.code_patch().clone(),
                BlockNumber::from(tip + ahead),
                summary.block_commitment(),
                summary.expiration_delta(),
                summary.user_params(),
                summary.logs().clone(),
            );
            let payload = ProposalPayload::new(&bound_ahead)
                .with_procedure_threshold_metadata(
                    ProcedureName::SendAsset,
                    1,
                    word_to_hex(&setup.salt),
                )
                .with_required_signatures(1)
                .to_json()
                .to_string();
            pending_proto_delta(
                &setup.account,
                nonce,
                payload,
                &word_to_hex(&setup.signer_commitment),
            )
        })
        .collect();
    setup
        .guardian
        .set_persistent_get_delta_proposals(GetDeltaProposalsResponse {
            success: true,
            message: String::new(),
            proposals,
        });
    let rpc = setup.rpc.clone();
    let chain_mmr_requests = || rpc.chain_mmr_requests();
    let before = chain_mmr_requests();
    setup.client.miden_client.sync_state().await.unwrap();
    let per_sync = chain_mmr_requests() - before;
    assert!(per_sync > 0, "a chain sync must reach the mock node");
    let syncs_since = |before: usize| (chain_mmr_requests() - before) / per_sync;

    let before = chain_mmr_requests();
    let listed = setup
        .client
        .list_proposals()
        .await
        .expect("the listing reports both proposals");
    assert_eq!(syncs_since(before), 1, "chain syncs for one listing");
    assert_eq!(listed.len(), 2, "proposals: {listed:?}");
    for proposal in &listed {
        match &proposal.verification {
            crate::proposal::ProposalVerification::Failed { retryable, message } => {
                assert!(
                    retryable,
                    "a node behind the bound block clears on a later listing: {message}"
                );
                assert!(
                    message.contains("has not reached that block yet"),
                    "message: {message}"
                );
            }
            other => panic!("expected a failed verification, got {other:?}"),
        }
    }

    let before = chain_mmr_requests();
    let (verified, skipped) = setup
        .client
        .list_proposals_isolating_failures()
        .await
        .expect("the recovery listing isolates both proposals");
    assert_eq!(
        syncs_since(before),
        1,
        "chain syncs for one recovery listing"
    );
    assert!(verified.is_empty(), "verified: {verified:?}");
    assert_eq!(skipped.len(), 2, "skipped: {skipped:?}");
}

/// A client holding `account` on `api`, synced and pointed at a fresh mock
/// GUARDIAN that serves the account's state.
async fn client_on_mock_guardian(
    api: Arc<miden_client::testing::mock::MockRpcApi>,
    account: &miden_protocol::account::Account,
    keystore: Arc<GuardianKeyStore>,
) -> (
    super::MultisigClient,
    tempfile::TempDir,
    guardian_client::testing::mocks::MockGuardianHandle,
    String,
    Arc<SyncCountingRpc>,
) {
    let dir = tempfile::tempdir().unwrap();
    let rpc = Arc::new(SyncCountingRpc::new(api.clone()));
    let (mut client, _store) = offline_client_parts_with_rpc(
        dir.path(),
        rpc.clone(),
        api.protocol_config(),
        None,
        keystore,
    )
    .await;
    client.set_node_rpc_client(api);
    client.add_or_update_account(account, true).await.unwrap();
    client.account = Some(MultisigAccount::new(account.clone()));
    client.miden_client.sync_state().await.unwrap();

    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_state(registered_state(account));
    client
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    (client, dir, handle, endpoint, rpc)
}

/// Every built-in proposal records the block its summary binds as
/// `bound_block_num`. Rust readers accept a missing value, so only this test
/// pins the seven Rust writers. The mock's canned push response carries no
/// matching commitment, so creation fails after the push under test.
#[tokio::test]
async fn built_in_proposals_write_the_bound_block_num() {
    use guardian_shared::FromJson;
    use miden_client::transaction::TransactionSummary;
    use miden_confidential_contracts::multisig_guardian::{
        MultisigGuardianBuilder, MultisigGuardianConfig,
    };

    use super::test_support::test_wallet;
    use crate::procedures::ProcedureName;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let second_signer = Word::from([7u32, 7, 7, 7]);
    let new_guardian = Word::from([4u32, 4, 4, 4]);
    let account = MultisigGuardianBuilder::new(MultisigGuardianConfig::new(
        1,
        vec![keystore.commitment(), second_signer],
        Word::from([9u32, 9, 9, 9]),
    ))
    .with_seed([56; 32])
    .build()
    .expect("1-of-2 multisig account builds");
    let note = p2id_note_for(&account, 31, NoteType::Private);
    let api = chain_with_notes(vec![RawOutputNote::Full(note.clone())]);
    let (mut client, _dir, handle, endpoint, _) =
        client_on_mock_guardian(api, &account, keystore.clone()).await;
    let node_rpc = client.node_rpc_client();
    crate::transaction::ensure_notes_authenticated(
        &mut client.miden_client,
        &node_rpc,
        std::slice::from_ref(&note),
    )
    .await
    .unwrap();
    // A switch first checks that its target serves the commitment it names,
    // and the target here is this same mock.
    handle.set_persistent_get_pubkey(word_to_hex(&new_guardian));

    // One proposal per builder in `transaction/builder.rs` (seven sites). A
    // P2ID transfer spends from the vault, so it runs on a funded account.
    for tx_type in [
        TransactionType::add_cosigner(Word::from([3u32, 3, 3, 3])),
        TransactionType::RemoveCosigner {
            commitment: second_signer,
        },
        TransactionType::UpdateSigners {
            new_threshold: 2,
            signer_commitments: vec![keystore.commitment(), second_signer],
        },
        TransactionType::SwitchGuardian {
            new_endpoint: endpoint,
            new_commitment: new_guardian,
        },
        TransactionType::UpdateProcedureThreshold {
            procedure: ProcedureName::SendAsset,
            new_threshold: 1,
        },
        TransactionType::consume_notes_v2(vec![note.id()], vec![SerializedNote::from_note(&note)]),
    ] {
        let _ = client.propose_transaction(tx_type).await;
    }
    let mut pushed = handle.pushed_proposals();

    let mut funded = multisig_account(keystore.commitment(), Word::from([9u32, 9, 9, 9]), 58);
    let funded_api = fee_charging_chain_holding(&mut funded);
    let (mut payer, _payer_dir, payer_handle, _, _) =
        client_on_mock_guardian(funded_api, &funded, keystore).await;
    let fee_faucet = crate::transaction::synced_fee_faucet_id(&payer.miden_client)
        .await
        .unwrap();
    let _ = payer
        .propose_transaction(TransactionType::transfer(
            test_wallet(201).id(),
            fee_faucet,
            1000,
        ))
        .await;
    pushed.extend(payer_handle.pushed_proposals());

    assert_eq!(
        pushed.len(),
        7,
        "every builder reaches GUARDIAN: {pushed:?}"
    );
    for request in pushed {
        let payload: serde_json::Value = serde_json::from_str(&request.delta_payload).unwrap();
        let summary = TransactionSummary::from_json(&payload["tx_summary"]).unwrap();
        assert_eq!(
            payload["metadata"]["bound_block_num"].as_u64(),
            Some(u64::from(summary.block_number().as_u32())),
            "bound_block_num must name the block the summary binds: {payload}"
        );
        assert!(payload["metadata"].get("chain_anchor").is_none());
    }
}

/// An imported proposal GUARDIAN pinned to a state other than the one this
/// client holds is refused before any approval is relayed or any
/// acknowledgement requested, as `execute_proposal` refuses it. The mock's
/// sign handler is left unconfigured, so a relay attempted first would fail
/// with a GUARDIAN error instead of the base mismatch.
#[tokio::test]
async fn execute_imported_proposal_refuses_a_proposal_pinned_to_another_state() {
    use guardian_client::GetDeltaProposalResponse;

    use crate::export::{ExportedProposal, ExportedSignature};
    use crate::procedures::ProcedureName;

    let mut setup = client_with_summary(61).await;
    let payload = ProposalPayload::new(&setup.tx_summary)
        .with_procedure_threshold_metadata(ProcedureName::SendAsset, 1, word_to_hex(&setup.salt))
        .with_required_signatures(1)
        .to_json();
    let proposals = list_served(&mut setup, payload.clone()).await;
    assert_eq!(proposals.len(), 1, "proposals: {proposals:?}");
    let exported = ExportedProposal::from_proposal(&proposals[0], setup.account.id())
        .unwrap()
        .with_signatures(vec![ExportedSignature {
            signer_commitment: word_to_hex(&setup.signer_commitment),
            signature: setup
                .client
                .key_manager
                .sign_word_hex(setup.tx_summary.to_commitment()),
            scheme: guardian_shared::SignatureScheme::Falcon,
            public_key_hex: None,
            message_format: Default::default(),
        }]);

    let foreign_base = word_to_hex(&Word::from([7u32, 7, 7, 7]));
    setup
        .guardian
        .set_persistent_get_delta_proposal(GetDeltaProposalResponse {
            success: true,
            message: String::new(),
            proposal: Some(guardian_client::DeltaObject {
                prev_commitment: foreign_base.clone(),
                ..pending_proto_delta(
                    &setup.account,
                    1,
                    payload.to_string(),
                    &word_to_hex(&setup.signer_commitment),
                )
            }),
        });

    let refused = setup
        .client
        .execute_imported_proposal(&exported)
        .await
        .expect_err("an imported proposal pinned to another state must not execute");
    assert!(
        matches!(
            &refused,
            crate::error::MultisigError::ProposalBaseMismatch { pinned, .. } if *pinned == foreign_base
        ),
        "unexpected error: {refused}"
    );
    assert!(
        !setup
            .guardian
            .calls()
            .iter()
            .any(|call| call == "push_delta"),
        "no acknowledgement is requested for a refused proposal"
    );
}

use sync_counting::SyncCountingRpc;

mod sync_counting {
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use miden_client::rpc::domain::account::{AccountProof, GetAccountRequest};
    use miden_client::rpc::domain::account_vault::AccountVaultInfo;
    use miden_client::rpc::domain::note::{FetchedNote, SyncNotesBlock};
    use miden_client::rpc::domain::nullifier::NullifierUpdate;
    use miden_client::rpc::domain::storage_map::StorageMapInfo;
    use miden_client::rpc::domain::sync::{ChainMmrInfo, SyncTarget};
    use miden_client::rpc::domain::transaction::{TransactionLogsInfo, TransactionRecord};
    use miden_client::rpc::encryption::{
        AttestedTransactionEncryptionKey, SealedTransactionInputs,
    };
    use miden_client::rpc::{
        NetworkNoteStatusInfo, NodeRpcClient, RpcError, RpcLimits, RpcStatusInfo,
    };
    use miden_client::testing::mock::MockRpcApi;
    use miden_protocol::Word;
    use miden_protocol::account::AccountId;
    use miden_protocol::address::NetworkId;
    use miden_protocol::batch::{ProposedBatch, ProvenBatch};
    use miden_protocol::block::{BlockHeader, BlockNumber, SignedBlock};
    use miden_protocol::crypto::merkle::mmr::MmrProof;
    use miden_protocol::note::{NoteId, NoteScript, NoteTag};
    use miden_protocol::protocol_config::ProtocolConfig;
    use miden_protocol::transaction::{ProvenTransaction, TransactionId};
    use miden_protocol::vm::ExecutionProof;

    /// The mock node, counting the `sync_chain_mmr` requests a client sends it.
    pub(super) struct SyncCountingRpc {
        inner: Arc<MockRpcApi>,
        chain_mmr_requests: AtomicUsize,
    }

    impl SyncCountingRpc {
        pub(super) fn new(inner: Arc<MockRpcApi>) -> Self {
            Self {
                inner,
                chain_mmr_requests: AtomicUsize::new(0),
            }
        }

        pub(super) fn chain_mmr_requests(&self) -> usize {
            self.chain_mmr_requests.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl NodeRpcClient for SyncCountingRpc {
        async fn get_code_witnesses(
            &self,
            code_tree_root: miden_client::rpc::CodeTreeRoot,
            procedure_roots: &[miden_client::rpc::ProcedureRoot],
        ) -> std::result::Result<Vec<miden_client::rpc::CodeWitness>, RpcError> {
            self.inner
                .get_code_witnesses(code_tree_root, procedure_roots)
                .await
        }

        async fn subscribe_blocks(
            &self,
            block_from: BlockNumber,
        ) -> std::result::Result<
            miden_client::rpc::RpcStream<miden_client::rpc::domain::block::SubscribedBlock>,
            RpcError,
        > {
            self.inner.subscribe_blocks(block_from).await
        }

        async fn subscribe_proofs(
            &self,
            block_from: BlockNumber,
        ) -> std::result::Result<
            miden_client::rpc::RpcStream<miden_client::rpc::domain::block::SubscribedProof>,
            RpcError,
        > {
            self.inner.subscribe_proofs(block_from).await
        }

        async fn sync_code_registry(
            &self,
            block_from: Option<BlockNumber>,
            block_to: BlockNumber,
        ) -> Result<miden_protocol::block::BlockCodePatch, RpcError> {
            self.inner.sync_code_registry(block_from, block_to).await
        }

        async fn sync_chain_mmr(
            &self,
            current_block_height: BlockNumber,
            upper_bound: SyncTarget,
        ) -> Result<ChainMmrInfo, RpcError> {
            self.chain_mmr_requests.fetch_add(1, Ordering::SeqCst);
            self.inner
                .sync_chain_mmr(current_block_height, upper_bound)
                .await
        }

        async fn set_genesis_commitment(&self, commitment: Word) -> Result<(), RpcError> {
            self.inner.set_genesis_commitment(commitment).await
        }

        async fn get_genesis_block_header(
            &self,
        ) -> Result<(BlockHeader, ProtocolConfig), RpcError> {
            self.inner.get_genesis_block_header().await
        }

        async fn get_transaction_encryption_key(
            &self,
        ) -> Result<AttestedTransactionEncryptionKey, RpcError> {
            self.inner.get_transaction_encryption_key().await
        }

        async fn submit_proven_transaction(
            &self,
            proven_transaction: &ProvenTransaction,
            sealed_transaction_inputs: SealedTransactionInputs,
        ) -> Result<BlockNumber, RpcError> {
            self.inner
                .submit_proven_transaction(proven_transaction, sealed_transaction_inputs)
                .await
        }

        async fn submit_proven_batch(
            &self,
            proven_batch: &ProvenBatch,
            proposed_batch: &ProposedBatch,
            transaction_inputs: Vec<SealedTransactionInputs>,
        ) -> Result<BlockNumber, RpcError> {
            self.inner
                .submit_proven_batch(proven_batch, proposed_batch, transaction_inputs)
                .await
        }

        async fn register_account(
            &self,
            invitation_code: &str,
            account_id: AccountId,
        ) -> Result<(), RpcError> {
            self.inner
                .register_account(invitation_code, account_id)
                .await
        }

        async fn is_account_allowed(&self, account_id: AccountId) -> Result<bool, RpcError> {
            self.inner.is_account_allowed(account_id).await
        }

        async fn is_invitation_code_valid(&self, invitation_code: &str) -> Result<bool, RpcError> {
            self.inner.is_invitation_code_valid(invitation_code).await
        }

        async fn get_block_header_by_number(
            &self,
            block_num: Option<BlockNumber>,
            include_mmr_proof: bool,
        ) -> Result<(BlockHeader, Option<MmrProof>), RpcError> {
            self.inner
                .get_block_header_by_number(block_num, include_mmr_proof)
                .await
        }

        async fn get_block_by_number(
            &self,
            block_num: BlockNumber,
            include_proof: bool,
        ) -> Result<(SignedBlock, Option<ExecutionProof>), RpcError> {
            self.inner
                .get_block_by_number(block_num, include_proof)
                .await
        }

        async fn get_notes_by_id(&self, note_ids: &[NoteId]) -> Result<Vec<FetchedNote>, RpcError> {
            self.inner.get_notes_by_id(note_ids).await
        }

        async fn sync_notes(
            &self,
            block_from: BlockNumber,
            block_to: BlockNumber,
            note_tags: &BTreeSet<NoteTag>,
        ) -> Result<Vec<SyncNotesBlock>, RpcError> {
            self.inner.sync_notes(block_from, block_to, note_tags).await
        }

        async fn sync_nullifiers(
            &self,
            prefix: &[u16],
            block_from: BlockNumber,
            block_to: BlockNumber,
        ) -> Result<Vec<NullifierUpdate>, RpcError> {
            self.inner
                .sync_nullifiers(prefix, block_from, block_to)
                .await
        }

        async fn get_account(
            &self,
            request: GetAccountRequest,
        ) -> Result<(BlockNumber, AccountProof), RpcError> {
            self.inner.get_account(request).await
        }

        async fn get_note_script_by_root(
            &self,
            root: Word,
        ) -> Result<Option<NoteScript>, RpcError> {
            self.inner.get_note_script_by_root(root).await
        }

        async fn get_transaction_logs(
            &self,
            account_id: AccountId,
            transaction_id: TransactionId,
        ) -> Result<Option<TransactionLogsInfo>, RpcError> {
            self.inner
                .get_transaction_logs(account_id, transaction_id)
                .await
        }

        async fn sync_storage_maps(
            &self,
            block_from: BlockNumber,
            block_to: BlockNumber,
            account_id: AccountId,
        ) -> Result<StorageMapInfo, RpcError> {
            self.inner
                .sync_storage_maps(block_from, block_to, account_id)
                .await
        }

        async fn sync_account_vault(
            &self,
            block_from: BlockNumber,
            block_to: BlockNumber,
            account_id: AccountId,
        ) -> Result<AccountVaultInfo, RpcError> {
            self.inner
                .sync_account_vault(block_from, block_to, account_id)
                .await
        }

        async fn sync_transactions(
            &self,
            block_from: BlockNumber,
            block_to: BlockNumber,
            account_ids: Vec<AccountId>,
        ) -> Result<Vec<TransactionRecord>, RpcError> {
            self.inner
                .sync_transactions(block_from, block_to, account_ids)
                .await
        }

        async fn get_network_id(&self) -> Result<NetworkId, RpcError> {
            self.inner.get_network_id().await
        }

        async fn get_rpc_limits(&self) -> Result<RpcLimits, RpcError> {
            self.inner.get_rpc_limits().await
        }

        fn has_rpc_limits(&self) -> Option<RpcLimits> {
            self.inner.has_rpc_limits()
        }

        async fn set_rpc_limits(&self, limits: RpcLimits) {
            self.inner.set_rpc_limits(limits).await;
        }

        async fn get_status_unversioned(&self) -> Result<RpcStatusInfo, RpcError> {
            self.inner.get_status_unversioned().await
        }

        async fn get_network_note_status(
            &self,
            note_id: NoteId,
        ) -> Result<NetworkNoteStatusInfo, RpcError> {
            self.inner.get_network_note_status(note_id).await
        }
    }
}

/// On a fee-charging chain a new proposal binds a max fee with a margin over the
/// estimate, and a request rebuilt from the signed summary binds that cap again
/// rather than estimating the fee anew, so it reproduces the summary the
/// cosigners signed even after the fee changes.
#[tokio::test]
async fn a_proposal_binds_a_capped_max_fee_that_its_rebuilt_request_reproduces() {
    use crate::transaction::{
        PROPOSAL_FEE_MARGIN_PERCENT, build_update_signers_transaction_request, proposal_auth_args,
        summary_with_max_fee,
    };

    const MAX_FEE_USER_PARAM: usize = 1;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let mut account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), 54);
    let api = fee_charging_chain_holding(&mut account);

    let dir = tempfile::tempdir().unwrap();
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir.path(), api.clone(), None, keystore.clone()).await;
    client.set_node_rpc_client(api.clone());
    client.add_or_update_account(&account, true).await.unwrap();
    client.miden_client.sync_state().await.unwrap();

    let signers = signer_specs(
        &[signer_commitment, Word::from([7u32, 7, 7, 7])],
        client.key_manager.scheme(),
    );
    let request_with = |auth_args| {
        build_update_signers_transaction_request(1, &signers, auth_args, std::iter::empty(), None)
            .unwrap()
            .0
    };
    let auth_args = client
        .multisig_auth_args(Word::from([5u32, 6, 7, 8]), None, None)
        .await
        .unwrap();

    let estimated = execute_for_summary_at_tip(
        &mut client.miden_client,
        account.id(),
        request_with(&auth_args),
    )
    .await
    .unwrap();
    let estimate = estimated.user_params().as_elements()[MAX_FEE_USER_PARAM].as_canonical_u64();
    assert!(estimate > 0, "a fee-charging chain estimates a fee");

    let (capped_request, signed) = summary_with_max_fee(
        &mut client.miden_client,
        account.id(),
        request_with(&auth_args),
        &auth_args,
    )
    .await
    .unwrap();
    let max_fee = signed.user_params().as_elements()[MAX_FEE_USER_PARAM].as_canonical_u64();
    assert_eq!(
        max_fee,
        (estimate * u64::from(PROPOSAL_FEE_MARGIN_PERCENT)).div_ceil(100)
    );

    let from_capped_request =
        execute_for_summary_at_tip(&mut client.miden_client, account.id(), capped_request)
            .await
            .unwrap();
    assert_eq!(from_capped_request, signed);

    let rebuilt_auth_args = proposal_auth_args(&client.miden_client, &signed)
        .await
        .unwrap();
    let rebuilt = execute_for_summary_at_tip(
        &mut client.miden_client,
        account.id(),
        request_with(&rebuilt_auth_args),
    )
    .await
    .unwrap();
    assert_eq!(rebuilt, signed);
}

/// On a fee-charging chain a custom request that sets no max fee is refused before
/// anything reaches Guardian, since its summary would drift with the chain's fee; the
/// same request with a max fee bound passes the check.
#[tokio::test]
async fn a_custom_request_without_a_max_fee_is_refused_on_a_fee_charging_chain() {
    use crate::error::MultisigError;
    use crate::transaction::build_update_signers_transaction_request;

    let keystore = Arc::new(GuardianKeyStore::generate());
    let signer_commitment = keystore.commitment();
    let mut account = multisig_account(signer_commitment, Word::from([9u32, 9, 9, 9]), 55);
    let api = fee_charging_chain_holding(&mut account);

    let dir = tempfile::tempdir().unwrap();
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir.path(), api.clone(), None, keystore.clone()).await;
    client.set_node_rpc_client(api.clone());
    client.add_or_update_account(&account, true).await.unwrap();
    client.miden_client.sync_state().await.unwrap();
    client.account = Some(MultisigAccount::new(account.clone()));

    let signers = signer_specs(
        &[signer_commitment, Word::from([7u32, 7, 7, 7])],
        client.key_manager.scheme(),
    );
    let request_with = |auth_args| {
        build_update_signers_transaction_request(1, &signers, auth_args, std::iter::empty(), None)
            .unwrap()
            .0
    };
    let auth_args = client
        .multisig_auth_args(Word::from([1u32, 2, 3, 4]), None, None)
        .await
        .unwrap();

    let unbound = miden_client_proto::encode(&request_with(&auth_args));
    match client.check_custom_transaction(&unbound, "custom_op").await {
        Err(MultisigError::MaxFeeNotDeclared { estimated_fee }) => assert!(estimated_fee > 0),
        other => panic!("expected MaxFeeNotDeclared, got {other:?}"),
    }

    let bound_request = client
        .bind_max_fee(request_with(&auth_args), &auth_args)
        .await
        .unwrap();
    let bound = miden_client_proto::encode(&bound_request);
    let result = client.check_custom_transaction(&bound, "custom_op").await;
    assert!(
        matches!(result, Err(MultisigError::GuardianConnection(_))),
        "a request with a max fee is drafted and goes on to Guardian, which this test does not \
         run: {result:?}"
    );
}
