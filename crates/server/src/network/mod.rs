pub mod miden;

pub use guardian_shared::retry::RpcReadMode;

use crate::config::positive_u32_from_env;
use crate::error::GuardianError;
use crate::metadata::auth::{Auth, ChainCosigner, Credentials};
use crate::state_object::StateHead;
use async_trait::async_trait;
use guardian_shared::SignatureScheme;
use std::sync::{Arc, LazyLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Conservative process-wide cap on concurrent state reconstructions.
///
/// State reconstruction (`apply_delta` / `verify_delta`) is synchronous,
/// CPU-bound work whose cost grows with account storage size — the
/// `executed_transactions` replay map is never pruned, so it grows unbounded
/// with account history. The `apply_delta` microbenchmark
/// (`crate::testing::apply_delta_bench`) measures ~1 ms for a fresh account
/// rising to ~1 s for a large, long-lived one. Without a shared bound, a
/// canonicalization backlog (up to `max_concurrent_accounts` in flight) or a
/// burst of concurrent `push_delta` requests could run many such jobs at once,
/// contend for host CPU, and degrade API latency on the leader replica.
///
/// This bound protects runtime responsiveness; it does not reduce the
/// O(account-size) reconstruction work or repeated full-state passes tracked in
/// [issue #328](https://github.com/OpenZeppelin/guardian/issues/328).
///
/// The capacity is half the host's cores (minimum 1): reconstructions may use
/// at most half the machine, leaving the rest for the async runtime, signature
/// verification, and storage I/O, and concurrent `push_delta` requests don't
/// serialize behind a single slow (large-account) reconstruction on hosts with
/// more than two cores. Background work is further capped at one slot by the
/// [`Reconstructor::run_background`] admission gate. A runtime-safety bound
/// derived from the host, not operator policy, so deliberately not
/// configurable.
fn max_concurrent_reconstructions() -> usize {
    std::thread::available_parallelism()
        .map(|cores| cores.get() / 2)
        .unwrap_or(1)
        .max(1)
}

/// Failure of a reconstruction dispatched through [`Reconstructor::run`].
/// Kept distinct from [`GuardianError`] so the caller preserves the split:
/// the operation itself failing is the client's fault, the task failing to run
/// is the server's.
#[derive(Debug)]
pub enum ReconstructError {
    /// The reconstruction operation (`apply_delta` / `verify_delta`) returned
    /// an error — an invalid delta, i.e. a client fault.
    Operation(String),
    /// The blocking task did not run to completion (panic or runtime
    /// shutdown) — a server fault, never the client's.
    Task(String),
}

impl From<ReconstructError> for GuardianError {
    fn from(error: ReconstructError) -> Self {
        match error {
            ReconstructError::Operation(message) => GuardianError::InvalidDelta(message),
            ReconstructError::Task(message) => {
                GuardianError::StorageError(format!("state reconstruction failed: {message}"))
            }
        }
    }
}

/// A process-wide bound on concurrent, CPU-bound state reconstructions, shared
/// by the canonicalization worker and the `push_delta` API path so neither can
/// exceed the limit — individually or in aggregate.
///
/// Two gates. `cpu` is the real CPU bound both paths pass through. `admission`
/// is a background-only gate the worker takes *before* `cpu`: because Tokio
/// semaphores are fair (FIFO), account tasks running with
/// `buffer_unordered(max_concurrent_accounts)` could otherwise queue many
/// reconstructions on the `cpu` gate, and a `push_delta` arriving after them
/// would wait behind the whole backlog. With `admission` capacity 1, only the
/// active background reconstruction can hold or wait for `cpu`. A larger
/// admission (see [`Self::allow_background_admission`]) lets that many
/// background reconstructions run at once, never more than `cpu` allows.
#[derive(Clone)]
pub struct Reconstructor {
    cpu: Arc<Semaphore>,
    cpu_permits: usize,
    admission: Arc<Semaphore>,
    admission_capacity: Arc<std::sync::Mutex<usize>>,
}

impl Reconstructor {
    fn with_capacity(cpu_permits: usize) -> Self {
        Self {
            cpu: Arc::new(Semaphore::new(cpu_permits)),
            cpu_permits,
            admission: Arc::new(Semaphore::new(1)),
            admission_capacity: Arc::new(std::sync::Mutex::new(1)),
        }
    }

    /// Raise the background admission gate to `admission` concurrent
    /// reconstructions, capped at the CPU gate. It never lowers the gate.
    /// Returns the capacity in effect.
    pub fn allow_background_admission(
        &self,
        admission: crate::canonicalization::RebuildAdmission,
    ) -> usize {
        let admission = admission.for_slots(self.cpu_permits);
        let target = admission.clamp(1, self.cpu_permits);
        let mut capacity = self
            .admission_capacity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if target > *capacity {
            self.admission.add_permits(target - *capacity);
            *capacity = target;
        }
        *capacity
    }

    /// API path (`push_delta`): straight to the shared CPU gate.
    pub async fn run<T, F>(&self, op: F) -> Result<T, ReconstructError>
    where
        F: FnOnce() -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        self.dispatch(None, op).await
    }

    /// Background path (canonicalization worker): take the background admission
    /// gate before the shared CPU gate. Both permits move into the blocking
    /// closure, so cancellation cannot admit another background reconstruction
    /// while detached work is still using the CPU slot.
    pub async fn run_background<T, F>(&self, op: F) -> Result<T, ReconstructError>
    where
        F: FnOnce() -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        let admission = self
            .admission
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| ReconstructError::Task(format!("admission gate closed: {e}")))?;
        self.dispatch(Some(admission), op).await
    }

    async fn dispatch<T, F>(
        &self,
        admission: Option<OwnedSemaphorePermit>,
        op: F,
    ) -> Result<T, ReconstructError>
    where
        F: FnOnce() -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        let cpu = self
            .cpu
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| ReconstructError::Task(format!("reconstruction gate closed: {e}")))?;

        let span = tracing::Span::current();
        let kind = if admission.is_some() {
            "background"
        } else {
            "foreground"
        };
        match tokio::task::spawn_blocking(move || {
            let _span = span.enter();
            let _admission = admission;
            let _cpu = cpu;
            let started = std::time::Instant::now();
            let result = op();
            metrics::histogram!(
                crate::metrics::names::STATE_RECONSTRUCTION_DURATION_SECONDS,
                crate::metrics::names::LABEL_KIND => kind
            )
            .record(started.elapsed().as_secs_f64());
            result
        })
        .await
        {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(operation_error)) => Err(ReconstructError::Operation(operation_error)),
            Err(join_error) => {
                tracing::error!(error = %join_error, "state reconstruction task failed to complete");
                Err(ReconstructError::Task(join_error.to_string()))
            }
        }
    }

    #[cfg(test)]
    fn available_cpu_permits(&self) -> usize {
        self.cpu.available_permits()
    }

    #[cfg(test)]
    fn available_admission_permits(&self) -> usize {
        self.admission.available_permits()
    }
}

/// The one shared reconstruction gate for the whole process.
pub fn reconstructor() -> &'static Reconstructor {
    static INSTANCE: LazyLock<Reconstructor> =
        LazyLock::new(|| Reconstructor::with_capacity(max_concurrent_reconstructions()));
    &INSTANCE
}

/// Outcome of comparing a locally-computed state commitment against the
/// on-chain one. A mismatch is a legitimate observation (the tx has not
/// landed yet, or the account advanced past the expected state), not an
/// error: `Err` from [`NetworkClient::verify_commitment`] is reserved for
/// failures to make the comparison at all, such as an RPC failure.
/// An account's on-chain state as of the block the node read it at, both from one response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedState {
    pub verification: StateVerification,
    pub block: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateVerification {
    /// The on-chain commitment equals the locally-computed one.
    Match,
    /// The chain has no state for this account at all — its first
    /// transaction has not landed yet. How absence is detected is
    /// network-specific and owned by the [`NetworkClient`] impl; callers
    /// never see the raw sentinel the chain reports for unknown accounts.
    Absent,
    /// The on-chain commitment differs; carries the observed on-chain
    /// value so callers can classify the mismatch.
    Mismatch { on_chain: String },
}

/// What the chain itself says about an account's guardian binding, read
/// directly from published on-chain storage rather than from a state the
/// client supplied. Only accounts with public state expose their storage;
/// for the rest the chain holds a bare commitment and the binding is
/// `Opaque`. Used by the release sweep (issue #434) to recognize a
/// guardian switch whose delta never reached this server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnChainGuardianBinding {
    /// The account publishes its storage. `guardian_commitment` is the
    /// guardian public key commitment it holds (`None` when the state
    /// carries no guardian binding). The rest describes the state the
    /// read observed, so callers can tie the binding to it:
    /// `on_chain_commitment` and `nonce` are that state's commitment and
    /// nonce, and `block_num` is the block the node answered at.
    Visible {
        on_chain_commitment: String,
        guardian_commitment: Option<String>,
        nonce: u64,
        block_num: u32,
    },
    /// The chain does not expose this account's storage (private
    /// account, or a network without published account state): the
    /// guardian binding cannot be read from chain.
    Opaque,
}

/// Outcome of [`NetworkClient::find_transaction_ending_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionSearch {
    /// Block holding a committed transaction whose final state
    /// commitment is the searched one, if the searched range has one.
    pub found_in_block: Option<u32>,
    /// The first block this search did not cover: a later search for the
    /// same commitment resumes here instead of re-reading older blocks.
    pub resume_from_block: u32,
}

/// A candidate settled with the fee its transaction paid after the summary its signers signed, as
/// [`NetworkClient::settle_fee_from_chain`] reads it from the chain.
#[derive(Debug, Clone, PartialEq)]
pub struct SettledDelta {
    /// The candidate's delta payload, recording the fee paid.
    pub delta_payload: serde_json::Value,
    /// The state the settled delta leaves, whose commitment is the chain's.
    pub applied: AppliedState,
}

/// An account as policy modules see it, with its nonce: the fee note a transaction creates
/// derives its serial number from the nonce of the state it starts from.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleAccount {
    pub view: guardian_module_sdk::AccountView,
    pub nonce: u64,
}

/// What policy modules receive about a delta, built from the decode that verifies and applies
/// it: the account views of its base state and of the state it produces, and the transaction.
/// Each part that cannot be extracted is kept as its error, so the decode itself still
/// succeeds; a request that needs a missing part cannot be built, and the pipeline then refuses
/// as unavailable whatever the modules' `on_error` says (RFC 0002 section 4.2), since a
/// requester could otherwise switch fail-open modules off with a delta they cannot read.
#[derive(Debug, Clone)]
pub struct ModuleInputs {
    pub before: Result<ModuleAccount, String>,
    pub after: Result<ModuleAccount, String>,
    pub transaction: Result<ModuleTransaction, String>,
}

/// What policy modules receive about an account state at registration, from one decode: the
/// account view and the whole vault and storage.
#[derive(Debug, Clone)]
pub struct ModuleAccountInputs {
    pub view: Result<ModuleAccount, String>,
    pub state: Result<guardian_module_sdk::MidenAccountState, String>,
}

/// The state [`NetworkClient::apply_delta`] produced: the new state blob,
/// plus the commitment, nonce, and auth bindings of the account it encodes,
/// read off the account the method already holds so a caller persisting or
/// inspecting the state never decodes the blob again (issue #328).
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedState {
    pub state_json: serde_json::Value,
    pub commitment: String,
    /// `None` on a network without account nonces (see
    /// [`crate::state_object::StateObject::nonce`]).
    pub nonce: Option<u64>,
    /// Cosigners the account's storage carries, each with the scheme it
    /// stores for it, the values [`NetworkClient::should_update_auth`]
    /// reads. Empty when the account carries none.
    pub cosigners: Vec<ChainCosigner>,
    /// The guardian public key commitment the account's storage carries,
    /// the value [`NetworkClient::extract_guardian_commitment`] reads.
    pub guardian_commitment: Option<String>,
}

impl AppliedState {
    /// The account auth to persist after this state commits, or `None`
    /// when the state carries no cosigner commitments to sync.
    pub fn updated_auth(&self, current_auth: &Auth) -> Option<Auth> {
        if self.cosigners.is_empty() {
            None
        } else {
            Some(current_auth.with_chain_cosigners(self.cosigners.clone()))
        }
    }
}

/// Who may act on an account according to one of its states: the signer
/// commitments of its multisig signer map, sorted so two bindings compare
/// as sets, and its guardian public-key commitment, both read from one
/// decode. An account whose layout carries neither has an empty roster
/// and no guardian; two states of one account compare equal when the
/// queued candidates between them changed neither (issue #17).
/// The schemes are part of the binding: a candidate that keeps every key
/// but re-registers one under another scheme changes who may sign.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthBinding {
    /// Sorted by commitment.
    pub signers: Vec<ChainCosigner>,
    pub guardian: Option<String>,
    pub guardian_scheme: Option<SignatureScheme>,
}

/// What a policy module receives about one transaction: the projection and the summary's
/// binary encoding, both decoded from the same bytes the Guardian signs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModuleTransaction {
    pub projection: guardian_module_sdk::MidenTransaction,
    pub raw_tx_summary: Vec<u8>,
}

#[async_trait]
pub trait NetworkClient: Send + Sync {
    /// Commitment (hex) and nonce of the account encoded in `state_json`,
    /// both read from one decode. `nonce` is `None` on a network without
    /// account nonces.
    fn get_state_head(
        &self,
        account_id: &str,
        state_json: &serde_json::Value,
    ) -> Result<StateHead, String>;

    /// Compare an expected commitment against the on-chain account commitment.
    /// Returns `Err` only when the comparison could not be made.
    ///
    /// Canonicalization call sites must pass [`RpcReadMode::SingleAttempt`]:
    /// the pass holds a lease and retries structurally on its schedule, so a
    /// failed read is one missed observation, recovered by the next pass —
    /// never by re-querying the same endpoint within the pass.
    async fn verify_commitment(
        &self,
        account_id: &str,
        expected_commitment: &str,
        read_mode: RpcReadMode,
    ) -> Result<StateVerification, String>;

    /// [`Self::verify_commitment`] together with the block the node read the account at. The
    /// two come from one response, so the state is exactly the account's as of that block,
    /// which a separate tip read, possibly served by another node, cannot promise.
    async fn observe_commitment(
        &self,
        account_id: &str,
        expected_commitment: &str,
        read_mode: RpcReadMode,
    ) -> Result<ObservedState, String>;

    /// Verify delta is valid for given state
    fn verify_delta(
        &self,
        prev_proof: &str,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<(), String>;

    /// Apply delta to state
    fn apply_delta(
        &self,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<AppliedState, String>;

    /// [`Self::verify_delta`] then [`Self::apply_delta`], decoding the
    /// previous state once for both.
    fn verify_and_apply_delta(
        &self,
        prev_proof: &str,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<AppliedState, String>;

    /// [`Self::verify_and_apply_delta`] on a previous state the caller has
    /// already decoded, so a request that reads the decoded account for its
    /// own checks does not rebuild it a second time.
    fn verify_and_apply_delta_to_account(
        &self,
        prev_proof: &str,
        prev_account: miden_protocol::account::Account,
        delta_payload: &serde_json::Value,
    ) -> Result<AppliedState, String>;

    /// Verifies (when `prev_commitment` is given) and applies `delta_payload`, and builds what
    /// policy modules receive about it from the same decode. Called inside the reconstruction
    /// task, so request assembly decodes nothing. The transaction's fee note is told apart with
    /// the chain fee [`Self::load_fee_faucet`] loaded before.
    fn apply_delta_with_module_inputs(
        &self,
        prev_commitment: Option<&str>,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
    ) -> Result<(AppliedState, ModuleInputs), String> {
        let applied = match prev_commitment {
            Some(prev_commitment) => {
                self.verify_and_apply_delta(prev_commitment, prev_state_json, delta_payload)?
            }
            None => self.apply_delta(prev_state_json, delta_payload)?,
        };
        let before = self.module_account_view(prev_state_json);
        let transaction = before
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|before| self.module_transaction(delta_payload, before.nonce));
        let inputs = ModuleInputs {
            before,
            after: self.module_account_view(&applied.state_json),
            transaction,
        };
        Ok((applied, inputs))
    }

    /// [`Self::apply_delta_with_module_inputs`] on a previous state the caller has already
    /// decoded, as [`Self::verify_and_apply_delta_to_account`] is to
    /// [`Self::verify_and_apply_delta`].
    fn verify_and_apply_delta_to_account_with_module_inputs(
        &self,
        prev_proof: &str,
        prev_account: miden_protocol::account::Account,
        delta_payload: &serde_json::Value,
    ) -> Result<(AppliedState, ModuleInputs), String> {
        use guardian_shared::ToJson;
        self.apply_delta_with_module_inputs(
            Some(prev_proof),
            &prev_account.to_json(),
            delta_payload,
        )
    }

    /// Merge multiple deltas
    fn merge_deltas(
        &self,
        delta_payloads: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, String>;

    /// Get delta proposal ID
    fn delta_proposal_id(
        &self,
        account_id: &str,
        nonce: u64,
        delta_payload: &serde_json::Value,
    ) -> Result<String, String>;

    /// Validate account ID format
    fn validate_account_id(&self, account_id: &str) -> Result<(), String>;

    /// Validate that the credential (public key) is authorized for the account
    /// Checks storage slot 0 (single signer) or slot 1 (mapping of cosigners)
    fn validate_credential(
        &self,
        state_json: &serde_json::Value,
        credential: &Credentials,
        auth: &Auth,
    ) -> Result<(), String>;

    /// Validate that account storage is bound to this server's GUARDIAN
    /// public key commitment, stored under `expected_guardian_scheme`: the
    /// scheme the account verifies this server's acknowledgements with.
    fn validate_guardian_commitment(
        &self,
        state_json: &serde_json::Value,
        expected_guardian_commitment: &str,
        expected_guardian_scheme: SignatureScheme,
    ) -> Result<(), String>;

    /// Validate that `state_json` carries the guarded multisig auth and that
    /// every approver has a supported scheme stored for it. Guardian
    /// acknowledges a delta only after the multisig push gate counts verified
    /// cosigner approvals, so it registers no other account. The chain
    /// verifies an approver's signatures under its stored scheme, so one
    /// without it can never sign. `/configure` checks this; canonicalization
    /// does not, and keeps an approver's registered scheme when the state
    /// stores none.
    fn validate_multisig_auth(&self, state_json: &serde_json::Value) -> Result<(), String>;

    /// Validate that `state_json` is a state a new account can have: a
    /// first state at nonce 0 starts with an empty vault. `/configure`
    /// stores such a state with no chain read, since its seed binds the rest
    /// of it to its account id.
    fn validate_first_state(&self, state_json: &serde_json::Value) -> Result<(), String>;

    /// Extract the guardian public key commitment stored in the account
    /// state, or `Ok(None)` when the state carries no guardian binding
    /// (non-guardian account types, networks without the concept). Used
    /// by the release-on-guardian-switch hook to detect that a committed
    /// delta moved the account to a different guardian. The default is
    /// `Ok(None)` — "cannot tell" — so backends without guardian storage
    /// never trigger a release.
    fn extract_guardian_commitment(
        &self,
        state_json: &serde_json::Value,
    ) -> Result<Option<String>, String> {
        let _ = state_json;
        Ok(None)
    }

    /// Read the account's guardian binding from published on-chain
    /// storage (see [`OnChainGuardianBinding`]). Returns `Err` only when
    /// the read could not be made (RPC failure, malformed response);
    /// an account whose storage is not published yields `Ok(Opaque)`.
    /// The default is `Opaque` — "cannot tell" — so backends without
    /// on-chain guardian storage never trigger a release.
    ///
    /// Sweep call sites must pass [`RpcReadMode::SingleAttempt`] for the
    /// same reason as [`Self::verify_commitment`]: the pass retries
    /// structurally on its own schedule.
    async fn fetch_on_chain_guardian_binding(
        &self,
        account_id: &str,
        read_mode: RpcReadMode,
    ) -> Result<OnChainGuardianBinding, String> {
        let _ = (account_id, read_mode);
        Ok(OnChainGuardianBinding::Opaque)
    }

    /// Search the transactions committed against `account_id` from
    /// `from_block` through the chain tip for one whose **final** state
    /// commitment is `final_state_commitment`. Transaction headers are
    /// public for every account, private ones included, so a hit proves
    /// the account reached that state even after the chain moved past it.
    /// Only the final commitment is compared: a new account's first
    /// transaction records an empty initial commitment, not the state the
    /// account was registered with. `Err` only when the search could not
    /// be made. The default searches nothing, so backends without
    /// transaction history never trigger a release.
    ///
    /// Sweep call sites must pass [`RpcReadMode::SingleAttempt`] for the
    /// same reason as [`Self::verify_commitment`].
    async fn find_transaction_ending_at(
        &self,
        account_id: &str,
        final_state_commitment: &str,
        from_block: u32,
        read_mode: RpcReadMode,
    ) -> Result<TransactionSearch, String> {
        let _ = (account_id, final_state_commitment, read_mode);
        Ok(TransactionSearch {
            found_in_block: None,
            resume_from_block: from_block,
        })
    }

    /// Settles a candidate whose transaction landed with a fee its delta does not record. A
    /// transaction the client executed pays its fee after the summary its signers signed, so the
    /// state the candidate expects is short of what the account paid. Reads that payment from
    /// the chain, for the transaction that took the account from `prev_commitment` to
    /// `on_chain_commitment`, and returns the payload recording it with the state it leaves, only
    /// when that state's commitment is `on_chain_commitment`. `Ok(None)` when the chain has no
    /// such transaction, does not reveal what it paid, or the settled state is not the chain's;
    /// `Err` when the chain could not be read. The default settles nothing.
    ///
    /// Sweep call sites must pass [`RpcReadMode::SingleAttempt`] for the same reason as
    /// [`Self::verify_commitment`].
    async fn settle_fee_from_chain(
        &self,
        account_id: &str,
        prev_commitment: &str,
        prev_state_json: &serde_json::Value,
        delta_payload: &serde_json::Value,
        on_chain_commitment: &str,
        read_mode: RpcReadMode,
    ) -> Result<Option<SettledDelta>, String> {
        let _ = (
            account_id,
            prev_commitment,
            prev_state_json,
            delta_payload,
            on_chain_commitment,
            read_mode,
        );
        Ok(None)
    }

    /// The nonce of the account state in `state_json`, or `Ok(None)` when
    /// the network has no such notion. The release sweep compares it with
    /// the nonce of an on-chain read: a read older than the stored state
    /// is stale and never evidence of a switch. The canonical-nonce
    /// pre-check (issue #191) decodes it for a stored state that does not
    /// carry its nonce yet. The default is `Ok(None)`.
    fn account_nonce(&self, state_json: &serde_json::Value) -> Result<Option<u64>, String> {
        let _ = state_json;
        Ok(None)
    }

    /// The signer set and guardian key the account state in `state_json`
    /// binds (see [`AuthBinding`]), or `Ok(None)` when the network has no
    /// such notion. The candidate queue refuses to chain behind a
    /// candidate whose post-state binds a different set than the canonical
    /// state. The default is `Ok(None)`.
    fn account_auth_binding(
        &self,
        state_json: &serde_json::Value,
    ) -> Result<Option<AuthBinding>, String> {
        let _ = state_json;
        Ok(None)
    }

    /// The account's signers and thresholds as policy modules see them. Errors on auth state
    /// this network cannot interpret; an empty view is never returned.
    fn module_account_view(&self, state_json: &serde_json::Value) -> Result<ModuleAccount, String> {
        let _ = state_json;
        Err("policy modules are not supported on this network".into())
    }

    /// The account view and the whole vault and storage of one state, from one decode, as a
    /// registration's request carries them. Called inside the reconstruction task.
    fn module_account_inputs(&self, state_json: &serde_json::Value) -> ModuleAccountInputs {
        ModuleAccountInputs {
            view: self.module_account_view(state_json),
            state: self.module_account_state(state_json),
        }
    }

    /// The account's whole vault and storage, as a registration's subject carries them.
    fn module_account_state(
        &self,
        state_json: &serde_json::Value,
    ) -> Result<guardian_module_sdk::MidenAccountState, String> {
        let _ = state_json;
        Err("policy modules are not supported on this network".into())
    }

    /// The decoded effects of a transaction as policy modules see them. `tx_summary` is the
    /// bare summary the Guardian verifies and signs, never a proposal wrapper; `initial_nonce`
    /// is the nonce of the state it starts from, which identifies its fee note.
    fn module_transaction(
        &self,
        tx_summary: &serde_json::Value,
        initial_nonce: u64,
    ) -> Result<ModuleTransaction, String> {
        let _ = (tx_summary, initial_nonce);
        Err("policy modules are not supported on this network".into())
    }

    /// Reads the chain's fee faucet and base fee, again once the last read is stale, so module
    /// projections can tell the transaction's fee note from a payment. Until a first read
    /// succeeds a transaction carrying a fee-script note cannot be projected.
    async fn load_fee_faucet(&self) -> Result<(), String> {
        Ok(())
    }

    /// Determine if account auth should be updated given the state
    async fn should_update_auth(
        &self,
        state_json: &serde_json::Value,
        current_auth: &Auth,
    ) -> Result<Option<Auth>, String>;
}

/// Network type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum NetworkType {
    #[default]
    MidenLocal,
    MidenDevnet,
    MidenTestnet,
    MidenCedar,
    MidenMainnet,
}

impl NetworkType {
    const ACCEPTED_VALUES: &str = "MidenLocal (local), MidenDevnet (devnet), MidenTestnet (testnet), MidenCedar (cedar), MidenMainnet (mainnet); case-insensitive";

    pub fn from_env(var_name: &str) -> Result<Self, String> {
        match std::env::var(var_name) {
            Ok(value) => Self::from_name(&value).ok_or_else(|| {
                format!(
                    "{var_name} has unrecognized value \"{value}\"; accepted values: {}",
                    Self::ACCEPTED_VALUES
                )
            }),
            Err(std::env::VarError::NotPresent) => Err(format!(
                "{var_name} is not set; accepted values: {}",
                Self::ACCEPTED_VALUES
            )),
            Err(std::env::VarError::NotUnicode(_)) => Err(format!(
                "{var_name} contains non-Unicode data; accepted values: {}",
                Self::ACCEPTED_VALUES
            )),
        }
    }

    pub fn from_name(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "midenlocal" | "local" => Some(Self::MidenLocal),
            "midendevnet" | "devnet" => Some(Self::MidenDevnet),
            "midentestnet" | "testnet" => Some(Self::MidenTestnet),
            "midencedar" | "cedar" => Some(Self::MidenCedar),
            "midenmainnet" | "mainnet" => Some(Self::MidenMainnet),
            _ => None,
        }
    }

    pub fn rpc_endpoint(&self) -> &str {
        match self {
            NetworkType::MidenLocal => "http://localhost:57291",
            NetworkType::MidenDevnet => "https://rpc.devnet.miden.io",
            NetworkType::MidenTestnet => "https://rpc.testnet.miden.io",
            NetworkType::MidenCedar => "https://rpc.cedar.miden.io",
            NetworkType::MidenMainnet => "https://rpc.mainnet.miden.io",
        }
    }
}

/// Miden node RPC settings resolved from the environment on top of the
/// declared [`NetworkType`]. The endpoint override changes only the transport
/// target — network identity (bech32 prefixes, dashboard rendering) always
/// derives from the network type.
/// Node RPC settings keyed by the network they configure. Only Miden is
/// designed today; future networks add a variant here without reshaping the
/// builder surface.
#[derive(Debug)]
#[non_exhaustive]
pub enum RpcSettings {
    Miden(MidenRpcSettings),
}

impl RpcSettings {
    /// Resolves node RPC settings from the environment for the declared
    /// network type. The match is the one place that maps a network to its
    /// settings family; a future network type extends it here.
    pub fn from_env(network: NetworkType) -> Result<Self, String> {
        match network {
            NetworkType::MidenLocal
            | NetworkType::MidenDevnet
            | NetworkType::MidenTestnet
            | NetworkType::MidenCedar
            | NetworkType::MidenMainnet => Ok(Self::Miden(MidenRpcSettings::from_env(network)?)),
        }
    }

    /// Resolves explicit settings against the declared network — rejecting
    /// settings that were resolved for a different network — or falls back
    /// to the environment.
    pub(crate) fn resolve_for(
        explicit: Option<Self>,
        network: NetworkType,
    ) -> Result<Self, String> {
        match explicit {
            Some(Self::Miden(settings)) => {
                if settings.network() != network {
                    return Err(format!(
                        "Miden RPC settings were resolved for {} but the builder network is {}; \
                         resolve the settings for the declared network",
                        settings.network(),
                        network
                    ));
                }
                Ok(Self::Miden(settings))
            }
            None => Self::from_env(network),
        }
    }

    /// The executor for Guardian execution on this network, when the configuration offers it.
    /// `shutdown` is the execution drain's signal: a batch still collecting transactions is sent
    /// as soon as it fires.
    pub(crate) fn proposal_executor(
        &self,
        config: &crate::config::execution::ExecutionConfig,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> Result<
        Option<std::sync::Arc<dyn crate::services::execute_proposal::ProposalExecutor>>,
        String,
    > {
        let Ok(prover) = config.availability() else {
            return Ok(None);
        };
        match self {
            Self::Miden(settings) => crate::network::miden::execution::executor_for(
                settings.endpoint().expose_secret(),
                settings.timeout(),
                prover,
                &config.batch,
                shutdown,
            )
            .map(Some),
        }
    }

    /// The endpoint with credentials stripped, for startup logging.
    pub(crate) fn sanitized_endpoint(&self) -> String {
        match self {
            Self::Miden(settings) => settings.sanitized_endpoint(),
        }
    }

    /// Opens committed-block sources on the configured node for block watch
    /// (issue #585), polling as `config` says when it falls back to
    /// polling. Nothing is connected until a source is opened.
    pub(crate) fn block_source_factory(
        &self,
        config: &crate::block_watch::BlockWatchConfig,
    ) -> Arc<dyn crate::jobs::block_watch::BlockSourceFactory> {
        match self {
            Self::Miden(settings) => Arc::new(miden::block_feed::MidenBlockSourceFactory::new(
                settings.endpoint().clone(),
                settings.client_settings(),
                config.poll_interval(),
                config.poll_block_spacing(),
            )),
        }
    }

    /// Connects the network client for these settings. An endpoint override
    /// pointed at a public network identity warns: legitimate for a mirror,
    /// a mistake otherwise.
    pub(crate) async fn connect(&self) -> Result<Arc<dyn NetworkClient>, String> {
        match self {
            Self::Miden(settings) => {
                if settings.overrides_public_network() {
                    tracing::warn!(
                        network = %settings.network(),
                        rpc_endpoint = settings.sanitized_endpoint(),
                        "Miden RPC endpoint override points a public network identity at a \
                         custom node; legitimate for a mirror, a mistake otherwise"
                    );
                }
                let client = miden::MidenNetworkClient::from_settings(settings)
                    .await
                    .map_err(|e| format!("Failed to create network client: {e}"))?;
                Ok(Arc::new(client))
            }
        }
    }
}

#[derive(Debug)]
pub struct MidenRpcSettings {
    endpoint: crate::secret::CredentialUrl,
    endpoint_overridden: bool,
    network: NetworkType,
    timeout_ms: u32,
    max_attempts: u32,
}

impl MidenRpcSettings {
    pub const ENDPOINT_ENV: &str = "GUARDIAN_MIDEN_RPC_ENDPOINT";
    pub const TIMEOUT_ENV: &str = "GUARDIAN_MIDEN_RPC_TIMEOUT_MS";
    pub const MAX_ATTEMPTS_ENV: &str = "GUARDIAN_MIDEN_RPC_MAX_ATTEMPTS";
    pub const DEFAULT_TIMEOUT_MS: u32 = 10_000;

    pub fn from_env(network: NetworkType) -> Result<Self, String> {
        let endpoint_override = match std::env::var(Self::ENDPOINT_ENV) {
            Ok(value) => Some(crate::secret::CredentialUrl::new(value)),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(format!("{} contains non-Unicode data", Self::ENDPOINT_ENV));
            }
        };
        let timeout_ms = positive_u32_from_env(Self::TIMEOUT_ENV, Self::DEFAULT_TIMEOUT_MS)?;
        let max_attempts = positive_u32_from_env(Self::MAX_ATTEMPTS_ENV, 1)?;
        Self::resolve(network, endpoint_override, timeout_ms, max_attempts)
    }

    fn resolve(
        network: NetworkType,
        endpoint_override: Option<crate::secret::CredentialUrl>,
        timeout_ms: u32,
        max_attempts: u32,
    ) -> Result<Self, String> {
        match endpoint_override {
            Some(value) => {
                let trimmed = value.expose_secret().trim();
                validate_rpc_endpoint(trimmed)
                    .map_err(|rule| format!("{}: {rule}", Self::ENDPOINT_ENV))?;
                Ok(Self {
                    endpoint: crate::secret::CredentialUrl::new(trimmed.to_owned()),
                    endpoint_overridden: true,
                    network,
                    timeout_ms,
                    max_attempts,
                })
            }
            None => Ok(Self {
                endpoint: crate::secret::CredentialUrl::new(network.rpc_endpoint().to_owned()),
                endpoint_overridden: false,
                network,
                timeout_ms,
                max_attempts,
            }),
        }
    }

    pub(crate) fn endpoint(&self) -> &crate::secret::CredentialUrl {
        &self.endpoint
    }

    pub(crate) fn network(&self) -> NetworkType {
        self.network
    }

    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::from(self.timeout_ms))
    }

    pub fn read_retry_policy(&self) -> guardian_shared::retry::RetryPolicy {
        guardian_shared::retry::RetryPolicy::new(self.max_attempts)
    }

    pub fn client_settings(&self) -> miden_rpc_client::RpcClientSettings {
        miden_rpc_client::RpcClientSettings::new(self.timeout(), self.read_retry_policy())
    }

    /// Returns the validated `scheme://host[:port]` endpoint origin.
    pub fn sanitized_endpoint(&self) -> String {
        self.endpoint.scheme_and_host()
    }

    /// An override pointed at a public network identity is legitimate for a
    /// mirror and a mistake otherwise; callers log a startup warning.
    pub fn overrides_public_network(&self) -> bool {
        self.endpoint_overridden
            && matches!(
                self.network,
                NetworkType::MidenDevnet
                    | NetworkType::MidenTestnet
                    | NetworkType::MidenCedar
                    | NetworkType::MidenMainnet
            )
    }
}

/// The rule text never echoes the operator-supplied value.
fn validate_rpc_endpoint(value: &str) -> Result<(), String> {
    let rule = "must be an origin-only absolute HTTP(S) URL (scheme://host[:port])".to_string();
    let url = url::Url::parse(value).map_err(|_| rule.clone())?;
    let is_origin_only = url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none();
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !is_origin_only
    {
        return Err(rule);
    }
    Ok(())
}

impl std::fmt::Display for NetworkType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetworkType::MidenLocal => write!(f, "MidenLocal"),
            NetworkType::MidenDevnet => write!(f, "MidenDevnet"),
            NetworkType::MidenTestnet => write!(f, "MidenTestnet"),
            NetworkType::MidenCedar => write!(f, "MidenCedar"),
            NetworkType::MidenMainnet => write!(f, "MidenMainnet"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GuardianError, MidenRpcSettings, NetworkType, ReconstructError, Reconstructor, RpcSettings,
        max_concurrent_reconstructions, reconstructor,
    };
    use crate::testing::env_lock::ENV_LOCK;
    use axum::http::StatusCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn process_wide_gate_capacity_is_half_the_cores_with_a_floor_of_one() {
        let capacity = max_concurrent_reconstructions();
        let cores = std::thread::available_parallelism()
            .expect("test host reports its parallelism")
            .get();
        assert_eq!(capacity, (cores / 2).max(1));
    }

    #[tokio::test]
    async fn both_paths_share_the_one_process_wide_reconstructor() {
        assert!(
            std::ptr::eq(reconstructor(), reconstructor()),
            "the API and worker paths resolve to the same gate instance",
        );
    }

    #[tokio::test]
    async fn capacity_one_serializes_concurrent_reconstructions() {
        let gate = Reconstructor::with_capacity(1);
        assert_eq!(peak_concurrency(&gate).await, 1);
    }

    #[tokio::test]
    async fn capacity_two_allows_overlap_proving_the_gate_is_the_limiter() {
        let gate = Reconstructor::with_capacity(2);
        assert_eq!(peak_concurrency(&gate).await, 2);
    }

    #[test]
    fn background_admission_is_capped_by_the_cpu_gate_and_never_lowered() {
        let gate = Reconstructor::with_capacity(4);
        assert_eq!(
            gate.allow_background_admission(crate::canonicalization::RebuildAdmission::Fixed(2)),
            2
        );
        assert_eq!(gate.available_admission_permits(), 2);
        assert_eq!(
            gate.allow_background_admission(crate::canonicalization::RebuildAdmission::Fixed(9)),
            4
        );
        assert_eq!(gate.available_admission_permits(), 4);
        assert_eq!(
            gate.allow_background_admission(crate::canonicalization::RebuildAdmission::Fixed(1)),
            4
        );

        let small_host = Reconstructor::with_capacity(1);
        assert_eq!(
            small_host
                .allow_background_admission(crate::canonicalization::RebuildAdmission::Fixed(3)),
            1
        );
        assert_eq!(small_host.available_admission_permits(), 1);
    }

    /// Prints how long 100 queued background rebuilds take to drain and how
    /// long foreground reconstructions wait for the gate meanwhile, per host
    /// size and background admission. Work is timed sleep, so this measures
    /// the gate's scheduling alone, not CPU contention.
    /// `cargo test -p guardian-server --lib rebuild_admission_scheduling -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "measurement, prints a report"]
    async fn rebuild_admission_scheduling_report() {
        const REBUILDS: usize = 100;
        const REBUILD: Duration = Duration::from_millis(40);
        const PUSH: Duration = Duration::from_millis(10);
        const PUSH_EVERY: Duration = Duration::from_millis(20);

        println!(
            "| vCPU | CPU permits | admission | drain s | push wait p50 ms | p95 ms | max ms |"
        );
        println!("|---:|---:|---:|---:|---:|---:|---:|");
        for cpu_permits in [1usize, 2, 4] {
            for admission in 1..=cpu_permits {
                let gate = Reconstructor::with_capacity(cpu_permits);
                gate.allow_background_admission(crate::canonicalization::RebuildAdmission::Fixed(
                    admission,
                ));
                let started = std::time::Instant::now();
                let background: Vec<_> = (0..REBUILDS)
                    .map(|_| {
                        let gate = gate.clone();
                        tokio::spawn(async move {
                            gate.run_background(|| {
                                std::thread::sleep(REBUILD);
                                Ok::<(), String>(())
                            })
                            .await
                            .unwrap()
                        })
                    })
                    .collect();
                let drained = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let pushes = tokio::spawn({
                    let gate = gate.clone();
                    let drained = drained.clone();
                    async move {
                        let mut waits = Vec::new();
                        while !drained.load(Ordering::SeqCst) {
                            let asked = std::time::Instant::now();
                            let waited = gate
                                .run(move || {
                                    let wait = asked.elapsed();
                                    std::thread::sleep(PUSH);
                                    Ok::<Duration, String>(wait)
                                })
                                .await
                                .unwrap();
                            waits.push(waited.as_secs_f64() * 1_000.0);
                            tokio::time::sleep(PUSH_EVERY).await;
                        }
                        waits
                    }
                });
                for rebuild in background {
                    rebuild.await.unwrap();
                }
                let drain = started.elapsed().as_secs_f64();
                drained.store(true, Ordering::SeqCst);
                let mut waits = pushes.await.unwrap();
                waits.sort_by(f64::total_cmp);
                let at = |q: f64| waits[((waits.len() - 1) as f64 * q).round() as usize];
                println!(
                    "| {} | {cpu_permits} | {admission} | {drain:.1} | {:.0} | {:.0} | {:.0} |",
                    cpu_permits * 2,
                    at(0.5),
                    at(0.95),
                    waits.last().copied().unwrap_or_default(),
                );
            }
        }
    }

    /// Run two reconstructions concurrently through `gate` and report the peak
    /// observed overlap. Each op holds for a beat so a permitted overlap is
    /// actually witnessed.
    async fn peak_concurrency(gate: &Reconstructor) -> usize {
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let op = |live: Arc<AtomicUsize>, peak: Arc<AtomicUsize>| {
            move || {
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                live.fetch_sub(1, Ordering::SeqCst);
                Ok::<(), String>(())
            }
        };
        let (a, b) = tokio::join!(
            gate.run(op(live.clone(), peak.clone())),
            gate.run(op(live.clone(), peak.clone())),
        );
        a.unwrap();
        b.unwrap();
        peak.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn dropped_caller_holds_permit_until_blocking_work_completes() {
        use tokio::sync::oneshot;

        let gate = Reconstructor::with_capacity(1);
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();

        let handle = tokio::spawn({
            let gate = gate.clone();
            async move {
                gate.run(move || {
                    let _ = started_tx.send(());
                    release_rx.blocking_recv().ok();
                    Ok::<(), String>(())
                })
                .await
            }
        });

        started_rx.await.expect("blocking op started");
        handle.abort();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            gate.available_cpu_permits(),
            0,
            "the detached blocking op must keep the permit after the caller is dropped",
        );

        release_tx.send(()).expect("release the blocking op");
        for _ in 0..200 {
            if gate.available_cpu_permits() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            gate.available_cpu_permits(),
            1,
            "the permit is released once the blocking op finishes",
        );
    }

    #[tokio::test]
    async fn dropped_background_caller_holds_admission_until_blocking_work_completes() {
        use tokio::sync::oneshot;

        let gate = Reconstructor::with_capacity(1);
        let second_started = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();

        let first = tokio::spawn({
            let gate = gate.clone();
            async move {
                gate.run_background(move || {
                    let _ = started_tx.send(());
                    release_rx.blocking_recv().ok();
                    Ok::<(), String>(())
                })
                .await
            }
        });

        started_rx.await.expect("background op started");
        first.abort();
        let _ = first.await;
        assert_eq!(
            gate.available_admission_permits(),
            0,
            "detached background work must retain admission after caller cancellation",
        );

        let second = tokio::spawn({
            let gate = gate.clone();
            let second_started = second_started.clone();
            async move {
                gate.run_background(move || {
                    second_started.fetch_add(1, Ordering::SeqCst);
                    Ok::<(), String>(())
                })
                .await
            }
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            second_started.load(Ordering::SeqCst),
            0,
            "another background op must not be admitted while detached work is active",
        );

        release_tx.send(()).expect("release the blocking op");
        second
            .await
            .expect("second task joins")
            .expect("second op runs");
        assert_eq!(second_started.load(Ordering::SeqCst), 1);
        assert_eq!(gate.available_admission_permits(), 1);
    }

    #[tokio::test]
    async fn api_push_is_served_before_a_queued_canonicalization_backlog() {
        use std::sync::Mutex;
        use tokio::sync::oneshot;

        let gate = Reconstructor::with_capacity(1);
        let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

        let (holder_started_tx, holder_started_rx) = oneshot::channel::<()>();
        let (release_holder_tx, release_holder_rx) = oneshot::channel::<()>();

        let holder = tokio::spawn({
            let gate = gate.clone();
            let order = order.clone();
            async move {
                gate.run_background(move || {
                    order.lock().unwrap().push("bg-holder");
                    let _ = holder_started_tx.send(());
                    release_holder_rx.blocking_recv().ok();
                    Ok::<(), String>(())
                })
                .await
                .unwrap();
            }
        });
        holder_started_rx
            .await
            .expect("holder occupies the CPU gate");

        let mut backlog = Vec::new();
        for _ in 0..5 {
            let gate = gate.clone();
            let order = order.clone();
            backlog.push(tokio::spawn(async move {
                gate.run_background(move || {
                    order.lock().unwrap().push("bg");
                    Ok::<(), String>(())
                })
                .await
                .unwrap();
            }));
        }

        let api = tokio::spawn({
            let gate = gate.clone();
            let order = order.clone();
            async move {
                gate.run(move || {
                    order.lock().unwrap().push("api");
                    Ok::<(), String>(())
                })
                .await
                .unwrap();
            }
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        release_holder_tx.send(()).expect("release the holder");

        holder.await.unwrap();
        api.await.unwrap();
        for task in backlog {
            task.await.unwrap();
        }

        let order = order.lock().unwrap();
        assert_eq!(
            order[1], "api",
            "the API push runs right after the executing reconstruction, ahead of the backlog: {order:?}",
        );
    }

    #[tokio::test]
    async fn operation_error_is_a_client_fault() {
        let gate = Reconstructor::with_capacity(1);
        let error = gate
            .run(|| Err::<(), String>("bad delta".to_string()))
            .await
            .expect_err("operation error surfaces");
        assert!(matches!(error, ReconstructError::Operation(_)));
        assert_eq!(
            GuardianError::from(error).http_status(),
            StatusCode::BAD_REQUEST,
        );
    }

    #[tokio::test]
    async fn task_panic_is_a_server_fault() {
        let gate = Reconstructor::with_capacity(1);
        let error = gate
            .run(|| -> Result<(), String> { panic!("reconstruction boom") })
            .await
            .expect_err("a panic surfaces as a task failure");
        assert!(matches!(error, ReconstructError::Task(_)));
        assert_eq!(
            GuardianError::from(error).http_status(),
            StatusCode::INTERNAL_SERVER_ERROR,
        );
    }

    #[test]
    fn from_env_errors_when_var_missing() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let var_name = "GUARDIAN_NETWORK_TYPE_TEST_MISSING";
        unsafe { std::env::remove_var(var_name) };

        let error = NetworkType::from_env(var_name).unwrap_err();

        assert!(error.contains(var_name));
        assert!(error.contains("MidenLocal"));
        assert!(error.contains("MidenDevnet"));
        assert!(error.contains("MidenTestnet"));
        assert!(error.contains("MidenCedar"));
        assert!(error.contains("MidenMainnet"));
    }

    #[test]
    fn resolve_for_rejects_settings_for_a_different_network() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let devnet = RpcSettings::from_env(NetworkType::MidenDevnet).unwrap();

        let error = RpcSettings::resolve_for(Some(devnet), NetworkType::MidenLocal).unwrap_err();

        assert!(error.contains("resolved for MidenDevnet"));
        assert!(error.contains("MidenLocal"));
    }

    #[test]
    fn resolve_for_accepts_matching_settings_and_falls_back_to_env() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let local = RpcSettings::from_env(NetworkType::MidenLocal).unwrap();

        assert!(RpcSettings::resolve_for(Some(local), NetworkType::MidenLocal).is_ok());
        assert!(RpcSettings::resolve_for(None, NetworkType::MidenLocal).is_ok());
    }

    #[test]
    fn from_env_errors_when_value_unrecognized() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let var_name = "GUARDIAN_NETWORK_TYPE_TEST_INVALID";
        unsafe { std::env::set_var(var_name, "tesnet") };

        let error = NetworkType::from_env(var_name).unwrap_err();

        assert!(error.contains(var_name));
        assert!(error.contains("tesnet"));
        assert!(error.contains("MidenTestnet"));
        assert!(error.contains("MidenMainnet"));
        unsafe { std::env::remove_var(var_name) };
    }

    #[cfg(unix)]
    #[test]
    fn from_env_errors_when_value_is_not_unicode() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        let _guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let var_name = "GUARDIAN_NETWORK_TYPE_TEST_NOT_UNICODE";
        unsafe { std::env::set_var(var_name, OsString::from_vec(vec![0xff])) };

        let error = NetworkType::from_env(var_name).unwrap_err();

        assert!(error.contains(var_name));
        assert!(error.contains("non-Unicode"));
        unsafe { std::env::remove_var(var_name) };
    }

    #[test]
    fn from_env_parses_every_accepted_spelling() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let cases = [
            ("MidenLocal", NetworkType::MidenLocal),
            ("local", NetworkType::MidenLocal),
            ("LOCAL", NetworkType::MidenLocal),
            ("MidenDevnet", NetworkType::MidenDevnet),
            ("devnet", NetworkType::MidenDevnet),
            ("DEVNET", NetworkType::MidenDevnet),
            ("MidenTestnet", NetworkType::MidenTestnet),
            ("testnet", NetworkType::MidenTestnet),
            ("MidenCedar", NetworkType::MidenCedar),
            ("cedar", NetworkType::MidenCedar),
            ("MidenMainnet", NetworkType::MidenMainnet),
            ("mainnet", NetworkType::MidenMainnet),
        ];

        let var_name = "GUARDIAN_NETWORK_TYPE_TEST_PRESENT";
        for (value, expected) in cases {
            unsafe { std::env::set_var(var_name, value) };
            assert_eq!(NetworkType::from_env(var_name).unwrap(), expected);
        }
        unsafe { std::env::remove_var(var_name) };
    }

    #[test]
    fn rpc_settings_default_to_the_network_endpoint() {
        let settings = MidenRpcSettings::resolve(NetworkType::MidenLocal, None, 30_000, 1).unwrap();
        assert_eq!(
            settings.endpoint().expose_secret(),
            "http://localhost:57291"
        );
        assert!(!settings.overrides_public_network());
    }

    #[test]
    fn rpc_settings_accept_a_valid_override() {
        let settings = MidenRpcSettings::resolve(
            NetworkType::MidenLocal,
            Some(crate::secret::CredentialUrl::new(
                " http://node-sidecar:57291 ".to_string(),
            )),
            30_000,
            1,
        )
        .unwrap();
        assert_eq!(
            settings.endpoint().expose_secret(),
            "http://node-sidecar:57291"
        );
        assert!(!settings.overrides_public_network());
    }

    #[test]
    fn rpc_settings_reject_invalid_overrides_without_echoing_the_value() {
        for value in [
            "localhost:57291",
            "rpc.example",
            "ftp://rpc.example",
            "https://",
            "",
        ] {
            let error = MidenRpcSettings::resolve(
                NetworkType::MidenLocal,
                Some(crate::secret::CredentialUrl::new(value.to_string())),
                30_000,
                1,
            )
            .unwrap_err();
            assert!(error.contains("GUARDIAN_MIDEN_RPC_ENDPOINT"), "{error}");
            assert!(error.contains("absolute HTTP(S) URL"), "{error}");
            if !value.is_empty() {
                assert!(
                    !error.contains(value),
                    "error must not echo the value: {error}"
                );
            }
        }
    }

    #[test]
    fn rpc_settings_flag_public_network_overrides() {
        for network in [
            NetworkType::MidenDevnet,
            NetworkType::MidenTestnet,
            NetworkType::MidenCedar,
            NetworkType::MidenMainnet,
        ] {
            let settings = MidenRpcSettings::resolve(
                network,
                Some(crate::secret::CredentialUrl::new(
                    "https://mirror.internal".to_string(),
                )),
                30_000,
                1,
            )
            .unwrap();
            assert!(settings.overrides_public_network());
        }
    }

    #[test]
    fn rpc_settings_reject_endpoint_components_tonic_does_not_send_as_auth() {
        for value in [
            "https://user:s3cret@mirror.internal:8443",
            "https://mirror.internal:8443/rpc",
            "https://mirror.internal:8443?key=abc",
            "https://mirror.internal:8443#rpc",
        ] {
            let error = MidenRpcSettings::resolve(
                NetworkType::MidenLocal,
                Some(crate::secret::CredentialUrl::new(value.to_string())),
                30_000,
                1,
            )
            .unwrap_err();

            assert!(error.contains("origin-only absolute HTTP(S) URL"));
            assert!(
                !error.contains(value),
                "error must not echo the value: {error}"
            );
        }
    }

    #[test]
    fn rpc_settings_from_env_reads_the_override() {
        let _lock = ENV_LOCK.lock().unwrap();
        let var = MidenRpcSettings::ENDPOINT_ENV;
        unsafe { std::env::set_var(var, "http://node-sidecar:57291") };
        let settings = MidenRpcSettings::from_env(NetworkType::MidenLocal).unwrap();
        unsafe { std::env::remove_var(var) };
        assert_eq!(
            settings.endpoint().expose_secret(),
            "http://node-sidecar:57291"
        );
    }

    #[test]
    fn rpc_settings_parse_timeout_and_attempts_with_defaults() {
        let settings = MidenRpcSettings::resolve(
            NetworkType::MidenLocal,
            None,
            MidenRpcSettings::DEFAULT_TIMEOUT_MS,
            1,
        )
        .unwrap();
        assert_eq!(settings.timeout(), std::time::Duration::from_secs(10));
        assert_eq!(settings.read_retry_policy().max_attempts(), 1);

        let tuned = MidenRpcSettings::resolve(NetworkType::MidenLocal, None, 10_000, 2).unwrap();
        assert_eq!(tuned.timeout(), std::time::Duration::from_millis(10_000));
        assert_eq!(tuned.read_retry_policy().max_attempts(), 2);
    }

    #[test]
    fn rpc_settings_from_env_reject_malformed_numbers() {
        let _lock = ENV_LOCK.lock().unwrap();
        let var = MidenRpcSettings::TIMEOUT_ENV;
        unsafe { std::env::set_var(var, "not-a-number") };
        let error = MidenRpcSettings::from_env(NetworkType::MidenLocal).unwrap_err();
        unsafe { std::env::remove_var(var) };
        assert!(error.contains(var), "{error}");

        let attempts_var = MidenRpcSettings::MAX_ATTEMPTS_ENV;
        unsafe { std::env::set_var(attempts_var, "0") };
        let error = MidenRpcSettings::from_env(NetworkType::MidenLocal).unwrap_err();
        unsafe { std::env::remove_var(attempts_var) };
        assert!(error.contains(attempts_var), "{error}");
    }

    #[test]
    fn rpc_endpoint_validation_matches_the_fixture_corpus() {
        #[derive(serde::Deserialize)]
        struct Fixtures {
            endpoints: Vec<EndpointFixture>,
        }
        #[derive(serde::Deserialize)]
        struct EndpointFixture {
            input: String,
            valid: bool,
        }
        let fixtures: Fixtures = serde_json::from_str(include_str!(
            "../../../../fixtures/miden-multisig-client/rpc-policy-fixtures.json"
        ))
        .expect("fixtures must parse");
        for fixture in fixtures.endpoints {
            let result = MidenRpcSettings::resolve(
                NetworkType::MidenLocal,
                Some(crate::secret::CredentialUrl::new(fixture.input.clone())),
                30_000,
                1,
            );
            assert_eq!(result.is_ok(), fixture.valid, "input: {:?}", fixture.input);
        }
    }

    #[test]
    fn rpc_settings_from_env_map_miden_networks_to_the_miden_family() {
        let _lock = ENV_LOCK.lock().unwrap();
        for network in [
            NetworkType::MidenLocal,
            NetworkType::MidenDevnet,
            NetworkType::MidenTestnet,
            NetworkType::MidenCedar,
            NetworkType::MidenMainnet,
        ] {
            let settings = super::RpcSettings::from_env(network).unwrap();
            let super::RpcSettings::Miden(miden) = settings;
            assert_eq!(miden.endpoint().expose_secret(), network.rpc_endpoint());
        }
    }
}
