use anyhow::anyhow;
use miden_client::rpc::Endpoint;
use miden_multisig_client::{
    AbandonStatus, EcdsaGuardianKeyStore, GuardianKeyStore, KeyManager, MultisigClient,
    ProposalStatus, SignatureScheme, StartSessionOptions,
};
use miden_multisig_client::{ExecutionState, ProposalExecutionMode};
use miden_protocol::Word;
use miden_protocol::account::AccountId;
use miden_protocol::asset::Asset;

use crate::manifest::{NetworkName, Scheme, Shape};
use crate::scenario::signers::{RunSigner, RunSigners};

use super::{ActionOutcome, Runner};

pub struct LiveContext {
    pub network: NetworkName,
    pub guardian_endpoint: String,
    pub account_dir: std::path::PathBuf,
    /// Where the treasury lock and spend ledger live. Deliberately not
    /// `account_dir`: that one is per run, and the lock and the cap only work
    /// while every spender in the run shares one directory, including the
    /// `fund` subprocess the TypeScript leg spawns.
    pub treasury_dir: std::path::PathBuf,
    /// A second GUARDIAN deployment, required only by the migration scenario.
    pub migration_endpoint: Option<String>,
    /// A GUARDIAN with candidate queueing switched on (issue #17), required
    /// only by the candidate-queue scenarios. The main one keeps the default
    /// of one in-flight candidate per account.
    pub queue_endpoint: Option<String>,
}

/// Every word the cosigners' key managers signed, in order. With a Guardian
/// session active they sign only transaction approvals, so a request a key
/// manager signed instead of the session shows up here as another word.
#[derive(Clone, Default)]
pub struct WalletSignatures(std::sync::Arc<std::sync::Mutex<Vec<Word>>>);

impl WalletSignatures {
    fn record(&self, message: Word) {
        self.0.lock().expect("wallet signatures lock").push(message);
    }

    fn len(&self) -> usize {
        self.0.lock().expect("wallet signatures lock").len()
    }

    fn since(&self, mark: usize) -> Vec<Word> {
        self.0.lock().expect("wallet signatures lock")[mark..].to_vec()
    }
}

/// A cosigner's key manager that records what it signs into
/// [`WalletSignatures`].
struct RecordingKeyManager {
    inner: Box<dyn KeyManager>,
    signed: WalletSignatures,
}

impl KeyManager for RecordingKeyManager {
    fn scheme(&self) -> SignatureScheme {
        self.inner.scheme()
    }

    fn commitment(&self) -> Word {
        self.inner.commitment()
    }

    fn commitment_hex(&self) -> String {
        self.inner.commitment_hex()
    }

    fn public_key_hex(&self) -> String {
        self.inner.public_key_hex()
    }

    fn sign_word_hex(&self, message: Word) -> String {
        self.signed.record(message);
        self.inner.sign_word_hex(message)
    }
}

/// The account a scenario is working on, shared by its actions.
///
/// Each cosigner keeps its own client and its own store: they are separate
/// parties, and one client standing in for several would make a 2-of-3 pass for
/// reasons no real deployment enjoys.
pub struct LiveSession {
    pub clients: Vec<MultisigClient>,
    /// The GUARDIAN this account is registered with: the main one, or the
    /// queue server for the candidate-queue scenarios. A signer added later
    /// has to talk to the same one.
    pub guardian_endpoint: String,
    /// Retained so a cosigner's key can be handed to the other SDK. The client
    /// does not expose its key, and it should not: only this harness has a
    /// reason to move key material between processes.
    pub signers: RunSigners,
    pub threshold: u32,
    pub scheme: Scheme,
    pub account_id: AccountId,
    pub proposal_id: Option<String>,
    pub exported_proposal: Option<String>,
    /// The signer being added, held aside so it cannot sign its own admission.
    pub incoming: Option<Vec<MultisigClient>>,
    /// Index of the signer a removal took away, kept so its eviction can be tested.
    pub departed: Option<usize>,
    pub expected_signers: Option<Vec<String>>,
    pub expected_threshold: Option<u32>,
    pub faucet: Option<AccountId>,
    pub treasury: Option<AccountId>,
    pub sent_amount: u64,
    pub balance_before_send: Option<u64>,
    /// Set once a GUARDIAN migration is proposed: completion is judged differently.
    pub migrating: bool,
    pub expected_procedure: Option<miden_multisig_client::ProcedureName>,
    pub expected_procedure_threshold: Option<u32>,
    pub transferred: u64,
    pub balance_seen: bool,
    /// The producer's serialized transaction request, kept verbatim. Preparing
    /// a custom execution re-executes these exact bytes to reproduce the signed
    /// commitment, so rebuilding them with a fresh salt would not match.
    pub custom_request: Option<Vec<u8>>,
    /// The nonce the custom proposal was pushed with, which is the candidate
    /// the abandon has to pin.
    pub custom_nonce: Option<u64>,
    /// The custom proposal's id, which names the transaction the abandon
    /// releases.
    pub custom_proposal_id: Option<String>,
    /// Every word the cosigners' key managers signed.
    pub wallet_signatures: WalletSignatures,
    /// How many words they had signed when `session-start` finished.
    pub sessions_started_at: Option<usize>,
    /// The exporting cosigner's own copy of the private P2ID proposal, listed
    /// from GUARDIAN before execution: GUARDIAN deletes the proposal once its
    /// transaction is canonical, so the note is exported from this copy.
    pub private_send: Option<miden_multisig_client::Proposal>,
}

fn endpoint(network: NetworkName) -> Endpoint {
    match network {
        NetworkName::Devnet => Endpoint::devnet(),
        NetworkName::Testnet => Endpoint::testnet(),
    }
}

async fn build_cosigners(
    context: &LiveContext,
    guardian_endpoint: &str,
    signers: &RunSigners,
    run_tag: &str,
    mode: ProposalExecutionMode,
    wallet_signatures: &WalletSignatures,
) -> anyhow::Result<Vec<MultisigClient>> {
    let mut clients = Vec::with_capacity(signers.signers.len());
    for (index, signer) in signers.signers.iter().enumerate() {
        let dir = context
            .account_dir
            .join(run_tag)
            .join(format!("cosigner-{index}"));
        std::fs::create_dir_all(&dir)?;

        let builder = MultisigClient::builder()
            .miden_endpoint(endpoint(context.network))
            .guardian_endpoint(guardian_endpoint.to_string())
            .account_dir(&dir)
            .execution_mode(mode);

        let inner: Box<dyn KeyManager> = match signer {
            RunSigner::Falcon(key) => Box::new(GuardianKeyStore::new(key.clone())),
            RunSigner::Ecdsa(key) => Box::new(EcdsaGuardianKeyStore::new(key.clone())),
        };
        let builder = builder.key_manager(Box::new(RecordingKeyManager {
            inner,
            signed: wallet_signatures.clone(),
        }));

        let mut client = builder
            .build()
            .await
            .map_err(|error| anyhow!("cannot build cosigner {index}: {error}"))?;
        client
            .reset_miden_client()
            .await
            .map_err(|error| anyhow!("cannot reset cosigner {index}: {error}"))?;
        clients.push(client);
    }
    Ok(clients)
}

fn commitments(clients: &[MultisigClient]) -> Vec<Word> {
    clients
        .iter()
        .map(|client| client.user_commitment())
        .collect()
}

/// Builds the multisig account locally. Nothing reaches the chain here: the
/// account exists on chain only once it transacts.
pub async fn create(
    runner: &Runner,
    shape: Shape,
    scheme: Scheme,
    run_tag: &str,
    mode: ProposalExecutionMode,
) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    create_on(
        runner,
        context.guardian_endpoint.clone(),
        shape,
        scheme,
        run_tag,
        mode,
    )
    .await
}

/// [`create`] against the queue server, so every later action of the scenario
/// talks to a GUARDIAN that queues chained candidates (issue #17).
pub async fn create_queued(
    runner: &Runner,
    shape: Shape,
    scheme: Scheme,
    run_tag: &str,
    mode: ProposalExecutionMode,
) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let Some(endpoint) = context.queue_endpoint.clone() else {
        return ActionOutcome::EnvironmentBlocked {
            reason: "QUAL_GUARDIAN_QUEUE_GRPC is unset, so no queue-enabled GUARDIAN is running \
                     to qualify the candidate queue against"
                .to_string(),
        };
    };
    create_on(runner, endpoint, shape, scheme, run_tag, mode).await
}

async fn create_on(
    runner: &Runner,
    guardian_endpoint: String,
    shape: Shape,
    scheme: Scheme,
    run_tag: &str,
    mode: ProposalExecutionMode,
) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let Some((threshold, total)) = shape.threshold_and_total() else {
        return ActionOutcome::failed_setup(format!("{shape:?} is not a usable multisig shape"));
    };
    let Some(signers) = RunSigners::for_shape(threshold, total, scheme) else {
        return ActionOutcome::failed_setup(format!(
            "cannot generate a {threshold}-of-{total} {scheme:?} signer set"
        ));
    };

    let wallet_signatures = WalletSignatures::default();
    let mut clients = match build_cosigners(
        context,
        &guardian_endpoint,
        &signers,
        run_tag,
        mode,
        &wallet_signatures,
    )
    .await
    {
        Ok(clients) => clients,
        Err(error) => return ActionOutcome::failed_setup(error.to_string()),
    };

    let signer_commitments = commitments(&clients);
    if let Err(error) = clients[0]
        .create_account(threshold, signer_commitments)
        .await
    {
        return ActionOutcome::failed_product(format!(
            "creating the multisig account failed: {error}"
        ));
    }

    let Some(account_id) = clients[0].account_id() else {
        return ActionOutcome::failed_product(
            "the account was created but the client reports no account id".to_string(),
        );
    };

    *runner.session.lock().await = Some(LiveSession {
        clients,
        guardian_endpoint,
        signers,
        threshold,
        scheme,
        account_id,
        proposal_id: None,
        exported_proposal: None,
        incoming: None,
        departed: None,
        expected_signers: None,
        expected_threshold: None,
        faucet: None,
        treasury: None,
        sent_amount: 0,
        balance_before_send: None,
        migrating: false,
        expected_procedure: None,
        expected_procedure_threshold: None,
        transferred: 0,
        balance_seen: false,
        custom_request: None,
        custom_nonce: None,
        custom_proposal_id: None,
        wallet_signatures,
        sessions_started_at: None,
        private_send: None,
    });
    ActionOutcome::Passed
}

/// Opens a session on the long-lived account instead of creating a fresh one.
///
/// Registers the account with GUARDIAN. A GUARDIAN call, not a chain
/// transaction, so it runs before the account is funded.
pub async fn register(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    match session.clients[0].push_account().await {
        Ok(()) => ActionOutcome::Passed,
        Err(error) => ActionOutcome::failed_product(format!(
            "registering account {} with GUARDIAN failed: {error}",
            session.account_id
        )),
    }
}

/// Reads the registered account back through GUARDIAN, which is what makes the
/// registration an observation rather than an assumption.
pub async fn verify_registration(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    match session.clients[0].get_deltas().await {
        Ok(_) => ActionOutcome::Passed,
        Err(error) => ActionOutcome::failed_product(format!(
            "GUARDIAN would not serve state for {}: {error}",
            session.account_id
        )),
    }
}

/// What one ephemeral account is funded with.
///
/// Enough to consume the note and execute a handful of proposals, and no more:
/// residue is accepted rather than swept, so an over-funded account is spend
/// the run never gets back.
const ACCOUNT_FUNDING: u64 = 200_000;

/// How long a funding note may take to appear before the run gives up on it.
const NOTE_ARRIVAL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(180);

async fn wait_for_notes(
    client: &mut MultisigClient,
    deadline: std::time::Duration,
) -> Result<Vec<miden_multisig_client::ConsumableNote>, ActionOutcome> {
    let started = std::time::Instant::now();
    let mut last_error = None;
    let mut wait = std::time::Duration::from_secs(1);

    while started.elapsed() < deadline {
        if let Err(error) = client.sync().await {
            last_error = Some(error.to_string());
        } else {
            match client.list_consumable_notes().await {
                Ok(notes) if !notes.is_empty() => return Ok(notes),
                Ok(_) => {}
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        // Chain events usually land within a few seconds, so early polls are
        // tight and back off rather than waiting a flat interval every time.
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(std::time::Duration::from_secs(5));
    }

    Err(ActionOutcome::EnvironmentBlocked {
        reason: format!(
            "the funding note did not reach the account within {}s{}",
            deadline.as_secs(),
            last_error
                .map(|error| format!("; last error: {error}"))
                .unwrap_or_default()
        ),
    })
}

/// Funds the account and proposes consuming that funding note.
///
/// This ordering is forced rather than chosen. On a fee-charging chain the
/// account cannot execute anything until it holds the fee asset, and the only
/// way in is to consume an inbound note, which for a multisig means a proposal.
/// The first proposal an account makes is therefore always this one.
pub async fn create_proposal(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let funded = match crate::funding::service::fund_once(
        context.network,
        &context.treasury_dir,
        session.account_id,
        ACCOUNT_FUNDING,
    )
    .await
    {
        Ok(funded) => funded,
        Err(error) => {
            return ActionOutcome::failed_setup(format!(
                "cannot fund {}: {error}",
                session.account_id
            ));
        }
    };

    let Some(funded) = funded else {
        return ActionOutcome::Skipped {
            reason: "this chain charges nothing, so there is no funding note to consume"
                .to_string(),
        };
    };
    session.faucet = Some(funded.faucet);
    session.treasury = Some(funded.treasury);
    // Accumulated, not assigned. A scenario can fund more than once: this
    // action funds because the first proposal an account makes is always the
    // consume of its funding note, and `asset-transfer` funds for its own
    // reasons, so a scenario that runs both sends two notes. The consume
    // proposal then takes every note it can see, which is one or two depending
    // on whether the first had committed yet, and an assignment here recorded
    // only the second. The balance assertion is an upper bound, so under-
    // recording the total made it fail whenever both notes landed in time: a
    // race in the harness, reported against the product.
    session.transferred += funded.amount;

    // A submitted transfer is not yet a visible note: it has to be committed in
    // a block first. Polled against a deadline rather than slept on, so a
    // network that is merely slow is distinguishable from one that lost it.
    let client = &mut session.clients[0];
    let notes = match wait_for_notes(client, NOTE_ARRIVAL_DEADLINE).await {
        Ok(notes) => notes,
        Err(error) => return error,
    };

    let note_ids = notes.iter().map(|note| note.id).collect();
    match client
        .propose_transaction(miden_multisig_client::TransactionType::consume_notes(
            note_ids,
        ))
        .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("creating the consume proposal failed: {error}"))
        }
    }
}

/// Lifetime of the sessions a scenario starts: well past any step budget, and
/// within the Guardian's default maximum of eight hours.
const SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

/// The network label the Guardian reports on `GET /status`, which a session
/// grant must name.
async fn guardian_environment(runner: &Runner) -> Result<String, ActionOutcome> {
    let url = format!("{}/status", runner.endpoints.http);
    let response = runner
        .http
        .get(&url)
        .send()
        .await
        .map_err(|error| ActionOutcome::failed_setup(format!("cannot reach {url}: {error}")))?;
    let status: serde_json::Value = response.json().await.map_err(|error| {
        ActionOutcome::failed_product(format!("GET /status did not return JSON: {error}"))
    })?;
    status["environment"]
        .as_str()
        .filter(|environment| !environment.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            ActionOutcome::failed_product("GET /status reported no environment".to_string())
        })
}

/// Starts a Guardian session on every cosigner: each key manager signs one
/// grant, then a delegated signer signs that cosigner's later Guardian
/// requests, its delta pushes included.
pub async fn start_sessions(runner: &Runner) -> ActionOutcome {
    let network = match guardian_environment(runner).await {
        Ok(network) => network,
        Err(outcome) => return outcome,
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    for (index, client) in session.clients.iter_mut().enumerate() {
        if let Err(error) = client
            .start_session(StartSessionOptions {
                network: network.clone(),
                ttl: SESSION_TTL,
            })
            .await
        {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} could not start a Guardian session: {error}"
            ));
        }
    }
    session.sessions_started_at = Some(session.wallet_signatures.len());
    ActionOutcome::Passed
}

/// Confirms the cosigners' Guardian requests since `session-start`, delta
/// pushes included, were signed by their sessions: every cosigner still holds
/// its session, and their key managers signed nothing but the proposal's
/// transaction summary. A request signed by a key manager would have signed
/// its own message instead.
pub async fn assert_sessions_active(runner: &Runner) -> ActionOutcome {
    let guard = runner.session.lock().await;
    let Some(session) = guard.as_ref() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(mark) = session.sessions_started_at else {
        return ActionOutcome::failed_setup("no session was started in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.as_deref() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    let summary = match Word::try_from(proposal_id) {
        Ok(summary) => summary,
        Err(error) => {
            return ActionOutcome::failed_setup(format!(
                "proposal id {proposal_id} is not a word: {error}"
            ));
        }
    };
    for (index, client) in session.clients.iter().enumerate() {
        if client.session().is_none() {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} lost its Guardian session; its requests fell back to the key manager"
            ));
        }
    }
    let requests = session
        .wallet_signatures
        .since(mark)
        .into_iter()
        .filter(|message| *message != summary)
        .count();
    if requests > 0 {
        return ActionOutcome::failed_product(format!(
            "the key managers signed {requests} Guardian request(s) while a session was active"
        ));
    }
    ActionOutcome::Passed
}

/// Collects signatures from the other cosigners until the threshold is met.
pub async fn sign_proposal(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };

    let account_id = session.account_id;
    let threshold = session.threshold as usize;

    // The proposer's own signature is already on it, so the remaining cosigners
    // make up the difference.
    for index in 1..threshold {
        let Some(client) = session.clients.get_mut(index) else {
            return ActionOutcome::failed_setup(format!("cosigner {index} is missing"));
        };
        if let Err(error) = client.pull_account(account_id).await {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} could not load the account: {error}"
            ));
        }
        if let Err(error) = client.sync().await {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} could not sync: {error}"
            ));
        }
        if let Err(error) = client.sign_proposal(&proposal_id).await {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} could not sign: {error}"
            ));
        }
    }

    ActionOutcome::Passed
}

/// Executes the proposal and confirms the account moved.
pub async fn execute_proposal(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };

    let migrating = session.migrating;
    // Signatures collected off-channel live in the document and were never
    // pushed, so GUARDIAN's copy is short of the threshold and the online path
    // refuses. An offline-created proposal is not there at all. Either way the
    // document is the thing the cosigners actually signed, so execute from it;
    // the acknowledgement still comes from GUARDIAN.
    let document = match session
        .exported_proposal
        .as_deref()
        .map(miden_multisig_client::ExportedProposal::from_json)
    {
        Some(Ok(document)) => Some(document),
        Some(Err(error)) => {
            return ActionOutcome::failed_setup(format!(
                "the offline proposal is not readable: {error}"
            ));
        }
        None => None,
    };
    let client = &mut session.clients[0];
    let nonce_before = chain_nonce(client).await;
    // Read before executing: once the proposal leaves the pending set there is
    // nothing left to read it from, and completion has to be bound to it. An
    // offline document carries its own nonce, which is the one it was signed
    // at, so an offline proposal GUARDIAN never listed is still bound.
    let binding = if migrating {
        Binding::Migration
    } else if let Some(document) = &document {
        Binding::Nonce(document.nonce)
    } else {
        match proposal_nonce(client, &proposal_id).await {
            Ok(nonce) => Binding::Nonce(nonce),
            Err(reason) => return unbindable(reason),
        }
    };

    let executed = match &document {
        Some(document) => client.execute_imported_proposal(document).await,
        None => client.execute_proposal(&proposal_id).await,
    };

    if let Err(error) = executed {
        return ActionOutcome::failed_product(format!("executing the proposal failed: {error}"));
    }

    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!("syncing after execution failed: {error}"));
    }

    match wait_for_execution(client, &proposal_id, binding).await {
        Completion::Confirmed => ActionOutcome::Passed,
        Completion::Discarded(reason) => ActionOutcome::failed_product(format!(
            "the proposal left the pending set without becoming canonical: {reason}"
        )),
        Completion::Pending(reason) => {
            // Still pending means either the chain never took the transaction or
            // GUARDIAN has not caught up, and only the account's own nonce
            // separates them. Corroboration, not the definition of done.
            let nonce_after = chain_nonce(client).await;
            if let (Some(before), Some(after)) = (nonce_before, nonce_after)
                && before == after
            {
                return ActionOutcome::failed_product(format!(
                    "the proposal was executed but the account nonce never moved past {before}, \
                     so nothing reached the chain"
                ));
            }
            ActionOutcome::EnvironmentBlocked {
                reason: format!("the executed proposal was {reason}"),
            }
        }
    }
}

async fn chain_nonce(client: &mut MultisigClient) -> Option<u64> {
    client.sync().await.ok()?;
    client.account().map(|account| account.nonce())
}

/// Signs with cosigners until `target` signatures stand on the proposal.
///
/// Creating a proposal in Rust already carries the proposer's signature, so
/// index 0 is not offered it again.
async fn collect_signatures(session: &mut LiveSession, target: usize) -> Result<(), ActionOutcome> {
    let proposal_id = session.proposal_id.clone().ok_or_else(|| {
        ActionOutcome::failed_setup("no proposal has been created in this scenario")
    })?;
    let account_id = session.account_id;

    let mut collected = 1;
    for index in 1..session.clients.len() {
        if collected >= target {
            break;
        }
        let client = &mut session.clients[index];
        if let Err(error) = client.pull_account(account_id).await {
            return Err(ActionOutcome::failed_product(format!(
                "cosigner {index} could not load the account: {error}"
            )));
        }
        if let Err(error) = client.sync().await {
            return Err(ActionOutcome::failed_product(format!(
                "cosigner {index} could not sync: {error}"
            )));
        }
        match client.sign_proposal(&proposal_id).await {
            Ok(_) => collected += 1,
            Err(error) => {
                return Err(ActionOutcome::failed_product(format!(
                    "cosigner {index} could not sign: {error}"
                )));
            }
        }
    }

    if collected < target {
        return Err(ActionOutcome::failed_product(format!(
            "collected {collected} signature(s) but {target} were needed"
        )));
    }
    Ok(())
}

async fn signature_count(client: &mut MultisigClient, proposal_id: &str) -> Option<usize> {
    client
        .list_proposals()
        .await
        .ok()?
        .into_iter()
        .find(|proposal| proposal.id == proposal_id)
        .map(|proposal| proposal.signatures.len())
}

fn vault_amount(account: &miden_protocol::account::Account, faucet: AccountId) -> u64 {
    account
        .vault()
        .assets()
        .filter_map(|asset| asset.as_fungible())
        .filter(|fungible| fungible.faucet_id() == faucet)
        .map(|fungible| fungible.amount().as_u64())
        .sum()
}

/// A proposal one signature short of threshold must not execute, and must
/// survive the attempt so the remaining cosigner can still sign it.
pub async fn reject_below_threshold(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    if session.threshold < 2 {
        return ActionOutcome::Skipped {
            reason: "a 1-of-n account has no below-threshold state".to_string(),
        };
    }

    let target = session.threshold as usize - 1;
    if let Err(outcome) = collect_signatures(session, target).await {
        return outcome;
    }

    let client = &mut session.clients[0];
    let nonce_before = chain_nonce(client).await;
    match client.execute_proposal(&proposal_id).await {
        Ok(()) => ActionOutcome::failed_product(format!(
            "a proposal with {target} of {} signatures executed",
            session.threshold
        )),
        Err(error) => {
            // Matched on the variant, not on words in the message. `signature`
            // appears in unrelated failures, so a substring match would accept a
            // refusal that had nothing to do with the count and report it as
            // threshold enforcement.
            if !matches!(
                error,
                miden_multisig_client::MultisigError::ProposalNotReady { .. }
            ) {
                return ActionOutcome::failed_product(format!(
                    "the proposal was refused, but not for being below threshold: {error}"
                ));
            }
            // The refusal here is the client's own pre-flight check, and
            // GUARDIAN acknowledges a delta without counting cosigner
            // signatures, so confirm nothing reached the chain rather than
            // assuming the refusal stopped it.
            if chain_nonce(client).await != nonce_before {
                return ActionOutcome::failed_product(
                    "the account nonce advanced after a below-threshold execution was refused"
                        .to_string(),
                );
            }
            match client.list_proposals().await {
                Ok(proposals) if proposals.iter().any(|entry| entry.id == proposal_id) => {
                    ActionOutcome::Passed
                }
                Ok(_) => ActionOutcome::failed_product(
                    "the refused proposal was discarded instead of staying pending".to_string(),
                ),
                Err(error) => ActionOutcome::failed_product(format!(
                    "listing proposals after the refusal failed: {error}"
                )),
            }
        }
    }
}

/// Signing twice with one key must not count twice toward the threshold.
pub async fn reject_duplicate_signature(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };

    let client = &mut session.clients[0];
    let Some(before) = signature_count(client, &proposal_id).await else {
        return ActionOutcome::failed_product(
            "the proposal disappeared before the duplicate was attempted".to_string(),
        );
    };

    let outcome = client.sign_proposal(&proposal_id).await;
    // Not `unwrap_or(before)`. Falling back to the count from before the
    // attempt turns an unreadable listing into evidence that the count did not
    // change, which is the one thing this scenario exists to establish. Not
    // being able to look is not an answer.
    let Some(after) = signature_count(client, &proposal_id).await else {
        return ActionOutcome::failed_product(
            "the signature count could not be read after the duplicate was attempted, so \
             whether the duplicate was counted is unknown"
                .to_string(),
        );
    };

    match outcome {
        Ok(_) if after > before => ActionOutcome::failed_product(format!(
            "a duplicate signature was accepted; the count went from {before} to {after}"
        )),
        Ok(_) => ActionOutcome::Passed,
        Err(_) if after == before => ActionOutcome::Passed,
        Err(error) => ActionOutcome::failed_product(format!(
            "the duplicate was refused with {error} but still changed the count from {before} to {after}"
        )),
    }
}

/// A cosigner holding only its own key rebuilds the account from GUARDIAN.
///
/// The recovering cosigner is the one that has taken no part in the scenario,
/// and each cosigner has its own store, so nothing local can be standing in for
/// what GUARDIAN serves.
pub async fn recover_by_cosigner(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let account_id = session.account_id;
    let last = session.clients.len() - 1;
    if last == 0 {
        return ActionOutcome::Skipped {
            reason: "a 1-of-1 account has no other cosigner to recover through".to_string(),
        };
    }

    let client = &mut session.clients[last];
    match client.recover_by_key().await {
        Ok(recovered) => {
            if recovered
                .iter()
                .any(|entry| entry.account_id == account_id.to_hex())
            {
                ActionOutcome::Passed
            } else {
                ActionOutcome::failed_product(format!(
                    "GUARDIAN did not offer {account_id} to a cosigner holding one of its keys"
                ))
            }
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "the cosigner could not recover {account_id}: {error}"
        )),
    }
}

/// How long an executed proposal may take to leave the pending set.
const CANONICALIZATION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(180);

/// How far past the block a proposal's summary binds the chain must move before a late execution:
/// beyond the fifty or so blocks devnet serves historical account state for, so the execution
/// cannot lean on state at the bound block.
const LATE_EXECUTION_BLOCKS: u32 = 60;
const LATE_EXECUTION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);

/// Waits until the chain tip is [`LATE_EXECUTION_BLOCKS`] past the block the scenario's proposal
/// binds, read from the node directly rather than through a client's synced store.
pub async fn advance_past_bound(runner: &Runner) -> ActionOutcome {
    use miden_client::rpc::{GrpcClient, NodeRpcClient};
    use miden_protocol::block::BlockNumber;

    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    let bound = match session.clients[0].list_proposals().await {
        Ok(proposals) => match proposals.into_iter().find(|entry| entry.id == proposal_id) {
            Some(proposal) => proposal.tx_summary.block_number().as_u32(),
            None => {
                return ActionOutcome::failed_setup(format!(
                    "proposal {proposal_id} is not listed"
                ));
            }
        },
        Err(error) => {
            return ActionOutcome::failed_setup(format!("listing proposals failed: {error}"));
        }
    };
    let target = bound + LATE_EXECUTION_BLOCKS;

    let rpc = GrpcClient::new(&endpoint(context.network), 10_000);
    match rpc
        .get_block_header_by_number(Some(BlockNumber::GENESIS), false)
        .await
    {
        Ok((genesis, _)) => {
            if let Err(error) = rpc.set_genesis_commitment(genesis.commitment()).await {
                return ActionOutcome::EnvironmentBlocked {
                    reason: format!("cannot pin the node's genesis: {error}"),
                };
            }
        }
        Err(error) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("cannot read the node's genesis header: {error}"),
            };
        }
    }
    let started = std::time::Instant::now();
    loop {
        match rpc.get_block_header_by_number(None, false).await {
            Ok((tip, _)) if tip.block_num().as_u32() >= target => return ActionOutcome::Passed,
            Ok(_) | Err(_) if started.elapsed() > LATE_EXECUTION_DEADLINE => {
                return ActionOutcome::EnvironmentBlocked {
                    reason: format!(
                        "the chain did not reach block {target} within {LATE_EXECUTION_DEADLINE:?}"
                    ),
                };
            }
            Ok(_) | Err(_) => tokio::time::sleep(std::time::Duration::from_secs(5)).await,
        }
    }
}

/// How long GUARDIAN may take to report an execution committed.
const GUARDIAN_EXECUTION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);

/// Refusals a repeated request may meet once the accepted execution has moved past the point
/// where GUARDIAN answers with it: the lease changing hands as it finishes, the proposal turned
/// into a candidate, or the proposal removed once the candidate settled. None starts anything.
const REPEAT_AFTER_PROGRESS: [&str; 3] = [
    "GUARDIAN_EXECUTION_BUSY",
    "conflict_pending_delta",
    "proposal_not_found",
];

/// The answer to a second execution request for the proposal GUARDIAN has just accepted, sent
/// at once so the first is still in flight, or has only just finished.
enum RepeatAnswer {
    Execution(guardian_client::ProposalExecution),
    Refused { code: Option<String>, error: String },
}

/// The code GUARDIAN refused a request with, also when the refusal left the request in doubt.
fn refusal_code(error: &miden_multisig_client::MultisigError) -> Option<String> {
    match error {
        miden_multisig_client::MultisigError::GuardianExecutionRefused { code, .. } => {
            Some(code.clone())
        }
        miden_multisig_client::MultisigError::GuardianExecutionInDoubt { cause, .. } => {
            refusal_code(cause)
        }
        _ => None,
    }
}

impl RepeatAnswer {
    fn from_sdk(
        answer: Result<guardian_client::ProposalExecution, miden_multisig_client::MultisigError>,
    ) -> Self {
        match answer {
            Ok(execution) => Self::Execution(execution),
            Err(error) => Self::Refused {
                code: refusal_code(&error),
                error: error.to_string(),
            },
        }
    }

    fn from_base(
        answer: Result<guardian_client::ProposalExecution, guardian_client::ClientError>,
    ) -> Self {
        match answer {
            Ok(execution) => Self::Execution(execution),
            Err(error) => Self::Refused {
                code: error.guardian_code(),
                error: error.to_string(),
            },
        }
    }

    /// Exactly once: the repeat is answered with the same execution and starts nothing, or is
    /// refused only because that execution already moved on. A repeat that GUARDIAN newly
    /// accepted means a second attempt, which is also how a first attempt that already failed
    /// reads.
    fn verdict(self, proposal_id: &str) -> Option<ActionOutcome> {
        match self {
            Self::Execution(execution)
                if !execution.newly_accepted
                    && execution.proposal_id.eq_ignore_ascii_case(proposal_id) =>
            {
                None
            }
            Self::Execution(execution) => Some(ActionOutcome::failed_product(format!(
                "a repeated request for the execution in flight started another or answered for \
                 another proposal: {execution:?}"
            ))),
            Self::Refused {
                code: Some(code), ..
            } if REPEAT_AFTER_PROGRESS.contains(&code.as_str()) => None,
            Self::Refused { error, .. } => Some(ActionOutcome::failed_product(format!(
                "a repeated request for the execution in flight was refused: {error}"
            ))),
        }
    }
}

/// Hands the threshold-met proposal to GUARDIAN and waits for GUARDIAN to report it committed,
/// then for the chain and GUARDIAN's history to agree, exactly as a self-execution is judged.
/// No cosigner proves or submits anything.
pub async fn guardian_execute(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    let client = &mut session.clients[0];
    if client.execution_mode() != ProposalExecutionMode::GuardianExecutable {
        return ActionOutcome::failed_setup(
            "the proposal was created by a self-executed client, so GUARDIAN holds no request",
        );
    }
    let binding = match proposal_nonce(client, &proposal_id).await {
        Ok(nonce) => Binding::Nonce(nonce),
        Err(reason) => return unbindable(reason),
    };

    match client.request_guardian_execution(&proposal_id).await {
        Ok(execution) if execution.newly_accepted => {}
        Ok(execution) => {
            return ActionOutcome::failed_product(format!(
                "GUARDIAN reported an execution it did not start: {execution:?}"
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "GUARDIAN refused to execute the proposal: {error}"
            ));
        }
    }
    let repeat = RepeatAnswer::from_sdk(client.request_guardian_execution(&proposal_id).await);
    if let Some(outcome) = repeat.verdict(&proposal_id) {
        return outcome;
    }

    let started = std::time::Instant::now();
    let mut observed = Vec::new();
    loop {
        match client.execution_status(&proposal_id).await {
            Ok(execution) => {
                if observed.last() != Some(&execution.state) {
                    observed.push(execution.state);
                }
                match execution.state {
                    ExecutionState::Committed => break,
                    ExecutionState::Failed => {
                        let failure = execution.error.map_or_else(
                            || "no cause".to_string(),
                            |failure| format!("{:?}: {}", failure.code, failure.message),
                        );
                        return ActionOutcome::ExecutionFailed {
                            reason: format!(
                                "GUARDIAN execution failed after {observed:?}: {failure}"
                            ),
                        };
                    }
                    ExecutionState::Pending
                    | ExecutionState::Proving
                    | ExecutionState::Submitted => {}
                }
            }
            Err(error) => {
                return ActionOutcome::failed_product(format!(
                    "reading the execution failed after {observed:?}: {error}"
                ));
            }
        }
        if started.elapsed() > GUARDIAN_EXECUTION_DEADLINE {
            return ActionOutcome::failed_product(format!(
                "GUARDIAN execution did not commit within {GUARDIAN_EXECUTION_DEADLINE:?}; states seen {observed:?}"
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }

    confirm_guardian_commit(client, &proposal_id, binding).await
}

/// Once GUARDIAN reports `committed`, the chain and GUARDIAN's history must agree, exactly as a
/// self-execution is judged.
async fn confirm_guardian_commit(
    client: &mut MultisigClient,
    proposal_id: &str,
    binding: Binding,
) -> ActionOutcome {
    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!("syncing after execution failed: {error}"));
    }
    match wait_for_execution(client, proposal_id, binding).await {
        Completion::Confirmed => ActionOutcome::Passed,
        Completion::Discarded(reason) => ActionOutcome::failed_product(format!(
            "GUARDIAN reported committed but the delta was discarded: {reason}"
        )),
        Completion::Pending(reason) => ActionOutcome::failed_product(format!(
            "GUARDIAN reported committed but the account never agreed: {reason}"
        )),
    }
}

/// Takes the threshold-met proposal to its outcome with the base client alone: authenticated
/// GUARDIAN requests signed as one cosigner, with no multisig SDK and no node involved in the
/// request or the polling. The multisig client only reads the chain afterwards, to judge the
/// outcome.
pub async fn guardian_execute_base_client(runner: &Runner) -> ActionOutcome {
    use guardian_client::{EcdsaKeyStore, FalconKeyStore, GuardianClient, Signer};
    use std::sync::Arc;

    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    if session.clients[0].execution_mode() != ProposalExecutionMode::GuardianExecutable {
        return ActionOutcome::failed_setup(
            "the proposal was created by a self-executed client, so GUARDIAN holds no request",
        );
    }
    let binding = match proposal_nonce(&mut session.clients[0], &proposal_id).await {
        Ok(nonce) => Binding::Nonce(nonce),
        Err(reason) => return unbindable(reason),
    };

    let signer: Arc<dyn Signer> = match &session.signers.signers[0] {
        RunSigner::Falcon(key) => Arc::new(FalconKeyStore::new(key.clone())),
        RunSigner::Ecdsa(key) => Arc::new(EcdsaKeyStore::new(key.clone())),
    };
    let mut base = match GuardianClient::connect(session.guardian_endpoint.clone()).await {
        Ok(client) => client.with_signer(signer),
        Err(error) => {
            return ActionOutcome::failed_setup(format!(
                "cannot reach {}: {error}",
                session.guardian_endpoint
            ));
        }
    };
    let account_id = session.account_id;
    match base.execute_delta_proposal(&account_id, &proposal_id).await {
        Ok(execution) if execution.newly_accepted => {}
        Ok(execution) => {
            return ActionOutcome::failed_product(format!(
                "GUARDIAN reported an execution it did not start: {execution:?}"
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "GUARDIAN refused the base client's execution request: {error}"
            ));
        }
    }
    let repeat =
        RepeatAnswer::from_base(base.execute_delta_proposal(&account_id, &proposal_id).await);
    if let Some(outcome) = repeat.verdict(&proposal_id) {
        return outcome;
    }
    let started = std::time::Instant::now();
    loop {
        match base
            .get_delta_proposal_execution(&account_id, &proposal_id)
            .await
        {
            Ok(execution) => match execution.state {
                ExecutionState::Committed => break,
                ExecutionState::Failed => {
                    return ActionOutcome::ExecutionFailed {
                        reason: format!(
                            "the base client saw the execution fail: {:?}",
                            execution.error
                        ),
                    };
                }
                ExecutionState::Pending | ExecutionState::Proving | ExecutionState::Submitted => {}
            },
            Err(error) => {
                return ActionOutcome::failed_product(format!(
                    "the base client could not read the execution: {error}"
                ));
            }
        }
        if started.elapsed() > GUARDIAN_EXECUTION_DEADLINE {
            return ActionOutcome::failed_product(format!(
                "GUARDIAN execution did not commit within {GUARDIAN_EXECUTION_DEADLINE:?}"
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    confirm_guardian_commit(&mut session.clients[0], &proposal_id, binding).await
}

enum Completion {
    /// Confirmed on chain, agreed with GUARDIAN, and canonical in history.
    Confirmed,
    /// The proposal is gone but nothing canonical carries its state. A delta
    /// that canonicalization abandons is removed from the pending set exactly
    /// like one that succeeded, so this is the case a pending-set check alone
    /// reports as a pass.
    Discarded(String),
    /// Still pending when the deadline passed.
    Pending(String),
}

/// The nonce a proposal will land at, read while it is still listed.
///
/// Completion has to be bound to the proposal it was asked about, and once the
/// proposal leaves the pending set there is nothing left to read the nonce
/// from, so callers capture it before executing.
async fn proposal_nonce(client: &mut MultisigClient, proposal_id: &str) -> Result<u64, String> {
    client
        .list_proposals()
        .await
        .map_err(|error| format!("listing proposals failed: {error}"))?
        .into_iter()
        .find(|entry| entry.id == proposal_id)
        .map(|entry| entry.nonce)
        .ok_or_else(|| format!("proposal {proposal_id} is not listed"))
}

/// A proposal whose nonce cannot be read is refused before it is executed.
///
/// Completion cannot be confirmed without the nonce, so executing anyway spent
/// the transaction, waited out the whole canonicalization deadline and then
/// reported the product, for what was never more than a listing the harness
/// could not read.
fn unbindable(reason: String) -> ActionOutcome {
    ActionOutcome::failed_setup(format!(
        "the proposal nonce could not be read before executing, so completion could not be \
         bound to it; nothing was executed: {reason}"
    ))
}

/// What ties an executed proposal's completion to that proposal.
#[derive(Clone, Copy)]
enum Binding {
    /// The canonical delta must land at this nonce.
    Nonce(u64),
    /// A migration repoints the client at the GUARDIAN it just moved to, and
    /// that GUARDIAN has no history for an account it has only just been
    /// handed. The canonical delta stays with the one being left behind, so
    /// chain agreement is what completion means.
    Migration,
}

/// Waits for an executed proposal to be provably complete.
///
/// Completion is not "the proposal disappeared": canonicalization removes the
/// proposal whether it applied the delta or gave up on it. So this asks the SDK
/// the same questions a consumer would — does local state match the chain, and
/// does GUARDIAN's canonical history carry that state — instead of re-deriving
/// an answer from the pending list.
async fn wait_for_execution(
    client: &mut MultisigClient,
    proposal_id: &str,
    binding: Binding,
) -> Completion {
    let started = std::time::Instant::now();
    let mut wait = std::time::Duration::from_secs(1);
    let mut last = String::from("never answered");

    while started.elapsed() < CANONICALIZATION_DEADLINE {
        let _ = client.sync().await;

        // Presence alone is not enough: a proposal reported as finalized is
        // done, not pending. This listing comes from GUARDIAN rather than a
        // local cache, so it does not carry stale entries the way the
        // TypeScript one can, but the two must agree on what pending means.
        let still_pending = match client.list_proposals().await {
            Ok(proposals) => proposals
                .iter()
                .find(|entry| entry.id == proposal_id)
                .is_some_and(|entry| !matches!(entry.status, ProposalStatus::Finalized)),
            Err(error) => {
                last = error.to_string();
                true
            }
        };

        if !still_pending {
            match client.verify_state_commitment().await {
                Ok(verified) => {
                    let commitment = normalize_hex(&verified.on_chain_commitment_hex);
                    let wanted = match binding {
                        Binding::Migration => return Completion::Confirmed,
                        Binding::Nonce(wanted) => wanted,
                    };
                    match client.delta_history(Some(20), None).await {
                        Ok(page) => {
                            // Bound to the proposal, not merely to the account
                            // being self-consistent. Matching on the commitment
                            // alone answers "is this account in a state some
                            // canonical delta explains", which an account whose
                            // delta was discarded satisfies just as well: it
                            // never moved, so it still agrees with chain and the
                            // *previous* delta still carries that commitment.
                            // The nonce is what ties the answer to the delta
                            // under test.
                            let canonical = page.entries.iter().any(|entry| {
                                entry.nonce == wanted
                                    && entry.new_commitment.as_deref().is_some_and(|recorded| {
                                        normalize_hex(recorded) == commitment
                                    })
                            });
                            if canonical {
                                return Completion::Confirmed;
                            }
                            last = format!(
                                "no canonical delta at nonce {wanted} carries commitment \
                                 {commitment}"
                            );
                        }
                        Err(error) => last = format!("reading the delta history failed: {error}"),
                    }
                }
                Err(error) => last = format!("state commitment disagrees: {error}"),
            }
        }

        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(std::time::Duration::from_secs(5));

        if !still_pending && started.elapsed() >= CANONICALIZATION_DEADLINE {
            return Completion::Discarded(last);
        }
    }

    match client.list_proposals().await {
        Ok(proposals) if !proposals.iter().any(|entry| entry.id == proposal_id) => {
            Completion::Discarded(last)
        }
        _ => Completion::Pending(format!(
            "still pending after {}s; {last}",
            CANONICALIZATION_DEADLINE.as_secs()
        )),
    }
}

fn normalize_hex(value: &str) -> String {
    value.trim_start_matches("0x").to_ascii_lowercase()
}

/// Asserts the account's holdings, first as an empty baseline and then against
/// what the transfer delivered.
///
/// The second reading is bounded rather than exact: executing the consuming
/// transaction pays a fee out of the same asset, so the account keeps less than
/// it received.
pub async fn assert_balance(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    if !session.balance_seen {
        let Some(account) = session.clients[0].account() else {
            return ActionOutcome::failed_setup("the client holds no account to read".to_string());
        };
        let held = account.inner().vault().assets().count();
        if held > 0 {
            return ActionOutcome::failed_product(format!(
                "a freshly created account already holds {held} asset(s)"
            ));
        }
        session.balance_seen = true;
        return ActionOutcome::Passed;
    }

    let Some(faucet) = session.faucet else {
        return ActionOutcome::failed_setup("nothing was transferred to this account");
    };
    let transferred = session.transferred;

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing before the balance read failed: {error}"
        ));
    }

    let Some(account) = session.clients[0].account() else {
        return ActionOutcome::failed_setup("the client holds no account to read".to_string());
    };
    let balance = vault_amount(account.inner(), faucet);

    if balance == 0 {
        ActionOutcome::failed_product(format!(
            "the account holds nothing of faucet {faucet} after consuming the note"
        ))
    } else if balance > transferred {
        ActionOutcome::failed_product(format!(
            "the account holds {balance} but only {transferred} was transferred"
        ))
    } else {
        ActionOutcome::Passed
    }
}

/// Sends assets to the multisig account from the treasury.
pub async fn transfer_asset(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    match crate::funding::service::fund_once(
        context.network,
        &context.treasury_dir,
        session.account_id,
        ACCOUNT_FUNDING,
    )
    .await
    {
        Ok(Some(funded)) => {
            session.faucet = Some(funded.faucet);
            session.treasury = Some(funded.treasury);
            session.transferred += funded.amount;
            ActionOutcome::Passed
        }
        Ok(None) => ActionOutcome::Skipped {
            reason: "this chain charges nothing, so there is nothing to transfer".to_string(),
        },
        Err(error) => ActionOutcome::failed_setup(format!(
            "cannot transfer to {}: {error}",
            session.account_id
        )),
    }
}

/// Consumes the transferred note through a full proposal lifecycle.
pub async fn consume_note(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let threshold = session.threshold as usize;

    let notes = match wait_for_notes(&mut session.clients[0], NOTE_ARRIVAL_DEADLINE).await {
        Ok(notes) => notes,
        Err(outcome) => return outcome,
    };

    let note_ids = notes.iter().map(|note| note.id).collect();
    match session.clients[0]
        .propose_transaction(miden_multisig_client::TransactionType::consume_notes(
            note_ids,
        ))
        .await
    {
        Ok(proposal) => session.proposal_id = Some(proposal.id.clone()),
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "creating the consume proposal failed: {error}"
            ));
        }
    }

    if let Err(outcome) = collect_signatures(session, threshold).await {
        return outcome;
    }

    let proposal_id = session.proposal_id.clone().unwrap_or_default();
    let client = &mut session.clients[0];
    // Read before executing, for the same reason: completion is bound to this
    // proposal, and the proposal is gone by the time it is judged.
    let nonce = match proposal_nonce(client, &proposal_id).await {
        Ok(nonce) => nonce,
        Err(reason) => return unbindable(reason),
    };
    if let Err(error) = client.execute_proposal(&proposal_id).await {
        return ActionOutcome::failed_product(format!("consuming the note failed: {error}"));
    }
    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!("syncing after the consume failed: {error}"));
    }

    match wait_for_execution(client, &proposal_id, Binding::Nonce(nonce)).await {
        Completion::Confirmed => ActionOutcome::Passed,
        Completion::Discarded(reason) => ActionOutcome::failed_product(format!(
            "the consuming proposal left the pending set without becoming canonical: {reason}"
        )),
        Completion::Pending(reason) => ActionOutcome::EnvironmentBlocked {
            reason: format!("the consuming proposal was {reason}"),
        },
    }
}

/// Serializes the pending proposal for transport over a side channel.
pub async fn export_proposal(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };

    match session.clients[0]
        .export_proposal_to_string(&proposal_id)
        .await
    {
        Ok(json) => {
            session.exported_proposal = Some(json);
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("exporting the proposal failed: {error}"))
        }
    }
}

/// Signs the exported proposal on each cosigner's own client until the
/// threshold is met, passing the document along rather than any shared state.
///
/// Nothing reaches GUARDIAN here: the point of the offline path is that the
/// signatures travel inside the document.
pub async fn sign_proposal_external(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(document) = session.exported_proposal.clone() else {
        return ActionOutcome::failed_setup("no proposal has been exported in this scenario");
    };
    let threshold = session.threshold as usize;
    let account_id = session.account_id;

    let mut exported = match miden_multisig_client::ExportedProposal::from_json(&document) {
        Ok(exported) => exported,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "the exported proposal is not readable: {error}"
            ));
        }
    };

    for index in 0..session.clients.len() {
        if exported.signatures.len() >= threshold {
            break;
        }
        let client = &mut session.clients[index];
        if index > 0
            && let Err(error) = client.pull_account(account_id).await
        {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} could not load the account: {error}"
            ));
        }
        match client.sign_imported_proposal(&mut exported).await {
            Ok(()) => {}
            Err(error) => {
                let message = error.to_string().to_lowercase();
                if message.contains("already signed") {
                    continue;
                }
                return ActionOutcome::failed_product(format!(
                    "cosigner {index} could not sign offline: {error}"
                ));
            }
        }
    }

    if exported.signatures.len() < threshold {
        return ActionOutcome::failed_product(format!(
            "the offline document carries {} signature(s) but the threshold is {threshold}",
            exported.signatures.len()
        ));
    }

    match exported.to_json() {
        Ok(json) => {
            session.exported_proposal = Some(json);
            ActionOutcome::Passed
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "re-serializing the signed proposal failed: {error}"
        )),
    }
}

/// Brings the externally signed document back into the executing client.
pub async fn import_proposal(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(document) = session.exported_proposal.clone() else {
        return ActionOutcome::failed_setup("no proposal has been signed offline in this scenario");
    };
    let threshold = session.threshold as usize;

    match session.clients[0]
        .import_proposal_from_string(&document)
        .await
    {
        Ok(imported) => {
            if imported.signatures.len() < threshold {
                return ActionOutcome::failed_product(format!(
                    "the imported proposal kept {} of {threshold} signatures",
                    imported.signatures.len()
                ));
            }
            session.proposal_id = Some(imported.id.clone());
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("importing the signed proposal failed: {error}"))
        }
    }
}

/// Reads the acknowledgement identity of the GUARDIAN an account would migrate
/// to. Scheme-specific: GUARDIAN holds one identity per signature scheme and the
/// account binds the one matching its own.
async fn migration_target_commitment(endpoint: &str, scheme: Scheme) -> anyhow::Result<Word> {
    let scheme = match scheme {
        Scheme::Falcon => "falcon",
        Scheme::Ecdsa => "ecdsa",
        other => anyhow::bail!("{other:?} has no GUARDIAN acknowledgement identity"),
    };
    let mut client = guardian_client::GuardianClient::connect(endpoint.to_string()).await?;
    let (commitment, _) = client.get_pubkey(Some(scheme)).await?;
    Ok(Word::try_from(commitment.as_str())?)
}

/// Builds a GUARDIAN migration proposal without contacting GUARDIAN.
///
/// Migration needs a second deployment to migrate to: the account's guardian
/// slot must actually change, and re-pointing it at the GUARDIAN it already
/// uses produces no state change for the transaction to commit. The endpoint is
/// supplied by the stack rather than assumed, so a run without one reports that
/// it could not test migration instead of testing something else.
pub async fn create_proposal_offline(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let Some(target) = context.migration_endpoint.clone() else {
        return ActionOutcome::EnvironmentBlocked {
            // Named as the driver actually reads it. The Rust driver speaks
            // gRPC, so it takes the gRPC endpoint; the TypeScript one takes
            // the HTTP endpoint. Pointing a reader at a variable nothing reads
            // sends them to configure the wrong thing.
            reason: "migration needs a second GUARDIAN deployment; set \
                     QUAL_GUARDIAN_MIGRATION_GRPC to one"
                .to_string(),
        };
    };

    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let commitment = match migration_target_commitment(&target, session.scheme).await {
        Ok(commitment) => commitment,
        Err(error) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("the migration target at {target} is unreachable: {error}"),
            };
        }
    };

    let client = &mut session.clients[0];
    let current = client
        .account()
        .and_then(|account| account.guardian_commitment().ok());
    if current == Some(commitment) {
        return ActionOutcome::EnvironmentBlocked {
            reason: format!(
                "the migration target at {target} has the same identity as the current GUARDIAN"
            ),
        };
    }

    match client
        .create_proposal_offline(miden_multisig_client::TransactionType::SwitchGuardian {
            new_endpoint: target,
            new_commitment: commitment,
        })
        .await
    {
        Ok(exported) => match exported.to_json() {
            Ok(json) => {
                session.proposal_id = Some(exported.id.clone());
                session.exported_proposal = Some(json);
                session.migrating = true;
                ActionOutcome::Passed
            }
            Err(error) => ActionOutcome::failed_product(format!(
                "serializing the offline migration proposal failed: {error}"
            )),
        },
        Err(error) => ActionOutcome::failed_product(format!(
            "building the offline migration proposal failed: {error}"
        )),
    }
}

/// Rotates GUARDIAN through the pending set instead of around it.
///
/// The offline path is the air-gapped one: nothing reaches GUARDIAN until the
/// signed document is imported. This is the other half of the flow, and the
/// half a deployment actually uses when GUARDIAN is reachable: the proposal is
/// coordinated by GUARDIAN, cosigners sign it there, and only then does it
/// execute. Rotation is a first-class custody operation, so qualifying only the
/// air-gapped path leaves the common one untested.
///
/// The distinction is asserted rather than assumed: a proposal that never
/// reached GUARDIAN's pending set was created offline whatever the call was
/// named.
pub async fn switch_guardian_online(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let Some(target) = context.migration_endpoint.clone() else {
        return ActionOutcome::EnvironmentBlocked {
            reason: "rotation needs a second GUARDIAN to rotate to; set \
                     QUAL_GUARDIAN_MIGRATION_GRPC to one"
                .to_string(),
        };
    };

    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let commitment = match migration_target_commitment(&target, session.scheme).await {
        Ok(commitment) => commitment,
        Err(error) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("the rotation target at {target} is unreachable: {error}"),
            };
        }
    };

    let client = &mut session.clients[0];
    let current = client
        .account()
        .and_then(|account| account.guardian_commitment().ok());
    if current == Some(commitment) {
        return ActionOutcome::EnvironmentBlocked {
            reason: format!(
                "the rotation target at {target} has the same identity as the current GUARDIAN"
            ),
        };
    }

    let proposal = match client
        .propose_transaction(miden_multisig_client::TransactionType::SwitchGuardian {
            new_endpoint: target.clone(),
            new_commitment: commitment,
        })
        .await
    {
        Ok(proposal) => proposal,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "proposing a rotation to {target} through GUARDIAN failed: {error}"
            ));
        }
    };

    // What makes this the online path. `list_proposals` reads GUARDIAN's
    // pending set, so a proposal missing from it was coordinated somewhere
    // else, which is the offline flow wearing this scenario's name.
    match client.list_proposals().await {
        Ok(proposals) => {
            if !proposals.iter().any(|pending| pending.id == proposal.id) {
                return ActionOutcome::failed_product(format!(
                    "the rotation proposal {} is not in GUARDIAN's pending set, so it was not \
                     coordinated online",
                    proposal.id
                ));
            }
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing proposals after proposing the rotation failed: {error}"
            ));
        }
    }

    session.proposal_id = Some(proposal.id);
    // Completion is judged differently for a rotation: the GUARDIAN the client
    // moves to has no history for an account it was just handed.
    session.migrating = true;
    ActionOutcome::Passed
}

/// Confirms the rotation actually moved the account, rather than only executing.
///
/// The offline scenario asserts the shape of the document it produced, which
/// says nothing about the account. This reads the account's own binding after
/// execution: a rotation that executed without changing the bound identity is
/// the failure worth catching, because every other signal looks like success.
pub async fn assert_guardian_switched(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let Some(target) = context.migration_endpoint.clone() else {
        return ActionOutcome::failed_setup("no rotation target is configured");
    };

    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let expected = match migration_target_commitment(&target, session.scheme).await {
        Ok(commitment) => commitment,
        Err(error) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("the rotation target at {target} is unreachable: {error}"),
            };
        }
    };

    let client = &mut session.clients[0];
    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing after the rotation failed: {error}"
        ));
    }

    let Some(account) = client.account() else {
        return ActionOutcome::failed_setup("the client holds no account to read".to_string());
    };
    match account.guardian_commitment() {
        Ok(bound) if bound == expected => ActionOutcome::Passed,
        Ok(bound) => ActionOutcome::failed_product(format!(
            "the rotation executed but the account still binds {}, not {} at {target}",
            bound.to_hex(),
            expected.to_hex()
        )),
        Err(error) => ActionOutcome::failed_product(format!(
            "the account's GUARDIAN binding could not be read after the rotation: {error}"
        )),
    }
}

/// Rotates the account back from the second GUARDIAN to the main one.
///
/// The online rotation leaves the main GUARDIAN holding the account as
/// released. Switching back registers the account there again, and GUARDIAN
/// takes a released account's state from the chain only: the registration
/// that follows the switch transaction is refused as not on chain until that
/// transaction lands, and the SDK has to wait it out. Every cosigner moves to
/// the second GUARDIAN first, since the switch back is proposed and signed
/// there.
pub async fn switch_guardian_back(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let Some(current) = context.migration_endpoint.clone() else {
        return ActionOutcome::failed_setup("no rotation target is configured");
    };

    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    if !session.migrating {
        return ActionOutcome::failed_setup(
            "switching back needs a rotation to the second GUARDIAN first",
        );
    }
    let home = session.guardian_endpoint.clone();

    let commitment = match migration_target_commitment(&home, session.scheme).await {
        Ok(commitment) => commitment,
        Err(error) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("the main GUARDIAN at {home} is unreachable: {error}"),
            };
        }
    };

    for (index, client) in session.clients.iter_mut().enumerate().skip(1) {
        if let Err(error) = client.set_guardian_endpoint(&current, false).await {
            return ActionOutcome::failed_product(format!(
                "cosigner {index} could not move to {current}: {error}"
            ));
        }
    }

    let client = &mut session.clients[0];
    let proposal = match client
        .propose_transaction(miden_multisig_client::TransactionType::SwitchGuardian {
            new_endpoint: home.clone(),
            new_commitment: commitment,
        })
        .await
    {
        Ok(proposal) => proposal,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "proposing the switch back to {home} through {current} failed: {error}"
            ));
        }
    };

    match client.list_proposals().await {
        Ok(proposals) if proposals.iter().any(|pending| pending.id == proposal.id) => {}
        Ok(_) => {
            return ActionOutcome::failed_product(format!(
                "the switch-back proposal {} is not in the pending set at {current}",
                proposal.id
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing proposals after proposing the switch back failed: {error}"
            ));
        }
    }

    session.proposal_id = Some(proposal.id);
    ActionOutcome::Passed
}

/// Confirms the account is bound to the main GUARDIAN again, and that the main
/// GUARDIAN serves it: a cosigner that loads the account from it receives the
/// state that binds it. A GUARDIAN that still held the account as released
/// would refuse the load.
pub async fn assert_guardian_switched_back(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let home = session.guardian_endpoint.clone();
    let account_id = session.account_id;

    let expected = match migration_target_commitment(&home, session.scheme).await {
        Ok(commitment) => commitment,
        Err(error) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("the main GUARDIAN at {home} is unreachable: {error}"),
            };
        }
    };

    let Some(cosigner) = session.clients.get_mut(1) else {
        return ActionOutcome::failed_setup("switching back needs a second cosigner");
    };
    if let Err(error) = cosigner.set_guardian_endpoint(&home, false).await {
        return ActionOutcome::failed_product(format!(
            "a cosigner could not move back to {home}: {error}"
        ));
    }
    if let Err(error) = cosigner.pull_account(account_id).await {
        return ActionOutcome::failed_product(format!(
            "the main GUARDIAN at {home} does not serve the account after the switch back: {error}"
        ));
    }
    let Some(account) = cosigner.account() else {
        return ActionOutcome::failed_setup("the cosigner holds no account to read".to_string());
    };
    match account.guardian_commitment() {
        Ok(bound) if bound == expected => ActionOutcome::Passed,
        Ok(bound) => ActionOutcome::failed_product(format!(
            "the main GUARDIAN at {home} serves a state that binds {}, not its own {}",
            bound.to_hex(),
            expected.to_hex()
        )),
        Err(error) => ActionOutcome::failed_product(format!(
            "the GUARDIAN binding of the state the main GUARDIAN serves could not be read: {error}"
        )),
    }
}

/// A paused account is refused on a live network, and works again once
/// unpaused.
///
/// The deterministic scenario proves GUARDIAN's own gate: a paused account is
/// refused a proposal. It cannot prove the part that matters to custody, which
/// is that the pause actually stops a transaction that would otherwise reach
/// the chain. Execution needs GUARDIAN's acknowledgement, so a paused account
/// cannot execute, and nothing lands.
///
/// The proposal is created before the pause deliberately: refusing to create
/// one shows the gate on the way in, while refusing to execute one that is
/// already signed and ready shows the gate standing between a client and the
/// chain. That second refusal is the custody property.
///
/// Unpauses whatever the attempt concluded, then leaves the proposal intact so
/// the scenario's next action can execute it. A pause that cannot be lifted, or
/// that leaves the account unable to transact afterwards, is as much a defect
/// as one that fails to stop anything.
pub async fn assert_paused_refuses_execution(runner: &Runner) -> ActionOutcome {
    let Some(fixtures) = runner.fixtures.as_ref() else {
        return ActionOutcome::failed_setup("the server fixtures were not loaded");
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    let account_id = session.account_id.to_string();

    let base = runner.endpoints.http.trim_end_matches('/').to_string();
    if let Err(outcome) = super::account::operator_login(runner, &base, fixtures).await {
        return outcome;
    }
    if let Err(outcome) = super::account::set_paused(runner, &base, &account_id, true).await {
        return outcome;
    }

    let attempt = match session.clients[0].execute_proposal(&proposal_id).await {
        Ok(_) => ActionOutcome::failed_product(
            "a paused account executed a proposal; the pause did not stand between the client \
             and the chain"
                .to_string(),
        ),
        Err(error) => {
            let rendered = error.to_string();
            // Wording, because the code is not reachable here. GUARDIAN answers
            // `GUARDIAN_ACCOUNT_PAUSED`, but by the time the refusal surfaces
            // as a `MultisigError` only the gRPC status and the human message
            // survive: `guardian_client::ClientError` exposes `guardian_code`
            // and `MultisigError` has no equivalent. Recorded as a finding in
            // docs/QUALIFICATION.md rather than worked around silently.
            //
            // A loose match is tolerable here only because the scenario proves
            // causation structurally rather than by reading the message: the
            // next action executes the same proposal with the same client and
            // must succeed once unpaused. Refused while paused and accepted
            // when not is the evidence; this check only rules out a refusal
            // that obviously has nothing to do with pausing.
            if rendered.contains("account is paused") {
                ActionOutcome::Passed
            } else {
                ActionOutcome::failed_product(format!(
                    "the paused account was refused, but not as paused: {rendered}"
                ))
            }
        }
    };

    // Always, whatever the attempt concluded. An account left paused fails the
    // rest of the scenario for a reason that has nothing to do with it.
    match super::account::set_paused(runner, &base, &account_id, false).await {
        Ok(()) => attempt,
        Err(unpause_failure) => match attempt {
            ActionOutcome::Passed => unpause_failure,
            other => other,
        },
    }
}

/// The label a producer chooses for a proposal type the SDK does not model.
const CUSTOM_PROPOSAL_TYPE: &str = "qualification_probe";

/// Proposes a transaction the SDK has no type for, the way a producer does.
///
/// Every other scenario proposes through the typed API, so all of them exercise
/// the seven built-in proposal types and none of them exercise the producer
/// path (issue #266): serialized Miden transaction bytes plus a label the SDK
/// has never heard of. That path is the unbounded one, and an integration built
/// on it would break without this suite noticing.
///
/// The transaction itself is an ordinary P2ID send, chosen because its
/// correctness is already covered elsewhere. What is under test is the label
/// surviving the round trip, not the payment.
pub async fn create_custom_proposal(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let (Some(faucet), Some(treasury)) = (session.faucet, session.treasury) else {
        return ActionOutcome::failed_setup(
            "the account was never funded, so it holds nothing to send",
        );
    };

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing before the proposal failed: {error}"
        ));
    }

    let Some(account) = session.clients[0].account() else {
        return ActionOutcome::failed_setup("the client holds no account to read".to_string());
    };
    let asset = match miden_protocol::asset::FungibleAsset::new(faucet, P2ID_AMOUNT) {
        Ok(asset) => Asset::from(asset),
        Err(error) => {
            return ActionOutcome::failed_setup(format!(
                "{P2ID_AMOUNT} of {faucet} is not a valid asset: {error}"
            ));
        }
    };

    let auth_args = match session.clients[0]
        .multisig_auth_args(miden_multisig_client::generate_salt(), None, None)
        .await
    {
        Ok(auth_args) => auth_args,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "building the auth args for a custom proposal failed: {error}"
            ));
        }
    };

    // Built and serialized here rather than through the typed API, because
    // producer-supplied bytes are the thing being qualified.
    let request = match miden_multisig_client::build_p2id_transaction_request(
        account.inner(),
        treasury,
        vec![asset],
        miden_protocol::note::NoteType::Public,
        miden_multisig_client::P2ideHeights::default(),
        &auth_args,
        [],
    ) {
        Ok(request) => request,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "building a transaction request for a custom proposal failed: {error}"
            ));
        }
    };
    let bytes = miden_protocol::utils::serde::Serializable::to_bytes(&request);

    match session.clients[0]
        .propose_custom_transaction(&bytes, CUSTOM_PROPOSAL_TYPE)
        .await
    {
        Ok(proposal) => {
            if proposal.metadata.proposal_type.as_deref() != Some(CUSTOM_PROPOSAL_TYPE) {
                return ActionOutcome::failed_product(format!(
                    "the proposal came back labelled {:?}, not `{CUSTOM_PROPOSAL_TYPE}`",
                    proposal.metadata.proposal_type
                ));
            }
            session.custom_nonce = Some(proposal.nonce);
            session.custom_proposal_id = Some(proposal.id.clone());
            session.proposal_id = Some(proposal.id);
            session.custom_request = Some(bytes);
            ActionOutcome::Passed
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "proposing a `{CUSTOM_PROPOSAL_TYPE}` transaction failed: {error}"
        )),
    }
}

/// Confirms GUARDIAN stored and serves the producer's own label.
///
/// The label is the whole contract of the producer API: a GUARDIAN that
/// accepted the proposal but returned it as `custom`, or as one of its own
/// built-ins, would leave every producer unable to tell its proposals apart
/// while every other signal looked healthy. Read back from GUARDIAN rather
/// than from the client that made it, because the client's own copy would
/// agree with itself.
pub async fn assert_custom_proposal_type(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };

    match session.clients[0].list_proposals().await {
        Ok(proposals) => match proposals.iter().find(|proposal| proposal.id == proposal_id) {
            Some(proposal) => match proposal.metadata.proposal_type.as_deref() {
                Some(CUSTOM_PROPOSAL_TYPE) => ActionOutcome::Passed,
                other => ActionOutcome::failed_product(format!(
                    "GUARDIAN serves the proposal as {other:?}, not as the producer's \
                         `{CUSTOM_PROPOSAL_TYPE}`"
                )),
            },
            None => ActionOutcome::failed_product(format!(
                "GUARDIAN does not list the custom proposal {proposal_id}"
            )),
        },
        Err(error) => ActionOutcome::failed_product(format!("listing proposals failed: {error}")),
    }
}

/// Far enough ahead that the note stays locked for the life of the run, without
/// needing the chain tip to compute it. The assets stay in the note; these
/// accounts are ephemeral and their residue is accepted rather than swept.
const P2IDE_TIMELOCK_HEIGHT: u32 = 4_000_000_000;

/// Sends a timelocked note to the account itself.
///
/// P2ID is covered; P2IDE is the same flow with a height attached, and nothing
/// exercised it. Self-addressed on purpose: the timelock is only observable
/// from the recipient's side, and sending to a counterparty this scenario does
/// not drive would leave nothing to assert against.
pub async fn send_p2ide(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(faucet) = session.faucet else {
        return ActionOutcome::failed_setup("the account was never funded, so it holds nothing");
    };
    let account_id = session.account_id;

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing before the transfer failed: {error}"
        ));
    }
    let Some(before) = held_balance(&session.clients[0], faucet) else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    if before <= P2ID_AMOUNT {
        return ActionOutcome::failed_setup(format!(
            "the account holds {before}, which is not enough to send {P2ID_AMOUNT} and pay the fee"
        ));
    }

    let Some(timelock) = std::num::NonZeroU32::new(P2IDE_TIMELOCK_HEIGHT) else {
        return ActionOutcome::failed_setup("the timelock height must be non-zero");
    };

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::transfer_p2ide(
            account_id,
            faucet,
            P2ID_AMOUNT,
            miden_protocol::note::NoteType::Public,
            miden_multisig_client::P2ideHeights {
                reclaim: None,
                timelock: Some(timelock),
            },
        ),
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            session.balance_before_send = Some(before);
            session.sent_amount = P2ID_AMOUNT;
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("proposing the timelocked send failed: {error}"))
        }
    }
}

/// Confirms the height on the note is doing something.
///
/// A P2IDE note whose timelock were dropped, or encoded as the on-chain "no
/// constraint" zero, would be indistinguishable from a plain P2ID at every
/// other point in this flow: the transaction executes, the balance moves, the
/// note lands. The difference shows only here, and only as the pair of answers
/// below. Committed alone would pass for a P2ID; not-consumable alone would
/// pass for a note that never arrived.
pub async fn assert_p2ide_timelocked(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing after the transfer failed: {error}"
        ));
    }

    let committed = match session.clients[0].list_committed_notes().await {
        Ok(notes) => notes,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing committed notes failed: {error}"
            ));
        }
    };
    if committed.is_empty() {
        return ActionOutcome::failed_product(
            "the timelocked note never reached the account, so the timelock cannot be read"
                .to_string(),
        );
    }

    let consumable = match session.clients[0].list_consumable_notes().await {
        Ok(notes) => notes,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing consumable notes failed: {error}"
            ));
        }
    };

    let unlocked: Vec<String> = consumable
        .iter()
        .filter(|note| committed.iter().any(|held| held.id == note.id))
        .map(|note| note.id.to_hex())
        .collect();
    if unlocked.is_empty() {
        ActionOutcome::Passed
    } else {
        ActionOutcome::failed_product(format!(
            "a note timelocked to block {P2IDE_TIMELOCK_HEIGHT} is already consumable: {}",
            unlocked.join(", ")
        ))
    }
}

/// Assembles the execution advice a producer integration needs, which is where
/// the SDK's responsibility for a custom proposal ends.
///
/// A custom proposal is deliberately not executed by `execute_proposal`: the
/// SDK cannot rebuild an arbitrary producer transaction, so it hands back the
/// cosigner signatures and GUARDIAN's acknowledgement, and the integration
/// injects them into its own request and submits with its own Miden client.
/// This scenario stops at that boundary rather than reimplementing an
/// integration, and says so.
///
/// What the boundary is worth asserting for: preparing re-executes the
/// producer's own bytes at the chain tip, bound to the proposal's block, and
/// refuses unless they reproduce the signed commitment. So a pass here means the label
/// survived, the threshold was met, and the bytes still match what was signed.
/// That last part is the anti-tamper property of the producer API.
pub async fn prepare_custom_execution(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    let Some(request) = session.custom_request.clone() else {
        return ActionOutcome::failed_setup("no custom proposal was created in this scenario");
    };

    match session.clients[0]
        .prepare_custom_execution(&proposal_id, &request)
        .await
    {
        Ok(advice) if advice.is_empty() => ActionOutcome::failed_product(
            "the custom proposal prepared no execution advice, so an integration would have \
             nothing to inject"
                .to_string(),
        ),
        Ok(_) => ActionOutcome::Passed,
        Err(error) => {
            ActionOutcome::failed_product(format!("preparing the custom execution failed: {error}"))
        }
    }
}

/// How long an abandoned candidate may take to resolve. The quarantine is a
/// short wall-clock minimum plus a couple of at-base observations, so this is
/// generous rather than tight.
const ABANDON_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// The negative control for how every other scenario asserts completion.
///
/// Completion is chain confirmation plus a canonical delta, and not "the
/// proposal left the pending set", because canonicalization removes a discarded
/// delta exactly as it removes a successful one. Every other scenario exercises
/// the positive side of that rule. This is the negative: it produces a real
/// discard and checks nothing serves it as live, so the rule is falsified by
/// experiment rather than only correct by construction.
///
/// The candidate comes from the producer API, which is the one path that
/// separates acknowledgement from submission. `prepare_custom_execution` pushes
/// the delta to obtain GUARDIAN's acknowledgement, and `submit_transaction` is
/// a separate call the integration makes. Stopping in between leaves a
/// candidate that can never land, which is precisely the state the abandon API
/// exists for, and it reaches that state through supported calls rather than by
/// forcing GUARDIAN into it.
///
/// Nothing here reaches Miden, so the account stays at the candidate's base and
/// the abandon resolves through its designed at-base path rather than through
/// retry exhaustion.
pub async fn abandon_and_assert_hidden(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(nonce) = session.custom_nonce else {
        return ActionOutcome::failed_setup("no custom proposal was prepared in this scenario");
    };
    let Some(proposal_id) = session.custom_proposal_id.clone() else {
        return ActionOutcome::failed_setup("no custom proposal was prepared in this scenario");
    };

    let client = &mut session.clients[0];

    // Established before abandoning, or the check afterwards means nothing: a
    // proposal already gone from the pending set would satisfy it without the
    // discard having hidden anything.
    match client.list_proposals().await {
        Ok(proposals) => {
            if !proposals.iter().any(|pending| pending.id == proposal_id) {
                return ActionOutcome::failed_product(format!(
                    "the proposal {proposal_id} is not pending before the abandon, so its \
                     absence afterwards would prove nothing"
                ));
            }
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing proposals before the abandon failed: {error}"
            ));
        }
    }

    let abandoned = match client.abandon_candidate(nonce, &proposal_id).await {
        Ok(request) => request,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "abandoning the candidate at nonce {nonce} failed: {error}"
            ));
        }
    };

    let deadline = std::time::Instant::now() + ABANDON_DEADLINE;
    loop {
        let state = match client.abandon_status(nonce, &abandoned.commitment).await {
            Ok(AbandonStatus::Abandoned) => break,
            Ok(AbandonStatus::Landed) => {
                return ActionOutcome::failed_product(
                    "the candidate canonicalized, so nothing was discarded to look for; this \
                     scenario never submits, so GUARDIAN saw a transaction it should not have"
                        .to_string(),
                );
            }
            Ok(other) => format!("{other:?}"),
            Err(error) => error.to_string(),
        };
        if std::time::Instant::now() >= deadline {
            return ActionOutcome::failed_product(format!(
                "the abandoned candidate at nonce {nonce} was still {state} after {}s",
                ABANDON_DEADLINE.as_secs()
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }

    // The discard is only safe while it is invisible to what a client reads by
    // default. A discarded delta still listed as a pending proposal is the
    // shape that makes "it left the pending set" look like completion.
    match client.list_proposals().await {
        Ok(proposals) => {
            if proposals.iter().any(|pending| pending.id == proposal_id) {
                return ActionOutcome::failed_product(format!(
                    "the delta at nonce {nonce} was discarded but its proposal {proposal_id} is \
                     still listed as pending"
                ));
            }
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing proposals after the discard failed: {error}"
            ));
        }
    }

    // It must not have moved the account. Reading state back is what a client
    // does next, and it is the other way a discard could pass for a completion.
    if let Err(error) = client.verify_state_commitment().await {
        return ActionOutcome::failed_product(format!(
            "the account does not agree with chain after a discarded delta: {error}"
        ));
    }

    // The rule itself, not only its symptom. Everything above shows the discard
    // is invisible to what a client reads by default, which is worth having,
    // but the code that has to tell a discard from a success is
    // `wait_for_execution`: every other live scenario trusts its verdict. Ask
    // it about a delta that really was discarded, and it must say so rather
    // than read the empty pending set as completion.
    match wait_for_execution(client, &proposal_id, Binding::Nonce(nonce)).await {
        Completion::Discarded(_) => ActionOutcome::Passed,
        Completion::Confirmed => ActionOutcome::failed_product(
            "the completion check calls a discarded delta confirmed, so every scenario that \
             trusts it would read an abandoned candidate as a successful execution"
                .to_string(),
        ),
        Completion::Pending(reason) => ActionOutcome::failed_product(format!(
            "the completion check still calls the discarded delta pending after its deadline: \
             {reason}"
        )),
    }
}

/// Checks the offline proposal really is a GUARDIAN migration.
pub async fn assert_guardian_migration(runner: &Runner) -> ActionOutcome {
    let guard = runner.session.lock().await;
    let Some(session) = guard.as_ref() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(document) = session.exported_proposal.as_ref() else {
        return ActionOutcome::failed_setup(
            "no offline proposal has been created in this scenario",
        );
    };

    let exported = match miden_multisig_client::ExportedProposal::from_json(document) {
        Ok(exported) => exported,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "the offline proposal is not readable: {error}"
            ));
        }
    };

    match exported.to_proposal() {
        Ok(proposal) => match proposal.transaction_type {
            miden_multisig_client::TransactionType::SwitchGuardian { .. } => ActionOutcome::Passed,
            other => ActionOutcome::failed_product(format!(
                "the offline proposal is a {} proposal, not a migration",
                other.type_name()
            )),
        },
        Err(error) => ActionOutcome::failed_product(format!(
            "the offline proposal does not decode to a proposal: {error}"
        )),
    }
}

/// Hands one cosigner's key to the TypeScript driver and has it sign the
/// proposal.
///
/// The signature has to come from the other SDK's own process for the scenario
/// to mean anything, so this shells out rather than signing here. The key
/// travels in a file, not an argument, so it stays out of the process list.
pub async fn handoff_to_typescript(runner: &Runner) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("no proposal has been created in this scenario");
    };
    if session.clients.len() < 2 {
        return ActionOutcome::failed_setup("this shape has no second cosigner to hand off to");
    }

    let account_id = session.account_id;
    let scheme = session.scheme;
    let commitment = session.clients[1].user_commitment_hex();

    let Some(key) = session
        .signers
        .signers
        .get(1)
        .map(RunSigner::to_auth_secret_key)
    else {
        return ActionOutcome::failed_setup("the second cosigner has no retained key");
    };

    let dir = context.account_dir.join("handoff");
    if let Err(error) = std::fs::create_dir_all(&dir) {
        return ActionOutcome::failed_setup(format!(
            "cannot prepare the handoff directory: {error}"
        ));
    }
    let key_file = dir.join(format!("{account_id}.key"));
    if let Err(error) = crate::handoff::write_key(&key_file, &key) {
        return ActionOutcome::failed_setup(error.to_string());
    }

    let result = crate::handoff::cosign_with_typescript(crate::handoff::TypescriptCosign {
        network: context.network,
        // The TypeScript SDK reaches GUARDIAN over HTTP, unlike this driver.
        guardian_http_endpoint: runner.endpoints.http.clone(),
        account_id: account_id.to_hex(),
        proposal_id: proposal_id.clone(),
        scheme,
        key_file: key_file.clone(),
    })
    .await;
    let _ = std::fs::remove_file(&key_file);

    if let Err(error) = result {
        return ActionOutcome::failed_product(format!(
            "the TypeScript driver could not sign {proposal_id}: {error}"
        ));
    }

    let wanted = commitment.trim_start_matches("0x").to_ascii_lowercase();
    match session.clients[0].list_proposals().await {
        Ok(proposals) => {
            let signed = proposals
                .iter()
                .find(|entry| entry.id == proposal_id)
                .map(|entry| {
                    entry.signatures.iter().any(|signature| {
                        signature
                            .signer_commitment
                            .trim_start_matches("0x")
                            .eq_ignore_ascii_case(&wanted)
                    })
                })
                .unwrap_or(false);
            if signed {
                ActionOutcome::Passed
            } else {
                ActionOutcome::failed_product(
                    "the TypeScript driver reported success but its signature is not on the \
                     proposal"
                        .to_string(),
                )
            }
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "reading back the handed-off signature failed: {error}"
        )),
    }
}

fn normalize_commitments(commitments: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = commitments
        .into_iter()
        .map(|entry| entry.trim_start_matches("0x").to_ascii_lowercase())
        .collect();
    out.sort();
    out
}

fn current_signer_set(client: &MultisigClient) -> Option<Vec<String>> {
    client
        .account()
        .map(|account| normalize_commitments(account.cosigner_commitments_hex()))
}

/// Proposes admitting a signer that does not yet hold the account.
///
/// The incoming signer gets its own client and is kept out of the cosigner list
/// until the change executes: a key that could sign its own admission would make
/// the threshold meaningless.
pub async fn add_signer(runner: &Runner, run_tag: &str) -> ActionOutcome {
    let Some(context) = runner.live.as_ref() else {
        return ActionOutcome::failed_setup("the live context is not configured");
    };
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let Some(incoming_signers) = RunSigners::for_shape(1, 1, session.scheme) else {
        return ActionOutcome::failed_setup("cannot generate an incoming signer");
    };
    let incoming = match build_cosigners(
        context,
        &session.guardian_endpoint,
        &incoming_signers,
        &format!("{run_tag}-incoming"),
        session.clients[0].execution_mode(),
        &session.wallet_signatures,
    )
    .await
    {
        Ok(clients) => clients,
        Err(error) => return ActionOutcome::failed_setup(error.to_string()),
    };
    let commitment = incoming[0].user_commitment();
    let commitment_hex = normalize_commitments(vec![incoming[0].user_commitment_hex()])
        .pop()
        .unwrap_or_default();

    let Some(before) = current_signer_set(&session.clients[0]) else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    if before.contains(&commitment_hex) {
        return ActionOutcome::failed_setup("the incoming signer already holds the account");
    }

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::add_cosigner(commitment),
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            let mut expected = before;
            expected.push(commitment_hex);
            expected.sort();
            session.expected_signers = Some(expected);
            session.expected_threshold = Some(session.threshold);
            session.incoming = Some(incoming);
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("proposing the added signer failed: {error}"))
        }
    }
}

/// Proposes removing the cosigner that has taken no part in the scenario.
pub async fn remove_signer(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let last = session.clients.len() - 1;
    let departing = session.clients[last].user_commitment();
    let departing_hex = normalize_commitments(vec![session.clients[last].user_commitment_hex()])
        .pop()
        .unwrap_or_default();

    let Some(before) = current_signer_set(&session.clients[0]) else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    if !before.contains(&departing_hex) {
        return ActionOutcome::failed_setup(format!("{departing_hex} is not in the signer set"));
    }
    if (before.len() as u32) - 1 < session.threshold {
        return ActionOutcome::Skipped {
            reason: "removing a signer would drop the set below its own threshold".to_string(),
        };
    }

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::remove_cosigner(departing),
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            session.expected_signers =
                Some(before.into_iter().filter(|e| e != &departing_hex).collect());
            session.expected_threshold = Some(session.threshold);
            session.departed = Some(last);
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("proposing the removed signer failed: {error}"))
        }
    }
}

/// Proposes raising the threshold to require every current signer.
///
/// Expressed as an update to the whole signer set, because the on-chain
/// procedure takes the set and the threshold together. Both SDKs pass the
/// current set unchanged; changing membership here is refused.
pub async fn change_threshold(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let Some(account) = session.clients[0].account() else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    let commitments = account.cosigner_commitments();
    let target = commitments.len() as u32;
    if target == session.threshold {
        return ActionOutcome::Skipped {
            reason: "the threshold already requires every signer".to_string(),
        };
    }
    let before = normalize_commitments(account.cosigner_commitments_hex());

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::update_signers(target, commitments),
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            session.expected_signers = Some(before);
            session.expected_threshold = Some(target);
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("proposing the threshold change failed: {error}"))
        }
    }
}

/// Asserts the executed membership change landed, on chain and in GUARDIAN's
/// view. Both are checked because a change visible in only one of them is the
/// divergence this suite exists to catch.
pub async fn assert_signer_set(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let (Some(expected_signers), Some(expected_threshold)) =
        (session.expected_signers.clone(), session.expected_threshold)
    else {
        return ActionOutcome::failed_setup("no membership change was proposed in this scenario");
    };
    let account_id = session.account_id;

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!("syncing after the change failed: {error}"));
    }

    let Some(account) = session.clients[0].account() else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    let on_chain = normalize_commitments(account.cosigner_commitments_hex());
    if on_chain != expected_signers {
        return ActionOutcome::failed_product(format!(
            "the on-chain signer set is {} but {} was expected",
            on_chain.join(","),
            expected_signers.join(",")
        ));
    }
    match account.threshold() {
        Ok(threshold) if threshold == expected_threshold => {}
        Ok(threshold) => {
            return ActionOutcome::failed_product(format!(
                "the on-chain threshold is {threshold} but {expected_threshold} was expected"
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!("reading the threshold failed: {error}"));
        }
    }

    // GUARDIAN's own view, reached through a client that did not execute the
    // change, so a stale local cache cannot answer for it.
    // A client that still holds the account and did not execute the change.
    // The obvious candidate, the last cosigner, is the one a removal just took
    // away, and a removed key cannot authenticate by design.
    let reader_index = (1..session.clients.len())
        .find(|index| {
            current_signer_set(&session.clients[*index]).is_some()
                && normalize_commitments(vec![session.clients[*index].user_commitment_hex()])
                    .first()
                    .is_some_and(|commitment| expected_signers.contains(commitment))
        })
        .unwrap_or(0);
    let reader = match session.incoming.as_mut() {
        Some(clients) => &mut clients[0],
        None => &mut session.clients[reader_index],
    };
    // Polled, not read once. A proposal leaving the pending set does not mean
    // GUARDIAN has finished applying it: its authorization list can still be
    // the pre-change one, and a newly admitted signer is refused until it
    // catches up.
    let started = std::time::Instant::now();
    let mut wait = std::time::Duration::from_secs(1);
    let mut last = String::from("never answered");
    while started.elapsed() < SETTLE_DEADLINE {
        match reader.pull_account(account_id).await {
            Ok(_) => match current_signer_set(reader) {
                Some(served) if served == expected_signers => return ActionOutcome::Passed,
                Some(served) => last = format!("serves {}", served.join(",")),
                None => last = "served no account state".to_string(),
            },
            Err(error) => last = error.to_string(),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(std::time::Duration::from_secs(5));
    }

    ActionOutcome::failed_product(format!(
        "GUARDIAN {last} but {} was expected after {}s",
        expected_signers.join(","),
        SETTLE_DEADLINE.as_secs()
    ))
}

/// How long GUARDIAN may take to finish applying an executed change before the
/// suite treats the disagreement as real.
pub(super) const SETTLE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(180);

/// Proposes, waiting out the window where GUARDIAN refuses a new proposal
/// because earlier changes are still pending: the account's candidate queue
/// is full, or, with a queue depth of 1, any change is pending. Creating a
/// proposal is a GUARDIAN call, not a chain submission, so retrying it risks
/// nothing.
async fn propose_when_settled(
    client: &mut MultisigClient,
    transaction: miden_multisig_client::TransactionType,
) -> Result<miden_multisig_client::Proposal, String> {
    let started = std::time::Instant::now();
    let mut wait = std::time::Duration::from_secs(1);
    loop {
        match client.propose_transaction(transaction.clone()).await {
            Ok(proposal) => return Ok(proposal),
            Err(error) => {
                let message = error.to_string();
                if !message.contains("already a pending change")
                    || started.elapsed() >= SETTLE_DEADLINE
                {
                    return Err(message);
                }
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(std::time::Duration::from_secs(5));
            }
        }
    }
}

/// What the account sends back to the treasury, well under what it holds.
pub(super) const P2ID_AMOUNT: u64 = 1_000;

/// The procedure whose threshold override the suite exercises.
const OVERRIDE_PROCEDURE: miden_multisig_client::ProcedureName =
    miden_multisig_client::ProcedureName::SendAsset;

pub(super) fn held_balance(client: &MultisigClient, faucet: AccountId) -> Option<u64> {
    client
        .account()
        .map(|account| vault_amount(account.inner(), faucet))
}

/// Proposes sending assets out of the multisig, back to the treasury that
/// funded it. A real counterparty rather than the account itself, so the note
/// has to leave the vault to somewhere that can actually claim it.
pub async fn send_asset(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let (Some(faucet), Some(treasury)) = (session.faucet, session.treasury) else {
        return ActionOutcome::failed_setup(
            "the account was never funded, so it holds nothing to send",
        );
    };

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing before the transfer failed: {error}"
        ));
    }
    let Some(before) = held_balance(&session.clients[0], faucet) else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    if before <= P2ID_AMOUNT {
        return ActionOutcome::failed_setup(format!(
            "the account holds {before}, which is not enough to send {P2ID_AMOUNT} and pay the fee"
        ));
    }

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::transfer_with_note_type(
            treasury,
            faucet,
            P2ID_AMOUNT,
            miden_protocol::note::NoteType::Public,
        ),
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            session.balance_before_send = Some(before);
            session.sent_amount = P2ID_AMOUNT;
            ActionOutcome::Passed
        }
        Err(error) => {
            ActionOutcome::failed_product(format!("proposing the transfer failed: {error}"))
        }
    }
}

/// Asserts the sent assets left the vault.
///
/// Bounded rather than exact: the transaction pays its fee out of the same
/// asset, so the account gives up at least what it sent.
pub async fn assert_asset_sent(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let (Some(faucet), Some(before)) = (session.faucet, session.balance_before_send) else {
        return ActionOutcome::failed_setup("no transfer was proposed in this scenario");
    };
    let sent = session.sent_amount;

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing after the transfer failed: {error}"
        ));
    }
    let Some(after) = held_balance(&session.clients[0], faucet) else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };

    let floor = before.saturating_sub(sent);
    if after > floor {
        return ActionOutcome::failed_product(format!(
            "the account holds {after} after sending {sent}, but no more than {floor} was expected"
        ));
    }
    ActionOutcome::Passed
}

/// Proposes a private P2ID from the account to itself, and has the cosigner
/// that exports the note list and keep its own copy of the proposal.
///
/// The account is its own recipient so both SDK legs can consume the note
/// without a second wallet. A private note publishes only its commitment, so
/// the account learns it only from the note file a cosigner exports.
pub async fn send_private_p2id(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(faucet) = session.faucet else {
        return ActionOutcome::failed_setup(
            "the account was never funded, so it holds nothing to send",
        );
    };
    let account_id = session.account_id;

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing before the transfer failed: {error}"
        ));
    }
    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::transfer_with_note_type(
            account_id,
            faucet,
            P2ID_AMOUNT,
            miden_protocol::note::NoteType::Private,
        ),
    )
    .await
    {
        Ok(proposal) => session.proposal_id = Some(proposal.id),
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "proposing the private transfer failed: {error}"
            ));
        }
    }
    let Some(proposal_id) = session.proposal_id.clone() else {
        return ActionOutcome::failed_setup("the private transfer has no proposal id");
    };
    if session.clients.len() < 2 {
        return ActionOutcome::failed_setup(
            "delivery needs a cosigner other than the proposer to export the note",
        );
    }
    match session.clients[1].list_proposals().await {
        Ok(listed) => match listed.into_iter().find(|listed| listed.id == proposal_id) {
            Some(own_copy) => {
                session.private_send = Some(own_copy);
                ActionOutcome::Passed
            }
            None => ActionOutcome::failed_product(format!(
                "the exporting cosigner does not see the pending proposal {proposal_id}"
            )),
        },
        Err(error) => ActionOutcome::failed_product(format!(
            "the exporting cosigner could not list proposals: {error}"
        )),
    }
}

/// Delivers the executed private P2ID note the way a recipient receives it.
///
/// The cosigner that requested the execution recorded its transaction, private
/// note included, so the delivery is checked on a cosigner that neither proposed
/// nor requested it. That cosigner cannot learn the note by syncing, so it is
/// first shown not to be consumable there. Another cosigner then exports it
/// from its own copy of the proposal, listed before GUARDIAN executed it, and
/// the receiving cosigner imports the file and waits for that note to become
/// consumable. `note-consume` then spends it through the requester.
pub async fn deliver_private_note(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(proposal) = session.private_send.clone() else {
        return ActionOutcome::failed_setup("no private transfer was proposed in this scenario");
    };
    let note_id = match session.clients[0].p2id_note_id(&proposal) {
        Ok(id) => id,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "rebuilding the private note id failed: {error}"
            ));
        }
    };

    let consumable = |notes: &[miden_multisig_client::ConsumableNote]| {
        notes.iter().any(|note| note.id == note_id)
    };
    let Some(receiver) = session
        .clients
        .len()
        .checked_sub(1)
        .filter(|last| *last >= 2)
    else {
        return ActionOutcome::failed_setup(
            "delivery needs a cosigner other than the requester and the exporter to receive the note",
        );
    };
    let account_id = session.account_id;
    if let Err(error) = session.clients[receiver].pull_account(account_id).await {
        return ActionOutcome::failed_product(format!(
            "the receiving cosigner could not load the account: {error}"
        ));
    }
    if let Err(error) = session.clients[receiver].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing after the execution failed: {error}"
        ));
    }
    match session.clients[receiver].list_consumable_notes().await {
        Ok(notes) if consumable(&notes) => {
            return ActionOutcome::failed_product(format!(
                "private note {} was consumable before its file was imported, so the import \
                 proves nothing",
                note_id.to_hex()
            ));
        }
        Ok(_) => {}
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "listing consumable notes failed: {error}"
            ));
        }
    }

    let bytes = match session.clients[1]
        .export_p2id_note_to_bytes(&proposal)
        .await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "a cosigner could not export the private note from the proposal: {error}"
            ));
        }
    };
    match session.clients[receiver]
        .import_note_from_bytes(&bytes)
        .await
    {
        Ok(imported)
            if imported.trim_start_matches("0x") == note_id.to_hex().trim_start_matches("0x") => {}
        Ok(imported) => {
            return ActionOutcome::failed_product(format!(
                "the exported file imported note {imported}, not {}",
                note_id.to_hex()
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "importing the exported note file failed: {error}"
            ));
        }
    }

    let started = std::time::Instant::now();
    let mut wait = std::time::Duration::from_secs(1);
    let mut last_error = None;
    while started.elapsed() < NOTE_ARRIVAL_DEADLINE {
        if let Err(error) = session.clients[receiver].sync().await {
            last_error = Some(error.to_string());
        } else {
            match session.clients[receiver].list_consumable_notes().await {
                Ok(notes) if consumable(&notes) => return ActionOutcome::Passed,
                Ok(_) => {}
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(std::time::Duration::from_secs(5));
    }
    ActionOutcome::EnvironmentBlocked {
        reason: format!(
            "the imported private note {} did not become consumable within {}s{}",
            note_id.to_hex(),
            NOTE_ARRIVAL_DEADLINE.as_secs(),
            last_error
                .map(|error| format!("; last error: {error}"))
                .unwrap_or_default()
        ),
    }
}

/// Proposes lowering the send override to one signature while the account
/// threshold stays above it. A P2ID transfer also calls `create_note`, which
/// keeps the account threshold, so the chain still needs that many signatures
/// for a transfer: an SDK that asks for the send override alone gets an
/// acknowledgement for a transfer the chain refuses (issue #524).
pub async fn lower_procedure_threshold(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    if session.threshold < 2 {
        return ActionOutcome::Skipped {
            reason: "a 1-of-n account has no override below its threshold".to_string(),
        };
    }

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::UpdateProcedureThreshold {
            procedure: OVERRIDE_PROCEDURE,
            new_threshold: 1,
        },
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            session.expected_procedure = Some(OVERRIDE_PROCEDURE);
            session.expected_procedure_threshold = Some(1);
            ActionOutcome::Passed
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "proposing the lower procedure threshold override failed: {error}"
        )),
    }
}

/// Proposes requiring every signer for one procedure, leaving the account's own
/// threshold alone. The override is what makes per-procedure policy testable:
/// the account stays 2-of-3 while that one procedure needs 3.
pub async fn set_procedure_threshold(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };

    let Some(account) = session.clients[0].account() else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    let target = account.cosigner_commitments().len() as u32;
    if target == session.threshold {
        return ActionOutcome::Skipped {
            reason: "an override equal to the account threshold proves nothing".to_string(),
        };
    }

    match propose_when_settled(
        &mut session.clients[0],
        miden_multisig_client::TransactionType::UpdateProcedureThreshold {
            procedure: OVERRIDE_PROCEDURE,
            new_threshold: target,
        },
    )
    .await
    {
        Ok(proposal) => {
            session.proposal_id = Some(proposal.id.clone());
            session.expected_procedure = Some(OVERRIDE_PROCEDURE);
            session.expected_procedure_threshold = Some(target);
            ActionOutcome::Passed
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "proposing the procedure threshold override failed: {error}"
        )),
    }
}

/// Asserts the override landed and the account's own threshold did not move.
pub async fn assert_procedure_threshold(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let (Some(procedure), Some(expected)) = (
        session.expected_procedure,
        session.expected_procedure_threshold,
    ) else {
        return ActionOutcome::failed_setup("no override was proposed in this scenario");
    };
    // The account threshold this assertion expects, not the one the account
    // started with: a scenario may change it after setting the override, and
    // that the override outlives such a change is the point of doing both.
    let account_threshold = session.expected_threshold.unwrap_or(session.threshold);

    if let Err(error) = session.clients[0].sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing after the override failed: {error}"
        ));
    }
    let Some(account) = session.clients[0].account() else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };

    match account.procedure_threshold(procedure) {
        Ok(Some(actual)) if actual == expected => {}
        Ok(actual) => {
            return ActionOutcome::failed_product(format!(
                "the override for {procedure:?} is {} but {expected} was expected",
                actual
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "absent".to_string())
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!("reading the override failed: {error}"));
        }
    }

    match account.threshold() {
        Ok(threshold) if threshold == account_threshold => ActionOutcome::Passed,
        Ok(threshold) => ActionOutcome::failed_product(format!(
            "the account threshold moved to {threshold}; an override must not change it"
        )),
        Err(error) => {
            ActionOutcome::failed_product(format!("reading the account threshold failed: {error}"))
        }
    }
}

/// Asserts the removed signer is actually evicted, not merely delisted.
///
/// Serving a stale signer set and still honouring the removed key are different
/// failures: the first misleads a reader, the second means the removal did not
/// take effect and a compromised cosigner cannot be evicted. This separates them
/// by having the removed key attempt an authenticated call of its own.
pub async fn assert_removed_signer_refused(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(departed) = session.departed else {
        return ActionOutcome::failed_setup("no signer was removed in this scenario");
    };
    let account_id = session.account_id;
    let commitment = session.clients[departed].user_commitment_hex();

    match session.clients[departed].pull_account(account_id).await {
        Ok(_) => ActionOutcome::failed_product(format!(
            "GUARDIAN still serves {account_id} to the removed signer {commitment}"
        )),
        Err(error) => {
            let message = error.to_string().to_lowercase();
            // Refused is the point. Anything other than an authorization
            // refusal is not evidence of eviction, so it is reported rather
            // than counted.
            if message.contains("not an authorized signer")
                || message.contains("unauthenticated")
                || message.contains("authenticate")
                || message.contains("unauthorized")
            {
                ActionOutcome::Passed
            } else {
                ActionOutcome::failed_product(format!(
                    "the removed signer was refused, but not as unauthorized: {error}"
                ))
            }
        }
    }
}

/// How many transfers the chained scenario sends back to back. Three makes a
/// chain two hops deep behind its head, so the worker has to promote through a
/// successor's post-state when blocks batch them.
const CHAINED_TRANSFERS: usize = 3;

fn commitment_hex(word: Word) -> String {
    format!("0x{}", hex::encode(word.as_bytes()))
}

/// Sends [`CHAINED_TRANSFERS`] transfers from one device back to back, never
/// waiting for one to canonicalize before proposing the next, and asserts all
/// of them landed and were promoted in nonce order, with GUARDIAN's state
/// agreeing with the chain at the end.
///
/// This is the premise of queueing chained candidates (issue #17), and the part
/// no mock establishes: each transaction builds on the state the one before it
/// produced while that one is still a queued candidate on GUARDIAN, and perhaps
/// still in the node's mempool. At the default depth of one, GUARDIAN refuses
/// the second proposal outright.
///
/// Whether a transfer's delta was admitted behind a still-queued predecessor is
/// timing: a chain that confirms each transaction before the next is executed
/// leaves nothing queued. So it is observed rather than forced, on GUARDIAN's
/// own clock: the time a delta was admitted, read right after its execution,
/// against the time its predecessor became canonical (the stack runs a single
/// queue server, so both are stamped by one clock). A proposal accepted
/// behind a queued predecessor is not enough, because the predecessor can
/// settle before that proposal's delta is pushed. A run that never saw a delta
/// admitted behind a queued predecessor is environment-blocked rather than
/// passed, because it would not have exercised the queue at all.
pub async fn send_chained_transfers(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let (Some(faucet), Some(treasury)) = (session.faucet, session.treasury) else {
        return ActionOutcome::failed_setup(
            "the account was never funded, so it holds nothing to send",
        );
    };
    let account_id = session.account_id;
    let mut reader = match delta_reader(session).await {
        Ok(reader) => reader,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "connecting to GUARDIAN to read the transfers' deltas failed: {error}"
            ));
        }
    };
    let client = &mut session.clients[0];

    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing before the transfers failed: {error}"
        ));
    }
    let Some(before) = held_balance(client, faucet) else {
        return ActionOutcome::failed_setup("the client holds no account to read");
    };
    let sending = P2ID_AMOUNT * CHAINED_TRANSFERS as u64;
    if before <= sending {
        return ActionOutcome::failed_setup(format!(
            "the account holds {before}, which is not enough to send {sending} and pay the fees"
        ));
    }

    // (proposal id, nonce, the post-state its execution produced, when
    // GUARDIAN admitted its delta)
    let mut executed: Vec<(String, u64, String, Option<GuardianTime>)> =
        Vec::with_capacity(CHAINED_TRANSFERS);
    for index in 1..=CHAINED_TRANSFERS {
        // Not `propose_when_settled`: waiting for the predecessor is exactly
        // what this scenario must not do, so a refusal here is the failure.
        let proposal = match client
            .propose_transaction(
                miden_multisig_client::TransactionType::transfer_with_note_type(
                    treasury,
                    faucet,
                    P2ID_AMOUNT,
                    miden_protocol::note::NoteType::Public,
                ),
            )
            .await
        {
            Ok(proposal) => proposal,
            Err(error) => {
                return ActionOutcome::failed_product(format!(
                    "proposing transfer {index} of {CHAINED_TRANSFERS} while {} earlier one(s) \
                     were still settling was refused: {error}",
                    executed.len()
                ));
            }
        };
        if let Some((_, previous, _, _)) = executed.last()
            && proposal.nonce != previous + 1
        {
            return ActionOutcome::failed_product(format!(
                "transfer {index} was proposed at nonce {}, not {} after its predecessor: the \
                 client did not build on the state its last transfer produced",
                proposal.nonce,
                previous + 1
            ));
        }
        if let Err(error) = client.execute_proposal(&proposal.id).await {
            return ActionOutcome::failed_product(format!(
                "executing transfer {index} of {CHAINED_TRANSFERS} (nonce {}) failed: {error}",
                proposal.nonce
            ));
        }
        let Some(post_state) = client.account().map(|account| account.commitment()) else {
            return ActionOutcome::failed_setup("the client holds no account to read");
        };
        // Read before the worker can promote the delta, which replaces its
        // admission time with the time it became canonical.
        let admitted_at =
            match candidate_admitted_at(&mut reader, &account_id, proposal.nonce).await {
                Ok(admitted_at) => admitted_at,
                Err(error) => {
                    return ActionOutcome::failed_product(format!(
                        "reading transfer {index}'s delta (nonce {}) right after its execution \
                         failed: {error}",
                        proposal.nonce
                    ));
                }
            };
        executed.push((
            proposal.id,
            proposal.nonce,
            commitment_hex(post_state),
            admitted_at,
        ));
    }

    // The head of the chain is confirmed the way every other scenario
    // confirms an execution: the chain holds its post-state, and GUARDIAN's
    // canonical history carries it at its nonce.
    let Some((last_id, last_nonce, _, _)) = executed.last().cloned() else {
        return ActionOutcome::failed_setup("no transfer was executed");
    };
    match wait_for_execution(client, &last_id, Binding::Nonce(last_nonce)).await {
        Completion::Confirmed => {}
        Completion::Discarded(reason) => {
            return ActionOutcome::failed_product(format!(
                "the last transfer (nonce {last_nonce}) left the pending set without becoming \
                 canonical: {reason}"
            ));
        }
        Completion::Pending(reason) => {
            return ActionOutcome::EnvironmentBlocked {
                reason: format!("the last transfer (nonce {last_nonce}) was {reason}"),
            };
        }
    }

    // Every transfer before it is canonical too, at its own nonce, carrying the
    // post-state its execution produced, and promoted no later than the one
    // after it: GUARDIAN walked the chain in nonce order. A transfer whose
    // delta was admitted before its predecessor became canonical was queued
    // behind it.
    let history = match client.delta_history(Some(20), None).await {
        Ok(page) => page.entries,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "reading the delta history failed: {error}"
            ));
        }
    };
    let mut promoted_at: Option<String> = None;
    let mut admitted_behind_a_candidate = 0usize;
    for (index, (_, nonce, post_state, admitted_at)) in executed.iter().enumerate() {
        let Some(entry) = history.iter().find(|entry| entry.nonce == *nonce) else {
            return ActionOutcome::failed_product(format!(
                "transfer {} (nonce {nonce}) is not canonical although the chain moved past it",
                index + 1
            ));
        };
        if entry
            .new_commitment
            .as_deref()
            .is_none_or(|recorded| normalize_hex(recorded) != normalize_hex(post_state))
        {
            return ActionOutcome::failed_product(format!(
                "transfer {} (nonce {nonce}) is canonical with commitment {:?}, but its execution \
                 produced {post_state}",
                index + 1,
                entry.new_commitment
            ));
        }
        if let Some(previous) = &promoted_at
            && entry.timestamp < *previous
        {
            return ActionOutcome::failed_product(format!(
                "transfer {} (nonce {nonce}) was promoted at {}, before its predecessor at \
                 {previous}",
                index + 1,
                entry.timestamp
            ));
        }
        if let (Some(admitted), Some(previous)) =
            (admitted_at, promoted_at.as_deref().and_then(guardian_time))
            && *admitted < previous
        {
            admitted_behind_a_candidate += 1;
        }
        promoted_at = Some(entry.timestamp.clone());
    }

    if let Err(error) = client.verify_state_commitment().await {
        return ActionOutcome::failed_product(format!(
            "the account does not agree with chain after the transfers settled: {error}"
        ));
    }

    if admitted_behind_a_candidate == 0 {
        return ActionOutcome::EnvironmentBlocked {
            reason: format!(
                "each of the {CHAINED_TRANSFERS} transfers' predecessors became canonical before \
                 its delta was admitted (or the admission was never observed), so no delta was \
                 queued behind a candidate and the queue was never exercised"
            ),
        };
    }
    ActionOutcome::Passed
}

/// A GUARDIAN timestamp: RFC 3339, from the server's clock.
type GuardianTime = chrono::DateTime<chrono::FixedOffset>;

fn guardian_time(timestamp: &str) -> Option<GuardianTime> {
    chrono::DateTime::parse_from_rfc3339(timestamp).ok()
}

/// Reads deltas straight from the account's GUARDIAN, signing as its first
/// cosigner. The SDK reports where a delta is in the abandon lifecycle, not
/// when GUARDIAN admitted it, and that time is what tells a delta queued
/// behind a candidate from one admitted on an empty queue.
async fn delta_reader(session: &LiveSession) -> anyhow::Result<guardian_client::GuardianClient> {
    let signer: std::sync::Arc<dyn guardian_client::Signer> = match session.signers.signers.first()
    {
        Some(RunSigner::Falcon(key)) => {
            std::sync::Arc::new(guardian_client::FalconKeyStore::new(key.clone()))
        }
        Some(RunSigner::Ecdsa(key)) => {
            std::sync::Arc::new(guardian_client::EcdsaKeyStore::new(key.clone()))
        }
        None => return Err(anyhow!("the account has no cosigner to read GUARDIAN as")),
    };
    Ok(
        guardian_client::GuardianClient::connect(session.guardian_endpoint.clone())
            .await?
            .with_signer(signer),
    )
}

/// When GUARDIAN admitted the delta at `nonce`: `None` once it is no longer a
/// candidate, because the worker promoted it first, which is no evidence
/// either way. The delta was just admitted, so a read that fails, or finds no
/// delta there, is an error rather than missing evidence.
async fn candidate_admitted_at(
    reader: &mut guardian_client::GuardianClient,
    account_id: &AccountId,
    nonce: u64,
) -> anyhow::Result<Option<GuardianTime>> {
    use guardian_client::delta_status::Status;
    let response = reader.get_delta(account_id, nonce).await?;
    let status = response
        .delta
        .and_then(|delta| delta.status)
        .and_then(|status| status.status)
        .ok_or_else(|| anyhow!("GUARDIAN returned no delta status at nonce {nonce}"))?;
    match status {
        Status::CandidateAt(timestamp) => guardian_time(&timestamp)
            .map(Some)
            .ok_or_else(|| anyhow!("GUARDIAN reported an unreadable admission time {timestamp}")),
        _ => Ok(None),
    }
}

/// While a stranded head holds the queue, a proposal built on the canonical
/// state is refused at once.
///
/// The head is the producer's prepared but never submitted transaction (the
/// `custom-proposal-prepare` step): acknowledged, so queued, and never going to
/// land. The account's local state never included it, so the next proposal is
/// built on the canonical state and carries the head's nonce. Its delta could
/// never be admitted, and on a queue with room it would otherwise have been
/// stored for cosigners to sign, pinned behind the head.
pub async fn assert_stranded_head_blocks_proposal(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(head) = session.custom_nonce else {
        return ActionOutcome::failed_setup("no custom proposal was prepared in this scenario");
    };
    let (Some(faucet), Some(treasury)) = (session.faucet, session.treasury) else {
        return ActionOutcome::failed_setup(
            "the account was never funded, so it holds nothing to send",
        );
    };
    let account_id = match session.clients[0].account() {
        Some(account) => account.id(),
        None => return ActionOutcome::failed_setup("the scenario's client holds no account"),
    };
    let queued = match delta_reader(session).await {
        Ok(mut reader) => candidate_admitted_at(&mut reader, &account_id, head).await,
        Err(error) => Err(error),
    };
    match queued {
        Ok(Some(_)) => {}
        Ok(None) => {
            return ActionOutcome::failed_setup(format!(
                "the prepared head at nonce {head} is not a queued candidate"
            ));
        }
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "reading the head at nonce {head} failed: {error}"
            ));
        }
    }
    let client = &mut session.clients[0];

    match client
        .propose_transaction(
            miden_multisig_client::TransactionType::transfer_with_note_type(
                treasury,
                faucet,
                P2ID_AMOUNT,
                miden_protocol::note::NoteType::Public,
            ),
        )
        .await
    {
        Ok(proposal) => ActionOutcome::failed_product(format!(
            "a proposal at nonce {} was accepted while the stranded head holds nonce {head}; its \
             delta could never be admitted",
            proposal.nonce
        )),
        Err(error) if error.to_string().contains("already a pending change") => {
            ActionOutcome::Passed
        }
        Err(error) => ActionOutcome::failed_product(format!(
            "the proposal behind the stranded head was refused, but not as a pending conflict: \
             {error}"
        )),
    }
}

/// Abandons the stranded head and shows the account recovers: once the abandon
/// resolves, a fresh transfer built on the resynced state is accepted at the
/// head's nonce, lands, and is promoted.
///
/// The abandon releases the account through its designed at-base path, since
/// nothing ever submitted the head. What this adds over the abandon scenario is
/// the other half: the queue is usable again, and the slot the head held is
/// taken by the fresh transaction rather than left blocked.
pub async fn abandon_stranded_head_and_recover(runner: &Runner) -> ActionOutcome {
    let mut guard = runner.session.lock().await;
    let Some(session) = guard.as_mut() else {
        return ActionOutcome::failed_setup("no account has been created in this scenario");
    };
    let Some(head) = session.custom_nonce else {
        return ActionOutcome::failed_setup("no custom proposal was prepared in this scenario");
    };
    let (Some(faucet), Some(treasury)) = (session.faucet, session.treasury) else {
        return ActionOutcome::failed_setup(
            "the account was never funded, so it holds nothing to send",
        );
    };
    let Some(proposal_id) = session.custom_proposal_id.clone() else {
        return ActionOutcome::failed_setup("no custom proposal was prepared in this scenario");
    };
    let client = &mut session.clients[0];

    let abandoned = match client.abandon_candidate(head, &proposal_id).await {
        Ok(request) => request,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "abandoning the stranded head at nonce {head} failed: {error}"
            ));
        }
    };
    let deadline = std::time::Instant::now() + ABANDON_DEADLINE;
    loop {
        let state = match client.abandon_status(head, &abandoned.commitment).await {
            Ok(AbandonStatus::Abandoned) => break,
            Ok(AbandonStatus::Landed) => {
                return ActionOutcome::failed_product(
                    "the stranded head canonicalized although nothing ever submitted it"
                        .to_string(),
                );
            }
            Ok(other) => format!("{other:?}"),
            Err(error) => error.to_string(),
        };
        if std::time::Instant::now() >= deadline {
            return ActionOutcome::failed_product(format!(
                "the abandoned head at nonce {head} was still {state} after {}s",
                ABANDON_DEADLINE.as_secs()
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }

    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!(
            "resyncing after the abandon failed: {error}"
        ));
    }
    let proposal = match client
        .propose_transaction(
            miden_multisig_client::TransactionType::transfer_with_note_type(
                treasury,
                faucet,
                P2ID_AMOUNT,
                miden_protocol::note::NoteType::Public,
            ),
        )
        .await
    {
        Ok(proposal) => proposal,
        Err(error) => {
            return ActionOutcome::failed_product(format!(
                "the account did not accept a fresh proposal after the abandon resolved: {error}"
            ));
        }
    };
    if proposal.nonce != head {
        return ActionOutcome::failed_product(format!(
            "the fresh transfer was proposed at nonce {}, not at the abandoned head's nonce {head}",
            proposal.nonce
        ));
    }
    if let Err(error) = client.execute_proposal(&proposal.id).await {
        return ActionOutcome::failed_product(format!(
            "executing the fresh transfer at nonce {head} failed: {error}"
        ));
    }
    if let Err(error) = client.sync().await {
        return ActionOutcome::failed_product(format!(
            "syncing after the fresh transfer failed: {error}"
        ));
    }
    match wait_for_execution(client, &proposal.id, Binding::Nonce(head)).await {
        Completion::Confirmed => ActionOutcome::Passed,
        Completion::Discarded(reason) => ActionOutcome::failed_product(format!(
            "the fresh transfer left the pending set without becoming canonical: {reason}"
        )),
        Completion::Pending(reason) => ActionOutcome::EnvironmentBlocked {
            reason: format!("the fresh transfer was {reason}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use miden_multisig_client::MultisigError;
    use miden_protocol::Word;
    use miden_protocol::transaction::TransactionId;

    use super::refusal_code;

    #[test]
    fn a_refusal_that_left_the_request_in_doubt_keeps_its_code() {
        let refused = MultisigError::GuardianExecutionRefused {
            code: "GUARDIAN_EXECUTION_BUSY".to_string(),
            message: String::new(),
            retryable: true,
            retry_after: None,
            blocking_proposal_id: None,
        };
        let in_doubt = MultisigError::GuardianExecutionInDoubt {
            proposal_id: "0x01".to_string(),
            pending_transaction_id: TransactionId::from_raw(Word::default()),
            cause: Box::new(refused),
        };

        assert_eq!(
            refusal_code(&in_doubt).as_deref(),
            Some("GUARDIAN_EXECUTION_BUSY")
        );
    }
}
