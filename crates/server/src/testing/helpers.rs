use std::collections::HashMap;
use std::sync::Arc;

use crate::ack::AckRegistry;
use crate::api::grpc::GuardianService;
use crate::builder::handle::{HttpRouterConfig, build_http_router};
use crate::dashboard::DashboardState;
use crate::metadata::auth::Auth;
use crate::metadata::filesystem::FilesystemMetadataStore;
use crate::middleware::{BodyLimitConfig, RateLimitConfig, RateLimitStore};
use crate::network::{NetworkClient, StateVerification};
use crate::state::AppState;
use crate::storage::StorageBackend;
use crate::storage::filesystem::FilesystemService;
use crate::testing::mocks::MockNetworkClient;
use async_trait::async_trait;
use chrono::Utc;
use guardian_shared::auth_request_message::AuthRequestMessage;
use guardian_shared::auth_request_payload::AuthRequestPayload;
use guardian_shared::hex::IntoHex;
use guardian_shared::{FromJson, ToJson};
use miden_protocol::account::AccountCodePatch;
use miden_protocol::account::{AccountDelta, AccountId, AccountVaultDelta};
use miden_protocol::crypto::dsa::ecdsa_k256_keccak::SigningKey as EcdsaSecretKey;
use miden_protocol::crypto::dsa::falcon512_eidos::SecretKey;
use miden_protocol::transaction::{
    InputNotes, RawOutputNotes, TransactionLogs, TransactionSummary, TransactionSummaryUserParams,
};
use miden_protocol::utils::serde::Serializable;
use miden_protocol::{Felt, Word, ZERO};
use prost::Message;

pub use crate::api::grpc::guardian::*;
pub use tonic::{Request, metadata::MetadataValue};

/// Committed transactions per account as `(block, initial, final)` state
/// commitments.
type TransactionLog = HashMap<String, Vec<(u32, String, String)>>;

pub struct IntegrationMockNetworkClient {
    miden_client: crate::network::miden::MidenNetworkClient,
    initial_commitments: std::sync::Mutex<HashMap<String, String>>,
    /// Published on-chain state per account, as the release sweep's
    /// storage read would see it (issue #434): the account JSON whose
    /// guardian slot is inspected with the real inspector. Absent =
    /// the account does not publish its storage (`Opaque`).
    published_states: std::sync::Mutex<HashMap<String, serde_json::Value>>,
    /// Committed transactions per account as `(block, initial, final)`
    /// state commitments, as `SyncTransactions` would list them.
    transactions: std::sync::Mutex<TransactionLog>,
    /// The chain tip every read answers at; `advance_chain` moves it.
    chain_tip: std::sync::atomic::AtomicU32,
}

impl IntegrationMockNetworkClient {
    pub fn new(miden_client: crate::network::miden::MidenNetworkClient) -> Self {
        Self {
            miden_client,
            initial_commitments: std::sync::Mutex::new(HashMap::new()),
            published_states: std::sync::Mutex::new(HashMap::new()),
            transactions: std::sync::Mutex::new(HashMap::new()),
            chain_tip: std::sync::atomic::AtomicU32::new(1),
        }
    }

    /// Record a transaction the chain committed against `account_id` in
    /// `block`, moving the tip up to it if needed.
    pub fn register_transaction(
        &mut self,
        account_id: String,
        block: u32,
        initial_state_commitment: String,
        final_state_commitment: String,
    ) {
        self.chain_tip
            .fetch_max(block, std::sync::atomic::Ordering::SeqCst);
        self.transactions
            .lock()
            .expect("transactions lock")
            .entry(account_id)
            .or_default()
            .push((block, initial_state_commitment, final_state_commitment));
    }

    /// Answer every read at `tip` from now on.
    pub fn set_chain_tip(&self, tip: u32) {
        self.chain_tip
            .store(tip, std::sync::atomic::Ordering::SeqCst);
    }

    /// Produce one more (empty) block.
    pub fn advance_chain(&self) {
        self.chain_tip
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn register_account(&mut self, account_id: String, commitment: String) {
        self.initial_commitments
            .lock()
            .expect("commitments lock")
            .insert(account_id, commitment);
    }

    /// Move the registered on-chain commitment after the client has been
    /// shared with an `AppState` — the e2e twin of a transaction landing
    /// (or the chain advancing) between two worker passes.
    pub fn set_on_chain_commitment(&self, account_id: &str, commitment: &str) {
        self.initial_commitments
            .lock()
            .expect("commitments lock")
            .insert(account_id.to_string(), commitment.to_string());
    }

    /// Register the account state the chain publishes for `account_id`.
    /// `fetch_on_chain_guardian_binding` then reports the registered
    /// commitment together with the guardian key this state carries,
    /// mirroring a public account whose storage the node serves.
    pub fn publish_state(&mut self, account_id: String, state_json: serde_json::Value) {
        self.published_states
            .lock()
            .expect("published states lock")
            .insert(account_id, state_json);
    }
}

#[async_trait]
impl NetworkClient for IntegrationMockNetworkClient {
    fn get_state_head(
        &self,
        _account_id: &str,
        state_json: &serde_json::Value,
    ) -> Result<crate::state_object::StateHead, String> {
        use miden_protocol::account::Account;

        let account = Account::from_json(state_json)
            .map_err(|e| format!("Failed to deserialize account: {e}"))?;

        let local_commitment = account.to_commitment();
        let local_commitment_hex = format!("0x{}", hex::encode(local_commitment.as_bytes()));

        Ok(crate::state_object::StateHead {
            commitment: local_commitment_hex,
            nonce: Some(account.nonce().as_canonical_u64()),
        })
    }

    async fn verify_commitment(
        &self,
        account_id: &str,
        expected_commitment: &str,
        _read_mode: crate::network::RpcReadMode,
    ) -> Result<StateVerification, String> {
        let mut commitments = self.initial_commitments.lock().expect("commitments lock");
        if let Some(on_chain_commitment) = commitments.get(account_id) {
            if expected_commitment != on_chain_commitment {
                return Ok(StateVerification::Mismatch {
                    on_chain: on_chain_commitment.clone(),
                });
            }
        } else {
            commitments.insert(account_id.to_string(), expected_commitment.to_string());
        }

        Ok(StateVerification::Match)
    }

    async fn observe_commitment(
        &self,
        account_id: &str,
        expected_commitment: &str,
        read_mode: crate::network::RpcReadMode,
    ) -> Result<crate::network::ObservedState, String> {
        let verification = self
            .verify_commitment(account_id, expected_commitment, read_mode)
            .await?;
        Ok(crate::network::ObservedState {
            verification,
            block: 0,
        })
    }

    fn verify_delta(
        &self,
        prev_proof: &str,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<(), String> {
        self.miden_client
            .verify_delta(prev_proof, prev_state_json, delta_payload)
    }

    fn apply_delta(
        &self,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<crate::network::AppliedState, String> {
        self.miden_client
            .apply_delta(prev_state_json, delta_payload)
    }

    fn verify_and_apply_delta(
        &self,
        prev_proof: &str,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<crate::network::AppliedState, String> {
        self.miden_client
            .verify_and_apply_delta(prev_proof, prev_state_json, delta_payload)
    }

    fn verify_and_apply_delta_to_account(
        &self,
        prev_proof: &str,
        prev_account: miden_protocol::account::Account,
        delta_payload: &serde_json::Value,
    ) -> Result<crate::network::AppliedState, String> {
        self.miden_client
            .verify_and_apply_delta_to_account(prev_proof, prev_account, delta_payload)
    }

    fn merge_deltas(
        &self,
        delta_payloads: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        self.miden_client.merge_deltas(delta_payloads)
    }

    fn delta_proposal_id(
        &self,
        account_id: &str,
        nonce: u64,
        delta_payload: &serde_json::Value,
    ) -> Result<String, String> {
        self.miden_client
            .delta_proposal_id(account_id, nonce, delta_payload)
    }

    fn validate_account_id(&self, account_id: &str) -> Result<(), String> {
        self.miden_client.validate_account_id(account_id)
    }

    fn validate_credential(
        &self,
        _state_json: &serde_json::Value,
        _credential: &crate::metadata::auth::Credentials,
        _auth: &crate::metadata::auth::Auth,
    ) -> Result<(), String> {
        // For integration tests, skip actual validation since test keys won't match account fixture
        Ok(())
    }

    fn validate_guardian_commitment(
        &self,
        _state_json: &serde_json::Value,
        _expected_guardian_commitment: &str,
        _expected_guardian_scheme: guardian_shared::SignatureScheme,
    ) -> Result<(), String> {
        Ok(())
    }

    fn extract_guardian_commitment(
        &self,
        state_json: &serde_json::Value,
    ) -> Result<Option<String>, String> {
        self.miden_client.extract_guardian_commitment(state_json)
    }

    async fn fetch_on_chain_guardian_binding(
        &self,
        account_id: &str,
        _read_mode: crate::network::RpcReadMode,
    ) -> Result<crate::network::OnChainGuardianBinding, String> {
        let published = self
            .published_states
            .lock()
            .expect("published states lock")
            .get(account_id)
            .cloned();
        let Some(state_json) = published else {
            return Ok(crate::network::OnChainGuardianBinding::Opaque);
        };
        let on_chain_commitment = self
            .initial_commitments
            .lock()
            .expect("commitments lock")
            .get(account_id)
            .cloned()
            .ok_or_else(|| format!("no registered on-chain commitment for {account_id}"))?;
        let guardian_commitment = self.miden_client.extract_guardian_commitment(&state_json)?;
        let nonce = self
            .miden_client
            .account_nonce(&state_json)?
            .ok_or_else(|| "published state carries no nonce".to_string())?;
        Ok(crate::network::OnChainGuardianBinding::Visible {
            on_chain_commitment,
            guardian_commitment,
            nonce,
            block_num: self.chain_tip.load(std::sync::atomic::Ordering::SeqCst),
        })
    }

    async fn find_transaction_ending_at(
        &self,
        account_id: &str,
        final_state_commitment: &str,
        from_block: u32,
        _read_mode: crate::network::RpcReadMode,
    ) -> Result<crate::network::TransactionSearch, String> {
        let tip = self.chain_tip.load(std::sync::atomic::Ordering::SeqCst);
        let found_in_block = self
            .transactions
            .lock()
            .expect("transactions lock")
            .get(account_id)
            .and_then(|transactions| {
                transactions
                    .iter()
                    .filter(|(block, _, _)| (from_block..=tip).contains(block))
                    .find(|(_, _, final_commitment)| final_commitment == final_state_commitment)
                    .map(|(block, _, _)| *block)
            });
        Ok(crate::network::TransactionSearch {
            found_in_block,
            resume_from_block: tip.saturating_add(1).max(from_block),
        })
    }

    fn account_nonce(&self, state_json: &serde_json::Value) -> Result<Option<u64>, String> {
        self.miden_client.account_nonce(state_json)
    }

    fn account_auth_binding(
        &self,
        state_json: &serde_json::Value,
    ) -> Result<Option<crate::network::AuthBinding>, String> {
        self.miden_client.account_auth_binding(state_json)
    }

    fn validate_multisig_auth(&self, state_json: &serde_json::Value) -> Result<(), String> {
        self.miden_client.validate_multisig_auth(state_json)
    }

    fn validate_first_state(&self, state_json: &serde_json::Value) -> Result<(), String> {
        self.miden_client.validate_first_state(state_json)
    }

    async fn should_update_auth(
        &self,
        state_json: &serde_json::Value,
        current_auth: &Auth,
    ) -> Result<Option<Auth>, String> {
        self.miden_client
            .should_update_auth(state_json, current_auth)
            .await
    }
}

pub async fn create_test_app_state() -> AppState {
    let storage_dir =
        std::env::temp_dir().join(format!("guardian_test_storage_{}", uuid::Uuid::new_v4()));
    let metadata_dir =
        std::env::temp_dir().join(format!("guardian_test_metadata_{}", uuid::Uuid::new_v4()));
    let keystore_dir =
        std::env::temp_dir().join(format!("guardian_test_keystore_{}", uuid::Uuid::new_v4()));

    std::fs::create_dir_all(&storage_dir).expect("Failed to create storage directory");
    std::fs::create_dir_all(&metadata_dir).expect("Failed to create metadata directory");
    std::fs::create_dir_all(&keystore_dir).expect("Failed to create keystore directory");

    let storage = FilesystemService::new(storage_dir)
        .await
        .expect("Failed to create storage");
    let metadata = FilesystemMetadataStore::new(metadata_dir)
        .await
        .expect("Failed to create metadata");

    let storage_backend: Arc<dyn StorageBackend> = Arc::new(storage);

    let mock_client = MockNetworkClient::new();
    let ack = AckRegistry::new(keystore_dir)
        .await
        .expect("Failed to create signer registry");

    AppState {
        execution: Default::default(),
        miden_sessions: std::sync::Arc::new(crate::session::MidenSessions::default()),
        modules: None,
        storage: storage_backend,
        metadata: Arc::new(metadata),
        network_client: Arc::new(mock_client),
        ack,
        canonicalization: Some(crate::canonicalization::CanonicalizationConfig::default()),
        release_sweep: None,
        block_watch: None,
        clock: Arc::new(crate::clock::SystemClock),
        dashboard: Arc::new(DashboardState::default()),
        auditor: Arc::new(crate::audit::LogAuditor::new()),
        #[cfg(feature = "evm")]
        evm: Arc::new(crate::evm::EvmAppState::for_tests()),
    }
}

pub fn create_grpc_service(state: AppState) -> GuardianService {
    GuardianService { app_state: state }
}

pub fn create_request_with_auth<T>(
    payload: T,
    pubkey: &str,
    sig: &str,
    timestamp: i64,
) -> Request<T> {
    let mut request = Request::new(payload);
    let metadata = request.metadata_mut();

    metadata.insert(
        "x-pubkey",
        MetadataValue::try_from(pubkey).expect("Valid pubkey metadata"),
    );
    metadata.insert(
        "x-signature",
        MetadataValue::try_from(sig).expect("Valid sig metadata"),
    );
    metadata.insert(
        "x-timestamp",
        MetadataValue::try_from(timestamp.to_string()).expect("Valid timestamp metadata"),
    );

    request
}

pub fn create_signed_request_with_auth<T: Message>(
    payload: T,
    account_id_hex: &str,
    signer: &TestSigner,
) -> Request<T> {
    let request_payload = AuthRequestPayload::from_protobuf_message(&payload);
    let (sig, timestamp) = signer.sign_request(account_id_hex, &request_payload);
    create_request_with_auth(payload, &signer.pubkey_hex, &sig, timestamp)
}

pub fn create_miden_falcon_rpo_auth(cosigner_commitments: Vec<String>) -> AuthConfig {
    AuthConfig {
        auth_type: Some(auth_config::AuthType::MidenFalconRpo(MidenFalconRpoAuth {
            cosigner_commitments,
        })),
    }
}

pub fn create_miden_network_config() -> NetworkConfig {
    NetworkConfig {
        network_type: Some(network_config::NetworkType::Miden(MidenNetworkConfig {
            network_type: "local".to_string(),
        })),
    }
}

/// Router under test. Delegates to the production route table so tests
/// exercise the paths, methods, and layer composition the deployed server
/// actually serves. Layers are permissive by default; tests that assert on
/// body-limit or rate-limit behavior override the relevant field:
///
/// ```ignore
/// build_http_router(state, HttpRouterConfig {
///     body_limit_config: Some(BodyLimitConfig { max_bytes: 100 }),
///     ..test_router_config()
/// })
/// ```
pub fn create_router(state: AppState) -> axum::Router {
    build_http_router(state, test_router_config())
}

/// Permissive layer configuration: no CORS, rate limiting disabled, a body
/// limit far above any fixture, and no metrics layer (tests never install a
/// global recorder).
pub(crate) fn test_router_config() -> HttpRouterConfig {
    HttpRouterConfig {
        cors_layer: None,
        rate_limit_store: RateLimitStore::new(RateLimitConfig {
            enabled: false,
            burst_per_sec: u32::MAX,
            per_min: u32::MAX,
        }),
        body_limit_config: Some(BodyLimitConfig {
            max_bytes: 16 * 1024 * 1024,
        }),
        metrics_enabled: false,
    }
}

pub fn load_fixture_account() -> (AccountId, String, serde_json::Value) {
    let fixture_json: serde_json::Value =
        serde_json::from_str(crate::testing::fixtures::ACCOUNT_JSON)
            .expect("Failed to parse fixture JSON");

    let account_id_hex = fixture_json["account_id"]
        .as_str()
        .expect("No account_id in fixture")
        .to_string();

    let account_id = AccountId::from_hex(&account_id_hex).expect("Invalid account ID in fixture");

    (account_id, account_id_hex, fixture_json)
}

pub fn load_fixture_account_grpc() -> (AccountId, String, String) {
    let (account_id, account_id_hex, fixture_json) = load_fixture_account();
    let fixture_string =
        serde_json::to_string(&fixture_json).expect("Failed to serialize fixture JSON");
    (account_id, account_id_hex, fixture_string)
}

/// A guarded-multisig account built straight from the upstream
/// `AuthGuardedMultisig` component (plus a `BasicWallet`), whose approvers
/// and GUARDIAN each carry their own scheme, as `miden-standards` stores
/// them. Available under every feature set, unlike the contracts crate.
pub fn build_guarded_multisig_account(
    seed: [u8; 32],
    threshold: u32,
    approvers: &[(Word, guardian_shared::SignatureScheme)],
    guardian: (Word, guardian_shared::SignatureScheme),
) -> miden_protocol::account::Account {
    use miden_protocol::account::AccountBuilder;
    use miden_protocol::account::auth::PublicKeyCommitment;
    use miden_standards::account::auth::{
        Approver, ApproverSet, AuthGuardedMultisig, AuthGuardedMultisigConfig, GuardianConfig,
    };
    use miden_standards::account::wallets::BasicWallet;

    let approver = |(commitment, scheme): (Word, guardian_shared::SignatureScheme)| {
        Approver::new(PublicKeyCommitment::from(commitment), scheme.auth_scheme())
    };
    let approver_set =
        ApproverSet::new(approvers.iter().copied().map(approver).collect(), threshold)
            .expect("valid approver set");
    let config =
        AuthGuardedMultisigConfig::new(approver_set, GuardianConfig::new(approver(guardian)))
            .expect("valid guarded-multisig config");
    let component: miden_protocol::account::AccountComponent = AuthGuardedMultisig::new(config)
        .expect("valid guarded multisig")
        .into();
    AccountBuilder::new(seed)
        .with_component(component)
        .with_component(BasicWallet)
        .build()
        .expect("account builds")
}

/// A single-key account built from the upstream `AuthSingleSig` component
/// (plus a `BasicWallet`): an account without the multisig auth.
pub fn build_single_key_account(
    seed: [u8; 32],
    signer: (Word, guardian_shared::SignatureScheme),
) -> miden_protocol::account::Account {
    use miden_protocol::account::AccountBuilder;
    use miden_protocol::account::auth::PublicKeyCommitment;
    use miden_standards::account::auth::{Approver, AuthSingleSig};
    use miden_standards::account::wallets::BasicWallet;

    let (commitment, scheme) = signer;
    AccountBuilder::new(seed)
        .with_component(miden_protocol::account::AccountComponent::from(
            AuthSingleSig::new(Approver::new(
                PublicKeyCommitment::from(commitment),
                scheme.auth_scheme(),
            )),
        ))
        .with_component(BasicWallet)
        .build()
        .expect("account builds")
}

/// A key commitment parsed from its `0x` hex.
pub fn word_from_commitment_hex(hex: &str) -> Word {
    use guardian_shared::hex::FromHex;
    Word::from_hex(hex).expect("valid commitment hex")
}

/// Signer 1 of the fixture account and the account's full cosigner set, in
/// the signer map's canonical (index) order, as generated alongside
/// `account.json` by `generate_fixtures`. Configuring the fixture account
/// through the real extraction path (`IntegrationMockNetworkClient` over a
/// `MidenNetworkClient`) only succeeds with this declared set, and only
/// these keys then pass the account's cosigner check.
pub fn fixture_signer() -> (TestSigner, Vec<String>) {
    let keys: serde_json::Value = serde_json::from_str(crate::testing::fixtures::KEYS_JSON)
        .expect("Failed to parse keys.json");
    let signer = fixture_signer_n(1);
    let cosigner_commitments = (1..=3)
        .map(|i| {
            keys[format!("signer_{i}_commitment")]
                .as_str()
                .expect("signer commitment")
                .to_string()
        })
        .collect();
    (signer, cosigner_commitments)
}

/// Signer `n` (1-based) of the fixture account, from `keys.json`.
pub fn fixture_signer_n(n: usize) -> TestSigner {
    let keys: serde_json::Value = serde_json::from_str(crate::testing::fixtures::KEYS_JSON)
        .expect("Failed to parse keys.json");
    let signer = TestSigner::from_secret_key(fixture_secret_key_n(n));
    assert_eq!(
        signer.commitment_hex,
        keys[format!("signer_{n}_commitment")]
            .as_str()
            .expect("signer commitment"),
        "keys.json signer {n} commitment must match its secret key"
    );
    signer
}

/// The secret key of signer `n` (1-based) of the fixture account.
pub fn fixture_secret_key_n(n: usize) -> SecretKey {
    use miden_protocol::utils::serde::Deserializable;

    let keys: serde_json::Value = serde_json::from_str(crate::testing::fixtures::KEYS_JSON)
        .expect("Failed to parse keys.json");
    let secret_key_bytes = hex::decode(
        keys[format!("signer_{n}_secret_key")]
            .as_str()
            .expect("signer key"),
    )
    .expect("signer key hex");
    SecretKey::read_from_bytes(&secret_key_bytes).expect("signer key bytes")
}

/// What [`store_authorizing_proposal`] replaced, so the proposal store can
/// be put back the way the test had arranged it once the push is done.
pub struct StoredAuthorization {
    account_id: String,
    proposal_id: Option<String>,
    prior: Option<crate::delta_object::DeltaObject>,
}

impl StoredAuthorization {
    pub async fn restore(self, state: &crate::state::AppState) {
        let Some(proposal_id) = self.proposal_id else {
            return;
        };
        match self.prior {
            Some(row) => {
                state
                    .storage
                    .submit_delta_proposal(&proposal_id, &row)
                    .await
                    .expect("prior proposal restored");
            }
            None => {
                state
                    .storage
                    .delete_delta_proposal(&self.account_id, &proposal_id)
                    .await
                    .expect("authorizing proposal removed");
            }
        }
    }
}

/// Store the pending proposal that authorizes `delta` under the multisig
/// push gate (issue #524): the row matching `delta`'s transaction summary,
/// carrying one verified Falcon approval per given key. When the row
/// already exists (a test created it through the proposal service), only
/// its signatures are replaced, so its payload and metadata survive. The
/// returned [`StoredAuthorization`] restores the prior store contents, so
/// a test's proposal-listing assertions keep their meaning.
pub async fn store_authorizing_proposal(
    state: &crate::state::AppState,
    delta: &crate::delta_object::DeltaObject,
    approver_keys: &[SecretKey],
) -> StoredAuthorization {
    use crate::delta_object::{CosignerSignature, DeltaObject, DeltaStatus, ProposalSignature};
    use guardian_shared::FromJson;

    let untouched = StoredAuthorization {
        account_id: delta.account_id.clone(),
        proposal_id: None,
        prior: None,
    };
    let Ok(proposal_id) = state.network_client.delta_proposal_id(
        &delta.account_id,
        delta.nonce,
        &delta.delta_payload,
    ) else {
        return untouched;
    };
    let Ok(summary) =
        miden_protocol::transaction::TransactionSummary::from_json(&delta.delta_payload)
    else {
        return untouched;
    };
    let signers: Vec<TestSigner> = approver_keys
        .iter()
        .map(|key| TestSigner::from_secret_key(key.clone()))
        .collect();
    let status = DeltaStatus::Pending {
        timestamp: "2024-11-14T12:00:00Z".to_string(),
        proposer_id: signers[0].commitment_hex.clone(),
        cosigner_sigs: signers
            .iter()
            .map(|signer| CosignerSignature {
                signature: ProposalSignature::Falcon {
                    signature: signer.sign_word(summary.to_commitment()),
                },
                timestamp: "2024-11-14T12:00:00Z".to_string(),
                signer_id: signer.commitment_hex.clone(),
            })
            .collect(),
    };
    let prior = state
        .storage
        .pull_delta_proposal(&delta.account_id, &proposal_id)
        .await
        .ok();
    let proposal = match prior.clone() {
        Some(mut row) => {
            row.status = status;
            row
        }
        None => DeltaObject {
            account_id: delta.account_id.clone(),
            nonce: delta.nonce,
            prev_commitment: delta.prev_commitment.clone(),
            new_commitment: None,
            delta_payload: serde_json::json!({
                "tx_summary": delta.delta_payload,
                "signatures": [],
                "metadata": { "proposal_type": "custom" },
            }),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status,
            metadata: None,
        },
    };
    state
        .storage
        .submit_delta_proposal(&proposal_id, &proposal)
        .await
        .expect("authorizing proposal stored");
    StoredAuthorization {
        account_id: delta.account_id.clone(),
        proposal_id: Some(proposal_id),
        prior,
    }
}

/// Store the proposal that authorizes a fixture delta (as loaded by
/// [`load_fixture_delta`] / [`load_queue_fixture_delta`]) under the
/// multisig push gate, approved by all three fixture signers. The row
/// stays in the store afterwards, as it would in production.
pub async fn store_fixture_authorizing_proposal(
    state: &crate::state::AppState,
    fixture_delta: &serde_json::Value,
) {
    let delta = crate::delta_object::DeltaObject {
        account_id: fixture_delta["account_id"]
            .as_str()
            .expect("fixture account_id")
            .to_string(),
        nonce: fixture_delta["nonce"].as_u64().expect("fixture nonce"),
        prev_commitment: fixture_delta["prev_commitment"]
            .as_str()
            .expect("fixture prev_commitment")
            .to_string(),
        new_commitment: None,
        delta_payload: fixture_delta["delta_payload"].clone(),
        ack_sig: String::new(),
        ack_pubkey: String::new(),
        ack_scheme: String::new(),
        status: Default::default(),
        metadata: None,
    };
    store_authorizing_proposal(
        state,
        &delta,
        &[
            fixture_secret_key_n(1),
            fixture_secret_key_n(2),
            fixture_secret_key_n(3),
        ],
    )
    .await;
}

pub fn get_test_account_id() -> (AccountId, String) {
    let account_id_hex = "0x8a8a8a8a8a8a8a010a8a8a8a8a8a8a";
    let account_id = AccountId::from_hex(account_id_hex).expect("Valid account ID");
    (account_id, account_id_hex.to_string())
}

pub fn load_fixture_delta(delta_num: u8) -> serde_json::Value {
    let fixture_contents = match delta_num {
        1 => crate::testing::fixtures::DELTA_1_JSON,
        2 => crate::testing::fixtures::DELTA_2_JSON,
        3 => crate::testing::fixtures::DELTA_3_JSON,
        _ => panic!("Invalid delta number: {}", delta_num),
    };

    serde_json::from_str(fixture_contents).expect("Failed to parse delta fixture")
}

/// One of the roster-preserving `queue_N` fixtures (see
/// [`crate::testing::fixtures::QUEUE_1_JSON`]), the chain the candidate-queue
/// tests queue; `load_fixture_delta`'s chain changes the signer set.
pub fn load_queue_fixture_delta(delta_num: u8) -> serde_json::Value {
    let fixture_contents = match delta_num {
        1 => crate::testing::fixtures::QUEUE_1_JSON,
        2 => crate::testing::fixtures::QUEUE_2_JSON,
        3 => crate::testing::fixtures::QUEUE_3_JSON,
        _ => panic!("Invalid queue delta number: {}", delta_num),
    };

    serde_json::from_str(fixture_contents).expect("Failed to parse queue delta fixture")
}

// load_fixture_delta_old removed - use load_fixture_delta(1) instead

pub fn create_test_delta_payload(account_id_hex: &str) -> serde_json::Value {
    let account_id = AccountId::from_hex(account_id_hex).expect("Valid account ID");

    let delta = AccountDelta::new(
        account_id,
        miden_protocol::account::AccountStoragePatch::default(),
        AccountVaultDelta::default(),
        AccountCodePatch::default(),
        Felt::ZERO,
    )
    .expect("Valid empty delta");

    // Wrap the AccountDelta in a TransactionSummary
    let tx_summary = TransactionSummary::new(
        delta,
        InputNotes::new(Vec::new()).unwrap(),
        RawOutputNotes::new(Vec::new()).unwrap(),
        miden_protocol::transaction::TransactionCodePatch::default(),
        miden_protocol::block::BlockNumber::from(0),
        Word::from([ZERO; 4]),
        0,
        TransactionSummaryUserParams::new([ZERO; 6]),
        TransactionLogs::default(),
    );

    tx_summary.to_json()
}

/// A test signer that can be reused to sign multiple messages with the same keypair
/// Tracks the last used timestamp to prevent replay attack detection in tests
pub struct TestSigner {
    secret_key: SecretKey,
    pub pubkey_hex: String,
    pub commitment_hex: String,
    last_timestamp: std::cell::Cell<i64>,
}

impl Default for TestSigner {
    fn default() -> Self {
        Self::new()
    }
}

impl TestSigner {
    pub fn new() -> Self {
        Self::from_secret_key(SecretKey::new())
    }

    pub fn from_secret_key(secret_key: SecretKey) -> Self {
        let public_key = secret_key.public_key();
        let commitment = public_key.to_commitment();
        let commitment_hex = format!("0x{}", hex::encode(commitment.to_bytes()));
        let pubkey_hex = public_key.into_hex();
        Self {
            secret_key,
            pubkey_hex,
            commitment_hex,
            last_timestamp: std::cell::Cell::new(0),
        }
    }

    /// Sign an account ID with an auto-incrementing timestamp
    /// Ensures each call returns a timestamp greater than the previous one
    /// Returns (signature_hex, timestamp_ms)
    pub fn sign(&self, account_id_hex: &str) -> (String, i64) {
        let current = Utc::now().timestamp_millis();
        let last = self.last_timestamp.get();
        let timestamp = if current <= last { last + 1 } else { current };
        self.last_timestamp.set(timestamp);
        self.sign_with_timestamp(account_id_hex, timestamp)
    }

    /// Sign an account ID and request payload with an auto-incrementing timestamp.
    /// Ensures each call returns a timestamp greater than the previous one.
    /// Returns (signature_hex, timestamp_ms)
    pub fn sign_request(
        &self,
        account_id_hex: &str,
        request_payload: &AuthRequestPayload,
    ) -> (String, i64) {
        let current = Utc::now().timestamp_millis();
        let last = self.last_timestamp.get();
        let timestamp = if current <= last { last + 1 } else { current };
        self.last_timestamp.set(timestamp);
        self.sign_with_timestamp_and_request(account_id_hex, timestamp, request_payload)
    }

    pub fn sign_json_payload<T: serde::Serialize>(
        &self,
        account_id_hex: &str,
        request_payload: &T,
    ) -> (String, i64) {
        let request_payload = AuthRequestPayload::from_json_serializable(request_payload)
            .expect("Valid JSON payload");
        self.sign_request(account_id_hex, &request_payload)
    }

    /// Sign an account ID with a specific timestamp
    /// Returns (signature_hex, timestamp)
    pub fn sign_with_timestamp(&self, account_id_hex: &str, timestamp: i64) -> (String, i64) {
        self.sign_with_timestamp_and_request(
            account_id_hex,
            timestamp,
            &AuthRequestPayload::empty(),
        )
    }

    /// Sign an account ID and request payload with a specific timestamp.
    /// Returns (signature_hex, timestamp)
    pub fn sign_with_timestamp_and_request(
        &self,
        account_id_hex: &str,
        timestamp: i64,
        request_payload: &AuthRequestPayload,
    ) -> (String, i64) {
        let message = AuthRequestMessage::from_account_id_hex(
            account_id_hex,
            timestamp,
            request_payload.clone(),
        )
        .expect("Valid account ID")
        .to_word();

        let signature = self.secret_key.sign(message);
        let signature_hex = format!("0x{}", hex::encode(signature.to_bytes()));

        (signature_hex, timestamp)
    }

    pub fn sign_word(&self, message: Word) -> String {
        let signature = self.secret_key.sign(message);
        format!("0x{}", hex::encode(signature.to_bytes()))
    }
}

pub struct TestEcdsaSigner {
    secret_key: EcdsaSecretKey,
    pub pubkey_hex: String,
    pub commitment_hex: String,
    last_timestamp: std::cell::Cell<i64>,
}

impl Default for TestEcdsaSigner {
    fn default() -> Self {
        Self::new()
    }
}

impl TestEcdsaSigner {
    pub fn new() -> Self {
        let secret_key = EcdsaSecretKey::new();
        let public_key = secret_key.public_key();
        let commitment = public_key.to_commitment();
        let commitment_hex = format!("0x{}", hex::encode(commitment.to_bytes()));
        let pubkey_hex = format!("0x{}", hex::encode(public_key.to_bytes()));
        Self {
            secret_key,
            pubkey_hex,
            commitment_hex,
            last_timestamp: std::cell::Cell::new(0),
        }
    }

    pub fn sign_request(
        &self,
        account_id_hex: &str,
        request_payload: &AuthRequestPayload,
    ) -> (String, i64) {
        let current = Utc::now().timestamp_millis();
        let last = self.last_timestamp.get();
        let timestamp = if current <= last { last + 1 } else { current };
        self.last_timestamp.set(timestamp);
        self.sign_with_timestamp_and_request(account_id_hex, timestamp, request_payload)
    }

    pub fn sign_json_payload<T: serde::Serialize>(
        &self,
        account_id_hex: &str,
        request_payload: &T,
    ) -> (String, i64) {
        let request_payload = AuthRequestPayload::from_json_serializable(request_payload)
            .expect("Valid JSON payload");
        self.sign_request(account_id_hex, &request_payload)
    }

    pub fn sign_with_timestamp(&self, account_id_hex: &str, timestamp: i64) -> (String, i64) {
        self.sign_with_timestamp_and_request(
            account_id_hex,
            timestamp,
            &AuthRequestPayload::empty(),
        )
    }

    pub fn sign_with_timestamp_and_request(
        &self,
        account_id_hex: &str,
        timestamp: i64,
        request_payload: &AuthRequestPayload,
    ) -> (String, i64) {
        let message = AuthRequestMessage::from_account_id_hex(
            account_id_hex,
            timestamp,
            request_payload.clone(),
        )
        .expect("Valid account ID")
        .to_word();

        let signature = self.secret_key.sign(message);
        let signature_hex = format!("0x{}", hex::encode(signature.to_bytes()));

        (signature_hex, timestamp)
    }

    /// Sign an arbitrary `Word`. Used by lookup-endpoint tests where the
    /// digest is a `LookupAuthMessage::to_word`, not an
    /// `AuthRequestMessage::to_word`.
    pub fn sign_word(&self, message: Word) -> String {
        let signature = self.secret_key.sign(message);
        format!("0x{}", hex::encode(signature.to_bytes()))
    }

    pub fn sign_prehash(&self, digest: [u8; 32]) -> String {
        let signature = self.secret_key.sign_prehash(digest);
        format!("0x{}", hex::encode(signature.to_bytes()))
    }
}

/// Generates a Falcon signature for replay-resistant authentication.
/// Returns (pubkey_hex, commitment_hex, signature_hex, timestamp)
pub fn generate_falcon_signature_with_timestamp(
    account_id_hex: &str,
    timestamp: i64,
) -> (String, String, String, i64) {
    let signer = TestSigner::new();
    let (signature_hex, timestamp) = signer.sign_with_timestamp(account_id_hex, timestamp);
    (
        signer.pubkey_hex,
        signer.commitment_hex,
        signature_hex,
        timestamp,
    )
}

/// Convenience function that generates a signature with current timestamp (milliseconds)
pub fn generate_falcon_signature(account_id_hex: &str) -> (String, String, String, i64) {
    let timestamp = chrono::Utc::now().timestamp_millis();
    generate_falcon_signature_with_timestamp(account_id_hex, timestamp)
}

/// Generates an ECDSA signature for replay-resistant authentication.
/// Returns (pubkey_hex, commitment_hex, signature_hex, timestamp)
pub fn generate_ecdsa_signature_with_timestamp(
    account_id_hex: &str,
    timestamp: i64,
) -> (String, String, String, i64) {
    let signer = TestEcdsaSigner::new();
    let (signature_hex, timestamp) = signer.sign_with_timestamp(account_id_hex, timestamp);
    (
        signer.pubkey_hex,
        signer.commitment_hex,
        signature_hex,
        timestamp,
    )
}

/// Convenience function that generates an ECDSA signature with current timestamp (milliseconds)
pub fn generate_ecdsa_signature(account_id_hex: &str) -> (String, String, String, i64) {
    let timestamp = chrono::Utc::now().timestamp_millis();
    generate_ecdsa_signature_with_timestamp(account_id_hex, timestamp)
}

pub fn pubkey_hex_to_commitment_hex(pubkey_hex: &str) -> String {
    use miden_protocol::crypto::dsa::falcon512_eidos::PublicKey;
    use miden_protocol::utils::serde::{Deserializable, Serializable};

    let pubkey_hex = pubkey_hex.strip_prefix("0x").unwrap_or(pubkey_hex);
    let pubkey_bytes = hex::decode(pubkey_hex).expect("Valid public key hex");
    let pubkey = PublicKey::read_from_bytes(&pubkey_bytes).expect("Valid public key");
    let commitment = pubkey.to_commitment();
    format!("0x{}", hex::encode(commitment.to_bytes()))
}

pub async fn update_mock_on_chain_commitment(
    state: &AppState,
    account_id: String,
    commitment: String,
) {
    let _ = state;
    let _ = account_id;
    let _ = commitment;
}

pub fn create_test_app_state_with_mocks(
    storage: Arc<dyn StorageBackend>,
    network_client: Arc<dyn NetworkClient>,
    metadata: Arc<dyn crate::metadata::MetadataStore>,
) -> AppState {
    let keystore_dir =
        std::env::temp_dir().join(format!("guardian_test_keystore_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&keystore_dir).expect("Failed to create keystore directory");

    let storage_backend: Arc<dyn StorageBackend> = storage;

    let ack = futures::executor::block_on(AckRegistry::new(keystore_dir))
        .expect("Failed to create signer registry");

    AppState {
        execution: Default::default(),
        miden_sessions: std::sync::Arc::new(crate::session::MidenSessions::default()),
        modules: None,
        storage: storage_backend,
        metadata,
        network_client,
        ack,
        canonicalization: None, // Use optimistic mode for unit tests
        release_sweep: None,
        block_watch: None,
        clock: Arc::new(crate::clock::SystemClock),
        dashboard: Arc::new(DashboardState::default()),
        auditor: Arc::new(crate::audit::LogAuditor::new()),
        #[cfg(feature = "evm")]
        evm: Arc::new(crate::evm::EvmAppState::for_tests()),
    }
}

// -----------------------------------------------------------------
// Feature 006-operator-authz: `CapturingAuditor` test helper.
// -----------------------------------------------------------------

/// `Auditor` implementation that records every event in memory so
/// tests can assert on the count, ordering, and payload of audit
/// emissions. Used by US2 / US4 integration tests in place of the
/// production `LogAuditor` / `PostgresAuditor`.
#[derive(Clone, Default)]
pub struct CapturingAuditor {
    events: Arc<std::sync::Mutex<Vec<crate::audit::AuditEvent>>>,
}

impl CapturingAuditor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> Vec<crate::audit::AuditEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.events.lock().unwrap().clear();
    }
}

impl crate::audit::Auditor for CapturingAuditor {
    fn record(&self, event: crate::audit::AuditEvent) {
        self.events.lock().unwrap().push(event);
    }
}
