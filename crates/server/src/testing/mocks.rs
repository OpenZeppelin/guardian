use crate::delta_object::{DeltaObject, DeltaStatus};
use crate::metadata::MetadataStore;
use crate::metadata::auth::{Auth, Credentials};
use crate::network::{AppliedState, NetworkClient, StateVerification};
use crate::state_object::{StateHead, StateObject};
use crate::storage::StorageBackend;
use async_trait::async_trait;
use guardian_shared::FromJson;
use miden_protocol::account::Account;
use std::sync::{Arc, Mutex as StdMutex};

type StdResult<T, E> = std::result::Result<T, E>;
type ApplyDeltaResult = StdResult<AppliedState, String>;
type ShouldUpdateAuthResult = StdResult<Option<Auth>, String>;
type AccountAuthBindingResult = StdResult<Option<crate::network::AuthBinding>, String>;
type ExtractGuardianCommitmentResult = StdResult<Option<String>, String>;
type OnChainGuardianBindingResult = StdResult<crate::network::OnChainGuardianBinding, String>;
type TransactionSearchResult = StdResult<crate::network::TransactionSearch, String>;
type SettleFeeFromChainResult = StdResult<Option<crate::network::SettledDelta>, String>;
type AccountNonceResult = StdResult<Option<u64>, String>;
type PullDeltasResult = StdResult<Vec<DeltaObject>, String>;
type GetMetadataResult = StdResult<Option<crate::metadata::AccountMetadata>, String>;
type ListResult = StdResult<Vec<String>, String>;

fn delta_to_proposal_record(proposal: DeltaObject) -> crate::storage::ProposalRecord {
    crate::storage::ProposalRecord {
        account_id: proposal.account_id.clone(),
        commitment: proposal.new_commitment.clone().unwrap_or_default(),
        proposal,
    }
}

#[derive(Clone, Default)]
pub struct MockNetworkClient {
    pub verify_commitment_responses: Arc<StdMutex<Vec<StdResult<StateVerification, String>>>>,
    pub verify_commitment_calls: Arc<StdMutex<Vec<(String, String)>>>,
    pub verify_commitment_modes: Arc<StdMutex<Vec<crate::network::RpcReadMode>>>,
    pub get_state_head_responses: Arc<StdMutex<Vec<StdResult<StateHead, String>>>>,
    pub get_state_head_calls: Arc<StdMutex<Vec<(String, serde_json::Value)>>>,
    pub validate_credential_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub validate_guardian_commitment_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub validate_multisig_auth_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub validate_first_state_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub verify_delta_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub apply_delta_responses: Arc<StdMutex<Vec<ApplyDeltaResult>>>,
    pub should_update_auth_responses: Arc<StdMutex<Vec<ShouldUpdateAuthResult>>>,
    pub account_auth_binding_responses: Arc<StdMutex<Vec<AccountAuthBindingResult>>>,
    pub extract_guardian_commitment_responses: Arc<StdMutex<Vec<ExtractGuardianCommitmentResult>>>,
    pub fetch_on_chain_guardian_binding_responses: Arc<StdMutex<Vec<OnChainGuardianBindingResult>>>,
    pub fetch_on_chain_guardian_binding_calls: Arc<StdMutex<Vec<String>>>,
    pub find_transaction_ending_at_responses: Arc<StdMutex<Vec<TransactionSearchResult>>>,
    /// `(account_id, final_state_commitment, from_block)` per search.
    pub find_transaction_ending_at_calls: Arc<StdMutex<Vec<(String, String, u32)>>>,
    pub settle_fee_from_chain_responses: Arc<StdMutex<Vec<SettleFeeFromChainResult>>>,
    /// `(account_id, prev_commitment, on_chain_commitment)` per settlement.
    pub settle_fee_from_chain_calls: Arc<StdMutex<Vec<(String, String, String)>>>,
    pub account_nonce_responses: Arc<StdMutex<Vec<AccountNonceResult>>>,
    pub module_account_view: Arc<StdMutex<Option<guardian_module_sdk::AccountView>>>,
    pub module_projection: Arc<StdMutex<Option<guardian_module_sdk::MidenTransaction>>>,
    /// Account views and projections built for policy modules.
    pub module_decodes: Arc<std::sync::atomic::AtomicUsize>,
    /// Commitments of the decoded accounts passed to
    /// `verify_and_apply_delta_to_account`, one per call.
    pub verify_and_apply_delta_to_account_calls: Arc<StdMutex<Vec<String>>>,
    /// Calls to `verify_and_apply_delta`, which decodes the state itself.
    pub verify_and_apply_delta_json_calls: Arc<StdMutex<usize>>,
    /// The block every observed commitment reports it was read at.
    pub observed_block: Arc<StdMutex<u32>>,
    /// How long every observed commitment takes to answer.
    pub observation_delay: Arc<StdMutex<std::time::Duration>>,
}

impl MockNetworkClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_verify_commitment(self, response: StdResult<StateVerification, String>) -> Self {
        self.verify_commitment_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_get_state_head(self, response: StdResult<StateHead, String>) -> Self {
        self.get_state_head_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_validate_credential(self, response: StdResult<(), String>) -> Self {
        self.validate_credential_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_validate_guardian_commitment(self, response: StdResult<(), String>) -> Self {
        self.validate_guardian_commitment_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    /// Every state decodes to `view` and every delta to `projection`.
    pub fn with_module_views(
        self,
        view: guardian_module_sdk::AccountView,
        projection: guardian_module_sdk::MidenTransaction,
    ) -> Self {
        *self.module_account_view.lock().unwrap() = Some(view);
        *self.module_projection.lock().unwrap() = Some(projection);
        self
    }

    pub fn with_validate_first_state(self, response: StdResult<(), String>) -> Self {
        self.validate_first_state_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_validate_multisig_auth(self, response: StdResult<(), String>) -> Self {
        self.validate_multisig_auth_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_verify_delta(self, response: StdResult<(), String>) -> Self {
        self.verify_delta_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_extract_guardian_commitment(
        self,
        response: StdResult<Option<String>, String>,
    ) -> Self {
        self.extract_guardian_commitment_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    /// Queue one `fetch_on_chain_guardian_binding` answer (LIFO like
    /// every other queue here). The default with an empty queue is
    /// `Ok(Opaque)`, the trait default, so the release sweep stays
    /// inert in tests that don't opt in.
    pub fn with_fetch_on_chain_guardian_binding(
        self,
        response: StdResult<crate::network::OnChainGuardianBinding, String>,
    ) -> Self {
        self.fetch_on_chain_guardian_binding_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_fetch_on_chain_guardian_binding_calls(&self) -> Vec<String> {
        self.fetch_on_chain_guardian_binding_calls
            .lock()
            .unwrap()
            .clone()
    }

    /// Queue one `find_transaction_ending_at` answer (LIFO). The default
    /// with an empty queue is the trait default: nothing searched.
    pub fn with_find_transaction_ending_at(
        self,
        response: StdResult<crate::network::TransactionSearch, String>,
    ) -> Self {
        self.find_transaction_ending_at_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    /// Queue one `settle_fee_from_chain` answer (LIFO). The default with an
    /// empty queue is the trait default: nothing settled.
    pub fn with_settle_fee_from_chain(
        self,
        response: StdResult<Option<crate::network::SettledDelta>, String>,
    ) -> Self {
        self.settle_fee_from_chain_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_settle_fee_from_chain_calls(&self) -> Vec<(String, String, String)> {
        self.settle_fee_from_chain_calls.lock().unwrap().clone()
    }

    pub fn get_find_transaction_ending_at_calls(&self) -> Vec<(String, String, u32)> {
        self.find_transaction_ending_at_calls
            .lock()
            .unwrap()
            .clone()
    }

    /// Queue one `account_nonce` answer (LIFO). The default with an empty
    /// queue is `Ok(None)` (no nonce notion), which disables the sweep's
    /// stale-read guard.
    pub fn with_account_nonce(self, response: StdResult<Option<u64>, String>) -> Self {
        self.account_nonce_responses.lock().unwrap().push(response);
        self
    }

    /// Queue one `apply_delta` answer as `(state_json, commitment)`, with
    /// no nonce (like the mock's `account_nonce` default). Use
    /// [`Self::with_applied_state`] to also return a nonce.
    pub fn with_apply_delta(
        self,
        response: StdResult<(serde_json::Value, String), String>,
    ) -> Self {
        self.with_applied_state(response.map(|(state_json, commitment)| AppliedState {
            state_json,
            commitment,
            nonce: None,
            cosigners: Vec::new(),
            guardian_commitment: None,
        }))
    }

    pub fn with_applied_state(self, response: StdResult<AppliedState, String>) -> Self {
        self.apply_delta_responses.lock().unwrap().push(response);
        self
    }

    /// Queue one `account_auth_binding` answer. Answers pop LIFO, so queue
    /// the answer for the state read last first.
    pub fn with_account_auth_binding(self, response: AccountAuthBindingResult) -> Self {
        self.account_auth_binding_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_should_update_auth(self, response: StdResult<Option<Auth>, String>) -> Self {
        self.should_update_auth_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_verify_commitment_calls(&self) -> Vec<(String, String)> {
        self.verify_commitment_calls.lock().unwrap().clone()
    }

    pub fn get_verify_commitment_modes(&self) -> Vec<crate::network::RpcReadMode> {
        self.verify_commitment_modes.lock().unwrap().clone()
    }

    pub fn get_state_head_calls(&self) -> Vec<(String, serde_json::Value)> {
        self.get_state_head_calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl NetworkClient for MockNetworkClient {
    fn module_account_view(
        &self,
        _state_json: &serde_json::Value,
    ) -> StdResult<crate::network::ModuleAccount, String> {
        self.module_decodes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.module_account_view
            .lock()
            .unwrap()
            .clone()
            .map(|view| crate::network::ModuleAccount { view, nonce: 0 })
            .ok_or_else(|| "no module account view configured".to_string())
    }

    fn module_account_state(
        &self,
        _state_json: &serde_json::Value,
    ) -> StdResult<guardian_module_sdk::MidenAccountState, String> {
        Ok(guardian_module_sdk::MidenAccountState::default())
    }

    fn module_transaction(
        &self,
        tx_summary: &serde_json::Value,
        _initial_nonce: u64,
    ) -> StdResult<crate::network::ModuleTransaction, String> {
        self.module_decodes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let projection = self
            .module_projection
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "no module projection configured".to_string())?;
        Ok(crate::network::ModuleTransaction {
            projection,
            raw_tx_summary: serde_json::to_vec(tx_summary).map_err(|e| e.to_string())?,
        })
    }

    fn get_state_head(
        &self,
        account_id: &str,
        state_json: &serde_json::Value,
    ) -> StdResult<StateHead, String> {
        self.get_state_head_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), state_json.clone()));

        if let Some(response) = self.get_state_head_responses.lock().unwrap().pop() {
            return response;
        }

        let account = Account::from_json(state_json)
            .map_err(|e| format!("Failed to deserialize account: {e}"))?;
        Ok(StateHead {
            commitment: format!("0x{}", hex::encode(account.to_commitment().as_bytes())),
            nonce: Some(account.nonce().as_canonical_u64()),
        })
    }

    async fn verify_commitment(
        &self,
        account_id: &str,
        expected_commitment: &str,
        read_mode: crate::network::RpcReadMode,
    ) -> StdResult<StateVerification, String> {
        self.verify_commitment_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), expected_commitment.to_string()));
        self.verify_commitment_modes.lock().unwrap().push(read_mode);

        self.verify_commitment_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(StateVerification::Match))
    }

    async fn observe_commitment(
        &self,
        account_id: &str,
        expected_commitment: &str,
        read_mode: crate::network::RpcReadMode,
    ) -> StdResult<crate::network::ObservedState, String> {
        let delay = *self.observation_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        let verification = self
            .verify_commitment(account_id, expected_commitment, read_mode)
            .await?;
        Ok(crate::network::ObservedState {
            verification,
            block: *self.observed_block.lock().unwrap(),
        })
    }

    fn verify_delta(
        &self,
        _prev_proof: &str,
        _prev_state_json: &serde_json::Value,
        _delta_payload: &serde_json::Value,
    ) -> StdResult<(), String> {
        self.verify_delta_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    fn apply_delta(
        &self,
        _prev_state_json: &serde_json::Value,
        _delta_payload: &serde_json::Value,
    ) -> StdResult<AppliedState, String> {
        self.apply_delta_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| {
                Ok(AppliedState {
                    state_json: serde_json::json!({}),
                    commitment: "mock_new_commitment".to_string(),
                    nonce: None,
                    cosigners: Vec::new(),
                    guardian_commitment: None,
                })
            })
    }

    fn verify_and_apply_delta(
        &self,
        prev_proof: &str,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> StdResult<AppliedState, String> {
        *self.verify_and_apply_delta_json_calls.lock().unwrap() += 1;
        self.verify_delta(prev_proof, prev_state_json, delta_payload)?;
        self.apply_delta(prev_state_json, delta_payload)
    }

    fn verify_and_apply_delta_to_account(
        &self,
        prev_proof: &str,
        prev_account: miden_protocol::account::Account,
        delta_payload: &serde_json::Value,
    ) -> StdResult<AppliedState, String> {
        use guardian_shared::ToJson;
        self.verify_and_apply_delta_to_account_calls
            .lock()
            .unwrap()
            .push(prev_account.to_commitment().to_hex());
        let prev_state_json = prev_account.to_json();
        self.verify_delta(prev_proof, &prev_state_json, delta_payload)?;
        self.apply_delta(&prev_state_json, delta_payload)
    }

    fn verify_and_apply_delta_to_account_with_module_inputs(
        &self,
        prev_proof: &str,
        prev_account: miden_protocol::account::Account,
        delta_payload: &serde_json::Value,
    ) -> StdResult<(AppliedState, crate::network::ModuleInputs), String> {
        use guardian_shared::ToJson;
        let prev_state_json = prev_account.to_json();
        let applied =
            self.verify_and_apply_delta_to_account(prev_proof, prev_account, delta_payload)?;
        let before = self.module_account_view(&prev_state_json);
        let transaction = before
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|before| self.module_transaction(delta_payload, before.nonce));
        let inputs = crate::network::ModuleInputs {
            before,
            after: self.module_account_view(&applied.state_json),
            transaction,
        };
        Ok((applied, inputs))
    }

    fn merge_deltas(
        &self,
        _delta_payloads: Vec<serde_json::Value>,
    ) -> StdResult<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }

    fn validate_account_id(&self, _account_id: &str) -> StdResult<(), String> {
        Ok(())
    }

    fn validate_credential(
        &self,
        _state_json: &serde_json::Value,
        _credential: &Credentials,
        _auth: &Auth,
    ) -> StdResult<(), String> {
        self.validate_credential_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    fn validate_guardian_commitment(
        &self,
        _state_json: &serde_json::Value,
        _expected_guardian_commitment: &str,
        _expected_guardian_scheme: guardian_shared::SignatureScheme,
    ) -> StdResult<(), String> {
        self.validate_guardian_commitment_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    fn validate_first_state(&self, _state_json: &serde_json::Value) -> StdResult<(), String> {
        self.validate_first_state_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    fn validate_multisig_auth(&self, _state_json: &serde_json::Value) -> StdResult<(), String> {
        self.validate_multisig_auth_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    fn extract_guardian_commitment(
        &self,
        _state_json: &serde_json::Value,
    ) -> StdResult<Option<String>, String> {
        // Default `Ok(None)` ("no guardian binding visible") keeps the
        // release-on-switch hook inert in tests that don't opt in.
        self.extract_guardian_commitment_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    async fn fetch_on_chain_guardian_binding(
        &self,
        account_id: &str,
        _read_mode: crate::network::RpcReadMode,
    ) -> StdResult<crate::network::OnChainGuardianBinding, String> {
        self.fetch_on_chain_guardian_binding_calls
            .lock()
            .unwrap()
            .push(account_id.to_string());
        self.fetch_on_chain_guardian_binding_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::network::OnChainGuardianBinding::Opaque))
    }

    async fn find_transaction_ending_at(
        &self,
        account_id: &str,
        final_state_commitment: &str,
        from_block: u32,
        _read_mode: crate::network::RpcReadMode,
    ) -> StdResult<crate::network::TransactionSearch, String> {
        self.find_transaction_ending_at_calls.lock().unwrap().push((
            account_id.to_string(),
            final_state_commitment.to_string(),
            from_block,
        ));
        self.find_transaction_ending_at_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::network::TransactionSearch {
                found_in_block: None,
                resume_from_block: from_block,
            }))
    }

    async fn settle_fee_from_chain(
        &self,
        account_id: &str,
        prev_commitment: &str,
        _prev_state_json: &serde_json::Value,
        _delta_payload: &serde_json::Value,
        on_chain_commitment: &str,
        _read_mode: crate::network::RpcReadMode,
    ) -> StdResult<Option<crate::network::SettledDelta>, String> {
        self.settle_fee_from_chain_calls.lock().unwrap().push((
            account_id.to_string(),
            prev_commitment.to_string(),
            on_chain_commitment.to_string(),
        ));
        self.settle_fee_from_chain_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    fn account_nonce(&self, _state_json: &serde_json::Value) -> StdResult<Option<u64>, String> {
        self.account_nonce_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    async fn should_update_auth(
        &self,
        _state_json: &serde_json::Value,
        _current_auth: &Auth,
    ) -> StdResult<Option<Auth>, String> {
        self.should_update_auth_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    fn account_auth_binding(&self, _state_json: &serde_json::Value) -> AccountAuthBindingResult {
        // Default `Ok(None)` ("no notion of an auth binding") keeps the
        // candidate-queue gate inert in tests that don't opt in.
        self.account_auth_binding_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    fn delta_proposal_id(
        &self,
        _account_id: &str,
        _nonce: u64,
        _delta_payload: &serde_json::Value,
    ) -> Result<String, String> {
        Ok(format!("0x{}", "ab".repeat(32)))
    }
}

#[derive(Clone, Default)]
#[allow(clippy::type_complexity)]
pub struct MockStorageBackend {
    /// Reported by [`StorageBackend::kind`]. Defaults to
    /// [`StorageType::Postgres`] (no FR-029 threshold). Tests
    /// asserting filesystem-degraded behavior set this to
    /// `Filesystem` via [`Self::with_kind`].
    pub kind: Option<crate::storage::StorageType>,
    /// Reported by [`StorageBackend::pool_status`]. Defaults to `None`
    /// (no pool); set via [`Self::with_pool_status`].
    pub pool_status: Option<crate::storage::PoolStatus>,
    pub submit_state_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub submit_state_calls: Arc<StdMutex<Vec<StateObject>>>,
    pub replace_state_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::StateReplace, String>>>>,
    pub replace_state_calls: Arc<StdMutex<Vec<(StateObject, String)>>>,
    /// Served by `pull_state_head` instead of the peeked stored state: a
    /// head read that sees an older state than the full read after it.
    pub pull_state_head_override: Arc<StdMutex<Option<crate::state_object::StateHead>>>,
    pub submit_delta_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub submit_delta_calls: Arc<StdMutex<Vec<DeltaObject>>>,
    pub pull_state_responses: Arc<StdMutex<Vec<StdResult<StateObject, String>>>>,
    /// The state `pull_state` last returned: what the commitment and head
    /// reads describe once no further state is queued, since the stored
    /// state has not moved since.
    pub last_pulled_state: Arc<StdMutex<Option<StateObject>>>,
    pub pull_delta_responses: Arc<StdMutex<Vec<StdResult<DeltaObject, String>>>>,
    pub pull_deltas_after_responses: Arc<StdMutex<Vec<PullDeltasResult>>>,
    pub pull_candidate_deltas_responses: Arc<StdMutex<Vec<PullDeltasResult>>>,
    pub pull_recent_candidate_deltas_responses: Arc<StdMutex<Vec<PullDeltasResult>>>,
    pub pull_recent_candidate_deltas_calls: Arc<
        StdMutex<
            Vec<(
                chrono::DateTime<chrono::Utc>,
                Option<crate::storage::RecentCandidateCursor>,
                u32,
            )>,
        >,
    >,
    pub pull_recoverable_deltas_responses: Arc<StdMutex<Vec<PullDeltasResult>>>,
    pub list_accounts_with_recoverable_deltas_responses:
        Arc<StdMutex<Vec<StdResult<Vec<String>, String>>>>,
    pub submit_delta_proposal_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub submit_delta_proposal_calls: Arc<StdMutex<Vec<(String, DeltaObject)>>>,
    pub pull_delta_proposal_responses: Arc<StdMutex<Vec<StdResult<DeltaObject, String>>>>,
    pub pull_delta_proposal_calls: Arc<StdMutex<Vec<(String, String)>>>,
    pub pull_all_delta_proposals_responses: Arc<StdMutex<Vec<StdResult<Vec<DeltaObject>, String>>>>,
    pub pull_all_delta_proposals_calls: Arc<StdMutex<Vec<String>>>,
    pub update_delta_proposal_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub update_delta_proposal_calls: Arc<StdMutex<Vec<(String, DeltaObject)>>>,
    /// Answers for `update_delta_proposal_if_status`, popped last first;
    /// `Ok(true)` (the write committed) when empty. A committed write is
    /// recorded in `update_delta_proposal_calls`.
    pub update_delta_proposal_if_status_responses: Arc<StdMutex<Vec<StdResult<bool, String>>>>,
    pub delete_delta_proposal_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub delete_delta_proposal_calls: Arc<StdMutex<Vec<(String, String)>>>,
    pub delete_delta_calls: Arc<StdMutex<Vec<(String, u64)>>>,
    pub request_candidate_abandon_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::AbandonIntent, String>>>>,
    pub update_delta_status_calls:
        Arc<StdMutex<Vec<(String, u64, crate::delta_object::DeltaStatus)>>>,
    // Canonicalization lifecycle writes. When a scripted outcome is
    // queued it is returned directly (the fenced-backend behaviors:
    // `StaleLease` / `NotCandidate` / an error); otherwise the call
    // falls through to the single-process sequential helper so
    // existing tests keep observing the underlying submit/delete/
    // update calls.
    pub promote_candidate_sources: Arc<StdMutex<Vec<crate::storage::PromotableKind>>>,
    pub pull_superseded_deltas_responses:
        Arc<StdMutex<Vec<StdResult<Vec<crate::storage::SupersededDelta>, String>>>>,
    pub prune_superseded_calls: Arc<StdMutex<Vec<(String, chrono::DateTime<chrono::Utc>)>>>,
    pub submit_candidate_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::CandidateSubmission, String>>>>,
    pub promote_candidate_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::PromoteWrite, String>>>>,
    pub promote_candidate_fences: Arc<StdMutex<Vec<Option<crate::storage::LeaseFence>>>>,
    pub discard_candidate_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::CanonicalWrite, String>>>>,
    pub discard_candidate_calls: Arc<StdMutex<Vec<(String, u64, crate::storage::DeltaStatusKind)>>>,
    pub update_candidate_status_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::CanonicalWrite, String>>>>,
    // Execution reservation writes. A queued outcome is returned (LIFO);
    // otherwise the call reports the uncontended success variant, and the
    // loads report no execution.
    pub create_execution_reservation_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::ReservationWrite, String>>>>,
    pub create_execution_reservation_calls:
        Arc<StdMutex<Vec<crate::storage::NewExecutionReservation>>>,
    pub renew_execution_reservation_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::ReservationUpdate, String>>>>,
    pub claim_execution_reservation_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::ClaimWrite, String>>>>,
    pub load_active_execution_responses:
        Arc<StdMutex<Vec<StdResult<Option<crate::storage::ExecutionRecord>, String>>>>,
    pub load_latest_execution_responses:
        Arc<StdMutex<Vec<StdResult<Option<crate::storage::ExecutionRecord>, String>>>>,
    pub admit_execution_candidate_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::AdmissionWrite, String>>>>,
    pub admit_execution_candidate_calls: Arc<StdMutex<Vec<crate::storage::CandidateAdmission>>>,
    pub resolve_execution_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::ResolveWrite, String>>>>,
    pub fail_execution_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::ResolveWrite, String>>>>,
    pub execution_resolution_calls: Arc<StdMutex<Vec<crate::storage::ExecutionResolution>>>,
    pub list_active_executions_responses:
        Arc<StdMutex<Vec<StdResult<Vec<crate::storage::ExecutionRecord>, String>>>>,
    pub prune_execution_records_responses: Arc<StdMutex<Vec<StdResult<usize, String>>>>,
    pub prune_execution_records_calls: Arc<StdMutex<Vec<(chrono::DateTime<chrono::Utc>, usize)>>>,
    // Dashboard read APIs (feature `005-operator-dashboard-metrics`).
    // Each queue is consumed LIFO via `Vec::pop`, mirroring the
    // existing helpers — callers either push N identical responses or
    // push them in reverse order to control per-call values.
    pub list_account_deltas_paged_responses:
        Arc<StdMutex<Vec<StdResult<Vec<DeltaObject>, String>>>>,
    pub list_canonical_deltas_paged_responses:
        Arc<StdMutex<Vec<StdResult<Vec<DeltaObject>, String>>>>,
    pub list_account_proposals_paged_responses:
        Arc<StdMutex<Vec<StdResult<Vec<crate::storage::ProposalRecord>, String>>>>,
    pub list_global_deltas_paged_responses:
        Arc<StdMutex<Vec<StdResult<Vec<crate::storage::GlobalDeltaRow>, String>>>>,
    pub list_global_proposals_paged_responses:
        Arc<StdMutex<Vec<StdResult<Vec<crate::storage::ProposalRecord>, String>>>>,
    pub count_deltas_by_status_responses:
        Arc<StdMutex<Vec<StdResult<crate::storage::DeltaStatusCounts, String>>>>,
    /// Number of `count_deltas_by_status` invocations; the metrics
    /// refresher tests assert ticking cadence against this.
    pub count_deltas_by_status_calls: Arc<StdMutex<u64>>,
    pub count_in_flight_proposals_responses: Arc<StdMutex<Vec<StdResult<u64, String>>>>,
    pub latest_activity_timestamp_responses:
        Arc<StdMutex<Vec<StdResult<Option<chrono::DateTime<chrono::Utc>>, String>>>>,
    pub backfill_state_nonce_responses: Arc<StdMutex<Vec<StdResult<bool, String>>>>,
    /// `(account_id, commitment, nonce)` per backfill.
    pub backfill_state_nonce_calls: Arc<StdMutex<Vec<(String, String, u64)>>>,
    /// Makes `admit_delta_proposal` report the proposal as already stored.
    pub admit_already_stored: Arc<std::sync::atomic::AtomicBool>,
    /// Makes `admit_delta_proposal` report that the queue tail moved under
    /// the account lock (`ProposalWrite::TailMoved`).
    pub admit_tail_moved: Arc<std::sync::atomic::AtomicBool>,
    /// Served by `viable_request_bytes`.
    pub viable_request_bytes: Arc<std::sync::atomic::AtomicU64>,
    /// Stored commitments by account id, served by
    /// `pull_state_commitments_batch` (accounts not listed have no state).
    pub state_commitments: Arc<StdMutex<std::collections::HashMap<String, String>>>,
    /// Served by `pull_state_commitment` instead of the peeked stored
    /// state: a commitment read that sees another state than the full
    /// read after it.
    pub pull_state_commitment_override: Arc<StdMutex<Option<String>>>,
    /// Scripted `pull_state_commitment` failures, popped last first, before any other answer.
    pub pull_state_commitment_errors: Arc<StdMutex<Vec<String>>>,
    /// Scripted `pull_state_commitments_batch` failures, popped last first.
    pub state_commitments_errors: Arc<StdMutex<Vec<String>>>,
    /// The ids of every `pull_state_commitments_batch` call, in order.
    pub state_commitments_calls: Arc<StdMutex<Vec<Vec<String>>>>,
    /// `(account_id, commitment)` pairs that are canonical delta
    /// post-states, served by `filter_canonical_post_states`.
    pub canonical_post_states: Arc<StdMutex<std::collections::HashSet<(String, String)>>>,
    /// `(account_id, commitment)` pairs that are candidate delta
    /// post-states, served by `filter_candidate_post_states`.
    pub candidate_post_states: Arc<StdMutex<std::collections::HashSet<(String, String)>>>,
}

impl MockStorageBackend {
    /// Whether no execution was reserved or admitted through this backend.
    pub fn reserved_nothing(&self) -> bool {
        self.create_execution_reservation_calls
            .lock()
            .unwrap()
            .is_empty()
            && self
                .admit_execution_candidate_calls
                .lock()
                .unwrap()
                .is_empty()
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// The stored state as the payload-free reads (`pull_state_commitment`,
    /// `pull_state_head`) see it, without consuming a response: the state
    /// the next `pull_state` would return, or, once none is queued, the
    /// one it last returned. Both describe the same stored state.
    fn peek_stored_state(&self) -> StdResult<StateObject, String> {
        match self.pull_state_responses.lock().unwrap().last() {
            Some(response) => response.clone(),
            None => self
                .last_pulled_state
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "State not found".to_string()),
        }
    }

    /// Serve `commitment` as `account_id`'s stored commitment in
    /// `pull_state_commitments_batch`.
    pub fn with_state_commitment(self, account_id: &str, commitment: &str) -> Self {
        self.state_commitments
            .lock()
            .unwrap()
            .insert(account_id.to_string(), commitment.to_string());
        self
    }

    /// Fail the next `pull_state_commitment` with `error`, then answer as usual.
    pub fn with_pull_state_commitment_error(self, error: &str) -> Self {
        self.pull_state_commitment_errors
            .lock()
            .unwrap()
            .push(error.to_string());
        self
    }

    /// Serve `commitment` from `pull_state_commitment` whatever the stored
    /// state.
    pub fn with_pull_state_commitment(self, commitment: &str) -> Self {
        *self.pull_state_commitment_override.lock().unwrap() = Some(commitment.to_string());
        self
    }

    /// Record `commitment` as the post-state of one of `account_id`'s
    /// canonical deltas, for `filter_canonical_post_states`.
    pub fn with_canonical_post_state(self, account_id: &str, commitment: &str) -> Self {
        self.canonical_post_states
            .lock()
            .unwrap()
            .insert((account_id.to_string(), commitment.to_string()));
        self
    }

    /// Record `commitment` as the post-state of one of `account_id`'s
    /// candidate deltas, for `filter_candidate_post_states`.
    pub fn with_candidate_post_state(self, account_id: &str, commitment: &str) -> Self {
        self.candidate_post_states
            .lock()
            .unwrap()
            .insert((account_id.to_string(), commitment.to_string()));
        self
    }

    /// Fail the next `pull_state_commitments_batch` with `error`.
    pub fn with_state_commitments_error(self, error: &str) -> Self {
        self.state_commitments_errors
            .lock()
            .unwrap()
            .push(error.to_string());
        self
    }

    pub fn get_state_commitments_calls(&self) -> Vec<Vec<String>> {
        self.state_commitments_calls.lock().unwrap().clone()
    }

    pub fn with_kind(mut self, kind: crate::storage::StorageType) -> Self {
        self.kind = Some(kind);
        self
    }

    pub fn with_pool_status(mut self, status: crate::storage::PoolStatus) -> Self {
        self.pool_status = Some(status);
        self
    }

    pub fn with_submit_state(self, response: StdResult<(), String>) -> Self {
        self.submit_state_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_pull_state_head(self, head: crate::state_object::StateHead) -> Self {
        *self.pull_state_head_override.lock().unwrap() = Some(head);
        self
    }

    pub fn with_replace_state(
        self,
        response: StdResult<crate::storage::StateReplace, String>,
    ) -> Self {
        self.replace_state_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_submit_delta(self, response: StdResult<(), String>) -> Self {
        self.submit_delta_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_pull_state(self, response: StdResult<StateObject, String>) -> Self {
        self.pull_state_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_pull_delta(self, response: StdResult<DeltaObject, String>) -> Self {
        self.pull_delta_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_pull_deltas_after(self, response: StdResult<Vec<DeltaObject>, String>) -> Self {
        self.pull_deltas_after_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_pull_candidate_deltas(self, response: StdResult<Vec<DeltaObject>, String>) -> Self {
        self.pull_candidate_deltas_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_pull_recent_candidate_deltas(
        self,
        response: StdResult<Vec<DeltaObject>, String>,
    ) -> Self {
        self.pull_recent_candidate_deltas_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_pull_recoverable_deltas(
        self,
        response: StdResult<Vec<DeltaObject>, String>,
    ) -> Self {
        self.pull_recoverable_deltas_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_list_accounts_with_recoverable_deltas(
        self,
        response: StdResult<Vec<String>, String>,
    ) -> Self {
        self.list_accounts_with_recoverable_deltas_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_pull_recent_candidate_deltas_calls(
        &self,
    ) -> Vec<(
        chrono::DateTime<chrono::Utc>,
        Option<crate::storage::RecentCandidateCursor>,
        u32,
    )> {
        self.pull_recent_candidate_deltas_calls
            .lock()
            .unwrap()
            .clone()
    }

    pub fn get_discard_candidate_calls(
        &self,
    ) -> Vec<(String, u64, crate::storage::DeltaStatusKind)> {
        self.discard_candidate_calls.lock().unwrap().clone()
    }

    pub fn get_submit_state_calls(&self) -> Vec<StateObject> {
        self.submit_state_calls.lock().unwrap().clone()
    }

    pub fn get_replace_state_calls(&self) -> Vec<(StateObject, String)> {
        self.replace_state_calls.lock().unwrap().clone()
    }

    /// Queue one `backfill_state_nonce` answer (LIFO). The default with an
    /// empty queue is `Ok(true)`: the row took the nonce.
    pub fn with_backfill_state_nonce(self, response: StdResult<bool, String>) -> Self {
        self.backfill_state_nonce_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_backfill_state_nonce_calls(&self) -> Vec<(String, String, u64)> {
        self.backfill_state_nonce_calls.lock().unwrap().clone()
    }

    /// Queued `pull_state` answers not consumed yet.
    pub fn pending_pull_state_responses(&self) -> usize {
        self.pull_state_responses.lock().unwrap().len()
    }

    pub fn get_submit_delta_calls(&self) -> Vec<DeltaObject> {
        self.submit_delta_calls.lock().unwrap().clone()
    }

    pub fn with_submit_delta_proposal(self, response: StdResult<(), String>) -> Self {
        self.submit_delta_proposal_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_admit_already_stored(self) -> Self {
        self.admit_already_stored
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self
    }

    pub fn with_viable_request_bytes(self, bytes: u64) -> Self {
        self.viable_request_bytes
            .store(bytes, std::sync::atomic::Ordering::SeqCst);
        self
    }

    pub fn with_admit_tail_moved(self) -> Self {
        self.admit_tail_moved
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self
    }

    pub fn with_pull_delta_proposal(self, response: StdResult<DeltaObject, String>) -> Self {
        self.pull_delta_proposal_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_pull_all_delta_proposals(
        self,
        response: StdResult<Vec<DeltaObject>, String>,
    ) -> Self {
        self.pull_all_delta_proposals_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_update_delta_proposal(self, response: StdResult<(), String>) -> Self {
        self.update_delta_proposal_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_update_delta_proposal_if_status(self, response: StdResult<bool, String>) -> Self {
        self.update_delta_proposal_if_status_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_delete_delta_proposal(self, response: StdResult<(), String>) -> Self {
        self.delete_delta_proposal_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_submit_delta_proposal_calls(&self) -> Vec<(String, DeltaObject)> {
        self.submit_delta_proposal_calls.lock().unwrap().clone()
    }

    pub fn get_pull_delta_proposal_calls(&self) -> Vec<(String, String)> {
        self.pull_delta_proposal_calls.lock().unwrap().clone()
    }

    pub fn get_pull_all_delta_proposals_calls(&self) -> Vec<String> {
        self.pull_all_delta_proposals_calls.lock().unwrap().clone()
    }

    pub fn get_update_delta_proposal_calls(&self) -> Vec<(String, DeltaObject)> {
        self.update_delta_proposal_calls.lock().unwrap().clone()
    }

    pub fn get_delete_delta_proposal_calls(&self) -> Vec<(String, String)> {
        self.delete_delta_proposal_calls.lock().unwrap().clone()
    }

    pub fn with_request_candidate_abandon(
        self,
        response: StdResult<crate::storage::AbandonIntent, String>,
    ) -> Self {
        self.request_candidate_abandon_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_delete_delta_calls(&self) -> Vec<(String, u64)> {
        self.delete_delta_calls.lock().unwrap().clone()
    }

    pub fn get_update_delta_status_calls(
        &self,
    ) -> Vec<(String, u64, crate::delta_object::DeltaStatus)> {
        self.update_delta_status_calls.lock().unwrap().clone()
    }

    pub fn with_pull_superseded_deltas(
        self,
        response: StdResult<Vec<crate::storage::SupersededDelta>, String>,
    ) -> Self {
        self.pull_superseded_deltas_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_submit_candidate(
        self,
        response: StdResult<crate::storage::CandidateSubmission, String>,
    ) -> Self {
        self.submit_candidate_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_promote_candidate(
        self,
        response: StdResult<crate::storage::PromoteWrite, String>,
    ) -> Self {
        self.promote_candidate_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_create_execution_reservation(
        self,
        response: StdResult<crate::storage::ReservationWrite, String>,
    ) -> Self {
        self.create_execution_reservation_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_renew_execution_reservation(
        self,
        response: StdResult<crate::storage::ReservationUpdate, String>,
    ) -> Self {
        self.renew_execution_reservation_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_claim_execution_reservation(
        self,
        response: StdResult<crate::storage::ClaimWrite, String>,
    ) -> Self {
        self.claim_execution_reservation_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_load_active_execution(
        self,
        response: StdResult<Option<crate::storage::ExecutionRecord>, String>,
    ) -> Self {
        self.load_active_execution_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_load_latest_execution(
        self,
        response: StdResult<Option<crate::storage::ExecutionRecord>, String>,
    ) -> Self {
        self.load_latest_execution_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_admit_execution_candidate(
        self,
        response: StdResult<crate::storage::AdmissionWrite, String>,
    ) -> Self {
        self.admit_execution_candidate_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_resolve_execution(
        self,
        response: StdResult<crate::storage::ResolveWrite, String>,
    ) -> Self {
        self.resolve_execution_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_fail_execution(
        self,
        response: StdResult<crate::storage::ResolveWrite, String>,
    ) -> Self {
        self.fail_execution_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_list_active_executions(
        self,
        response: StdResult<Vec<crate::storage::ExecutionRecord>, String>,
    ) -> Self {
        self.list_active_executions_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_prune_execution_records(self, response: StdResult<usize, String>) -> Self {
        self.prune_execution_records_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_discard_candidate(
        self,
        response: StdResult<crate::storage::CanonicalWrite, String>,
    ) -> Self {
        self.discard_candidate_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_update_candidate_status(
        self,
        response: StdResult<crate::storage::CanonicalWrite, String>,
    ) -> Self {
        self.update_candidate_status_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_promote_candidate_sources(&self) -> Vec<crate::storage::PromotableKind> {
        self.promote_candidate_sources.lock().unwrap().clone()
    }

    pub fn get_promote_candidate_fences(&self) -> Vec<Option<crate::storage::LeaseFence>> {
        self.promote_candidate_fences.lock().unwrap().clone()
    }

    // Dashboard read APIs (feature `005-operator-dashboard-metrics`).

    pub fn with_list_account_deltas_paged(
        self,
        response: StdResult<Vec<DeltaObject>, String>,
    ) -> Self {
        self.list_account_deltas_paged_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_list_canonical_deltas_paged(
        self,
        response: StdResult<Vec<DeltaObject>, String>,
    ) -> Self {
        self.list_canonical_deltas_paged_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_list_account_proposals_paged(
        self,
        response: StdResult<Vec<crate::storage::ProposalRecord>, String>,
    ) -> Self {
        self.list_account_proposals_paged_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_list_global_deltas_paged(
        self,
        response: StdResult<Vec<crate::storage::GlobalDeltaRow>, String>,
    ) -> Self {
        self.list_global_deltas_paged_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_list_global_proposals_paged(
        self,
        response: StdResult<Vec<crate::storage::ProposalRecord>, String>,
    ) -> Self {
        self.list_global_proposals_paged_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_count_deltas_by_status(
        self,
        response: StdResult<crate::storage::DeltaStatusCounts, String>,
    ) -> Self {
        self.count_deltas_by_status_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_count_in_flight_proposals(self, response: StdResult<u64, String>) -> Self {
        self.count_in_flight_proposals_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_latest_activity_timestamp(
        self,
        response: StdResult<Option<chrono::DateTime<chrono::Utc>>, String>,
    ) -> Self {
        self.latest_activity_timestamp_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }
}

#[async_trait]
impl StorageBackend for MockStorageBackend {
    fn kind(&self) -> crate::storage::StorageType {
        self.kind
            .clone()
            .unwrap_or(crate::storage::StorageType::Postgres)
    }

    fn pool_status(&self) -> Option<crate::storage::PoolStatus> {
        self.pool_status
    }

    async fn submit_state(&self, state: &StateObject) -> StdResult<(), String> {
        self.submit_state_calls.lock().unwrap().push(state.clone());
        self.submit_state_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    async fn replace_state(
        &self,
        state: &StateObject,
        expected_commitment: &str,
    ) -> StdResult<crate::storage::StateReplace, String> {
        self.replace_state_calls
            .lock()
            .unwrap()
            .push((state.clone(), expected_commitment.to_string()));
        if let Some(response) = self.replace_state_responses.lock().unwrap().pop() {
            return response;
        }
        crate::storage::replace_state_sequential(self, state, expected_commitment).await
    }

    async fn submit_delta(&self, delta: &DeltaObject) -> StdResult<(), String> {
        self.submit_delta_calls.lock().unwrap().push(delta.clone());
        self.submit_delta_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    async fn pull_state(&self, _account_id: &str) -> StdResult<StateObject, String> {
        let response = self
            .pull_state_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Err("State not found".to_string()));
        if let Ok(state) = &response {
            *self.last_pulled_state.lock().unwrap() = Some(state.clone());
        }
        response
    }

    /// The commitment of the stored state, without consuming a response:
    /// see [`Self::peek_stored_state`].
    async fn pull_state_commitment(&self, _account_id: &str) -> StdResult<String, String> {
        if let Some(error) = self.pull_state_commitment_errors.lock().unwrap().pop() {
            return Err(error);
        }
        if let Some(commitment) = self.pull_state_commitment_override.lock().unwrap().clone() {
            return Ok(commitment);
        }
        self.peek_stored_state().map(|state| state.commitment)
    }

    async fn filter_canonical_post_states(
        &self,
        pairs: &[(&str, &str)],
    ) -> StdResult<std::collections::HashSet<(String, String)>, String> {
        let known = self.canonical_post_states.lock().unwrap();
        Ok(pairs
            .iter()
            .map(|(id, c)| ((*id).to_string(), (*c).to_string()))
            .filter(|pair| known.contains(pair))
            .collect())
    }

    async fn filter_candidate_post_states(
        &self,
        pairs: &[(&str, &str)],
    ) -> StdResult<std::collections::HashSet<(String, String)>, String> {
        let known = self.candidate_post_states.lock().unwrap();
        Ok(pairs
            .iter()
            .map(|(id, c)| ((*id).to_string(), (*c).to_string()))
            .filter(|pair| known.contains(pair))
            .collect())
    }

    async fn pull_state_commitments_batch(
        &self,
        account_ids: &[&str],
    ) -> StdResult<std::collections::HashMap<String, String>, String> {
        self.state_commitments_calls
            .lock()
            .unwrap()
            .push(account_ids.iter().map(|id| (*id).to_string()).collect());
        if let Some(error) = self.state_commitments_errors.lock().unwrap().pop() {
            return Err(error);
        }
        let stored = self.state_commitments.lock().unwrap();
        Ok(account_ids
            .iter()
            .filter_map(|id| stored.get(*id).map(|c| ((*id).to_string(), c.clone())))
            .collect())
    }

    /// The head of the stored state, without consuming a response: see
    /// [`Self::peek_stored_state`].
    async fn pull_state_head(
        &self,
        _account_id: &str,
    ) -> StdResult<crate::state_object::StateHead, String> {
        if let Some(head) = self.pull_state_head_override.lock().unwrap().clone() {
            return Ok(head);
        }
        self.peek_stored_state()
            .map(|state| crate::state_object::StateHead {
                commitment: state.commitment,
                nonce: state.nonce,
            })
    }

    async fn backfill_state_nonce(
        &self,
        account_id: &str,
        commitment: &str,
        nonce: u64,
    ) -> StdResult<bool, String> {
        self.backfill_state_nonce_calls.lock().unwrap().push((
            account_id.to_string(),
            commitment.to_string(),
            nonce,
        ));
        self.backfill_state_nonce_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(true))
    }

    async fn pull_delta(&self, _account_id: &str, _nonce: u64) -> StdResult<DeltaObject, String> {
        self.pull_delta_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Err("Mock: delta not found".to_string()))
    }

    async fn pull_deltas_after(
        &self,
        _account_id: &str,
        _from_nonce: u64,
    ) -> StdResult<Vec<DeltaObject>, String> {
        self.pull_deltas_after_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    // An explicit response wins; otherwise mirror the trait default over
    // the `pull_deltas_after` queue so existing tests keep driving the
    // processor through `with_pull_deltas_after`.
    async fn pull_candidate_deltas(&self, account_id: &str) -> StdResult<Vec<DeltaObject>, String> {
        if let Some(response) = self.pull_candidate_deltas_responses.lock().unwrap().pop() {
            return response;
        }
        let mut deltas: Vec<DeltaObject> = self
            .pull_deltas_after(account_id, 0)
            .await?
            .into_iter()
            .filter(|delta| delta.status.is_candidate())
            .collect();
        deltas.sort_by_key(|delta| delta.nonce);
        Ok(deltas)
    }

    async fn pull_recent_candidate_deltas(
        &self,
        since: chrono::DateTime<chrono::Utc>,
        cursor: Option<&crate::storage::RecentCandidateCursor>,
        limit: u32,
    ) -> StdResult<Vec<DeltaObject>, String> {
        self.pull_recent_candidate_deltas_calls
            .lock()
            .unwrap()
            .push((since, cursor.cloned(), limit));
        self.pull_recent_candidate_deltas_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    // An explicit response wins; otherwise no retained rows, so tests
    // that never touch issue #345 recovery see no behavior change.
    async fn pull_recoverable_deltas(
        &self,
        _account_id: &str,
        _abandoned_since: chrono::DateTime<chrono::Utc>,
    ) -> StdResult<Vec<DeltaObject>, String> {
        self.pull_recoverable_deltas_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    async fn list_accounts_with_recoverable_deltas(
        &self,
        _abandoned_since: chrono::DateTime<chrono::Utc>,
    ) -> StdResult<Vec<String>, String> {
        self.list_accounts_with_recoverable_deltas_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    async fn pull_superseded_deltas(
        &self,
        _account_id: &str,
        _since: chrono::DateTime<chrono::Utc>,
    ) -> StdResult<Vec<crate::storage::SupersededDelta>, String> {
        self.pull_superseded_deltas_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    async fn prune_superseded_deltas(
        &self,
        account_id: &str,
        before: chrono::DateTime<chrono::Utc>,
    ) -> StdResult<u64, String> {
        self.prune_superseded_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), before));
        Ok(0)
    }

    async fn submit_delta_proposal(
        &self,
        commitment: &str,
        proposal: &DeltaObject,
    ) -> Result<(), String> {
        self.submit_delta_proposal_calls
            .lock()
            .unwrap()
            .push((commitment.to_string(), proposal.clone()));
        self.submit_delta_proposal_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    async fn admit_delta_proposal(
        &self,
        admission: crate::storage::ProposalAdmission,
    ) -> Result<crate::storage::ProposalWrite, String> {
        if self
            .admit_already_stored
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(crate::storage::ProposalWrite::AlreadyStored);
        }
        if self
            .admit_tail_moved
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(crate::storage::ProposalWrite::TailMoved);
        }
        let viable = self
            .pull_pending_proposals(&admission.proposal.account_id)
            .await?
            .into_iter()
            .filter(|record| {
                record.proposal.prev_commitment == admission.proposal.prev_commitment
                    && admission
                        .viable_nonce
                        .is_none_or(|viable| record.proposal.nonce == viable)
            })
            .count();
        if viable >= admission.max_viable_proposals {
            return Ok(crate::storage::ProposalWrite::PendingLimit {
                limit: admission.max_viable_proposals,
            });
        }
        if admission.request_bytes > admission.max_account_request_bytes {
            return Ok(crate::storage::ProposalWrite::AccountRequestBytesLimit {
                limit: admission.max_account_request_bytes,
                used: 0,
            });
        }
        self.submit_delta_proposal(&admission.commitment, &admission.proposal)
            .await?;
        Ok(crate::storage::ProposalWrite::Stored)
    }

    async fn viable_request_bytes(
        &self,
        _account_id: &str,
        _prev_commitment: &str,
        _viable_nonce: Option<u64>,
    ) -> Result<u64, String> {
        Ok(self
            .viable_request_bytes
            .load(std::sync::atomic::Ordering::SeqCst))
    }

    async fn pull_delta_proposal(
        &self,
        account_id: &str,
        commitment: &str,
    ) -> Result<DeltaObject, String> {
        self.pull_delta_proposal_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), commitment.to_string()));
        self.pull_delta_proposal_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Err("Mock: proposal not found".to_string()))
    }

    async fn pull_all_delta_proposals(
        &self,
        account_id: &str,
    ) -> Result<Vec<crate::storage::ProposalRecord>, String> {
        self.pull_all_delta_proposals_calls
            .lock()
            .unwrap()
            .push(account_id.to_string());
        self.pull_all_delta_proposals_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
            .map(|proposals| {
                proposals
                    .into_iter()
                    .map(delta_to_proposal_record)
                    .collect()
            })
    }

    async fn update_delta_proposal(
        &self,
        commitment: &str,
        proposal: &DeltaObject,
    ) -> Result<(), String> {
        self.update_delta_proposal_calls
            .lock()
            .unwrap()
            .push((commitment.to_string(), proposal.clone()));
        self.update_delta_proposal_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    async fn update_delta_proposal_if_status(
        &self,
        commitment: &str,
        proposal: &DeltaObject,
        _expected: &DeltaStatus,
    ) -> Result<bool, String> {
        let response = self
            .update_delta_proposal_if_status_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(true));
        if matches!(response, Ok(true)) {
            self.update_delta_proposal_calls
                .lock()
                .unwrap()
                .push((commitment.to_string(), proposal.clone()));
        }
        response
    }

    async fn delete_delta_proposal(
        &self,
        account_id: &str,
        commitment: &str,
    ) -> Result<(), String> {
        self.delete_delta_proposal_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), commitment.to_string()));
        self.delete_delta_proposal_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(()))
    }

    async fn delete_delta(&self, account_id: &str, nonce: u64) -> Result<(), String> {
        self.delete_delta_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), nonce));
        Ok(())
    }

    async fn request_candidate_abandon(
        &self,
        _account_id: &str,
        _nonce: u64,
        _new_commitment: &str,
        _now: &str,
    ) -> Result<crate::storage::AbandonIntent, String> {
        self.request_candidate_abandon_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::AbandonIntent::Recorded))
    }

    async fn update_delta_status(
        &self,
        account_id: &str,
        nonce: u64,
        status: crate::delta_object::DeltaStatus,
    ) -> Result<(), String> {
        self.update_delta_status_calls.lock().unwrap().push((
            account_id.to_string(),
            nonce,
            status,
        ));
        Ok(())
    }

    async fn submit_candidate(
        &self,
        metadata: &dyn crate::metadata::MetadataStore,
        delta: &DeltaObject,
        now: &str,
        policy: crate::storage::CandidatePolicy,
    ) -> Result<crate::storage::CandidateSubmission, String> {
        if let Some(response) = self.submit_candidate_responses.lock().unwrap().pop() {
            return response;
        }
        crate::storage::submit_candidate_sequential(self, metadata, delta, now, policy).await
    }

    async fn promote_candidate(
        &self,
        metadata: &dyn crate::metadata::MetadataStore,
        promotion: crate::storage::CandidatePromotion,
    ) -> Result<crate::storage::PromoteWrite, String> {
        self.promote_candidate_fences
            .lock()
            .unwrap()
            .push(promotion.fence.clone());
        self.promote_candidate_sources
            .lock()
            .unwrap()
            .push(promotion.source);
        if let Some(response) = self.promote_candidate_responses.lock().unwrap().pop() {
            return response;
        }
        crate::storage::promote_candidate_sequential(self, metadata, promotion).await
    }

    async fn create_execution_reservation(
        &self,
        reservation: crate::storage::NewExecutionReservation,
    ) -> Result<crate::storage::ReservationWrite, String> {
        self.create_execution_reservation_calls
            .lock()
            .unwrap()
            .push(reservation);
        self.create_execution_reservation_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::ReservationWrite::Created { attempt: 1 }))
    }

    async fn renew_execution_reservation(
        &self,
        _account_id: &str,
        _fence: &crate::storage::LeaseFence,
        _lease_expires_at: chrono::DateTime<chrono::Utc>,
        _phase: crate::storage::ExecutionPhase,
    ) -> Result<crate::storage::ReservationUpdate, String> {
        self.renew_execution_reservation_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::ReservationUpdate::Applied))
    }

    async fn claim_execution_reservation(
        &self,
        _account_id: &str,
        _expected: &crate::storage::LeaseFence,
        _claimant: &crate::storage::LeaseFence,
        _lease_expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::storage::ClaimWrite, String> {
        self.claim_execution_reservation_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::ClaimWrite::Claimed))
    }

    async fn load_active_execution(
        &self,
        _account_id: &str,
    ) -> Result<Option<crate::storage::ExecutionRecord>, String> {
        self.load_active_execution_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    async fn load_latest_execution(
        &self,
        _account_id: &str,
        _proposal_id: &str,
    ) -> Result<Option<crate::storage::ExecutionRecord>, String> {
        self.load_latest_execution_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }

    async fn admit_execution_candidate(
        &self,
        _metadata: &dyn crate::metadata::MetadataStore,
        admission: crate::storage::CandidateAdmission,
    ) -> Result<crate::storage::AdmissionWrite, String> {
        self.admit_execution_candidate_calls
            .lock()
            .unwrap()
            .push(admission);
        self.admit_execution_candidate_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::AdmissionWrite::Admitted))
    }

    async fn resolve_execution(
        &self,
        _metadata: &dyn crate::metadata::MetadataStore,
        resolution: crate::storage::ExecutionResolution,
    ) -> Result<crate::storage::ResolveWrite, String> {
        self.execution_resolution_calls
            .lock()
            .unwrap()
            .push(resolution);
        self.resolve_execution_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::ResolveWrite::Resolved))
    }

    async fn fail_execution(
        &self,
        resolution: crate::storage::ExecutionResolution,
    ) -> Result<crate::storage::ResolveWrite, String> {
        self.execution_resolution_calls
            .lock()
            .unwrap()
            .push(resolution);
        self.fail_execution_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::storage::ResolveWrite::Resolved))
    }

    async fn settle_promoted_execution(
        &self,
        _account_id: &str,
        _fence: &crate::storage::LeaseFence,
        _now: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::storage::SettleWrite, String> {
        Ok(crate::storage::SettleWrite::NotPromoted)
    }

    async fn list_active_executions(&self) -> Result<Vec<crate::storage::ExecutionRecord>, String> {
        self.list_active_executions_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(Vec::new()))
    }

    async fn prune_execution_records(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
        limit: usize,
    ) -> Result<usize, String> {
        self.prune_execution_records_calls
            .lock()
            .unwrap()
            .push((cutoff, limit));
        self.prune_execution_records_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(0))
    }

    async fn discard_candidate(
        &self,
        metadata: &dyn crate::metadata::MetadataStore,
        account_id: &str,
        nonce: u64,
        kind: crate::storage::DeltaStatusKind,
        now: &str,
        _fence: Option<&crate::storage::LeaseFence>,
    ) -> Result<crate::storage::CanonicalWrite, String> {
        self.discard_candidate_calls
            .lock()
            .unwrap()
            .push((account_id.to_string(), nonce, kind));
        if let Some(response) = self.discard_candidate_responses.lock().unwrap().pop() {
            return response;
        }
        crate::storage::discard_candidate_sequential(self, metadata, account_id, nonce, kind, now)
            .await
    }

    async fn update_candidate_status(
        &self,
        account_id: &str,
        nonce: u64,
        status: crate::delta_object::DeltaStatus,
        _fence: Option<&crate::storage::LeaseFence>,
    ) -> Result<crate::storage::CanonicalWrite, String> {
        if let Some(response) = self.update_candidate_status_responses.lock().unwrap().pop() {
            return response;
        }
        crate::storage::update_candidate_status_sequential(self, account_id, nonce, status).await
    }

    // Dashboard read APIs (feature `005-operator-dashboard-metrics`).

    async fn list_account_deltas_paged(
        &self,
        _account_id: &str,
        _limit: u32,
        _cursor: Option<crate::storage::AccountDeltaCursor>,
    ) -> Result<Vec<DeltaObject>, String> {
        self.list_account_deltas_paged_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn list_canonical_deltas_paged(
        &self,
        _account_id: &str,
        _limit: u32,
        _cursor: Option<crate::storage::AccountDeltaCursor>,
    ) -> Result<Vec<DeltaObject>, String> {
        self.list_canonical_deltas_paged_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn list_account_proposals_paged(
        &self,
        _account_id: &str,
        _limit: u32,
        _cursor: Option<crate::storage::AccountProposalCursor>,
    ) -> Result<Vec<crate::storage::ProposalRecord>, String> {
        self.list_account_proposals_paged_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn list_global_deltas_paged(
        &self,
        _limit: u32,
        _cursor: Option<crate::storage::GlobalDeltaCursor>,
        _status_filter: Option<Vec<crate::storage::DeltaStatusKind>>,
    ) -> Result<Vec<crate::storage::GlobalDeltaRow>, String> {
        self.list_global_deltas_paged_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn list_global_proposals_paged(
        &self,
        _limit: u32,
        _cursor: Option<crate::storage::GlobalProposalCursor>,
    ) -> Result<Vec<crate::storage::ProposalRecord>, String> {
        self.list_global_proposals_paged_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn count_deltas_by_status(&self) -> Result<crate::storage::DeltaStatusCounts, String> {
        *self.count_deltas_by_status_calls.lock().unwrap() += 1;
        self.count_deltas_by_status_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(crate::storage::DeltaStatusCounts::default()))
    }

    async fn count_in_flight_proposals(&self) -> Result<u64, String> {
        self.count_in_flight_proposals_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(0))
    }

    async fn latest_activity_timestamp(
        &self,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
        self.latest_activity_timestamp_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(None))
    }
}

#[derive(Clone, Default)]
#[allow(clippy::type_complexity)]
pub struct MockMetadataStore {
    pub get_responses: Arc<StdMutex<Vec<GetMetadataResult>>>,
    pub get_calls: Arc<StdMutex<Vec<String>>>,
    /// Rows served by id for every `get`, ahead of `get_responses`.
    pub rows_by_id:
        Arc<StdMutex<std::collections::HashMap<String, crate::metadata::AccountMetadata>>>,
    pub set_responses: Arc<StdMutex<Vec<StdResult<(), String>>>>,
    pub set_calls: Arc<StdMutex<Vec<crate::metadata::AccountMetadata>>>,
    pub create_responses: Arc<StdMutex<Vec<StdResult<bool, String>>>>,
    pub create_calls: Arc<StdMutex<Vec<crate::metadata::AccountMetadata>>>,
    pub list_responses: Arc<StdMutex<Vec<ListResult>>>,
    pub list_paged_responses:
        Arc<StdMutex<Vec<StdResult<Vec<crate::metadata::AccountMetadata>, String>>>>,
    pub list_with_pending_candidates_responses: Arc<StdMutex<Vec<ListResult>>>,
    pub list_release_sweep_ids_responses: Arc<StdMutex<Vec<ListResult>>>,
    pub list_release_sweep_ids_calls: Arc<StdMutex<Vec<(Option<String>, u32)>>>,
    pub update_timestamp_cas_responses: Arc<StdMutex<Vec<StdResult<bool, String>>>>,
    pub update_timestamp_cas_calls: Arc<StdMutex<Vec<(String, String, i64)>>>,
    pub find_by_cosigner_commitment_responses: Arc<StdMutex<Vec<ListResult>>>,
    pub find_by_cosigner_commitment_calls: Arc<StdMutex<Vec<String>>>,
    /// Account ids passed to `set_released_if_state`, in call order.
    pub set_released_calls: Arc<StdMutex<Vec<String>>>,
    /// The expected state commitment each `set_released_if_state` call
    /// carried, in call order.
    pub set_released_expected_states: Arc<StdMutex<Vec<String>>>,
    pub set_released_responses:
        Arc<StdMutex<Vec<StdResult<crate::metadata::ReleaseTransition, String>>>>,
    /// `(account_id, expected_state_commitment)` per
    /// `clear_released_if_state` call.
    pub clear_released_calls: Arc<StdMutex<Vec<(String, String)>>>,
    pub clear_released_responses:
        Arc<StdMutex<Vec<StdResult<crate::metadata::ClearTransition, String>>>>,
    pub count_release_sweep_accounts_responses: Arc<StdMutex<Vec<StdResult<usize, String>>>>,
    /// Scripted `filter_release_sweep_ids` answers, popped last first;
    /// when empty the membership is computed from `rows_by_id`.
    pub filter_release_sweep_ids_responses:
        Arc<StdMutex<Vec<StdResult<crate::metadata::ReleaseSweepMembership, String>>>>,
    /// The ids of every `filter_release_sweep_ids` call, in order.
    pub filter_release_sweep_ids_calls: Arc<StdMutex<Vec<Vec<String>>>>,
    /// Reported by [`MetadataStore::pool_status`]. Defaults to `None`;
    /// set via [`Self::with_pool_status`].
    pub pool_status: Option<crate::storage::PoolStatus>,
}

impl MockMetadataStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_get(
        self,
        response: StdResult<Option<crate::metadata::AccountMetadata>, String>,
    ) -> Self {
        self.get_responses.lock().unwrap().push(response);
        self
    }

    /// Serve `metadata` for every `get` of its account id.
    pub fn with_row(self, metadata: crate::metadata::AccountMetadata) -> Self {
        self.rows_by_id
            .lock()
            .unwrap()
            .insert(metadata.account_id.clone(), metadata);
        self
    }

    pub fn with_create(self, response: StdResult<bool, String>) -> Self {
        self.create_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_set(self, response: StdResult<(), String>) -> Self {
        self.set_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_list(self, response: StdResult<Vec<String>, String>) -> Self {
        self.list_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_pool_status(mut self, status: crate::storage::PoolStatus) -> Self {
        self.pool_status = Some(status);
        self
    }

    pub fn with_list_paged(
        self,
        response: StdResult<Vec<crate::metadata::AccountMetadata>, String>,
    ) -> Self {
        self.list_paged_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_list_with_pending_candidates(
        self,
        response: StdResult<Vec<String>, String>,
    ) -> Self {
        self.list_with_pending_candidates_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    /// Queue one `list_release_sweep_ids` answer. Responses pop LIFO like
    /// every other queue here; an empty queue answers an empty page.
    pub fn with_list_release_sweep_ids(self, response: StdResult<Vec<String>, String>) -> Self {
        self.list_release_sweep_ids_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_list_release_sweep_ids_calls(&self) -> Vec<(Option<String>, u32)> {
        self.list_release_sweep_ids_calls.lock().unwrap().clone()
    }

    /// Queue one `set_released_if_state` answer; the default with an
    /// empty queue is `Ok(Released)`.
    pub fn with_set_released(
        self,
        response: StdResult<crate::metadata::ReleaseTransition, String>,
    ) -> Self {
        self.set_released_responses.lock().unwrap().push(response);
        self
    }

    /// Queue one `filter_release_sweep_ids` answer, ahead of the
    /// membership computed from the rows.
    pub fn with_filter_release_sweep_ids(
        self,
        response: StdResult<crate::metadata::ReleaseSweepMembership, String>,
    ) -> Self {
        self.filter_release_sweep_ids_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_filter_release_sweep_ids_calls(&self) -> Vec<Vec<String>> {
        self.filter_release_sweep_ids_calls.lock().unwrap().clone()
    }

    /// Queue one `count_release_sweep_accounts` answer; the default with
    /// an empty queue is `Ok(0)`.
    pub fn with_count_release_sweep_accounts(self, response: StdResult<usize, String>) -> Self {
        self.count_release_sweep_accounts_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn with_update_timestamp_cas(self, response: StdResult<bool, String>) -> Self {
        self.update_timestamp_cas_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    /// Queue one `clear_released_if_state` answer; the default with an
    /// empty queue is `Ok(NotReleased)`.
    pub fn with_clear_released(
        self,
        response: StdResult<crate::metadata::ClearTransition, String>,
    ) -> Self {
        self.clear_released_responses.lock().unwrap().push(response);
        self
    }

    pub fn with_find_by_cosigner_commitment(
        self,
        response: StdResult<Vec<String>, String>,
    ) -> Self {
        self.find_by_cosigner_commitment_responses
            .lock()
            .unwrap()
            .push(response);
        self
    }

    pub fn get_find_by_cosigner_commitment_calls(&self) -> Vec<String> {
        self.find_by_cosigner_commitment_calls
            .lock()
            .unwrap()
            .clone()
    }

    pub fn get_get_calls(&self) -> Vec<String> {
        self.get_calls.lock().unwrap().clone()
    }

    pub fn get_create_calls(&self) -> Vec<crate::metadata::AccountMetadata> {
        self.create_calls.lock().unwrap().clone()
    }

    pub fn get_set_calls(&self) -> Vec<crate::metadata::AccountMetadata> {
        self.set_calls.lock().unwrap().clone()
    }

    pub fn get_update_timestamp_cas_calls(&self) -> Vec<(String, String, i64)> {
        self.update_timestamp_cas_calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl MetadataStore for MockMetadataStore {
    fn pool_status(&self) -> Option<crate::storage::PoolStatus> {
        self.pool_status
    }

    async fn get(
        &self,
        account_id: &str,
    ) -> StdResult<Option<crate::metadata::AccountMetadata>, String> {
        self.get_calls.lock().unwrap().push(account_id.to_string());
        if let Some(row) = self.rows_by_id.lock().unwrap().get(account_id) {
            return Ok(Some(row.clone()));
        }
        let mut responses = self.get_responses.lock().unwrap();
        // Return cloned last response if multiple calls expected, otherwise pop
        if responses.len() > 1 {
            responses.pop().unwrap_or(Ok(None))
        } else {
            // Clone the last response to allow multiple gets without consuming
            responses.last().cloned().unwrap_or(Ok(None))
        }
    }

    async fn set(&self, metadata: crate::metadata::AccountMetadata) -> StdResult<(), String> {
        self.set_calls.lock().unwrap().push(metadata);
        // Always allow set operations by default
        self.set_responses.lock().unwrap().pop().unwrap_or(Ok(()))
    }

    async fn create(&self, metadata: crate::metadata::AccountMetadata) -> StdResult<bool, String> {
        self.create_calls.lock().unwrap().push(metadata);
        self.create_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(true))
    }

    async fn list(&self) -> StdResult<Vec<String>, String> {
        self.list_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    async fn count(&self) -> StdResult<u64, String> {
        self.list().await.map(|ids| ids.len() as u64)
    }

    async fn get_for_read_at(
        &self,
        account_id: &str,
        _auth_version: i64,
    ) -> StdResult<Option<crate::metadata::AccountMetadata>, String> {
        self.get(account_id).await
    }

    async fn get_for_read(
        &self,
        account_id: &str,
    ) -> StdResult<Option<crate::metadata::AccountMetadata>, String> {
        self.get(account_id).await
    }

    async fn list_paged(
        &self,
        _limit: u32,
        _cursor: Option<crate::metadata::AccountListCursor>,
        _paused: Option<bool>,
    ) -> StdResult<Vec<crate::metadata::AccountMetadata>, String> {
        self.list_paged_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn list_with_pending_candidates(&self) -> StdResult<Vec<String>, String> {
        self.list_with_pending_candidates_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    async fn list_release_sweep_ids(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> StdResult<Vec<String>, String> {
        self.list_release_sweep_ids_calls
            .lock()
            .unwrap()
            .push((after.map(str::to_string), limit));
        self.list_release_sweep_ids_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn purge_session_floors(
        &self,
        _max_age_ms: i64,
        _clock: &dyn crate::builder::clock::Clock,
    ) -> StdResult<u64, String> {
        Ok(0)
    }

    async fn advance_session_floor(
        &self,
        account_id: &str,
        floor_key: &str,
        timestamp: i64,
        _skew_ms: i64,
        _clock: &dyn crate::builder::clock::Clock,
    ) -> StdResult<crate::metadata::SessionFloorOutcome, String> {
        self.update_last_auth_timestamp_cas(account_id, floor_key, timestamp)
            .await
            .map(|advanced| {
                if advanced {
                    crate::metadata::SessionFloorOutcome::Advanced
                } else {
                    crate::metadata::SessionFloorOutcome::Replay
                }
            })
    }

    async fn update_last_auth_timestamp_cas(
        &self,
        account_id: &str,
        signer_commitment: &str,
        new_timestamp: i64,
    ) -> StdResult<bool, String> {
        self.update_timestamp_cas_calls.lock().unwrap().push((
            account_id.to_string(),
            signer_commitment.to_string(),
            new_timestamp,
        ));
        self.update_timestamp_cas_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(true)) // Default to success
    }

    async fn find_by_cosigner_commitment(
        &self,
        commitment: &str,
    ) -> StdResult<Vec<String>, String> {
        self.find_by_cosigner_commitment_calls
            .lock()
            .unwrap()
            .push(commitment.to_string());
        self.find_by_cosigner_commitment_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(vec![]))
    }

    async fn set_pause(
        &self,
        _account_id: &str,
        now: chrono::DateTime<chrono::Utc>,
        reason: &str,
    ) -> StdResult<crate::services::account_status::PauseTransition, String> {
        Ok(crate::services::account_status::PauseTransition {
            before_state: crate::services::account_status::AccountStatus::Active,
            after_state: crate::services::account_status::AccountStatus::Paused,
            paused_at: Some(now),
            paused_reason: Some(reason.to_string()),
        })
    }

    async fn clear_pause(
        &self,
        _account_id: &str,
    ) -> StdResult<crate::services::account_status::PauseTransition, String> {
        Ok(crate::services::account_status::PauseTransition {
            before_state: crate::services::account_status::AccountStatus::Paused,
            after_state: crate::services::account_status::AccountStatus::Active,
            paused_at: None,
            paused_reason: None,
        })
    }

    async fn set_released_if_state(
        &self,
        account_id: &str,
        _now: chrono::DateTime<chrono::Utc>,
        expected_state_commitment: &str,
        _storage: &dyn crate::storage::StorageBackend,
    ) -> StdResult<crate::metadata::ReleaseTransition, String> {
        self.set_released_calls
            .lock()
            .unwrap()
            .push(account_id.to_string());
        self.set_released_expected_states
            .lock()
            .unwrap()
            .push(expected_state_commitment.to_string());
        self.set_released_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::metadata::ReleaseTransition::Released))
    }

    async fn clear_released_if_state(
        &self,
        account_id: &str,
        expected_state_commitment: &str,
        _storage: &dyn crate::storage::StorageBackend,
    ) -> StdResult<crate::metadata::ClearTransition, String> {
        self.clear_released_calls.lock().unwrap().push((
            account_id.to_string(),
            expected_state_commitment.to_string(),
        ));
        self.clear_released_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(crate::metadata::ClearTransition::NotReleased))
    }

    async fn count_release_sweep_accounts(&self) -> StdResult<usize, String> {
        self.count_release_sweep_accounts_responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Ok(0))
    }

    async fn filter_release_sweep_ids(
        &self,
        ids: &[String],
    ) -> StdResult<crate::metadata::ReleaseSweepMembership, String> {
        self.filter_release_sweep_ids_calls
            .lock()
            .unwrap()
            .push(ids.to_vec());
        if let Some(response) = self
            .filter_release_sweep_ids_responses
            .lock()
            .unwrap()
            .pop()
        {
            return response;
        }
        let rows = self.rows_by_id.lock().unwrap();
        let mut membership = crate::metadata::ReleaseSweepMembership::default();
        for id in ids {
            match rows.get(id) {
                Some(row) if row.released_at.is_none() && row.network_config.is_miden() => {
                    if row.has_pending_candidate {
                        membership.pending_candidate.push(id.clone());
                    } else {
                        membership.sweepable.push(id.clone());
                    }
                }
                _ => {}
            }
        }
        Ok(membership)
    }
}
