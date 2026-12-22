//! Guardian-executable proposal creation against the in-process mock GUARDIAN and a mock chain:
//! what a proposal stores, what its summary binds, and that the stored request reproduces it.

use std::sync::Arc;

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
    let (mut client, handle, signers) =
        proposing_client(dir, mode, shape, MockGuardianService::default()).await;
    let _ = client
        .propose_transaction_with_options(transaction_type(signers), options)
        .await;
    let pushed = handle.pushed_proposals();
    assert_eq!(pushed.len(), 1, "the proposal was pushed once");
    let payload: serde_json::Value = serde_json::from_str(&pushed[0].delta_payload).unwrap();
    let summary = TransactionSummary::from_json(&payload["tx_summary"]).unwrap();
    Proposed {
        client,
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
    assert_eq!(envelope.protocol_line, "1.0");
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
            .map(drop)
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
        attempt: 1,
        updated_at: "2026-10-07T12:00:00Z".to_string(),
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

/// A summary whose user params set no approval expiration, so the store expects nothing for
/// it and the request goes straight to GUARDIAN.
fn local_execution_summary(
    account_id: miden_protocol::account::AccountId,
) -> miden_protocol::transaction::TransactionSummary {
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::account::{AccountCodePatch, AccountStoragePatch};
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionCodePatch, TransactionLogs, TransactionSummary,
        TransactionSummaryUserParams,
    };

    let delta = AccountDelta::new(
        account_id,
        AccountStoragePatch::default(),
        AccountVaultDelta::default(),
        AccountCodePatch::default(),
        miden_protocol::Felt::ONE,
    )
    .expect("a nonce-only delta is valid");
    TransactionSummary::new(
        delta,
        InputNotes::new(Vec::new()).unwrap(),
        RawOutputNotes::new(Vec::new()).unwrap(),
        TransactionCodePatch::default(),
        miden_protocol::block::BlockNumber::from(0u32),
        Word::default(),
        0,
        TransactionSummaryUserParams::new([miden_protocol::Felt::ZERO; 6]),
        TransactionLogs::default(),
    )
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
                attempt: 1,
                updated_at: "2026-10-07T12:00:00Z".to_string(),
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
            self.client.known_proposals.insert(
                self.account_id,
                PROPOSAL_ID,
                &transaction_type,
                &local_execution_summary(self.account_id),
            );
            self
        }

        async fn request(&mut self) -> crate::error::Result<guardian_client::ProposalExecution> {
            self.client
                .request_guardian_execution(PROPOSAL_ID)
                .await
                .map(|requested| requested.execution)
        }

        fn guardian_was_asked(&self) -> bool {
            self.handle
                .calls()
                .iter()
                .any(|call| call == "execute_delta_proposal")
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
        requester.client.known_proposals.insert(
            other,
            PROPOSAL_ID,
            &p2id(NoteType::Public),
            &local_execution_summary(other),
        );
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

mod expected_execution {
    use guardian_client::{ExecutionEnvelope, ExecutionError};
    use miden_client::transaction::TransactionId;

    use super::*;
    use crate::client::{ExecutionTracking, ExecutionWaitOptions, UntrackedExecution};
    use crate::error::MultisigError;

    fn envelope(proposed: &PinnedProposal, state: &str) -> ExecutionEnvelope {
        ExecutionEnvelope {
            account_id: proposed.account.id().to_string(),
            proposal_id: proposed.summary.to_commitment().to_hex(),
            state: state.to_string(),
            error: (state == "failed").then(|| ExecutionError {
                code: "GUARDIAN_EXECUTION_EXPIRED".to_string(),
                message: "scripted".to_string(),
                meta_json: None,
            }),
            delta_nonce: None,
            newly_accepted: true,
            proposal_exists: true,
            ignored_signatures: 0,
            attempt: 1,
            updated_at: "2026-10-07T12:00:00Z".to_string(),
        }
    }

    /// A cosigner that listed `proposed`, with GUARDIAN answering execution calls in order.
    async fn requester(
        proposed: &PinnedProposal,
        answers: Vec<Result<ExecutionEnvelope, tonic::Status>>,
    ) -> (
        MultisigClient,
        String,
        tempfile::TempDir,
        MockGuardianHandle,
    ) {
        let guardian = answers
            .into_iter()
            .fold(MockGuardianService::default(), |guardian, answer| {
                guardian.with_execution(answer)
            });
        let (mut cosigner, dir, _store, handle) =
            cosigner_served_by(proposed, &proposed.payload, guardian).await;
        let listed = cosigner.list_proposals().await.unwrap();
        (cosigner, listed[0].id.clone(), dir, handle)
    }

    fn provisional_id(proposed: &PinnedProposal) -> TransactionId {
        TransactionId::from_raw(proposed.summary.to_commitment())
    }

    #[tokio::test]
    async fn a_requested_execution_is_expected_under_the_summary_commitment() {
        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let (mut cosigner, proposal_id, _dir, _handle) =
            requester(&proposed, vec![Ok(envelope(&proposed, "pending"))]).await;

        let requested = cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .unwrap();

        let transaction_id = provisional_id(&proposed);
        assert_eq!(
            requested.tracking,
            ExecutionTracking::Expected { transaction_id }
        );
        assert_eq!(
            cosigner
                .expected_execution_transaction_id(&proposal_id)
                .await
                .unwrap(),
            Some(transaction_id)
        );
        let stored = cosigner
            .miden_client
            .get_account(proposed.account.id())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.to_commitment(),
            proposed.account.to_commitment(),
            "the account does not hold the changes of an expected transaction"
        );
    }

    #[tokio::test]
    async fn a_repeated_request_keeps_expecting_the_same_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let answers = vec![
            Ok(envelope(&proposed, "pending")),
            Ok(envelope(&proposed, "pending")),
        ];
        let (mut cosigner, proposal_id, _dir, _handle) = requester(&proposed, answers).await;

        cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .unwrap();
        let repeated = cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .unwrap();

        assert_eq!(
            repeated.tracking,
            ExecutionTracking::Expected {
                transaction_id: provisional_id(&proposed)
            }
        );
    }

    #[tokio::test]
    async fn stopping_frees_the_account_and_reports_whether_a_transaction_was_expected() {
        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let (mut cosigner, proposal_id, _dir, _handle) =
            requester(&proposed, vec![Ok(envelope(&proposed, "pending"))]).await;
        assert!(
            !cosigner
                .stop_expecting_execution(&proposal_id)
                .await
                .unwrap()
        );
        cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .unwrap();

        assert!(
            cosigner
                .stop_expecting_execution(&proposal_id)
                .await
                .unwrap()
        );
        assert_eq!(
            cosigner
                .expected_execution_transaction_id(&proposal_id)
                .await
                .unwrap(),
            None
        );
        assert!(
            !cosigner
                .stop_expecting_execution(&proposal_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_refused_request_leaves_nothing_expected() {
        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let refusal = tonic::Status::failed_precondition("refused");
        let (mut cosigner, proposal_id, _dir, handle) =
            requester(&proposed, vec![Err(refusal)]).await;

        cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .expect_err("GUARDIAN refused the execution");

        assert!(
            handle
                .calls()
                .iter()
                .any(|call| call == "execute_delta_proposal")
        );
        assert_eq!(
            cosigner
                .expected_execution_transaction_id(&proposal_id)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_failed_execution_stops_the_wait_from_expecting_its_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let answers = vec![
            Ok(envelope(&proposed, "pending")),
            Ok(envelope(&proposed, "failed")),
        ];
        let (mut cosigner, proposal_id, _dir, _handle) = requester(&proposed, answers).await;
        cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .unwrap();

        let finished = cosigner
            .wait_for_guardian_execution(&proposal_id, ExecutionWaitOptions::default())
            .await
            .unwrap();

        assert_eq!(finished.state, guardian_client::ExecutionState::Failed);
        assert_eq!(
            cosigner
                .expected_execution_transaction_id(&proposal_id)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_proposal_pinned_to_another_state_is_requested_but_not_expected() {
        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let (mut cosigner, proposal_id, _dir, handle) =
            requester(&proposed, vec![Ok(envelope(&proposed, "pending"))]).await;
        let mut elsewhere = crate::client::test_support::pending_proto_delta(
            &proposed.account,
            1,
            proposed.payload.to_string(),
            &crate::transaction::word_to_hex(&proposed.signer_commitment),
        );
        elsewhere.prev_commitment = crate::transaction::word_to_hex(&Word::from([7u32, 7, 7, 7]));
        handle.set_persistent_get_delta_proposal(guardian_client::GetDeltaProposalResponse {
            success: true,
            message: String::new(),
            proposal: Some(elsewhere),
        });

        let requested = cosigner
            .request_guardian_execution(&proposal_id)
            .await
            .unwrap();

        assert_eq!(
            requested.tracking,
            ExecutionTracking::Untracked(UntrackedExecution::AccountNotAtProposalBase)
        );
        assert!(requested.execution.newly_accepted);
    }

    #[tokio::test]
    async fn an_account_that_awaits_another_transaction_refuses_before_asking_guardian() {
        use miden_client::transaction::DelegatedTransaction;
        use miden_protocol::block::BlockNumber;

        let dir = tempfile::tempdir().unwrap();
        let proposed = pinned_consume_proposal(dir.path()).await;
        let (mut cosigner, proposal_id, _dir, handle) =
            requester(&proposed, vec![Ok(envelope(&proposed, "pending"))]).await;
        let signed = &proposed.summary;
        let competing = TransactionSummary::new(
            signed.account_delta().clone(),
            signed.input_notes().clone(),
            signed.output_notes().clone(),
            signed.code_patch().clone(),
            signed.block_number(),
            signed.block_commitment(),
            signed.expiration_delta() + 1,
            signed.user_params(),
            signed.logs().clone(),
        );
        let other = DelegatedTransaction::new(competing, BlockNumber::from(1_000u32));
        let awaited = cosigner
            .miden_client
            .save_delegated_transaction(&other)
            .await
            .unwrap();

        let refused = cosigner.request_guardian_execution(&proposal_id).await;

        match refused {
            Err(MultisigError::AccountAwaitsTransaction {
                account_id,
                transaction_id,
            }) => {
                assert_eq!(account_id, proposed.account.id());
                assert_eq!(transaction_id, awaited);
            }
            other => panic!("expected AccountAwaitsTransaction, got {other:?}"),
        }
        assert!(
            !handle
                .calls()
                .iter()
                .any(|call| call == "execute_delta_proposal")
        );
    }
}
