use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::executor::{
    ExecutedTransactionInfo, ExecutionAttempt, ExecutionInput, GuardianAck, ProposalExecutor,
    ProvenTransactionInfo, SelectedProposal, SendWindow, SignatureSelection, SubmissionOutcome,
};
use super::{ExecutionState as ExecutionServices, RequestExecutionParams, request_execution};
use crate::delta_object::{DeltaObject, DeltaStatus};
use crate::error::{GuardianError, LocalExecutionReason, Result};
use crate::metadata::auth::{Auth, Credentials};
use crate::services::execution_status::{
    ExecutionEnvelope, ExecutionState, current_execution, get_execution,
};
use crate::state::AppState;
use crate::state_object::StateObject;
use crate::storage::{
    CandidatePromotion, ExecutionFailure, ExecutionFailureCode, PromotableKind, PromoteWrite,
};
use crate::testing::helpers::{
    TestSigner, create_test_app_state, generate_falcon_signature_with_timestamp,
};

pub(crate) const ACCOUNT: &str = "0xa6cc46a9d729f0815cef58740803cb";
pub(crate) const BASE: &str = "0x1111111111111111111111111111111111111111111111111111111111111111";
pub(crate) const PROPOSAL: &str =
    "0x2222222222222222222222222222222222222222222222222222222222222222";
pub(crate) const NEW_COMMITMENT: &str = "mock_new_commitment";

pub(crate) fn stored_signature() -> crate::delta_object::CosignerSignature {
    crate::delta_object::CosignerSignature {
        signer_id: "0xstored".to_string(),
        signature: guardian_shared::ProposalSignature::Falcon {
            signature: "0xstored".to_string(),
        },
        timestamp: "2026-09-30T12:00:00Z".to_string(),
    }
}

fn fixture_summary() -> serde_json::Value {
    let delta: serde_json::Value =
        serde_json::from_str(crate::testing::fixtures::DELTA_1_JSON).unwrap();
    delta["delta_payload"].clone()
}

/// A signed summary whose transaction creates one P2ID output note of `note_type`.
pub(crate) fn summary_with_output_note(
    note_type: miden_protocol::note::NoteType,
) -> serde_json::Value {
    use guardian_shared::ToJson;
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::account::{AccountCodePatch, AccountId, AccountStoragePatch};
    use miden_protocol::asset::FungibleAsset;
    use miden_protocol::crypto::rand::EidosRandomCoin;
    use miden_protocol::transaction::{
        InputNotes, RawOutputNote, RawOutputNotes, TransactionLogs, TransactionSummary,
        TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word, ZERO};
    use miden_standards::note::P2idNote;

    let sender = AccountId::from_hex(ACCOUNT).unwrap();
    let target = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();
    let faucet = AccountId::from_hex("0x3f3f3f3e3f3f3f013f3f3f3f3f3f3f").unwrap();
    let asset: miden_protocol::asset::Asset = FungibleAsset::new(faucet, 100).unwrap().into();
    let mut rng = EidosRandomCoin::new(Word::from([9u32, 8, 7, 6]));
    let note = miden_protocol::note::Note::from(
        P2idNote::builder()
            .sender(sender)
            .target(target)
            .assets(vec![asset])
            .note_type(note_type)
            .generate_serial_number(&mut rng)
            .build()
            .unwrap(),
    );
    let delta = AccountDelta::new(
        sender,
        AccountStoragePatch::default(),
        AccountVaultDelta::default(),
        AccountCodePatch::default(),
        Felt::ZERO,
    )
    .unwrap();
    TransactionSummary::new(
        delta,
        InputNotes::new(Vec::new()).unwrap(),
        RawOutputNotes::new(vec![RawOutputNote::Full(note)]).unwrap(),
        miden_protocol::transaction::TransactionCodePatch::default(),
        miden_protocol::block::BlockNumber::from(0),
        Word::from([ZERO; 4]),
        0,
        TransactionSummaryUserParams::new([ZERO; 6]),
        TransactionLogs::default(),
    )
    .to_json()
}

/// A signed summary whose transaction rotates the account's guardian key, as
/// `update_guardian_public_key` does, and changes nothing else.
pub(crate) fn summary_changing_guardian() -> serde_json::Value {
    summary_patching_guardian(false)
}

/// A new account's first transaction: its delta creates every slot, the guardian slot with the
/// key the account was registered under.
pub(crate) fn summary_creating_the_account() -> serde_json::Value {
    summary_patching_guardian(true)
}

fn summary_patching_guardian(create: bool) -> serde_json::Value {
    use guardian_shared::ToJson;
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::account::{
        AccountCodePatch, AccountId, AccountStoragePatch, StorageMapKey, StorageMapPatch,
        StorageMapPatchEntries, StorageSlotPatch,
    };
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionLogs, TransactionSummary,
        TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word, ZERO};
    use miden_standards::account::auth::AuthGuardedMultisig;

    let mut entries = StorageMapPatchEntries::new();
    entries.insert(
        StorageMapKey::new(Word::from([ZERO; 4])),
        Word::from([5u32, 6, 7, 8]),
    );
    let storage = AccountStoragePatch::from_entries([(
        AuthGuardedMultisig::guardian_public_key_slot().clone(),
        StorageSlotPatch::Map(if create {
            StorageMapPatch::Create { entries }
        } else {
            StorageMapPatch::Update { entries }
        }),
    )])
    .unwrap();
    let delta = AccountDelta::new(
        AccountId::from_hex(ACCOUNT).unwrap(),
        storage,
        AccountVaultDelta::default(),
        AccountCodePatch::default(),
        Felt::ONE,
    )
    .unwrap();
    TransactionSummary::new(
        delta,
        InputNotes::new(Vec::new()).unwrap(),
        RawOutputNotes::new(Vec::new()).unwrap(),
        miden_protocol::transaction::TransactionCodePatch::default(),
        miden_protocol::block::BlockNumber::from(0),
        Word::from([ZERO; 4]),
        0,
        TransactionSummaryUserParams::new([ZERO; 6]),
        TransactionLogs::default(),
    )
    .to_json()
}

#[derive(Clone)]
pub(crate) struct Script {
    pub(crate) required: usize,
    pub(crate) valid: usize,
    pub(crate) prepare: std::result::Result<(), ExecutionFailure>,
    pub(crate) execute: std::result::Result<(), ExecutionFailure>,
    pub(crate) prove: std::result::Result<(), ExecutionFailure>,
    pub(crate) seal: std::result::Result<(), ExecutionFailure>,
    pub(crate) submission: SubmissionOutcome,
    pub(crate) tip: std::result::Result<u32, String>,
    pub(crate) expiration_block: u32,
    pub(crate) block_interval: Duration,
    pub(crate) proving_time: Duration,
    pub(crate) sealing_time: Duration,
    pub(crate) sending_time: Duration,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            required: 2,
            valid: 2,
            prepare: Ok(()),
            execute: Ok(()),
            prove: Ok(()),
            seal: Ok(()),
            submission: SubmissionOutcome::Accepted,
            tip: Ok(100),
            expiration_block: 356,
            block_interval: Duration::from_secs(3),
            proving_time: Duration::ZERO,
            sealing_time: Duration::ZERO,
            sending_time: Duration::ZERO,
        }
    }
}

#[derive(Default)]
pub(crate) struct Calls {
    pub(crate) prepared: usize,
    pub(crate) prepared_inputs: Vec<ExecutionInput>,
    pub(crate) executed_with_ack: Vec<bool>,
    pub(crate) proved: usize,
    pub(crate) submitted: usize,
    pub(crate) send_deadlines: Vec<Duration>,
}

struct FakeExecutor {
    script: Arc<Mutex<Script>>,
    calls: Arc<Mutex<Calls>>,
    /// The guardian slot every selection reads, this Guardian's key unless a test changes it.
    guardian: Arc<Mutex<Option<String>>>,
}

impl ProposalExecutor for FakeExecutor {
    fn select_signatures(
        self: Arc<Self>,
        input: ExecutionInput,
    ) -> Result<Box<dyn SelectedProposal>> {
        let selection = {
            let script = self.script.lock().unwrap();
            SignatureSelection {
                required: script.required,
                valid: script.valid,
                ignored: 1,
            }
        };
        let guardian = self.guardian.lock().unwrap().clone();
        Ok(Box::new(FakeSelected {
            executor: self,
            input,
            selection,
            guardian,
        }))
    }
}

struct FakeSelected {
    executor: Arc<FakeExecutor>,
    input: ExecutionInput,
    selection: SignatureSelection,
    guardian: Option<String>,
}

#[async_trait]
impl SelectedProposal for FakeSelected {
    fn selection(&self) -> &SignatureSelection {
        &self.selection
    }

    fn guardian_commitment(&self) -> Option<&str> {
        self.guardian.as_deref()
    }

    async fn prepare(
        self: Box<Self>,
    ) -> std::result::Result<Box<dyn ExecutionAttempt>, ExecutionFailure> {
        {
            let mut calls = self.executor.calls.lock().unwrap();
            calls.prepared += 1;
            calls.prepared_inputs.push(self.input);
        }
        let script = self.executor.script.lock().unwrap().clone();
        script.prepare.clone()?;
        Ok(Box::new(FakeAttempt {
            script,
            calls: self.executor.calls.clone(),
            payload: fixture_summary(),
        }))
    }
}

struct FakeAttempt {
    script: Script,
    calls: Arc<Mutex<Calls>>,
    payload: serde_json::Value,
}

#[async_trait]
impl ExecutionAttempt for FakeAttempt {
    fn reference_block(&self) -> u32 {
        100
    }

    fn summary_payload(&self) -> &serde_json::Value {
        &self.payload
    }

    fn requires_guardian_ack(&self) -> bool {
        true
    }

    async fn execute(
        &mut self,
        ack: Option<GuardianAck>,
    ) -> std::result::Result<ExecutedTransactionInfo, ExecutionFailure> {
        self.calls
            .lock()
            .unwrap()
            .executed_with_ack
            .push(ack.is_some_and(|ack| !ack.signature_hex.is_empty()));
        self.script.execute.clone()?;
        Ok(ExecutedTransactionInfo {
            final_account_commitment: NEW_COMMITMENT.to_string(),
            reference_block: 100,
            expiration_block: self.script.expiration_block,
            settled_payload: None,
        })
    }

    async fn prove(&mut self) -> std::result::Result<ProvenTransactionInfo, ExecutionFailure> {
        tokio::time::sleep(self.script.proving_time).await;
        self.calls.lock().unwrap().proved += 1;
        self.script.prove.clone()?;
        Ok(ProvenTransactionInfo {
            transaction_id: "0xtx".to_string(),
            reference_block: 100,
            expiration_block: self.script.expiration_block,
        })
    }

    async fn seal(&mut self) -> std::result::Result<(), ExecutionFailure> {
        tokio::time::sleep(self.script.sealing_time).await;
        self.script.seal.clone()
    }

    async fn send_window(&self) -> std::result::Result<SendWindow, ExecutionFailure> {
        let tip =
            self.script.tip.clone().map_err(|error| {
                ExecutionFailure::new(ExecutionFailureCode::NodeUnavailable, error)
            })?;
        Ok(SendWindow {
            tip,
            expiration_block: self.script.expiration_block,
            block_interval: self.script.block_interval,
        })
    }

    async fn submit(&mut self, deadline: Duration) -> SubmissionOutcome {
        {
            let mut calls = self.calls.lock().unwrap();
            calls.submitted += 1;
            calls.send_deadlines.push(deadline);
        }
        tokio::time::sleep(self.script.sending_time).await;
        self.script.submission.clone()
    }
}

pub(crate) struct Fixture {
    pub(crate) state: AppState,
    /// The chain the state reads.
    pub(crate) chain: crate::testing::mocks::MockNetworkClient,
    /// The guardian slot the executor's selections read.
    pub(crate) guardian: Arc<Mutex<Option<String>>>,
    pub(crate) calls: Arc<Mutex<Calls>>,
    pub(crate) script: Arc<Mutex<Script>>,
    signer: Mutex<TestSigner>,
    signer_commitment: String,
}

impl Fixture {
    pub(crate) async fn new(script: Script) -> Self {
        let mut state = create_test_app_state().await;
        let chain = crate::testing::mocks::MockNetworkClient::new();
        state.network_client = Arc::new(chain.clone());
        let calls = Arc::new(Mutex::new(Calls::default()));
        let script = Arc::new(Mutex::new(script));
        let guardian = Arc::new(Mutex::new(Some(
            state
                .ack
                .commitment(&guardian_shared::SignatureScheme::Falcon),
        )));
        state.execution = ExecutionServices {
            executor: Some(Arc::new(FakeExecutor {
                script: script.clone(),
                calls: calls.clone(),
                guardian: guardian.clone(),
            })),
            ..ExecutionServices::default()
        };
        let signer = TestSigner::new();
        let fixture = Self {
            state,
            chain,
            guardian,
            calls,
            script,
            signer_commitment: signer.commitment_hex.clone(),
            signer: Mutex::new(signer),
        };
        fixture.seed().await;
        fixture
    }

    async fn seed(&self) {
        self.state
            .metadata
            .set(crate::metadata::AccountMetadata {
                account_id: ACCOUNT.to_string(),
                auth: Auth::MidenFalconRpo {
                    cosigner_commitments: vec![self.signer_commitment.clone()],
                },
                network_config: crate::metadata::NetworkConfig::miden_default(),
                created_at: "2026-09-30T12:00:00Z".to_string(),
                updated_at: "2026-09-30T12:00:00Z".to_string(),
                has_pending_candidate: false,
                paused_at: None,
                paused_reason: None,
                released_at: None,
            })
            .await
            .unwrap();
        self.state
            .storage
            .submit_state(&StateObject {
                account_id: ACCOUNT.to_string(),
                commitment: BASE.to_string(),
                nonce: None,
                state_json: serde_json::json!({}),
                created_at: "2026-09-30T12:00:00Z".to_string(),
                updated_at: "2026-09-30T12:00:00Z".to_string(),
                auth_scheme: String::new(),
            })
            .await
            .unwrap();
        self.store_proposal(true).await;
    }

    /// Stores the base state again, carrying `nonce` as its account nonce.
    async fn store_state_nonce(&self, nonce: Option<u64>) {
        self.state
            .storage
            .submit_state(&StateObject {
                account_id: ACCOUNT.to_string(),
                commitment: BASE.to_string(),
                nonce,
                state_json: serde_json::json!({}),
                created_at: "2026-09-30T12:00:00Z".to_string(),
                updated_at: "2026-09-30T12:00:00Z".to_string(),
                auth_scheme: String::new(),
            })
            .await
            .unwrap();
    }

    pub(crate) async fn store_proposal(&self, guardian_executable: bool) {
        self.store_typed_proposal("p2id", guardian_executable).await;
    }

    pub(crate) async fn store_typed_proposal(
        &self,
        proposal_type: &str,
        guardian_executable: bool,
    ) {
        self.store_proposal_with_summary(proposal_type, guardian_executable, fixture_summary())
            .await;
    }

    pub(crate) async fn store_proposal_with_summary(
        &self,
        proposal_type: &str,
        guardian_executable: bool,
        tx_summary: serde_json::Value,
    ) {
        self.store_proposal_as(PROPOSAL, proposal_type, guardian_executable, tx_summary)
            .await;
    }

    pub(crate) async fn store_proposal_as(
        &self,
        proposal_id: &str,
        proposal_type: &str,
        guardian_executable: bool,
        tx_summary: serde_json::Value,
    ) {
        let mut payload = serde_json::json!({
            "tx_summary": tx_summary,
            "signatures": [],
            "metadata": { "proposal_type": proposal_type },
        });
        if guardian_executable {
            payload["transaction_request"] = serde_json::json!({
                "format_version": 1,
                "protocol_line": "0.17",
                "checksum": "0x00",
                "bytes": "",
            });
        }
        self.state
            .storage
            .submit_delta_proposal(
                proposal_id,
                &DeltaObject {
                    account_id: ACCOUNT.to_string(),
                    nonce: 1,
                    prev_commitment: BASE.to_string(),
                    new_commitment: None,
                    delta_payload: payload,
                    ack_sig: String::new(),
                    ack_pubkey: String::new(),
                    ack_scheme: String::new(),
                    status: DeltaStatus::Pending {
                        timestamp: "2026-09-30T12:00:00Z".to_string(),
                        proposer_id: self.signer_commitment.clone(),
                        cosigner_sigs: vec![stored_signature()],
                    },
                    metadata: None,
                },
            )
            .await
            .unwrap();
    }

    /// The cosigner's key and a signature over `payload`, as a transport client sends them.
    pub(crate) fn sign_request(
        &self,
        payload: &guardian_shared::auth_request_payload::AuthRequestPayload,
    ) -> (String, String, i64) {
        let signer = self.signer.lock().unwrap();
        let (signature, timestamp) = signer.sign_request(ACCOUNT, payload);
        (signer.pubkey_hex.clone(), signature, timestamp)
    }

    pub(crate) fn credentials(&self) -> Credentials {
        let signer = self.signer.lock().unwrap();
        let (signature, timestamp) = signer.sign(ACCOUNT);
        Credentials::signature(signer.pubkey_hex.clone(), signature, timestamp)
    }

    pub(crate) async fn request(&self) -> Result<ExecutionEnvelope> {
        request_execution(
            &self.state,
            RequestExecutionParams {
                account_id: ACCOUNT.to_string(),
                proposal_id: PROPOSAL.to_string(),
                credentials: self.credentials(),
            },
        )
        .await
    }

    pub(crate) async fn read(&self) -> Result<ExecutionEnvelope> {
        get_execution(&self.state, ACCOUNT, PROPOSAL, &self.credentials()).await
    }

    pub(crate) async fn settle(
        &self,
        until: impl Fn(ExecutionState) -> bool,
    ) -> (ExecutionEnvelope, Vec<ExecutionState>) {
        // A deadline rather than a poll count: a loaded CI runner can take seconds to reach a
        // state, and a settled execution still returns at its first poll.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut observed = Vec::new();
        while tokio::time::Instant::now() < deadline {
            let envelope = self.read().await.unwrap();
            if observed.last() != Some(&envelope.state) {
                observed.push(envelope.state);
            }
            if until(envelope.state) {
                return (envelope, observed);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the execution did not settle within 30s: {observed:?}");
    }

    pub(crate) async fn promote(&self) -> PromoteWrite {
        let candidate = self
            .state
            .storage
            .pull_delta(ACCOUNT, 1)
            .await
            .expect("the boundary admitted a candidate");
        let now = chrono::Utc::now().to_rfc3339();
        let mut delta = candidate;
        delta.status = DeltaStatus::canonical(now.clone());
        self.state
            .storage
            .promote_candidate(
                self.state.metadata.as_ref(),
                CandidatePromotion {
                    state: StateObject {
                        account_id: ACCOUNT.to_string(),
                        commitment: NEW_COMMITMENT.to_string(),
                        nonce: None,
                        state_json: serde_json::json!({}),
                        created_at: "2026-09-30T12:00:00Z".to_string(),
                        updated_at: now.clone(),
                        auth_scheme: String::new(),
                    },
                    delta,
                    new_auth: None,
                    now,
                    fence: None,
                    source: PromotableKind::Candidate,
                },
            )
            .await
            .unwrap()
    }
}

pub(crate) fn is_submitted_or_terminal(state: ExecutionState) -> bool {
    matches!(
        state,
        ExecutionState::Submitted | ExecutionState::Committed | ExecutionState::Failed
    )
}

#[tokio::test]
async fn a_threshold_met_proposal_is_executed_submitted_and_committed_by_promotion() {
    let f = Fixture::new(Script::default()).await;
    let accepted = f.request().await.unwrap();
    assert!(accepted.newly_accepted);
    assert_eq!(accepted.state, ExecutionState::Pending);
    assert_eq!(accepted.ignored_signatures, 1);

    let (submitted, observed) = f.settle(is_submitted_or_terminal).await;
    assert_eq!(
        submitted.state,
        ExecutionState::Submitted,
        "{observed:?} {:?}",
        submitted.error
    );
    assert_eq!(submitted.delta_nonce, Some(1));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        if f.calls.lock().unwrap().submitted > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    {
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.prepared, 1);
        assert_eq!(
            calls.executed_with_ack,
            vec![true],
            "executed with Guardian's acknowledgment"
        );
        assert_eq!(calls.submitted, 1);
    }

    let candidate = f.state.storage.pull_delta(ACCOUNT, 1).await.unwrap();
    assert!(candidate.status.is_candidate());
    assert!(!candidate.ack_sig.is_empty());
    assert_eq!(candidate.new_commitment.as_deref(), Some(NEW_COMMITMENT));

    assert_eq!(
        f.promote().await,
        PromoteWrite::Applied {
            settled_execution: true
        }
    );
    let committed = f.read().await.unwrap();
    assert_eq!(committed.state, ExecutionState::Committed);
    assert!(
        f.state
            .storage
            .pull_delta(ACCOUNT, 1)
            .await
            .unwrap()
            .status
            .is_canonical(),
        "the delta moved through the ordinary candidate to canonical lifecycle"
    );
    assert!(
        current_execution(&f.state, ACCOUNT, &f.credentials())
            .await
            .unwrap()
            .is_none(),
        "a terminal execution is not in flight"
    );
}

#[tokio::test]
async fn reported_states_only_move_forward_through_the_vocabulary() {
    let f = Fixture::new(Script::default()).await;
    f.request().await.unwrap();
    let (_, observed) = f.settle(is_submitted_or_terminal).await;
    let order = [
        ExecutionState::Pending,
        ExecutionState::Proving,
        ExecutionState::Submitted,
    ];
    let mut position = 0;
    for state in observed {
        let index = order
            .iter()
            .position(|expected| *expected == state)
            .unwrap_or_else(|| panic!("unexpected state {state:?}"));
        assert!(index >= position, "states moved backwards");
        position = index;
    }
}

#[tokio::test]
async fn a_repeated_request_returns_the_active_execution() {
    let f = Fixture::new(Script::default()).await;
    let first = f.request().await.unwrap();
    let again = f.request().await.unwrap();
    assert!(!again.newly_accepted);
    assert_eq!((first.attempt, again.attempt), (1, 1));
}

#[tokio::test]
async fn a_proposal_below_threshold_is_refused_and_reserves_nothing() {
    let f = Fixture::new(Script {
        valid: 1,
        ..Script::default()
    })
    .await;
    match f.request().await {
        Err(GuardianError::ProposalNotReady { required, valid }) => {
            assert_eq!((required, valid), (2, 1));
        }
        other => panic!("expected not ready, got {other:?}"),
    }
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        f.read().await,
        Err(GuardianError::ExecutionNotFound { .. })
    ));
}

/// Issue #518: the candidate an execution admits is labelled with the proposal's nonce, and a
/// delta row carries the nonce it leaves the account at. A proposal under another label (one an
/// earlier release recorded with a timestamp) is refused before anything is reserved, whether
/// the stored state carries its nonce or a row that does not is decoded for it.
#[tokio::test]
async fn a_proposal_not_labelled_with_the_next_nonce_is_refused_and_reserves_nothing() {
    let stored = Fixture::new(Script::default()).await;
    stored.store_state_nonce(Some(4)).await;
    let decoded = Fixture::new(Script::default()).await;
    let _ = decoded.chain.clone().with_account_nonce(Ok(Some(4)));
    for f in [&stored, &decoded] {
        match f.request().await {
            Err(GuardianError::InvalidDelta(message)) => {
                assert!(
                    message.contains("proposal nonce 1 ") && message.contains("next nonce 5"),
                    "{message}"
                );
            }
            other => panic!("expected an invalid delta, got {other:?}"),
        }
        assert_nothing_reserved(f).await;
    }

    let next = Fixture::new(Script::default()).await;
    next.store_state_nonce(Some(0)).await;
    assert!(
        next.request().await.unwrap().newly_accepted,
        "a proposal at the account's next nonce is accepted"
    );
}

/// The worker holds the rule too: a reproduced delta that leaves the account at another nonce
/// than the proposal's label is never admitted as a candidate.
#[tokio::test]
async fn a_reproduced_delta_at_another_nonce_fails_before_the_boundary() {
    let f = Fixture::new(Script::default()).await;
    let _ = f
        .chain
        .clone()
        .with_applied_state(Ok(crate::network::AppliedState {
            state_json: serde_json::json!({}),
            commitment: NEW_COMMITMENT.to_string(),
            nonce: Some(7),
            cosigners: Vec::new(),
            guardian_commitment: None,
        }));
    f.request().await.unwrap();
    let (failed, _) = f.settle(|state| state == ExecutionState::Failed).await;
    assert_eq!(
        failed.error.as_ref().map(|error| error.code.as_str()),
        Some("GUARDIAN_EXECUTION_BINDING_MISMATCH")
    );
    assert!(failed.proposal_exists, "the proposal is kept");
    assert!(
        f.state.storage.pull_delta(ACCOUNT, 1).await.is_err(),
        "no delta recorded"
    );
    assert_eq!(f.calls.lock().unwrap().submitted, 0, "nothing was sent");
}

#[tokio::test]
async fn a_non_cosigner_is_refused_on_authentication() {
    let f = Fixture::new(Script::default()).await;
    let (pubkey, _, signature, timestamp) =
        generate_falcon_signature_with_timestamp(ACCOUNT, chrono::Utc::now().timestamp_millis());
    let result = request_execution(
        &f.state,
        RequestExecutionParams {
            account_id: ACCOUNT.to_string(),
            proposal_id: PROPOSAL.to_string(),
            credentials: Credentials::signature(pubkey, signature, timestamp),
        },
    )
    .await;
    assert!(
        matches!(result, Err(GuardianError::AuthenticationFailed(_))),
        "{result:?}"
    );
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_non_cosigner_cannot_read_an_execution_or_what_holds_the_account() {
    let f = Fixture::new(Script {
        proving_time: Duration::from_millis(300),
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    let outsider = || {
        let (pubkey, _, signature, timestamp) = generate_falcon_signature_with_timestamp(
            ACCOUNT,
            chrono::Utc::now().timestamp_millis(),
        );
        Credentials::signature(pubkey, signature, timestamp)
    };
    let read = get_execution(&f.state, ACCOUNT, PROPOSAL, &outsider()).await;
    assert!(
        matches!(read, Err(GuardianError::AuthenticationFailed(_))),
        "{read:?}"
    );
    let current = current_execution(&f.state, ACCOUNT, &outsider()).await;
    assert!(
        matches!(current, Err(GuardianError::AuthenticationFailed(_))),
        "{current:?}"
    );
    assert!(
        current_execution(&f.state, ACCOUNT, &f.credentials())
            .await
            .unwrap()
            .is_some(),
        "the cosigner still reads the execution the outsider could not"
    );
    f.settle(is_submitted_or_terminal).await;
}

#[tokio::test]
async fn a_proposal_without_a_stored_request_is_not_guardian_executable() {
    let f = Fixture::new(Script::default()).await;
    f.store_proposal(false).await;
    assert!(matches!(
        f.request().await,
        Err(GuardianError::ProposalMissingTransactionRequest)
    ));
}

#[tokio::test]
async fn a_switch_guardian_proposal_executes_locally_and_reserves_nothing() {
    let f = Fixture::new(Script::default()).await;
    f.store_typed_proposal("switch_guardian", false).await;
    let result = f.request().await;
    assert!(
        matches!(
            &result,
            Err(GuardianError::ProposalExecutesLocally {
                proposal_type,
                reason: LocalExecutionReason::SwitchGuardian,
            }) if proposal_type == "switch_guardian"
        ),
        "{result:?}"
    );
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.state
            .storage
            .load_latest_execution(ACCOUNT, PROPOSAL)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.state
            .storage
            .pull_delta_proposal(ACCOUNT, PROPOSAL)
            .await
            .is_ok(),
        "the proposal stays usable for local execution"
    );
}

#[tokio::test]
async fn a_parked_delta_that_can_still_land_no_longer_refuses_execution() {
    let f = Fixture::new(Script::default()).await;
    f.state
        .storage
        .submit_delta(&crate::delta_object::DeltaObject {
            account_id: ACCOUNT.to_string(),
            nonce: 1,
            prev_commitment: BASE.to_string(),
            new_commitment: Some("0xclient".to_string()),
            delta_payload: serde_json::json!({}),
            ack_sig: "0xack".to_string(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: crate::delta_object::DeltaStatus::retained(
                chrono::Utc::now().to_rfc3339(),
                crate::delta_object::RetainReason::RetryExhausted,
            ),
            metadata: None,
        })
        .await
        .unwrap();
    let accepted = f.request().await.unwrap();
    assert!(accepted.newly_accepted);
    let (settled, _) = f.settle(is_submitted_or_terminal).await;
    assert_eq!(settled.state, ExecutionState::Submitted);
}

async fn assert_nothing_reserved(f: &Fixture) {
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.state
            .storage
            .load_latest_execution(ACCOUNT, PROPOSAL)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.calls.lock().unwrap().prepared, 0);
}

#[tokio::test]
async fn a_private_note_executes_like_a_public_one() {
    for note_type in [
        miden_protocol::note::NoteType::Private,
        miden_protocol::note::NoteType::Public,
    ] {
        let f = Fixture::new(Script::default()).await;
        f.store_proposal_with_summary("p2id", true, summary_with_output_note(note_type))
            .await;
        assert!(f.request().await.unwrap().newly_accepted, "{note_type:?}");
    }
}

#[tokio::test]
async fn a_new_accounts_first_transaction_is_no_guardian_switch() {
    let f = Fixture::new(Script::default()).await;
    f.store_proposal_with_summary("consume_notes", true, summary_creating_the_account())
        .await;
    assert!(f.request().await.unwrap().newly_accepted);
}

#[tokio::test]
async fn a_guardian_change_executes_locally_whatever_the_label_says() {
    for label in ["custom", "p2id"] {
        let f = Fixture::new(Script::default()).await;
        f.store_proposal_with_summary(label, true, summary_changing_guardian())
            .await;
        let result = f.request().await;
        assert!(
            matches!(
                &result,
                Err(GuardianError::ProposalExecutesLocally {
                    reason: LocalExecutionReason::SwitchGuardian,
                    ..
                })
            ),
            "{label}: {result:?}"
        );
        assert_nothing_reserved(&f).await;
    }
}

#[tokio::test]
async fn a_switch_guardian_proposal_is_refused() {
    let f = Fixture::new(Script::default()).await;
    f.store_typed_proposal("switch_guardian", true).await;
    let result = f.request().await;
    assert!(
        matches!(
            &result,
            Err(GuardianError::ProposalExecutesLocally {
                reason: LocalExecutionReason::SwitchGuardian,
                ..
            })
        ),
        "{result:?}"
    );
    assert_nothing_reserved(&f).await;
}

#[tokio::test]
async fn a_storage_outage_reading_the_proposal_is_not_a_missing_proposal() {
    let mut f = Fixture::new(Script::default()).await;
    f.state.storage = Arc::new(
        crate::testing::mocks::MockStorageBackend::new()
            .with_pull_delta_proposal(Err("Failed to get connection: pool timed out".to_string())),
    );
    let result = f.request().await;
    assert!(
        matches!(&result, Err(GuardianError::StorageError(_))),
        "{result:?}"
    );

    f.state.storage = Arc::new(
        crate::testing::mocks::MockStorageBackend::new().with_pull_delta_proposal(Err(
            "Failed to pull delta proposal: Record not found".to_string(),
        )),
    );
    let result = f.request().await;
    assert!(
        matches!(&result, Err(GuardianError::ProposalNotFound { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_server_without_an_executor_refuses_execution() {
    let f = Fixture::new(Script::default()).await;
    let mut state = f.state.clone();
    state.execution = ExecutionServices::default();
    let result = request_execution(
        &state,
        RequestExecutionParams {
            account_id: ACCOUNT.to_string(),
            proposal_id: PROPOSAL.to_string(),
            credentials: f.credentials(),
        },
    )
    .await;
    assert!(matches!(result, Err(GuardianError::ProvingUnavailable)));
}

#[tokio::test]
async fn a_never_executed_proposal_reads_as_execution_not_found_and_nothing_in_flight() {
    let f = Fixture::new(Script::default()).await;
    assert!(matches!(
        f.read().await,
        Err(GuardianError::ExecutionNotFound { .. })
    ));
    assert!(
        current_execution(&f.state, ACCOUNT, &f.credentials())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_pre_boundary_failure_releases_the_account_and_permits_a_retry() {
    let f = Fixture::new(Script {
        prepare: Err(ExecutionFailure {
            code: ExecutionFailureCode::ChainBehind,
            message: "node behind".to_string(),
        }),
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    let (failed, _) = f.settle(|state| state == ExecutionState::Failed).await;
    assert_eq!(
        failed.error.as_ref().map(|error| error.code.as_str()),
        Some("GUARDIAN_EXECUTION_CHAIN_BEHIND")
    );
    assert_eq!(failed.attempt, 1);
    assert!(failed.proposal_exists);
    assert!(
        f.state.storage.pull_delta(ACCOUNT, 1).await.is_err(),
        "no delta recorded"
    );
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_none(),
        "the account is unlocked"
    );
    let retry = f.request().await.unwrap();
    assert!(retry.newly_accepted, "a failed proposal can be retried");
    assert_eq!(retry.attempt, 2, "a retry starts the next attempt");
}

#[tokio::test]
async fn a_definitely_rejected_submission_discards_the_candidate_and_the_proposal() {
    let f = Fixture::new(Script {
        submission: SubmissionOutcome::Rejected {
            reason: "stale".to_string(),
        },
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    let (failed, _) = f.settle(|state| state == ExecutionState::Failed).await;
    assert_eq!(
        failed.error.map(|error| error.code),
        Some("GUARDIAN_EXECUTION_SUBMISSION_REJECTED".to_string())
    );
    assert!(!failed.proposal_exists);
    assert!(f.state.storage.pull_delta(ACCOUNT, 1).await.is_err());
}

#[tokio::test]
async fn a_send_the_node_never_processed_discards_the_candidate_and_keeps_the_proposal() {
    let f = Fixture::new(Script {
        submission: SubmissionOutcome::NotProcessed {
            reason: "rate limited".to_string(),
        },
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    let (failed, _) = f.settle(|state| state == ExecutionState::Failed).await;
    assert_eq!(
        failed.error.map(|error| error.code),
        Some("GUARDIAN_EXECUTION_SUBMISSION_NOT_PROCESSED".to_string())
    );
    assert!(failed.proposal_exists);
    assert!(f.state.storage.pull_delta(ACCOUNT, 1).await.is_err());
    assert!(
        f.state
            .storage
            .pull_delta_proposal(ACCOUNT, PROPOSAL)
            .await
            .unwrap()
            .status
            .is_pending()
    );

    f.script.lock().unwrap().submission = SubmissionOutcome::Accepted;
    assert!(
        f.request().await.unwrap().newly_accepted,
        "the kept proposal can be executed again"
    );
    let (retried, _) = f.settle(is_submitted_or_terminal).await;
    assert_eq!(retried.state, ExecutionState::Submitted);
}

async fn account_lease_is_free(f: &Fixture) -> bool {
    let probe = f.state.execution.leases.elector(ACCOUNT, "probe");
    for _ in 0..100 {
        if let Some(lease) = probe
            .try_acquire(std::time::Duration::from_secs(60))
            .await
            .unwrap()
        {
            probe.release(lease).await.unwrap();
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test]
async fn a_server_at_its_execution_cap_refuses_as_busy_and_reserves_nothing() {
    let mut f = Fixture::new(Script::default()).await;
    f.state.execution.capacity = Arc::new(tokio::sync::Semaphore::new(0));
    assert!(matches!(
        f.request().await,
        Err(crate::error::GuardianError::ExecutionBusy)
    ));
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_finished_execution_gives_its_capacity_back() {
    let mut f = Fixture::new(Script {
        submission: SubmissionOutcome::Rejected {
            reason: "stale".to_string(),
        },
        ..Script::default()
    })
    .await;
    let capacity = Arc::new(tokio::sync::Semaphore::new(1));
    f.state.execution.capacity = capacity.clone();
    f.request().await.unwrap();
    f.settle(|state| state == ExecutionState::Failed).await;
    for _ in 0..100 {
        if capacity.available_permits() == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the worker kept its permit after it finished");
}

#[tokio::test]
async fn a_rejected_submission_gives_the_account_lease_up() {
    let f = Fixture::new(Script {
        submission: SubmissionOutcome::Rejected {
            reason: "stale".to_string(),
        },
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    f.settle(|state| state == ExecutionState::Failed).await;
    assert!(
        account_lease_is_free(&f).await,
        "the next request on the account must not be turned away as busy"
    );
}

#[tokio::test]
async fn a_sent_execution_gives_the_lease_up_and_a_new_request_reads_it() {
    let f = Fixture::new(Script {
        submission: SubmissionOutcome::Unknown {
            reason: "timeout".to_string(),
        },
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    let (submitted, _) = f.settle(is_submitted_or_terminal).await;
    assert_eq!(submitted.state, ExecutionState::Submitted);
    assert!(account_lease_is_free(&f).await);
    let again = f.request().await.unwrap();
    assert!(!again.newly_accepted);
    assert_eq!(again.state, ExecutionState::Submitted);
}

#[tokio::test]
async fn an_unknown_submission_outcome_stays_submitted_and_holds_the_account() {
    let f = Fixture::new(Script {
        submission: SubmissionOutcome::Unknown {
            reason: "timeout".to_string(),
        },
        ..Script::default()
    })
    .await;
    f.request().await.unwrap();
    let (submitted, _) = f.settle(is_submitted_or_terminal).await;
    assert_eq!(submitted.state, ExecutionState::Submitted);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.read().await.unwrap().state, ExecutionState::Submitted);
    assert!(
        f.state
            .storage
            .load_active_execution(ACCOUNT)
            .await
            .unwrap()
            .is_some()
    );
}

/// A fixture whose account is evaluated by one `before_transaction_approved` instance.
async fn gated(
    module: Arc<crate::modules::testing::StubModule>,
    on_error: crate::modules::catalog::OnError,
    client_reason: crate::modules::catalog::ClientReason,
) -> Fixture {
    use crate::modules::catalog::HookName;
    let mut caps = crate::modules::testing::instance(
        "caps",
        &[HookName::BeforeTransactionApproved],
        on_error,
        module,
    );
    caps.config.client_reason = client_reason;
    gated_by(caps, guardian_module_sdk::MidenTransaction::default()).await
}

/// A fixture whose account is evaluated by `module`, the executed transaction's decoded effect
/// being `projection`.
async fn gated_by(
    module: crate::modules::registry::Instance,
    projection: guardian_module_sdk::MidenTransaction,
) -> Fixture {
    let mut f = Fixture::new(Script::default()).await;
    let _ = f
        .chain
        .clone()
        .with_module_views(guardian_module_sdk::AccountView::default(), projection);
    f.state.modules = Some(crate::modules::testing::pipeline(vec![module]));
    f
}

async fn failed_with(f: &Fixture) -> ExecutionFailureCode {
    f.request().await.unwrap();
    let (failed, _) = f.settle(|state| state == ExecutionState::Failed).await;
    assert!(
        failed.proposal_exists,
        "a module refusal keeps the proposal"
    );
    assert!(
        f.state.storage.pull_delta(ACCOUNT, 1).await.is_err(),
        "nothing is acknowledged or admitted"
    );
    assert_eq!(f.calls.lock().unwrap().proved, 0, "nothing is proved");
    let error = failed.error.expect("a failed execution carries its cause");
    ExecutionFailureCode::from_parts(&error.code, error.meta.as_ref())
        .expect("the wire failure decodes to a known code")
}

#[tokio::test]
async fn a_module_denial_ends_the_execution_before_the_ack_with_the_denial() {
    use guardian_shared::execution::ModuleDenial;
    let module = crate::modules::testing::StubModule::denying("amount_cap_exceeded");
    let f = gated(
        module.clone(),
        crate::modules::catalog::OnError::Deny,
        crate::modules::catalog::ClientReason::Full,
    )
    .await;
    assert_eq!(
        failed_with(&f).await,
        ExecutionFailureCode::ModuleDenied(ModuleDenial {
            module: Some("caps".into()),
            reason_code: "amount_cap_exceeded".into(),
            layer: Some("global".into()),
            client_message: None,
        })
    );
    assert_eq!(module.calls(), 1);
    assert_eq!(
        module.last_request().map(|request| request.submitter),
        Some(f.signer_commitment.clone()),
        "the module evaluates the cosigner whose request started the execution"
    );
}

#[tokio::test]
async fn a_generic_denial_on_the_execution_path_names_no_module() {
    use guardian_shared::execution::ModuleDenial;
    let f = gated(
        crate::modules::testing::StubModule::denying("amount_cap_exceeded"),
        crate::modules::catalog::OnError::Deny,
        crate::modules::catalog::ClientReason::Generic,
    )
    .await;
    assert_eq!(
        failed_with(&f).await,
        ExecutionFailureCode::ModuleDenied(ModuleDenial {
            module: None,
            reason_code: "policy_denied".into(),
            layer: None,
            client_message: None,
        })
    );
}

#[tokio::test]
async fn a_failing_fail_closed_module_ends_the_execution_as_unavailable() {
    let f = gated(
        crate::modules::testing::StubModule::new(crate::modules::testing::Behaviour::Fail),
        crate::modules::catalog::OnError::Deny,
        crate::modules::catalog::ClientReason::Full,
    )
    .await;
    assert_eq!(
        failed_with(&f).await,
        ExecutionFailureCode::ModuleUnavailable {
            module: Some("caps".into())
        }
    );
}

#[tokio::test]
async fn an_approving_module_lets_the_execution_through_and_is_recorded_on_the_delta() {
    let module = crate::modules::testing::StubModule::allowing();
    let f = gated(
        module.clone(),
        crate::modules::catalog::OnError::Deny,
        crate::modules::catalog::ClientReason::Full,
    )
    .await;
    f.request().await.unwrap();
    f.settle(is_submitted_or_terminal).await;
    assert_eq!(module.calls(), 1);
    let candidate = f
        .state
        .storage
        .pull_delta(ACCOUNT, 1)
        .await
        .expect("the boundary admitted a candidate");
    assert!(
        candidate
            .metadata
            .and_then(|metadata| metadata
                .plain()
                .and_then(|metadata| metadata.modules.clone()))
            .is_some(),
        "the approval is recorded on the acknowledged delta"
    );
}

#[tokio::test]
async fn a_guardian_execution_over_a_mandatory_cap_is_refused_before_anything_is_proved() {
    use guardian_shared::execution::ModuleDenial;
    const USDC: &str = "0x00000000000000000000000000aa00";
    let cap = crate::modules::testing::instance_with_params(
        "caps",
        &[crate::modules::catalog::HookName::BeforeTransactionApproved],
        Arc::new(guardian_module_sdk::policies::SpendingLimit),
        serde_json::json!({ "max_per_transaction": { USDC: "1000" } }),
    );
    let paying_5000 = guardian_module_sdk::MidenTransaction {
        output_notes: vec![guardian_module_sdk::OutputNote {
            note_id: "0xnote".into(),
            assets: vec![guardian_module_sdk::Asset {
                faucet_id: USDC.into(),
                value: Some(guardian_module_sdk::proto::asset::Value::FungibleAmount(
                    "5000".into(),
                )),
            }],
            p2id_target: Some("0xrecipient".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let f = gated_by(cap, paying_5000).await;
    assert_eq!(
        failed_with(&f).await,
        ExecutionFailureCode::ModuleDenied(ModuleDenial {
            module: Some("caps".into()),
            reason_code: "amount_cap_exceeded".into(),
            layer: Some("global".into()),
            client_message: Some(
                "The transaction sends more than this Guardian allows per transaction.".into()
            ),
        })
    );
    assert_eq!(f.calls.lock().unwrap().submitted, 0, "nothing is submitted");
}
