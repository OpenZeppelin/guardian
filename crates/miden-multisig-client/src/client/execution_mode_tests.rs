//! Guardian-executable proposal creation against the in-process mock GUARDIAN and a mock chain:
//! what a proposal stores, what its summary binds, and that the stored request reproduces it.

use std::sync::Arc;

use guardian_client::ExecutionEnvelope;
use guardian_client::testing::mocks::{MockGuardianHandle, MockGuardianService, start_mock_server};
use guardian_shared::FromJson;
use guardian_shared::request_envelope::TransactionRequestEnvelope;
use miden_client::transaction::TransactionSummary;
use miden_protocol::Word;

use super::test_support::{
    chain_with_notes, multisig_account, offline_client_parts_with_keystore, registered_state,
};
use crate::account::MultisigAccount;
use crate::client::MultisigClient;
use crate::error::MultisigError;
use crate::keystore::{GuardianKeyStore, KeyManager};
use crate::procedures::ProcedureName;
use crate::proposal::TransactionType;
use crate::transaction::{
    GUARDIAN_EXECUTABLE_APPROVAL_EXPIRATION_DELTA, GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA,
    ProposalExecutionMode, ProposalOptions, deserialize_transaction_request,
    execute_for_summary_at_tip, summary_approval_expiration_block_num, word_to_hex,
};

struct Proposed {
    client: MultisigClient,
    handle: MockGuardianHandle,
    payload: serde_json::Value,
    summary: TransactionSummary,
}

/// The pushed payload names the account state its summary was built on (issue #517): the
/// state the proposal's nonce label comes from.
fn assert_names_its_base(family: &str, proposed: &Proposed) {
    let built_on = proposed.client.require_account().unwrap().commitment();
    assert_eq!(
        proposed.payload["base_commitment"],
        serde_json::json!(word_to_hex(&built_on)),
        "{family}: the proposal names the state it was built on"
    );
}

/// Proposes the same threshold change under `mode`, returning the payload the client pushed.
/// The push fails after it is recorded, because the mock answers with a canned commitment.
async fn propose(dir: &std::path::Path, mode: ProposalExecutionMode) -> Proposed {
    propose_as(
        dir,
        mode,
        TransactionType::UpdateProcedureThreshold {
            procedure: ProcedureName::ReceiveAsset,
            new_threshold: 1,
        },
    )
    .await
}

async fn propose_as(
    dir: &std::path::Path,
    mode: ProposalExecutionMode,
    transaction_type: TransactionType,
) -> Proposed {
    propose_on(dir, mode, AccountShape::OneSigner, |_| transaction_type).await
}

/// The account a family needs to be proposable at all.
#[derive(Clone, Copy)]
enum AccountShape {
    OneSigner,
    /// A 1-of-2 account whose second signer can be removed or the threshold raised.
    TwoSigners,
    /// An existing 1-of-1 account holding fungible assets to send.
    Funded,
}

impl AccountShape {
    fn build(self, signer: Word) -> (miden_protocol::account::Account, Vec<Word>) {
        use miden_confidential_contracts::multisig_guardian::{
            MultisigGuardianBuilder, MultisigGuardianConfig,
        };
        let guardian = Word::from([9u32, 9, 9, 9]);
        match self {
            AccountShape::OneSigner => (multisig_account(signer, guardian, 61), vec![signer]),
            AccountShape::TwoSigners => {
                let second = GuardianKeyStore::generate().commitment();
                let account = MultisigGuardianBuilder::new(MultisigGuardianConfig::new(
                    1,
                    vec![signer, second],
                    guardian,
                ))
                .with_seed([63; 32])
                .build()
                .unwrap();
                (account, vec![signer, second])
            }
            AccountShape::Funded => {
                let existing = MultisigGuardianBuilder::new(MultisigGuardianConfig::new(
                    1,
                    vec![signer],
                    guardian,
                ))
                .with_seed([64; 32])
                .build_existing()
                .unwrap();
                let (id, _vault, storage, code, nonce, _seed) = existing.into_parts();
                let vault = miden_protocol::asset::AssetVault::new(&[
                    miden_protocol::asset::FungibleAsset::mock(1_000),
                ])
                .unwrap();
                (
                    miden_protocol::account::Account::new_unchecked(
                        id, vault, storage, code, nonce, None,
                    ),
                    vec![signer],
                )
            }
        }
    }
}

/// Proposes the transaction `transaction_type` builds for an account of `shape`, given the
/// account's signers.
async fn propose_on(
    dir: &std::path::Path,
    mode: ProposalExecutionMode,
    shape: AccountShape,
    transaction_type: impl FnOnce(Vec<Word>) -> TransactionType,
) -> Proposed {
    propose_on_with(
        dir,
        mode,
        ProposalOptions::default(),
        shape,
        transaction_type,
    )
    .await
}

/// A client in `mode` holding an account of `shape`, connected to `guardian`, and the account's
/// signers.
async fn proposing_client(
    dir: &std::path::Path,
    mode: ProposalExecutionMode,
    shape: AccountShape,
    guardian: MockGuardianService,
) -> (MultisigClient, MockGuardianHandle, Vec<Word>) {
    let keystore: Arc<dyn KeyManager> = Arc::new(GuardianKeyStore::generate());
    let (account, signers) = shape.build(keystore.commitment());
    let api = chain_with_notes(vec![]);
    let (mut client, _store) =
        offline_client_parts_with_keystore(dir, api.clone(), None, keystore).await;
    client.set_node_rpc_client(api);
    client.add_or_update_account(&account, false).await.unwrap();
    client.account = Some(MultisigAccount::new(account.clone()));
    client.miden_client.sync_state().await.unwrap();
    client.execution_mode = mode;

    let handle = guardian.handle();
    let endpoint = start_mock_server(guardian).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    client
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    (client, handle, signers)
}

/// [`propose_on`] with per-proposal `options`.
async fn propose_on_with(
    dir: &std::path::Path,
    mode: ProposalExecutionMode,
    options: ProposalOptions,
    shape: AccountShape,
    transaction_type: impl FnOnce(Vec<Word>) -> TransactionType,
) -> Proposed {
    propose_served_by(
        dir,
        mode,
        options,
        shape,
        transaction_type,
        MockGuardianService::default(),
    )
    .await
}

async fn propose_served_by(
    dir: &std::path::Path,
    mode: ProposalExecutionMode,
    options: ProposalOptions,
    shape: AccountShape,
    transaction_type: impl FnOnce(Vec<Word>) -> TransactionType,
    guardian: MockGuardianService,
) -> Proposed {
    let (mut client, handle, signers) = proposing_client(dir, mode, shape, guardian).await;
    let _ = client
        .propose_transaction_with_options(transaction_type(signers), options)
        .await;
    let pushed = handle.pushed_proposals();
    assert_eq!(pushed.len(), 1, "the proposal was pushed once");
    let payload: serde_json::Value = serde_json::from_str(&pushed[0].delta_payload).unwrap();
    let summary = TransactionSummary::from_json(&payload["tx_summary"]).unwrap();
    Proposed {
        client,
        handle,
        payload,
        summary,
    }
}

/// A proposal GUARDIAN refuses to store surfaces as a typed refusal carrying the server's code
/// and retry meta, not as an untyped server error.
#[tokio::test]
async fn a_refused_push_surfaces_typed_with_the_server_code() {
    let dir = tempfile::tempdir().unwrap();
    let refusal = tonic::Status::with_details(
        tonic::Code::InvalidArgument,
        "refused",
        serde_json::json!({
            "code": "GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE",
            "message": "This transaction is too large for Guardian to store.",
            "meta": { "retryable": false }
        })
        .to_string()
        .into_bytes()
        .into(),
    );
    let (mut client, handle, _signers) = proposing_client(
        dir.path(),
        ProposalExecutionMode::GuardianExecutable,
        AccountShape::OneSigner,
        MockGuardianService::default().with_push_delta_proposal(Err(refusal)),
    )
    .await;

    let outcome = client
        .propose_transaction(TransactionType::UpdateProcedureThreshold {
            procedure: ProcedureName::ReceiveAsset,
            new_threshold: 1,
        })
        .await;

    assert_eq!(handle.pushed_proposals().len(), 1);
    match outcome {
        Err(crate::error::MultisigError::GuardianProposalRefused {
            code,
            retryable,
            retry_after,
            ..
        }) => {
            assert_eq!(code, "GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE");
            assert!(!retryable);
            assert_eq!(retry_after, None);
        }
        other => panic!("expected GuardianProposalRefused, got {other:?}"),
    }
}

#[tokio::test]
async fn a_default_client_stores_no_request_and_signs_no_extra_bound() {
    let dir = tempfile::tempdir().unwrap();
    let proposed = propose(dir.path(), ProposalExecutionMode::SelfExecuted).await;
    let keys: Vec<&str> = proposed
        .payload
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["base_commitment", "metadata", "signatures", "tx_summary"]
    );
    assert_names_its_base("update_procedure_threshold", &proposed);
    assert_eq!(proposed.summary.expiration_delta(), 0);
    assert_eq!(
        summary_approval_expiration_block_num(&proposed.summary),
        None
    );
}

#[tokio::test]
async fn a_guardian_executable_client_stores_a_request_that_reproduces_its_summary() {
    let dir = tempfile::tempdir().unwrap();
    let mut proposed = propose(dir.path(), ProposalExecutionMode::GuardianExecutable).await;

    let envelope: TransactionRequestEnvelope =
        serde_json::from_value(proposed.payload["transaction_request"].clone()).unwrap();
    assert_eq!(envelope.protocol_line, "0.19");
    assert!(
        envelope.checksum.starts_with("0x")
            && envelope.checksum == envelope.checksum.to_lowercase()
    );
    let bytes = envelope.verified_bytes().unwrap();

    let summary = &proposed.summary;
    assert_eq!(
        summary.expiration_delta(),
        GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA.get(),
        "the transaction expiration is signed"
    );
    assert_eq!(
        summary_approval_expiration_block_num(summary).map(|block| block.as_u32()),
        Some(summary.block_number().as_u32() + GUARDIAN_EXECUTABLE_APPROVAL_EXPIRATION_DELTA.get()),
        "the approval expiration defaults to its Guardian-executable window"
    );

    let request = deserialize_transaction_request(&bytes).unwrap();
    assert!(request.block_numbers().contains(&summary.block_number()));
    let account_id = proposed.client.require_account().unwrap().id();
    let reproduced =
        execute_for_summary_at_tip(&mut proposed.client.miden_client, account_id, request)
            .await
            .unwrap();
    assert_eq!(
        reproduced.to_commitment(),
        summary.to_commitment(),
        "the stored request alone reproduces the signed summary, so the proposal id is unchanged"
    );
}

/// Starts a GUARDIAN a switch can target, serving the commitment the proposal names.
async fn switch_target(commitment: Word) -> String {
    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    handle.set_persistent_get_pubkey(crate::transaction::word_to_hex(&commitment));
    endpoint
}

#[tokio::test]
async fn every_family_a_one_signer_account_can_propose_carries_both_bounds_and_reproduces() {
    let families = [
        (
            "update_procedure_threshold",
            TransactionType::UpdateProcedureThreshold {
                procedure: ProcedureName::SendAsset,
                new_threshold: 1,
            },
        ),
        (
            "add_signer",
            TransactionType::AddCosigner {
                new_commitment: GuardianKeyStore::generate().commitment(),
                scheme: None,
            },
        ),
    ];
    for (family, transaction_type) in families {
        let dir = tempfile::tempdir().unwrap();
        let mut proposed = propose_as(
            dir.path(),
            ProposalExecutionMode::GuardianExecutable,
            transaction_type,
        )
        .await;
        assert_names_its_base(family, &proposed);
        let summary = &proposed.summary;
        assert_eq!(
            summary.expiration_delta(),
            GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA.get(),
            "{family}: the transaction expiration is signed"
        );
        assert_eq!(
            summary_approval_expiration_block_num(summary).map(|block| block.as_u32()),
            Some(
                summary.block_number().as_u32()
                    + GUARDIAN_EXECUTABLE_APPROVAL_EXPIRATION_DELTA.get()
            ),
            "{family}: the approval expiration is signed"
        );
        let envelope: TransactionRequestEnvelope =
            serde_json::from_value(proposed.payload["transaction_request"].clone())
                .unwrap_or_else(|e| panic!("{family}: no stored request: {e}"));
        let bytes = envelope.verified_bytes().unwrap();
        let account_id = proposed.client.require_account().unwrap().id();
        let reproduced = execute_for_summary_at_tip(
            &mut proposed.client.miden_client,
            account_id,
            deserialize_transaction_request(&bytes).unwrap(),
        )
        .await
        .unwrap_or_else(|e| panic!("{family}: the stored request does not execute: {e}"));
        assert_eq!(
            reproduced.to_commitment(),
            summary.to_commitment(),
            "{family}: the stored request reproduces the signed summary"
        );
    }
}

/// GUARDIAN never executes a switch, so a Guardian-executable client creates one exactly as a
/// self-executed client would: no stored request, no transaction expiration and no default
/// approval expiration. An approval expiration the caller sets still applies.
#[tokio::test]
async fn a_guardian_executable_client_creates_a_switch_self_executed() {
    let new_guardian = Word::from([11u32, 12, 13, 14]);
    let explicit = std::num::NonZeroU32::new(500).unwrap();
    for (options, expected_delta) in [
        (ProposalOptions::default(), None),
        (
            ProposalOptions {
                approval_expiration_delta: Some(explicit),
            },
            Some(explicit.get()),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = switch_target(new_guardian).await;
        let proposed = propose_on_with(
            dir.path(),
            ProposalExecutionMode::GuardianExecutable,
            options,
            AccountShape::OneSigner,
            |_| TransactionType::switch_guardian(endpoint, new_guardian),
        )
        .await;
        let keys: Vec<&str> = proposed
            .payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["base_commitment", "metadata", "signatures", "tx_summary"]
        );
        assert_names_its_base("switch_guardian", &proposed);
        assert_eq!(proposed.summary.expiration_delta(), 0);
        assert_eq!(
            summary_approval_expiration_block_num(&proposed.summary).map(|block| block.as_u32()),
            expected_delta.map(|delta| proposed.summary.block_number().as_u32() + delta),
        );
    }
}

type FamilyBuilder = Box<dyn FnOnce(Vec<Word>) -> TransactionType>;

#[tokio::test]
async fn the_signer_set_and_payment_families_carry_both_bounds_and_reproduce() {
    let asset = miden_protocol::asset::FungibleAsset::mock(1);
    let families: [(&str, AccountShape, FamilyBuilder); 3] = [
        (
            "remove_signer",
            AccountShape::TwoSigners,
            Box::new(|signers| TransactionType::RemoveCosigner {
                commitment: signers[1],
            }),
        ),
        (
            "change_threshold",
            AccountShape::TwoSigners,
            Box::new(|signers| TransactionType::UpdateSigners {
                new_threshold: 2,
                signer_commitments: signers,
            }),
        ),
        (
            "p2id",
            AccountShape::Funded,
            Box::new(move |_| TransactionType::P2ID {
                recipient: super::test_support::test_wallet(201).id(),
                faucet_id: asset.unwrap_fungible().faucet_id(),
                amount: 1,
                note_type: miden_protocol::note::NoteType::Public,
                heights: Default::default(),
            }),
        ),
    ];
    for (family, shape, transaction_type) in families {
        let dir = tempfile::tempdir().unwrap();
        let mut proposed = propose_on(
            dir.path(),
            ProposalExecutionMode::GuardianExecutable,
            shape,
            transaction_type,
        )
        .await;
        assert_guardian_executable(family, &mut proposed).await;
    }
}

async fn assert_guardian_executable(family: &str, proposed: &mut Proposed) {
    assert_names_its_base(family, proposed);
    let summary = &proposed.summary;
    assert_eq!(
        summary.expiration_delta(),
        GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA.get(),
        "{family}: the transaction expiration is signed"
    );
    assert_eq!(
        summary_approval_expiration_block_num(summary).map(|block| block.as_u32()),
        Some(summary.block_number().as_u32() + GUARDIAN_EXECUTABLE_APPROVAL_EXPIRATION_DELTA.get()),
        "{family}: the approval expiration is signed"
    );
    let envelope: TransactionRequestEnvelope =
        serde_json::from_value(proposed.payload["transaction_request"].clone())
            .unwrap_or_else(|e| panic!("{family}: no stored request: {e}"));
    let bytes = envelope.verified_bytes().unwrap();
    let account_id = proposed.client.require_account().unwrap().id();
    let reproduced = execute_for_summary_at_tip(
        &mut proposed.client.miden_client,
        account_id,
        deserialize_transaction_request(&bytes).unwrap(),
    )
    .await
    .unwrap_or_else(|e| panic!("{family}: the stored request does not execute: {e}"));
    assert_eq!(
        reproduced.to_commitment(),
        summary.to_commitment(),
        "{family}: the stored request reproduces the signed summary"
    );
}

#[tokio::test]
async fn the_same_effects_in_the_two_modes_are_different_proposals() {
    let (self_dir, guardian_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let self_executed = propose(self_dir.path(), ProposalExecutionMode::SelfExecuted).await;
    let guardian = propose(
        guardian_dir.path(),
        ProposalExecutionMode::GuardianExecutable,
    )
    .await;
    assert_ne!(
        self_executed.summary.to_commitment(),
        guardian.summary.to_commitment()
    );
}

struct PinnedProposal {
    api: Arc<miden_client::testing::mock::MockRpcApi>,
    account: miden_protocol::account::Account,
    note: miden_protocol::note::Note,
    signer_commitment: Word,
    cosigner_keystore: Arc<dyn KeyManager>,
    payload: serde_json::Value,
    summary: TransactionSummary,
    request_bytes: Vec<u8>,
}

/// A 1-of-2 account's Guardian-executable consume-notes proposal of one private note, as its
/// proposer pushed it, with the other signer's key for cosigning.
async fn pinned_consume_proposal(dir: &std::path::Path) -> PinnedProposal {
    use miden_protocol::note::NoteType;
    use miden_protocol::transaction::RawOutputNote;

    use miden_confidential_contracts::multisig_guardian::{
        MultisigGuardianBuilder, MultisigGuardianConfig,
    };

    let keystore: Arc<dyn KeyManager> = Arc::new(GuardianKeyStore::generate());
    let cosigner_keystore: Arc<dyn KeyManager> = Arc::new(GuardianKeyStore::generate());
    let account = MultisigGuardianBuilder::new(MultisigGuardianConfig::new(
        1,
        vec![keystore.commitment(), cosigner_keystore.commitment()],
        Word::from([9u32, 9, 9, 9]),
    ))
    .with_seed([62; 32])
    .build()
    .unwrap();
    let note = super::test_support::p2id_note_for(&account, 11, NoteType::Private);
    let api = chain_with_notes(vec![RawOutputNote::Full(note.clone())]);

    let (mut proposer, _store) =
        offline_client_parts_with_keystore(dir, api.clone(), None, keystore.clone()).await;
    proposer.set_node_rpc_client(api.clone());
    proposer
        .add_or_update_account(&account, true)
        .await
        .unwrap();
    proposer.account = Some(MultisigAccount::new(account.clone()));
    proposer.miden_client.sync_state().await.unwrap();
    proposer.execution_mode = ProposalExecutionMode::GuardianExecutable;
    let node_rpc = proposer.node_rpc_client();
    crate::transaction::ensure_notes_authenticated(
        &mut proposer.miden_client,
        &node_rpc,
        std::slice::from_ref(&note),
    )
    .await
    .unwrap();

    let guardian = MockGuardianService::default();
    let handle = guardian.handle();
    let endpoint = start_mock_server(guardian).await.unwrap();
    handle.set_persistent_get_state(registered_state(&account));
    proposer
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    let _ = proposer
        .propose_transaction(TransactionType::consume_notes(vec![note.id()]))
        .await;
    let pushed = handle.pushed_proposals();
    assert_eq!(pushed.len(), 1, "the proposal was pushed once");
    let payload: serde_json::Value = serde_json::from_str(&pushed[0].delta_payload).unwrap();
    let summary = TransactionSummary::from_json(&payload["tx_summary"]).unwrap();
    let envelope: TransactionRequestEnvelope =
        serde_json::from_value(payload["transaction_request"].clone()).unwrap();
    let request_bytes = envelope.verified_bytes().unwrap();
    PinnedProposal {
        api,
        account,
        note,
        signer_commitment: keystore.commitment(),
        cosigner_keystore,
        payload,
        summary,
        request_bytes,
    }
}

/// A Guardian-executable consume-notes proposal pins every note with its inclusion proof, so a
/// party whose store has never seen the notes, which is Guardian's position, reproduces the
/// signed summary from the stored request alone, at its own later tip.
#[tokio::test]
async fn a_pinned_consume_request_reproduces_on_a_store_that_never_saw_the_notes() {
    let dir = tempfile::tempdir().unwrap();
    let proposed = pinned_consume_proposal(dir.path()).await;

    proposed.api.advance_blocks(3);
    let executor_dir = tempfile::tempdir().unwrap();
    let (mut executor, _store) = offline_client_parts_with_keystore(
        executor_dir.path(),
        proposed.api.clone(),
        None,
        Arc::new(GuardianKeyStore::generate()),
    )
    .await;
    executor
        .add_or_update_account(&proposed.account, true)
        .await
        .unwrap();
    executor.miden_client.sync_state().await.unwrap();
    assert!(
        executor
            .miden_client
            .get_input_note(proposed.note.id())
            .await
            .unwrap()
            .is_none(),
        "the executing store has never seen the note"
    );

    let reproduced = execute_for_summary_at_tip(
        &mut executor.miden_client,
        proposed.account.id(),
        deserialize_transaction_request(&proposed.request_bytes).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(reproduced.to_commitment(), proposed.summary.to_commitment());
}

/// A fresh self-executed cosigner of `proposed`'s account, talking to a mock GUARDIAN that
/// serves `payload` as the account's one pending proposal.
async fn cosigner_served(
    proposed: &PinnedProposal,
    payload: &serde_json::Value,
) -> (
    MultisigClient,
    tempfile::TempDir,
    Arc<miden_client_sqlite_store::SqliteStore>,
) {
    let (cosigner, dir, store, _handle) =
        cosigner_served_by(proposed, payload, MockGuardianService::default()).await;
    (cosigner, dir, store)
}

/// [`cosigner_served`] against `guardian`, returning its handle too.
async fn cosigner_served_by(
    proposed: &PinnedProposal,
    payload: &serde_json::Value,
    guardian: MockGuardianService,
) -> (
    MultisigClient,
    tempfile::TempDir,
    Arc<miden_client_sqlite_store::SqliteStore>,
    MockGuardianHandle,
) {
    let served = || {
        super::test_support::pending_proto_delta(
            &proposed.account,
            1,
            payload.to_string(),
            &crate::transaction::word_to_hex(&proposed.signer_commitment),
        )
    };
    let guardian =
        guardian.with_sign_delta_proposal(Ok(guardian_client::SignDeltaProposalResponse {
            success: true,
            message: String::new(),
            delta: Some(served()),
        }));
    let handle = guardian.handle();
    let endpoint = start_mock_server(guardian).await.unwrap();
    handle.set_persistent_get_state(registered_state(&proposed.account));
    handle.set_persistent_get_delta_proposals(guardian_client::GetDeltaProposalsResponse {
        success: true,
        message: String::new(),
        proposals: vec![served()],
    });
    handle.set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(served()),
    });

    proposed.api.advance_blocks(5);
    let cosigner_dir = tempfile::tempdir().unwrap();
    let (mut cosigner, store) = offline_client_parts_with_keystore(
        cosigner_dir.path(),
        proposed.api.clone(),
        None,
        proposed.cosigner_keystore.clone(),
    )
    .await;
    cosigner.set_node_rpc_client(proposed.api.clone());
    cosigner
        .set_guardian_endpoint(&endpoint, false)
        .await
        .unwrap();
    cosigner
        .add_or_update_account(&proposed.account, true)
        .await
        .unwrap();
    cosigner.account = Some(MultisigAccount::new(proposed.account.clone()));
    cosigner.miden_client.sync_state().await.unwrap();
    (cosigner, cosigner_dir, store, handle)
}

/// A self-executed cosigner lists, verifies and exports a Guardian-executable proposal exactly as
/// it would any other: its rebuild takes the transaction expiration from the signed summary.
#[tokio::test]
async fn a_default_cosigner_lists_verifies_signs_and_exports_a_guardian_executable_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let proposed = pinned_consume_proposal(dir.path()).await;
    let proposal_id = proposed.summary.to_commitment().to_hex();
    let (mut cosigner, _cosigner_dir, _store) = cosigner_served(&proposed, &proposed.payload).await;
    assert_eq!(
        cosigner.execution_mode(),
        ProposalExecutionMode::SelfExecuted
    );

    let proposals = cosigner
        .list_proposals()
        .await
        .expect("the strict listing verifies a Guardian-executable proposal");
    assert_eq!(proposals.len(), 1);
    assert!(
        proposals[0].id.eq_ignore_ascii_case(&proposal_id),
        "{} vs {proposal_id}",
        proposals[0].id
    );
    assert!(proposals[0].is_verified(), "{:?}", proposals[0]);
    assert!(
        cosigner
            .known_proposals
            .admit(proposed.account.id(), &proposals[0].id,)
            .is_ok(),
        "a listed proposal is held for a GUARDIAN execution request"
    );

    let signed = cosigner
        .sign_proposal(&proposals[0].id)
        .await
        .expect("a default cosigner signs a Guardian-executable proposal");
    assert_eq!(signed.id, proposals[0].id);
    assert!(signed.is_verified(), "{signed:?}");

    let exported = cosigner
        .export_proposal_to_string(&proposals[0].id)
        .await
        .unwrap();
    assert!(exported.contains(&proposals[0].id));

    cosigner.known_proposals = crate::local_execution::KnownProposals::default();
    let admit = |cosigner: &MultisigClient| {
        cosigner
            .known_proposals
            .admit(proposed.account.id(), &proposals[0].id)
    };
    assert!(
        matches!(
            admit(&cosigner),
            Err(crate::error::MultisigError::ProposalNotHeldLocally { .. })
        ),
        "a client that never saw the proposal fails closed"
    );
    cosigner
        .import_proposal_from_string(&exported)
        .await
        .expect("the exported proposal imports");
    assert!(
        admit(&cosigner).is_ok(),
        "an imported proposal is held for a GUARDIAN execution request"
    );
}

/// Approvals collected off channel exist only in the exported document, and GUARDIAN executes a
/// proposal only once its stored copy carries a threshold of them, so an imported proposal's
/// approvals reach GUARDIAN before the execution request does.
#[tokio::test]
async fn an_imported_proposal_relays_its_approvals_before_requesting_execution() {
    let dir = tempfile::tempdir().unwrap();
    let proposed = pinned_consume_proposal(dir.path()).await;
    let proposal_id = proposed.summary.to_commitment().to_hex();
    let accepted = guardian_client::ExecutionEnvelope {
        account_id: proposed.account.id().to_string(),
        proposal_id: proposal_id.clone(),
        state: "pending".to_string(),
        error: None,
        delta_nonce: None,
        newly_accepted: true,
        proposal_exists: true,
        ignored_signatures: 0,
        updated_at: "2026-10-07T12:00:00Z".to_string(),
        attempt: 1,
    };
    let (mut cosigner, _cosigner_dir, _store, handle) = cosigner_served_by(
        &proposed,
        &proposed.payload,
        MockGuardianService::default().with_execution(Ok(accepted)),
    )
    .await;

    let listed = cosigner.list_proposals().await.unwrap();
    let document = cosigner
        .export_proposal_to_string(&listed[0].id)
        .await
        .unwrap();
    cosigner.known_proposals = crate::local_execution::KnownProposals::default();
    let mut exported = cosigner
        .import_proposal_from_string(&document)
        .await
        .unwrap();
    cosigner
        .sign_imported_proposal(&mut exported)
        .await
        .unwrap();
    assert!(
        exported.is_ready(),
        "the document carries a threshold of approvals"
    );
    let before = handle.calls().len();

    cosigner
        .request_imported_guardian_execution(&exported)
        .await
        .expect("an imported, threshold-met proposal is sent to GUARDIAN");

    let calls = handle.calls()[before..].to_vec();
    let relayed = calls.iter().position(|call| call == "sign_delta_proposal");
    let executed = calls
        .iter()
        .position(|call| call == "execute_delta_proposal");
    assert!(
        matches!((relayed, executed), (Some(relayed), Some(executed)) if relayed < executed),
        "the approvals are relayed before execution is requested: {calls:?}"
    );
}

/// An imported proposal whose transaction is recorded as pending had its approvals relayed
/// before the recording, and the account already reflects its changes, so a retry asks again
/// without counting the document's approvals against the account or relaying them.
#[tokio::test]
async fn an_imported_retry_of_a_recorded_proposal_relays_and_counts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let proposed = pinned_consume_proposal(dir.path()).await;
    let proposal_id = proposed.summary.to_commitment().to_hex();
    let accepted = guardian_client::ExecutionEnvelope {
        account_id: proposed.account.id().to_string(),
        proposal_id: proposal_id.clone(),
        state: "pending".to_string(),
        error: None,
        delta_nonce: None,
        newly_accepted: true,
        proposal_exists: true,
        ignored_signatures: 0,
        updated_at: "2026-10-07T12:00:00Z".to_string(),
        attempt: 1,
    };
    let (mut cosigner, _cosigner_dir, _store, handle) = cosigner_served_by(
        &proposed,
        &proposed.payload,
        MockGuardianService::default()
            .with_execution(Ok(accepted.clone()))
            .with_execution(Ok(accepted)),
    )
    .await;
    let listed = cosigner.list_proposals().await.unwrap();
    let document = cosigner
        .export_proposal_to_string(&listed[0].id)
        .await
        .unwrap();
    cosigner.known_proposals = crate::local_execution::KnownProposals::default();
    let mut exported = cosigner
        .import_proposal_from_string(&document)
        .await
        .unwrap();
    cosigner
        .sign_imported_proposal(&mut exported)
        .await
        .unwrap();
    cosigner
        .request_imported_guardian_execution(&exported)
        .await
        .unwrap();
    assert!(
        cosigner
            .pending_execution_transaction_id(&proposal_id)
            .await
            .unwrap()
            .is_some(),
        "the first request recorded the transaction"
    );
    exported.signatures.clear();
    let before = handle.calls().len();

    cosigner
        .request_imported_guardian_execution(&exported)
        .await
        .expect("a retry of a recorded proposal is sent to GUARDIAN");

    let calls = handle.calls()[before..].to_vec();
    assert!(
        calls.iter().any(|call| call == "execute_delta_proposal")
            && !calls.iter().any(|call| call == "sign_delta_proposal"),
        "the retry relays nothing and requests execution: {calls:?}"
    );
}

/// A listed proposal whose metadata does not reproduce its signed summary is listed with the
/// failure but not held, so a GUARDIAN execution request for it fails closed.
#[tokio::test]
async fn a_listed_proposal_that_fails_verification_is_not_held() {
    let dir = tempfile::tempdir().unwrap();
    let proposed = pinned_consume_proposal(dir.path()).await;
    let mut tampered = proposed.payload.clone();
    tampered["metadata"]["salt"] =
        serde_json::Value::String(crate::transaction::word_to_hex(&Word::from([
            1u32, 2, 3, 4,
        ])));
    let (mut cosigner, _cosigner_dir, _store) = cosigner_served(&proposed, &tampered).await;
    cosigner.execution_mode = ProposalExecutionMode::GuardianExecutable;

    let proposals = cosigner
        .list_proposals()
        .await
        .expect("a failed verification is reported on the proposal, not by the listing");
    assert_eq!(proposals.len(), 1);
    assert!(
        matches!(
            proposals[0].verification,
            crate::proposal::ProposalVerification::Failed { .. }
        ),
        "{:?}",
        proposals[0].verification
    );

    let requested = cosigner.request_guardian_execution(&proposals[0].id).await;
    assert!(
        matches!(
            requested,
            Err(crate::error::MultisigError::ProposalNotHeldLocally { .. })
        ),
        "{requested:?}"
    );
}

mod local_execution {
    use guardian_client::ExecutionEnvelope;
    use miden_protocol::account::AccountId;
    use miden_protocol::note::NoteType;

    use super::*;
    use crate::error::MultisigError;
    use crate::local_execution::LocalExecutionReason;
    use crate::proposal::P2ideHeights;

    const PROPOSAL_ID: &str = "0xabc123";

    struct Requester {
        client: MultisigClient,
        handle: MockGuardianHandle,
        account_id: AccountId,
        _dir: tempfile::TempDir,
    }

    impl Requester {
        async fn start() -> Self {
            Self::answering(Ok).await
        }

        /// A requester whose GUARDIAN answers an execution request with what `answer` makes of
        /// an accepted execution.
        async fn answering(
            answer: impl FnOnce(ExecutionEnvelope) -> Result<ExecutionEnvelope, tonic::Status>,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let keystore: Arc<dyn KeyManager> = Arc::new(GuardianKeyStore::generate());
            let account = multisig_account(keystore.commitment(), Word::from([9u32, 9, 9, 9]), 71);
            let (mut client, _store) = offline_client_parts_with_keystore(
                dir.path(),
                chain_with_notes(vec![]),
                None,
                keystore,
            )
            .await;
            client.account = Some(MultisigAccount::new(account.clone()));
            client.execution_mode = ProposalExecutionMode::GuardianExecutable;

            let accepted = ExecutionEnvelope {
                account_id: account.id().to_string(),
                proposal_id: PROPOSAL_ID.to_string(),
                state: "pending".to_string(),
                error: None,
                delta_nonce: None,
                newly_accepted: true,
                proposal_exists: true,
                ignored_signatures: 0,
                updated_at: "2026-10-07T12:00:00Z".to_string(),
                attempt: 1,
            };
            let guardian = MockGuardianService::default().with_execution(answer(accepted));
            let handle = guardian.handle();
            let endpoint = start_mock_server(guardian).await.unwrap();
            client
                .set_guardian_endpoint(&endpoint, false)
                .await
                .unwrap();
            Self {
                client,
                handle,
                account_id: account.id(),
                _dir: dir,
            }
        }

        fn holding(mut self, transaction_type: TransactionType) -> Self {
            self.client.known_proposals.hold(
                self.account_id,
                PROPOSAL_ID,
                crate::local_execution::LocalExecutionReason::of(&transaction_type),
                empty_transaction(self.account_id),
            );
            self
        }

        async fn request(&mut self) -> crate::error::Result<guardian_client::ProposalExecution> {
            self.client.request_guardian_execution(PROPOSAL_ID).await
        }

        fn guardian_was_asked(&self) -> bool {
            self.handle
                .calls()
                .iter()
                .any(|call| call == "execute_delta_proposal")
        }
    }

    /// A request whose answer was lost, with nothing recorded, returns its own error rather than
    /// an in-doubt one.
    #[tokio::test]
    async fn a_lost_request_with_nothing_recorded_returns_its_error() {
        let mut requester =
            Requester::answering(|_| Err(tonic::Status::unavailable("connection reset")))
                .await
                .holding(p2id(NoteType::Public));
        let outcome = requester.request().await;
        match outcome {
            Err(MultisigError::GuardianExecutionInDoubt { .. }) | Ok(_) => {
                panic!("expected the request's error, got {outcome:?}")
            }
            Err(error) => assert!(error.to_string().contains("connection reset"), "{error}"),
        }
    }

    fn p2id(note_type: NoteType) -> TransactionType {
        let faucet = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();
        TransactionType::P2ID {
            recipient: faucet,
            faucet_id: faucet,
            amount: 1,
            note_type,
            heights: P2ideHeights::default(),
        }
    }

    fn switch_guardian() -> TransactionType {
        TransactionType::SwitchGuardian {
            new_endpoint: "http://new-guardian.example".to_string(),
            new_commitment: Word::from([1u32, 2, 3, 4]),
        }
    }

    fn assert_local(
        outcome: crate::error::Result<guardian_client::ProposalExecution>,
        expected: LocalExecutionReason,
    ) {
        match outcome {
            Err(MultisigError::LocalExecutionRequired {
                proposal_id,
                reason,
            }) => {
                assert_eq!(proposal_id, PROPOSAL_ID);
                assert_eq!(reason, expected);
            }
            other => panic!("expected LocalExecutionRequired({expected}), got {other:?}"),
        }
    }

    #[test]
    fn the_only_reason_is_a_switch() {
        assert_eq!(
            LocalExecutionReason::of(&switch_guardian()),
            Some(LocalExecutionReason::SwitchGuardian)
        );
        assert_eq!(LocalExecutionReason::of(&p2id(NoteType::Private)), None);
        assert_eq!(LocalExecutionReason::of(&p2id(NoteType::Public)), None);
        assert_eq!(
            LocalExecutionReason::of(&TransactionType::AddCosigner {
                new_commitment: Word::from([1u32, 1, 1, 1]),
                scheme: None,
            }),
            None
        );
        assert_eq!(LocalExecutionReason::of(&TransactionType::Custom), None);
        assert_eq!(
            LocalExecutionReason::SwitchGuardian.as_str(),
            "switch_guardian"
        );
        assert_eq!(LocalExecutionReason::parse("private_note"), None);
    }

    #[test]
    fn the_error_says_to_execute_locally_and_names_the_reason() {
        let message = MultisigError::LocalExecutionRequired {
            proposal_id: PROPOSAL_ID.to_string(),
            reason: LocalExecutionReason::SwitchGuardian,
        }
        .to_string();
        assert_eq!(
            message,
            format!(
                "proposal {PROPOSAL_ID} must be executed locally, not by GUARDIAN: {}",
                LocalExecutionReason::SwitchGuardian.description()
            )
        );
    }

    #[tokio::test]
    async fn a_switch_is_refused() {
        let mut requester = Requester::start().await.holding(switch_guardian());
        assert_local(
            requester.request().await,
            LocalExecutionReason::SwitchGuardian,
        );
        assert!(!requester.guardian_was_asked());
    }

    /// A switch carries no stored request, so a GUARDIAN reached without the local check answers
    /// `GUARDIAN_PROPOSAL_MISSING_TRANSACTION_REQUEST`. The SDK never lets that answer through:
    /// it refuses the switch as a local execution before GUARDIAN is contacted.
    #[tokio::test]
    async fn a_switch_is_refused_locally_before_guardian_could_answer_missing_request() {
        let mut requester = Requester::answering(|_| {
            Err(tonic::Status::with_details(
                tonic::Code::FailedPrecondition,
                "refused",
                serde_json::json!({
                    "code": "GUARDIAN_PROPOSAL_MISSING_TRANSACTION_REQUEST",
                    "message": "This transaction wasn't created for Guardian to execute.",
                    "meta": { "retryable": false }
                })
                .to_string()
                .into_bytes()
                .into(),
            ))
        })
        .await
        .holding(switch_guardian());
        assert_local(
            requester.request().await,
            LocalExecutionReason::SwitchGuardian,
        );
        assert!(!requester.guardian_was_asked());
    }

    #[tokio::test]
    async fn a_private_p2id_is_sent() {
        let mut requester = Requester::start().await.holding(p2id(NoteType::Private));
        let execution = requester.request().await.unwrap();
        assert!(execution.newly_accepted);
        assert!(requester.guardian_was_asked());
    }

    #[tokio::test]
    async fn a_public_p2id_is_sent() {
        let mut requester = Requester::start().await.holding(p2id(NoteType::Public));
        requester.request().await.unwrap();
        assert!(requester.guardian_was_asked());
    }

    #[tokio::test]
    async fn other_types_are_sent() {
        let mut requester =
            Requester::start()
                .await
                .holding(TransactionType::UpdateProcedureThreshold {
                    procedure: ProcedureName::ReceiveAsset,
                    new_threshold: 1,
                });
        requester.request().await.unwrap();
        assert!(requester.guardian_was_asked());
    }

    #[tokio::test]
    async fn the_proposal_id_matches_without_its_prefix_or_case() {
        let mut requester = Requester::start().await.holding(p2id(NoteType::Public));
        requester
            .client
            .request_guardian_execution("ABC123")
            .await
            .unwrap();
        assert!(requester.guardian_was_asked());
    }

    #[tokio::test]
    async fn a_proposal_this_client_does_not_hold_fails_closed_without_asking_guardian() {
        let mut requester = Requester::start().await;
        match requester.request().await {
            Err(MultisigError::ProposalNotHeldLocally { proposal_id }) => {
                assert_eq!(proposal_id, PROPOSAL_ID)
            }
            other => panic!("expected ProposalNotHeldLocally, got {other:?}"),
        }
        assert!(!requester.guardian_was_asked());
    }

    #[tokio::test]
    async fn a_proposal_held_for_another_account_fails_closed() {
        let mut requester = Requester::start().await;
        let other = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();
        requester
            .client
            .known_proposals
            .hold(other, PROPOSAL_ID, None, empty_transaction(other));
        assert!(matches!(
            requester.request().await,
            Err(MultisigError::ProposalNotHeldLocally { .. })
        ));
        assert!(!requester.guardian_was_asked());
    }
}

/// The abandon names the proposal's transaction as well as the nonce, so a GUARDIAN execution
/// that took the nonce is never mistaken for it.
#[tokio::test]
async fn an_abandon_names_the_proposal_it_releases() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, handle, _signers) = proposing_client(
        dir.path(),
        ProposalExecutionMode::default(),
        AccountShape::OneSigner,
        MockGuardianService::default(),
    )
    .await;

    client.abandon_candidate(1, "0xabc").await.unwrap();

    let requests = handle.abandon_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].nonce, 1);
    assert_eq!(requests[0].proposal_id, "0xabc");
}

/// Commitments compare ignoring hex case: the abandoned delta stays itself whatever case
/// GUARDIAN spells its commitment in.
#[tokio::test]
async fn abandon_status_compares_commitments_ignoring_case() {
    use guardian_client::delta_status::Status as ProtoStatus;
    let dir = tempfile::tempdir().unwrap();
    let (mut client, _handle, _signers) = proposing_client(
        dir.path(),
        ProposalExecutionMode::default(),
        AccountShape::OneSigner,
        MockGuardianService::default().with_get_delta(Ok(guardian_client::GetDeltaResponse {
            success: true,
            message: String::new(),
            delta: Some(guardian_client::DeltaObject {
                nonce: 1,
                new_commitment: "0xABCDEF".to_string(),
                status: Some(guardian_client::DeltaStatus {
                    status: Some(ProtoStatus::CanonicalAt("2026-01-01T00:00:00Z".to_string())),
                    discard_reason: String::new(),
                    retain_reason: String::new(),
                }),
                ..Default::default()
            }),
        })),
    )
    .await;

    assert_eq!(
        client.abandon_status(1, "0xabcdef").await.unwrap(),
        super::AbandonStatus::Landed
    );
}

/// A threshold change drafted for `client`'s account, with `client`'s key as its proposer.
async fn draft_on(client: &mut MultisigClient) -> crate::transaction::ProposalDraft {
    let account = client.require_account().unwrap().clone();
    let node_rpc = client.node_rpc_client();
    crate::transaction::ProposalBuilder::new(TransactionType::UpdateProcedureThreshold {
        procedure: ProcedureName::ReceiveAsset,
        new_threshold: 1,
    })
    .with_execution_mode(client.execution_mode)
    .draft(
        &mut client.miden_client,
        &node_rpc,
        &account,
        client.key_manager.as_ref(),
    )
    .await
    .unwrap()
}

/// A check answers for exactly the proposal a push would create: same nonce, same payload, and
/// no approval, since nothing a check sends is stored.
#[tokio::test]
async fn a_check_sends_the_payload_a_push_sends_without_the_signature() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, handle, _signers) = proposing_client(
        dir.path(),
        ProposalExecutionMode::GuardianExecutable,
        AccountShape::OneSigner,
        MockGuardianService::default(),
    )
    .await;
    let draft = draft_on(&mut client).await;
    let mut guardian = client.create_authenticated_guardian_client().await.unwrap();

    let check = draft.check(&mut guardian).await.unwrap();
    assert!(!check.complete);
    assert!(
        handle.pushed_proposals().is_empty(),
        "a check creates nothing"
    );
    let _ = draft.push(&mut guardian, client.key_manager.as_ref()).await;

    let checked = &handle.checked_proposals()[0];
    let pushed = &handle.pushed_proposals()[0];
    assert_eq!(checked.nonce, pushed.nonce);
    let checked: serde_json::Value = serde_json::from_str(&checked.delta_payload).unwrap();
    let mut pushed: serde_json::Value = serde_json::from_str(&pushed.delta_payload).unwrap();
    assert!(
        checked.get("signatures").is_none(),
        "a check carries no approval"
    );
    let signatures = pushed
        .as_object_mut()
        .unwrap()
        .remove("signatures")
        .expect("a push carries the proposer's approval");
    assert_eq!(signatures.as_array().unwrap().len(), 1);
    assert_eq!(checked, pushed);
}

/// A Guardian-executable proposal's signed summary is recorded as a pending transaction that
/// moves the store's account to the proposal's nonce, is found again by its proposal's ID, and is
/// rolled back by it.
#[tokio::test]
async fn a_pending_guardian_execution_is_recorded_and_rolled_back_from_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, _handle, transaction, before) =
        pending_execution_on_its_pinned_base(dir.path()).await;

    let recorded = client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap()
        .expect("recorded");
    assert_eq!(
        stored_account(&client, before.id())
            .await
            .nonce()
            .as_canonical_u64(),
        transaction.nonce
    );
    assert_eq!(
        client.require_account().unwrap().commitment(),
        stored_account(&client, before.id()).await.to_commitment(),
        "the client's account follows the recorded transaction"
    );
    assert_eq!(
        pending_id(&client, PENDING_PROPOSAL_ID).await,
        Some(recorded)
    );

    assert!(
        client
            .discard_pending_execution(PENDING_PROPOSAL_ID)
            .await
            .unwrap()
    );
    assert_eq!(
        stored_account(&client, before.id()).await.to_commitment(),
        before.to_commitment()
    );
    assert_eq!(
        client.require_account().unwrap().commitment(),
        before.to_commitment(),
        "the client's account follows the rollback"
    );
    assert_eq!(pending_id(&client, PENDING_PROPOSAL_ID).await, None);
    assert!(
        !client
            .discard_pending_execution(PENDING_PROPOSAL_ID)
            .await
            .unwrap(),
        "a rolled back transaction is no longer pending"
    );
}

/// An account that already reflects the proposal's nonce is not recorded again, without GUARDIAN
/// being asked for the proposal's pinned base.
#[tokio::test]
async fn an_account_at_the_proposals_nonce_is_not_recorded_or_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, handle, mut transaction, before) =
        pending_execution_on_its_pinned_base(dir.path()).await;
    transaction.nonce = before.nonce().as_canonical_u64();
    let asked = handle
        .calls()
        .iter()
        .filter(|call| *call == "get_delta_proposal")
        .count();

    assert_eq!(
        client
            .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        handle
            .calls()
            .iter()
            .filter(|call| *call == "get_delta_proposal")
            .count(),
        asked
    );
}

/// Another proposal's pending transaction is never found or rolled back under a proposal's ID,
/// even when the two share their notes and expiration.
#[tokio::test]
async fn a_pending_transaction_is_found_and_rolled_back_only_by_its_own_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, _handle, transaction, before) =
        pending_execution_on_its_pinned_base(dir.path()).await;
    client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap()
        .expect("recorded");

    assert_eq!(pending_id(&client, "0xcompeting").await, None);
    assert!(
        !client
            .discard_pending_execution("0xcompeting")
            .await
            .unwrap()
    );
    assert_eq!(
        stored_account(&client, before.id())
            .await
            .nonce()
            .as_canonical_u64(),
        transaction.nonce
    );
}

/// A kept ID whose transaction the store no longer holds as pending finds nothing, even while
/// another proposal's transaction is pending, and is forgotten.
#[tokio::test]
async fn a_kept_id_of_a_transaction_no_longer_pending_finds_nothing_and_is_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, _handle, transaction, before) =
        pending_execution_on_its_pinned_base(dir.path()).await;
    client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap()
        .expect("recorded");
    let key = super::pending_execution::pending_execution_key(before.id(), "0xstale");
    let gone = miden_protocol::transaction::TransactionId::new(
        Word::from([9u32, 9, 9, 9]),
        Word::from([9u32, 9, 9, 9]),
        Word::from([9u32, 9, 9, 9]),
        Word::from([9u32, 9, 9, 9]),
    );
    client
        .miden_client
        .set_setting(key.clone(), gone)
        .await
        .unwrap();

    assert_eq!(pending_id(&client, "0xstale").await, None);
    assert_eq!(
        client
            .miden_client
            .get_setting::<miden_protocol::transaction::TransactionId>(key)
            .await
            .unwrap(),
        None
    );
}

/// A proposal GUARDIAN pinned to a state the store's account is not at is not recorded: the
/// summary would not apply as executed.
#[tokio::test]
async fn a_pending_guardian_execution_is_not_recorded_off_its_pinned_base() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, handle, transaction, before) =
        pending_execution_on_its_pinned_base(dir.path()).await;
    let mut pinned = super::test_support::pending_proto_delta(&before, 1, String::new(), "0x01");
    pinned.prev_commitment = word_to_hex(&Word::from([7u32, 7, 7, 7]));
    handle.set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(pinned),
    });

    assert_eq!(
        client
            .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        stored_account(&client, before.id()).await.to_commitment(),
        before.to_commitment()
    );
}

const PENDING_PROPOSAL_ID: &str = "0xpending";

/// The transaction of a held proposal the client never records as pending: an empty summary at
/// nonce 0.
fn empty_transaction(
    account_id: miden_protocol::account::AccountId,
) -> crate::local_execution::HeldTransaction {
    use miden_protocol::Felt;
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::account::{AccountCodePatch, AccountStoragePatch};
    use miden_protocol::block::BlockNumber;
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionSummary, TransactionSummaryUserParams,
    };

    let delta = AccountDelta::new(
        account_id,
        AccountStoragePatch::default(),
        AccountVaultDelta::default(),
        AccountCodePatch::default(),
        Felt::ZERO,
    )
    .expect("an empty delta is valid");
    crate::local_execution::HeldTransaction {
        metadata_fingerprint: String::new(),
        nonce: 0,
        tx_summary: TransactionSummary::new(
            delta,
            InputNotes::new(Vec::new()).expect("no input notes are valid"),
            RawOutputNotes::new(Vec::new()).expect("no output notes are valid"),
            BlockNumber::from(0u32),
            Word::default(),
            0,
            TransactionSummaryUserParams::new([Felt::ZERO; 6]),
        ),
    }
}

async fn pending_id(
    client: &MultisigClient,
    proposal_id: &str,
) -> Option<miden_protocol::transaction::TransactionId> {
    client
        .pending_execution_transaction_id(proposal_id)
        .await
        .unwrap()
}

/// What a held proposal's failed execution request left: its outcome, the store's account nonce
/// after it, the nonce the proposal moves the account to, the one it started at, and the pending
/// transaction still held for it.
struct FailedRequest {
    outcome: crate::error::Result<guardian_client::ProposalExecution>,
    after: u64,
    proposed: u64,
    before: u64,
    pending: Option<miden_protocol::transaction::TransactionId>,
}

/// A held proposal whose execution request fails as `request` does.
async fn failed_request(request: tonic::Status) -> FailedRequest {
    failed_request_pinned(request, |_| {}).await
}

async fn failed_request_pinned(
    request: tonic::Status,
    pin: impl FnOnce(&mut guardian_client::DeltaObject),
) -> FailedRequest {
    let dir = tempfile::tempdir().unwrap();
    let guardian = MockGuardianService::default().with_execution(Err(request));
    let (mut client, handle, transaction, before) =
        pending_execution_served_by(dir.path(), guardian).await;
    let mut pinned = super::test_support::pending_proto_delta(&before, 1, String::new(), "0x01");
    pin(&mut pinned);
    handle.set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(pinned),
    });
    client
        .known_proposals
        .hold(before.id(), PENDING_PROPOSAL_ID, None, transaction.clone());
    let outcome = client.request_guardian_execution(PENDING_PROPOSAL_ID).await;
    FailedRequest {
        outcome,
        after: stored_account(&client, before.id())
            .await
            .nonce()
            .as_canonical_u64(),
        proposed: transaction.nonce,
        before: before.nonce().as_canonical_u64(),
        pending: pending_id(&client, PENDING_PROPOSAL_ID).await,
    }
}

fn guardian_refusal(code: tonic::Code, guardian_code: &str) -> tonic::Status {
    tonic::Status::with_details(
        code,
        "refused",
        serde_json::json!({ "code": guardian_code, "message": guardian_code, "meta": { "retryable": false } })
            .to_string()
            .into_bytes()
            .into(),
    )
}

fn execution_envelope(state: &str, delta_nonce: Option<u64>) -> ExecutionEnvelope {
    attempt_envelope(state, delta_nonce, 1)
}

fn attempt_envelope(state: &str, delta_nonce: Option<u64>, attempt: u32) -> ExecutionEnvelope {
    ExecutionEnvelope {
        account_id: String::new(),
        proposal_id: PENDING_PROPOSAL_ID.to_string(),
        state: state.to_string(),
        error: (state == "failed").then(|| guardian_client::ExecutionError {
            code: "GUARDIAN_EXECUTION_SUBMISSION_REJECTED".to_string(),
            message: "the node rejected the transaction".to_string(),
            meta_json: None,
        }),
        delta_nonce,
        newly_accepted: false,
        proposal_exists: true,
        ignored_signatures: 0,
        updated_at: "2026-12-15T00:00:00Z".to_string(),
        attempt,
    }
}

fn refused_with(
    outcome: &crate::error::Result<guardian_client::ProposalExecution>,
    expected: &str,
) -> bool {
    matches!(outcome, Err(MultisigError::GuardianExecutionRefused { code, .. }) if code == expected)
}

/// A refusal GUARDIAN answered proves the request started nothing, so it rolls the pending
/// transaction back and returns the refusal.
#[tokio::test]
async fn a_refused_request_rolls_the_pending_transaction_back() {
    let failed = failed_request(guardian_refusal(
        tonic::Code::Aborted,
        "GUARDIAN_EXECUTION_CONFLICT",
    ))
    .await;
    assert!(
        refused_with(&failed.outcome, "GUARDIAN_EXECUTION_CONFLICT"),
        "{:?}",
        failed.outcome
    );
    assert_eq!(failed.after, failed.before);
    assert_eq!(failed.pending, None);
}

/// A retry that records nothing, because an earlier request's pending transaction is still held,
/// keeps that transaction on a refusal and fails in doubt: the earlier execution may still land.
#[tokio::test]
async fn a_refused_retry_keeps_an_earlier_requests_pending_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let guardian = MockGuardianService::default().with_execution(Err(guardian_refusal(
        tonic::Code::NotFound,
        "GUARDIAN_PROPOSAL_NOT_FOUND",
    )));
    let (mut client, _handle, transaction, before) =
        pending_execution_served_by(dir.path(), guardian).await;
    let earlier = client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap()
        .expect("recorded");
    client
        .known_proposals
        .hold(before.id(), PENDING_PROPOSAL_ID, None, transaction.clone());

    let outcome = client.request_guardian_execution(PENDING_PROPOSAL_ID).await;

    match outcome {
        Err(MultisigError::GuardianExecutionInDoubt {
            pending_transaction_id,
            ..
        }) => assert_eq!(pending_transaction_id, earlier),
        other => panic!("expected GuardianExecutionInDoubt, got {other:?}"),
    }
    assert_eq!(
        pending_id(&client, PENDING_PROPOSAL_ID).await,
        Some(earlier)
    );
}

/// A recorded proposal counts as verified while its metadata is the one it was recorded with:
/// the recorded transaction moved the account past the state the proposal is rebuilt on. Other
/// metadata for the same summary is rebuilt, and fails.
#[tokio::test]
async fn a_recorded_proposal_counts_as_verified_only_with_the_metadata_it_was_recorded_with() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, mut proposal, transaction) = recorded_proposal(dir.path()).await;

    client
        .verify_listed_proposal_summary_binding(&mut proposal)
        .await
        .expect("the recorded proposal counts as verified");

    proposal.metadata.new_threshold = Some(2);
    let outcome = client
        .verify_listed_proposal_summary_binding(&mut proposal)
        .await;
    assert!(outcome.is_err(), "other metadata is rebuilt: {outcome:?}");
    assert!(proposal.verification.is_failed());
    assert_ne!(
        proposal.metadata.fingerprint(),
        transaction.metadata_fingerprint
    );
}

/// Recording a proposal's transaction moves the account to the proposal's nonce, but the
/// proposal is still in flight, so both listings keep it.
#[tokio::test]
async fn a_recorded_proposal_stays_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, proposal, _) = recorded_proposal(dir.path()).await;
    assert_eq!(
        client.require_account().unwrap().nonce(),
        proposal.nonce,
        "the account reflects the recorded transaction"
    );

    let listed = client.list_proposals().await.unwrap();
    let (isolated, skipped) = client.list_proposals_isolating_failures().await.unwrap();

    assert!(listed.iter().any(|listed| listed.id == proposal.id));
    assert!(
        isolated.iter().any(|listed| listed.id == proposal.id),
        "{skipped:?}"
    );
}

async fn recorded_proposal(
    dir: &std::path::Path,
) -> (
    MultisigClient,
    crate::proposal::Proposal,
    crate::local_execution::HeldTransaction,
) {
    let proposed = propose_served_by(
        dir,
        ProposalExecutionMode::GuardianExecutable,
        ProposalOptions::default(),
        AccountShape::OneSigner,
        |_| TransactionType::UpdateProcedureThreshold {
            procedure: ProcedureName::ReceiveAsset,
            new_threshold: 1,
        },
        MockGuardianService::default(),
    )
    .await;
    let account_id = proposed.client.require_account().unwrap().id();
    let before = stored_account(&proposed.client, account_id).await;
    proposed
        .handle
        .set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
            success: true,
            message: String::new(),
            proposal: Some(super::test_support::pending_proto_delta(
                &before,
                1,
                String::new(),
                "0x01",
            )),
        });
    let proposal = proposal_of(&proposed, before.nonce().as_canonical_u64() + 1);
    proposed.handle.set_persistent_get_delta_proposals(
        guardian_client::GetDeltaProposalsResponse {
            success: true,
            message: String::new(),
            proposals: vec![super::test_support::pending_proto_delta(
                &before,
                proposal.nonce,
                proposed.payload.to_string(),
                "0x01",
            )],
        },
    );
    let transaction = crate::local_execution::HeldTransaction {
        nonce: proposal.nonce,
        tx_summary: proposal.tx_summary.clone(),
        metadata_fingerprint: proposal.metadata.fingerprint(),
    };
    let mut client = proposed.client;
    client
        .record_pending_execution(&proposal.id, &transaction)
        .await
        .unwrap()
        .expect("recorded");
    (client, proposal, transaction)
}

/// A request whose answer was lost may have started the execution, so it keeps the pending
/// transaction and fails in doubt, naming that transaction and carrying the request's error.
#[tokio::test]
async fn a_lost_request_is_in_doubt() {
    let failed = failed_request(tonic::Status::unavailable("connection reset")).await;
    match failed.outcome {
        Err(MultisigError::GuardianExecutionInDoubt {
            proposal_id,
            pending_transaction_id,
            cause,
        }) => {
            assert_eq!(proposal_id, PENDING_PROPOSAL_ID);
            assert_eq!(Some(pending_transaction_id), failed.pending);
            assert!(cause.to_string().contains("connection reset"), "{cause}");
        }
        other => panic!("expected GuardianExecutionInDoubt, got {other:?}"),
    }
    assert_eq!(failed.after, failed.proposed);
}

/// A server error carrying a GUARDIAN code may come after the execution started, so it is in
/// doubt too.
#[tokio::test]
async fn a_server_error_with_a_guardian_code_is_in_doubt() {
    let failed = failed_request(guardian_refusal(tonic::Code::Internal, "storage_error")).await;
    assert!(
        matches!(
            failed.outcome,
            Err(MultisigError::GuardianExecutionInDoubt { .. })
        ),
        "{:?}",
        failed.outcome
    );
    assert_eq!(failed.after, failed.proposed);
}

/// A busy refusal may come from another request holding the account, so it is in doubt too.
#[tokio::test]
async fn a_busy_refusal_is_in_doubt() {
    let failed = failed_request(guardian_refusal(
        tonic::Code::Aborted,
        "GUARDIAN_EXECUTION_BUSY",
    ))
    .await;
    assert!(
        matches!(
            failed.outcome,
            Err(MultisigError::GuardianExecutionInDoubt { .. })
        ),
        "{:?}",
        failed.outcome
    );
    assert_eq!(failed.after, failed.proposed);
}

/// A request whose pending transaction cannot be recorded, here because the pinned proposal does
/// not read back, still asks GUARDIAN to execute.
#[tokio::test]
async fn a_request_whose_pending_transaction_cannot_be_recorded_still_executes() {
    let failed = failed_request_pinned(
        guardian_refusal(tonic::Code::Aborted, "GUARDIAN_EXECUTION_CONFLICT"),
        |pinned| pinned.account_id = "0xother".to_string(),
    )
    .await;
    assert!(
        refused_with(&failed.outcome, "GUARDIAN_EXECUTION_CONFLICT"),
        "{:?}",
        failed.outcome
    );
    assert_eq!(failed.after, failed.before);
}

/// The public rollback discards the proposal's recorded transaction and restores the account.
#[tokio::test]
async fn discarding_a_pending_execution_restores_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, _handle, transaction, before) =
        pending_execution_on_its_pinned_base(dir.path()).await;
    client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap()
        .expect("recorded");

    assert!(
        client
            .discard_pending_execution(PENDING_PROPOSAL_ID)
            .await
            .unwrap()
    );
    assert_eq!(
        stored_account(&client, before.id()).await.to_commitment(),
        before.to_commitment()
    );
    assert_eq!(pending_id(&client, PENDING_PROPOSAL_ID).await, None);
    assert!(
        !client
            .discard_pending_execution(PENDING_PROPOSAL_ID)
            .await
            .unwrap()
    );
}

/// Where GUARDIAN's canonical head sits relative to the recorded transaction, and whether the
/// chain holds it.
enum Superseding {
    LandedAtItsNonce,
    LandedPastIt,
    Unconfirmed,
}

/// Syncs a client holding a recorded execution from a GUARDIAN whose canonical head holds another
/// commitment, and returns the client, the state that superseded the recorded one, and the
/// recorded transaction's ID.
async fn superseded_execution(
    dir: &std::path::Path,
    superseding: Superseding,
) -> (
    MultisigClient,
    miden_protocol::account::Account,
    Option<miden_protocol::transaction::TransactionId>,
) {
    let (mut client, handle, transaction, before) = pending_execution_on_its_pinned_base(dir).await;
    let recorded = client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap();
    let mut landed = before.clone();
    landed
        .increment_nonce(miden_protocol::Felt::ONE)
        .expect("nonce increments");
    if matches!(superseding, Superseding::LandedPastIt) {
        landed
            .increment_nonce(miden_protocol::Felt::ONE)
            .expect("nonce increments");
    }
    let on_chain = match superseding {
        Superseding::Unconfirmed => before.clone(),
        _ => landed.clone(),
    };
    let chain = miden_client::testing::MockChainBuilder::with_accounts(vec![on_chain])
        .expect("mock chain accepts account")
        .build()
        .expect("mock chain builds");
    client.set_node_rpc_client(Arc::new(miden_client::testing::mock::MockRpcApi::new(
        chain,
    )));
    handle.set_persistent_get_canonical_nonce(guardian_client::GetCanonicalNonceResponse {
        success: true,
        message: String::new(),
        account_id: landed.id().to_string(),
        nonce: landed.nonce().as_canonical_u64(),
        commitment: crate::transaction::word_to_hex(&landed.to_commitment()),
        error_code: String::new(),
    });
    handle.set_persistent_get_state(super::test_support::registered_state(&landed));
    let _ = client.sync_from_guardian().await;
    (client, landed, recorded)
}

/// GUARDIAN's canonical head at the recorded transaction's nonce, held by the chain, means another
/// transaction landed there: the recorded one is rolled back and GUARDIAN's state adopted.
#[tokio::test]
async fn a_recorded_execution_another_transaction_landed_instead_of_is_rolled_back() {
    let dir = tempfile::tempdir().unwrap();
    let (client, landed, _) = superseded_execution(dir.path(), Superseding::LandedAtItsNonce).await;

    assert_eq!(pending_id(&client, PENDING_PROPOSAL_ID).await, None);
    assert_eq!(
        stored_account(&client, landed.id()).await.to_commitment(),
        landed.to_commitment()
    );
}

/// GUARDIAN's canonical head past the recorded transaction's nonce, held by the chain, settles a
/// recorded transaction the chain sync did not commit: it did not land, so it is rolled back.
#[tokio::test]
async fn a_recorded_execution_the_chain_moved_past_without_it_is_rolled_back() {
    let dir = tempfile::tempdir().unwrap();
    let (client, landed, _) = superseded_execution(dir.path(), Superseding::LandedPastIt).await;

    assert_eq!(pending_id(&client, PENDING_PROPOSAL_ID).await, None);
    assert_eq!(
        stored_account(&client, landed.id()).await.to_commitment(),
        landed.to_commitment()
    );
}

/// A GUARDIAN head the chain does not hold proves nothing about the recorded transaction, so it
/// stays pending.
#[tokio::test]
async fn a_recorded_execution_stays_while_the_chain_does_not_hold_guardians_head() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _, recorded) = superseded_execution(dir.path(), Superseding::Unconfirmed).await;

    assert!(recorded.is_some());
    assert_eq!(pending_id(&client, PENDING_PROPOSAL_ID).await, recorded);
}

/// A held proposal requested once per answer in `requested`, GUARDIAN answering each request in
/// turn, then waited on, GUARDIAN reporting its execution failed at attempt `failed`. Returns
/// whether the transaction the first request recorded is still pending after the wait.
async fn waited_after_requests(
    requested: Vec<Result<ExecutionEnvelope, tonic::Status>>,
    failed: u32,
) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let requests = requested.len();
    let guardian = requested
        .into_iter()
        .fold(MockGuardianService::default(), |guardian, answer| {
            guardian.with_execution(answer)
        })
        .with_execution(Ok(attempt_envelope("failed", Some(1), failed)));
    let (mut client, handle, transaction, before) =
        pending_execution_served_by(dir.path(), guardian).await;
    handle.set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
        success: true,
        message: String::new(),
        proposal: Some(super::test_support::pending_proto_delta(
            &before,
            1,
            String::new(),
            "0x01",
        )),
    });
    client
        .known_proposals
        .hold(before.id(), PENDING_PROPOSAL_ID, None, transaction);
    for _ in 0..requests {
        let _ = client.request_guardian_execution(PENDING_PROPOSAL_ID).await;
    }
    assert!(
        pending_id(&client, PENDING_PROPOSAL_ID).await.is_some(),
        "the request recorded the transaction"
    );

    let execution = client
        .wait_for_guardian_execution(PENDING_PROPOSAL_ID, crate::ExecutionWaitOptions::default())
        .await
        .unwrap();

    assert_eq!(execution.state, guardian_client::ExecutionState::Failed);
    pending_id(&client, PENDING_PROPOSAL_ID).await.is_some()
}

/// The wait rolls back the pending transaction once the attempt the request started fails.
#[tokio::test]
async fn the_wait_rolls_back_the_pending_transaction_when_the_requested_attempt_fails() {
    assert!(!waited_after_requests(vec![Ok(attempt_envelope("pending", None, 1))], 1).await);
}

/// A failure of an earlier attempt says nothing about the attempt the request started, whose
/// transaction may still land, so the wait keeps it.
#[tokio::test]
async fn the_wait_keeps_the_pending_transaction_when_an_earlier_attempt_failed() {
    assert!(waited_after_requests(vec![Ok(attempt_envelope("pending", None, 2))], 1).await);
}

/// A request whose answer never arrived leaves no attempt to compare, so the wait keeps the
/// transaction for a later sync or the app.
#[tokio::test]
async fn the_wait_keeps_the_pending_transaction_of_a_request_in_doubt() {
    assert!(waited_after_requests(vec![Err(tonic::Status::unavailable("lost"))], 1).await);
}

/// A retry forgets the attempt the previous request was answered with before it asks, so when
/// its own answer never arrives, a failure of that previous attempt is not taken for its own.
#[tokio::test]
async fn the_wait_keeps_the_pending_transaction_of_a_retry_in_doubt() {
    assert!(
        waited_after_requests(
            vec![
                Ok(attempt_envelope("pending", None, 1)),
                Err(tonic::Status::unavailable("lost")),
            ],
            1,
        )
        .await
    );
}

/// A retry GUARDIAN refused conclusively started nothing, so the attempt the previous request was
/// answered with stays, and its failure rolls the transaction back.
#[tokio::test]
async fn the_wait_rolls_back_after_a_retry_that_started_nothing() {
    assert!(
        !waited_after_requests(
            vec![
                Ok(attempt_envelope("pending", None, 1)),
                Err(guardian_refusal(
                    tonic::Code::NotFound,
                    "GUARDIAN_PROPOSAL_NOT_FOUND"
                )),
            ],
            1,
        )
        .await
    );
}

/// A GUARDIAN that does not report attempts leaves nothing to compare either.
#[tokio::test]
async fn the_wait_keeps_the_pending_transaction_when_guardian_reports_no_attempt() {
    assert!(waited_after_requests(vec![Ok(attempt_envelope("pending", None, 0))], 0).await);
}

/// The wait keeps the pending transaction of an execution it finds committed, for a sync to
/// commit.
#[tokio::test]
async fn the_wait_keeps_the_pending_transaction_of_a_committed_execution() {
    let dir = tempfile::tempdir().unwrap();
    let guardian =
        MockGuardianService::default().with_execution(Ok(execution_envelope("committed", Some(1))));
    let (mut client, _handle, transaction, before) =
        pending_execution_served_by(dir.path(), guardian).await;
    let recorded = client
        .record_pending_execution(PENDING_PROPOSAL_ID, &transaction)
        .await
        .unwrap();

    client
        .wait_for_guardian_execution(PENDING_PROPOSAL_ID, crate::ExecutionWaitOptions::default())
        .await
        .unwrap();

    assert_eq!(pending_id(&client, PENDING_PROPOSAL_ID).await, recorded);
    assert_ne!(
        stored_account(&client, before.id()).await.to_commitment(),
        before.to_commitment()
    );
}

/// A Guardian-executable threshold change, held as the transaction a client records, with
/// GUARDIAN serving it pinned to the store's current account state.
async fn pending_execution_on_its_pinned_base(
    dir: &std::path::Path,
) -> (
    MultisigClient,
    MockGuardianHandle,
    crate::local_execution::HeldTransaction,
    miden_protocol::account::Account,
) {
    pending_execution_served_by(dir, MockGuardianService::default()).await
}

async fn pending_execution_served_by(
    dir: &std::path::Path,
    guardian: MockGuardianService,
) -> (
    MultisigClient,
    MockGuardianHandle,
    crate::local_execution::HeldTransaction,
    miden_protocol::account::Account,
) {
    let proposed = propose_served_by(
        dir,
        ProposalExecutionMode::GuardianExecutable,
        ProposalOptions::default(),
        AccountShape::OneSigner,
        |_| TransactionType::UpdateProcedureThreshold {
            procedure: ProcedureName::ReceiveAsset,
            new_threshold: 1,
        },
        guardian,
    )
    .await;
    let account_id = proposed.client.require_account().unwrap().id();
    let before = stored_account(&proposed.client, account_id).await;
    proposed
        .handle
        .set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
            success: true,
            message: String::new(),
            proposal: Some(super::test_support::pending_proto_delta(
                &before,
                1,
                String::new(),
                "0x01",
            )),
        });
    let transaction = crate::local_execution::HeldTransaction {
        nonce: before.nonce().as_canonical_u64() + 1,
        tx_summary: proposed.summary.clone(),
        metadata_fingerprint: proposal_of(&proposed, before.nonce().as_canonical_u64() + 1)
            .metadata
            .fingerprint(),
    };
    (proposed.client, proposed.handle, transaction, before)
}

/// The proposal a cosigner reads from GUARDIAN for the payload `proposed` pushed.
fn proposal_of(proposed: &Proposed, nonce: u64) -> crate::proposal::Proposal {
    crate::proposal::Proposal::from(&guardian_client::DeltaObject {
        account_id: proposed.client.require_account().unwrap().id().to_hex(),
        nonce,
        delta_payload: proposed.payload.to_string(),
        ..Default::default()
    })
    .expect("the pushed payload parses as a proposal")
}

async fn stored_account(
    client: &MultisigClient,
    account_id: miden_protocol::account::AccountId,
) -> miden_protocol::account::Account {
    client
        .miden_client
        .get_account(account_id)
        .await
        .unwrap()
        .expect("the store holds the account")
}
