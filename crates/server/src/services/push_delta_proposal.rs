use crate::builder::state::AppState;
use crate::delta_object::{CosignerSignature, DeltaObject, DeltaStatus};
use crate::error::{GuardianError, Result};
use crate::metadata::auth::{Credentials, RequestAuthFormat};
use crate::modules::HookName;
use crate::modules::request::{self, ProposalContext, TransactionInput};
use crate::services::account_status::ensure_account_active_metadata;
use crate::services::candidate_chain::{self, CandidateChain};
use crate::services::execution_codec::TransactionRequestEnvelope;
use crate::services::proposal_signature::{
    ensure_cosigner_approval, proposal_tx_summary, verify_proposal_signature,
};
use crate::services::{
    normalize_payload, resolve_account_allowing_session, resolve_account_for_read,
};
use crate::storage::{ChainPosition, ProposalAdmission, ProposalWrite};
use guardian_shared::DeltaSignature;
use guardian_shared::session_request::SessionOperation;
use serde::Deserialize;
use std::sync::Arc;

const DEFAULT_MAX_PENDING_PROPOSALS_PER_ACCOUNT: usize = 20;
const COMMITMENT_HEX_CHARS: usize = 64;
const MAX_PENDING_PROPOSALS_ENV_VAR: &str = "GUARDIAN_MAX_PENDING_PROPOSALS_PER_ACCOUNT";

fn max_pending_proposals_per_account() -> usize {
    std::env::var(MAX_PENDING_PROPOSALS_ENV_VAR)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAX_PENDING_PROPOSALS_PER_ACCOUNT)
}

/// The decoded size of the proposal's stored transaction request, zero when it carries none. A
/// request that is malformed or over the per-request cap refuses creation.
fn stored_request_bytes(state: &AppState, delta_payload: &serde_json::Value) -> Result<u64> {
    let Some(value) = delta_payload.get("transaction_request") else {
        return Ok(0);
    };
    let envelope = TransactionRequestEnvelope::deserialize(value)
        .map_err(|e| GuardianError::InvalidDelta(format!("Invalid transaction_request: {e}")))?;
    let bytes = envelope
        .stored_len()
        .map_err(|e| GuardianError::InvalidDelta(format!("Invalid transaction_request: {e}")))?
        as u64;
    let limit = u64::from(state.execution.config.max_proposal_request_bytes);
    if bytes > limit {
        return Err(GuardianError::ProposalRequestTooLarge { bytes, limit });
    }
    Ok(bytes)
}

/// The commitment of the state the proposer built the summary on (issue
/// #517): the payload's `base_commitment`, read like `tx_summary` and stored
/// with the rest of the payload. It travels in the payload rather than as a
/// request field because a server before 0.19.0 rebuilds the signed request
/// from the fields it knows, so a new request field would fail
/// authentication there; a payload key is stored and signed unchanged.
/// `None` when the payload names no base: an SDK before 0.19.0, or a summary
/// its caller built.
fn proposal_base_commitment(delta_payload: &serde_json::Value) -> Result<Option<String>> {
    let Some(value) = delta_payload.get("base_commitment") else {
        return Ok(None);
    };
    let invalid = || {
        GuardianError::InvalidDelta(
            "base_commitment must be a 0x-prefixed 32-byte hex commitment".to_string(),
        )
    };
    let hex = value
        .as_str()
        .and_then(|commitment| commitment.strip_prefix("0x"))
        .ok_or_else(invalid)?;
    if hex.len() != COMMITMENT_HEX_CHARS || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(Some(format!("0x{}", hex.to_ascii_lowercase())))
}

#[derive(Debug, Clone)]
pub struct PushDeltaProposalParams {
    pub account_id: String,
    pub nonce: u64,
    pub delta_payload: serde_json::Value,
    pub credentials: Credentials,
}

#[derive(Debug, Clone)]
pub struct PushDeltaProposalResult {
    pub delta: DeltaObject,
    pub commitment: String,
}

/// The answer of a dry-run check that passed. A denial or an unavailable module is the same
/// error proposal creation returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckProposalResult {
    /// False when an instance that opts out of dry runs was skipped.
    pub complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Create,
    DryRun,
}

enum Outcome {
    Created(Box<PushDeltaProposalResult>),
    Checked(CheckProposalResult),
}

pub async fn push_delta_proposal(
    state: &AppState,
    params: PushDeltaProposalParams,
) -> Result<PushDeltaProposalResult> {
    match propose(state, params, Mode::Create).await? {
        Outcome::Created(result) => Ok(*result),
        Outcome::Checked(_) => Err(GuardianError::StorageError(
            "proposal creation ended as a check".into(),
        )),
    }
}

/// Runs proposal creation up to the `before_proposal_created` modules without storing
/// anything (RFC 0002 section 2.7). Advisory: approval still decides.
pub async fn check_proposal(
    state: &AppState,
    params: PushDeltaProposalParams,
) -> Result<CheckProposalResult> {
    match propose(state, params, Mode::DryRun).await? {
        Outcome::Checked(result) => Ok(result),
        Outcome::Created(_) => Err(GuardianError::StorageError(
            "a proposal check stored a proposal".into(),
        )),
    }
}

#[tracing::instrument(
    name = "push_delta_proposal",
    level = "info",
    skip(state, params),
    fields(
        account_id = %params.account_id,
        nonce = params.nonce,
        ?mode,
        proposer_id = tracing::field::Empty,
        commitment = tracing::field::Empty,
        signer_count = tracing::field::Empty
    )
)]
async fn propose(state: &AppState, params: PushDeltaProposalParams, mode: Mode) -> Result<Outcome> {
    tracing::debug!("Pushing delta proposal");

    if crate::metadata::network::is_evm_account_id(&params.account_id)
        || params
            .delta_payload
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind == "evm")
    {
        return Err(GuardianError::UnsupportedForNetwork {
            network: "evm".to_string(),
            operation: "delta_proposal".to_string(),
        });
    }

    let PushDeltaProposalParams {
        account_id,
        nonce,
        delta_payload,
        credentials,
    } = params;

    let delta_payload = normalize_payload(delta_payload)?;
    for payload in [Some(&delta_payload), delta_payload.get("tx_summary")]
        .into_iter()
        .flatten()
    {
        crate::network::miden::paid_fee::ensure_unsettled(payload)
            .map_err(GuardianError::InvalidDelta)?;
    }
    let base_commitment = proposal_base_commitment(&delta_payload)?;

    let resolved = match mode {
        Mode::Create => {
            resolve_account_allowing_session(
                state,
                &account_id,
                &credentials,
                SessionOperation::PushDeltaProposal,
            )
            .await?
        }
        Mode::DryRun => {
            resolve_account_for_read(
                state,
                &account_id,
                &credentials,
                SessionOperation::CheckDeltaProposal,
            )
            .await?
        }
    };
    ensure_account_active_metadata(&resolved.metadata)?;
    let credentials_session = credentials.auth_format() == RequestAuthFormat::Session;
    let mut creation_slot = match mode {
        Mode::DryRun => {
            crate::modules::check_limit::admit(&account_id, &resolved.signer_commitment)?;
            None
        }
        Mode::Create if state.modules.is_some() => Some(
            crate::modules::check_limit::admit_creation(&account_id, &resolved.signer_commitment)?,
        ),
        Mode::Create => None,
    };
    let dry_run = match (mode, state.modules.as_deref()) {
        (Mode::DryRun, Some(modules)) => Some(modules.plan_dry_run(&account_id).await?),
        (Mode::DryRun, None) => Some((Vec::new(), true)),
        (Mode::Create, _) => None,
    };
    if resolved.metadata.network_config.is_evm() {
        return Err(GuardianError::UnsupportedForNetwork {
            network: "evm".to_string(),
            operation: "delta_proposal".to_string(),
        });
    }

    // Fetch current state to validate delta
    let mut current_state = resolved
        .storage
        .pull_state(&account_id)
        .await
        .map_err(|_| GuardianError::StateNotFound(account_id.clone()))?;

    // Queue admission (issue #17) and the nonce rule (issue #518): a
    // proposal is pinned to the tail of the account's candidate chain —
    // the state the eventual delta must build on — and its nonce is the
    // label that delta will carry, which the push refuses unless it is
    // the nonce the delta leaves the account at: the tail's account
    // nonce plus one (`CandidateChain::next_nonce`). A proposal whose
    // delta could never be admitted is refused up front rather than
    // after cosigners have signed it:
    // - while the queue is full (with depth 1 this is the historical
    //   "one in-flight candidate" refusal);
    // - when a queue exists and its nonce is at or below the tail's
    //   (409, wait for the queue to drain). Both SDKs label a proposal
    //   with the account's next nonce, so this is the cosigner that
    //   synced the canonical state (all `/state` serves) and proposes on
    //   it while another device's candidate is queued; its delta is
    //   refused while the queue holds the slot and collides with the
    //   promoted candidate once it drains, after which it resyncs.
    // - when the payload names the state the summary was built on
    //   (`base_commitment`, issue #517) and that state is not the tail:
    //   classified like a delta's `prev_commitment`, a base another queued
    //   candidate already claimed (the canonical state or a non-tail
    //   candidate's post-state) competes for that slot (409, build on the
    //   tail, `GET /state/tail`, or wait for the queue to drain), and a
    //   state this server does not know is a commitment mismatch against
    //   the canonical commitment the proposer can resync to (400). This
    //   catches what the label cannot: a sibling state at the tail's nonce;
    // - when its nonce is otherwise not the next nonce (400
    //   `invalid_delta`, at every depth): past it, the label was not
    //   derived from the tail (a timestamp, the TypeScript SDK's default
    //   through 0.18.0, or any client-chosen value); below it with
    //   nothing queued, the proposer's state is behind the canonical one.
    //   Without a `base_commitment` nothing here can tell which state a
    //   summary was built on, so the label is the one hint; recorded
    //   against the tail, such a proposal would be signed only for its push
    //   to be refused, holding a proposal slot meanwhile. Waiting for the
    //   queue fixes neither: the client relabels or resyncs. A client that
    //   builds on a non-empty tail (the device that pushed it, or one that
    //   read `GET /state/tail`) labels with the tail's nonce plus one.
    // - when the tail changes who may act on the account (a queued
    //   signer-set or guardian change): nothing chains behind it until it
    //   promotes (`ensure_tail_keeps_auth`, judged on the replayed tail);
    // - when the tail is a candidate a server before issue #518 queued
    //   under a label other than its nonce (a timestamp, at the head):
    //   its label is the one hint `next_nonce` has, and a proposal at that
    //   label plus one could never be pushed, so nothing is recorded behind
    //   it until it leaves the queue (409; judged on the replayed tail).
    //   A correctly labelled proposal is at or below such a label and is
    //   refused with 409 before the replay anyway.
    // These are judged on the reads below. A candidate admitted after them,
    // or one leaving the queue, moves the tail the proposal is pinned to, so
    // the storage admission checks the pin again under the account lock
    // (`storage::proposal_is_on_tail`, 409). The base named is not re-read
    // there: here it must be the tail the proposal is pinned to, so the pin
    // check covers it.
    //
    // No base: a proposal must see a promotion that emptied the queue
    // between the two reads, whatever base it names. A delta's base can skip
    // that re-read because the storage gate classifies it again under the
    // account lock, and so would refuse the delta. Without the re-read, a
    // proposal whose base names the state read before such a promotion would
    // be pinned to a state the account has already left and refused under
    // the lock, where the re-read records it on the promoted state.
    let chain = CandidateChain::load_for_admission(
        resolved.storage.as_ref(),
        &account_id,
        &mut current_state,
        None,
    )
    .await?;
    let max_pending_candidates = candidate_chain::max_pending_candidates(state);
    if chain.len() >= max_pending_candidates {
        tracing::info!(
            account_id = %account_id,
            nonce,
            queued = chain.len(),
            max_pending_candidates,
            "Candidate queue is full; refusing proposal as pending-delta conflict"
        );
        return Err(GuardianError::ConflictPendingDelta);
    }
    if let Some(base) = base_commitment.as_deref() {
        match chain.position(&current_state.commitment, base) {
            ChainPosition::Tail => {}
            ChainPosition::Competing => {
                tracing::info!(
                    account_id = %account_id,
                    nonce,
                    base_commitment = %base,
                    queued = chain.len(),
                    "Proposal builds on a state a queued candidate already claimed; refusing as \
                     pending-delta conflict"
                );
                return Err(GuardianError::ConflictPendingDelta);
            }
            ChainPosition::Unrelated => {
                tracing::info!(
                    account_id = %account_id,
                    nonce,
                    base_commitment = %base,
                    canonical_commitment = %current_state.commitment,
                    "Proposal builds on a state this server does not know; refusing as commitment \
                     mismatch"
                );
                return Err(GuardianError::CommitmentMismatch {
                    expected: current_state.commitment.clone(),
                    actual: base.to_string(),
                });
            }
        }
    }
    if let Some(tail_nonce) = chain.tail_nonce()
        && nonce <= tail_nonce
    {
        tracing::info!(
            account_id = %account_id,
            nonce,
            tail_nonce,
            "Proposal nonce does not extend the candidate queue; refusing as pending-delta conflict"
        );
        return Err(GuardianError::ConflictPendingDelta);
    }
    let next_nonce = chain
        .next_nonce(state, resolved.storage.as_ref(), &current_state)
        .await?;
    if let Some(next_nonce) = next_nonce
        && nonce != next_nonce
    {
        tracing::info!(
            account_id = %account_id,
            nonce,
            next_nonce,
            queued = chain.len(),
            "Proposal is not labelled with the nonce its delta leaves the account at; refusing it"
        );
        return Err(GuardianError::InvalidDelta(format!(
            "proposal nonce {nonce} is not the account's next nonce {next_nonce}"
        )));
    }

    let tail_commitment = chain.tail_commitment(&current_state.commitment).to_string();

    let pending_proposals = resolved
        .storage
        .pull_pending_proposals(&account_id)
        .await
        .map_err(|e| {
            tracing::error!(
                account_id = %account_id,
                error = %e,
                "Failed to load pending proposals in push_delta_proposal"
            );
            GuardianError::StorageError(format!("Failed to load pending proposals: {e}"))
        })?;

    // Only viable proposals consume capacity. A proposal built on a
    // superseded commitment can never become a candidate, so counting it
    // would let dead proposals accumulate until the account is permanently
    // locked out with PendingProposalsLimit (#337). Non-viable proposals
    // stay in storage and remain visible via pull_pending_proposals.
    // Viability is measured against the chain tail: that commitment is
    // what promotion drives the canonical state towards, and a proposal
    // pinned to it at any nonce but the next one is as dead as one on a
    // superseded commitment (see the refusals above): the push of its
    // delta is refused. That includes the timestamp-labelled proposals an
    // earlier release recorded there, which no longer execute. The limit
    // is checked before the tail replay, which costs one delta
    // application per queued candidate.
    let viable_pending = pending_proposals
        .iter()
        .filter(|record| {
            record.proposal.prev_commitment == tail_commitment
                && next_nonce.is_none_or(|next_nonce| record.proposal.nonce == next_nonce)
        })
        .count();

    // Pushing a pending proposal again stores nothing and answers with the stored one, so it
    // takes no capacity: it reaches storage, which reports it already stored.
    let proposal_id = delta_payload.get("tx_summary").map(|tx_summary| {
        state
            .network_client
            .delta_proposal_id(&account_id, nonce, tx_summary)
    });
    let already_pending = proposal_id.as_ref().is_some_and(|id| {
        id.as_ref().is_ok_and(|id| {
            pending_proposals
                .iter()
                .any(|record| &record.commitment == id)
        })
    });
    let max_pending_proposals = max_pending_proposals_per_account();
    if !already_pending && viable_pending >= max_pending_proposals {
        return Err(GuardianError::PendingProposalsLimit {
            limit: max_pending_proposals,
        });
    }

    let request_bytes = stored_request_bytes(state, &delta_payload)?;

    let tail = chain.reconstruct_tail(state, &current_state).await?;
    if !tail.is_labelled_with_its_nonce() {
        tracing::info!(
            account_id = %account_id,
            nonce,
            tail_nonce = ?tail.nonce,
            tail_account_nonce = ?tail.account_nonce,
            "The newest queued candidate is not labelled with the nonce it leaves the account \
             at (queued before issue #518); refusing as pending-delta conflict until it leaves \
             the queue"
        );
        return Err(GuardianError::ConflictPendingDelta);
    }
    candidate_chain::ensure_tail_keeps_auth(state, &current_state, &tail).await?;

    // Extract tx_summary and signatures from delta_payload
    let (tx_summary, proposal_id) = delta_payload
        .get("tx_summary")
        .zip(proposal_id)
        .ok_or_else(|| GuardianError::InvalidDelta("Missing 'tx_summary' field".to_string()))?;

    let signatures = delta_payload
        .get("signatures")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();

    let (plans, complete) = match (dry_run, state.modules.as_deref()) {
        (Some(planned), _) => planned,
        (None, Some(modules)) => (
            modules
                .plan(HookName::BeforeProposalCreated, &account_id)
                .await?
                .into_iter()
                .collect(),
            true,
        ),
        (None, None) => (Vec::new(), true),
    };
    // With modules to run, one decode verifies the delta against the tail and builds what they
    // receive, after the chain fee is loaded; without, the delta is only verified.
    if !plans.is_empty()
        && let Err(error) = state.network_client.load_fee_faucet().await
    {
        tracing::warn!(%error, "Fee faucet unknown; no output note is treated as the fee note");
    }
    let applied = {
        let client = state.network_client.clone();
        let prev_commitment = tail.commitment.clone();
        let prev_state_json = tail.state_json.clone();
        let tx_summary = Arc::new(tx_summary.clone());
        let evaluate = !plans.is_empty();
        crate::network::reconstructor()
            .run(move || {
                if evaluate {
                    client
                        .apply_delta_with_module_inputs(
                            Some(&prev_commitment),
                            &prev_state_json,
                            &tx_summary,
                        )
                        .map(Some)
                } else {
                    client
                        .verify_delta(&prev_commitment, &prev_state_json, &tx_summary)
                        .map(|()| None)
                }
            })
            .await?
    };
    let commitment = proposal_id.map_err(GuardianError::InvalidDelta)?;
    tracing::Span::current().record("commitment", tracing::field::display(&commitment));

    let proposer_id = resolved.signer_commitment.clone();
    tracing::Span::current().record("proposer_id", tracing::field::display(&proposer_id));

    // At creation only the proposer's own approval may be attached; every
    // other cosigner approves through the signing endpoint.
    let signature_timestamp = state.clock.now_rfc3339();
    let mut cosigner_sigs = Vec::new();
    for sig_value in signatures {
        let parsed: DeltaSignature = serde_json::from_value(sig_value).map_err(|e| {
            GuardianError::InvalidDelta(format!("Invalid signature entry in payload: {e}"))
        })?;

        if !cosigner_sigs.is_empty() || !parsed.signer_id.eq_ignore_ascii_case(&proposer_id) {
            return Err(GuardianError::InvalidProposalSignature(
                "Proposal creation accepts only the proposer's own signature".to_string(),
            ));
        }
        let tx_summary = proposal_tx_summary(&delta_payload)?;
        let approval_signer = verify_proposal_signature(&tx_summary, &parsed.signature)?;
        if !approval_signer.eq_ignore_ascii_case(&proposer_id) {
            return Err(GuardianError::InvalidProposalSignature(
                "Signature does not belong to the proposer".to_string(),
            ));
        }
        // Request auth already verified the proposer under its registered
        // scheme, so its own approval passes; checked as on the signing path
        // so the rule does not rest on request auth.
        ensure_cosigner_approval(&resolved.metadata.auth, &approval_signer, &parsed.signature)?;

        cosigner_sigs.push(CosignerSignature {
            signature: parsed.signature,
            timestamp: signature_timestamp.clone(),
            signer_id: proposer_id.clone(),
        });
    }
    tracing::Span::current().record("signer_count", cosigner_sigs.len());

    // The bytes the account's viable proposals hold, read before the modules run so a request
    // that cannot be stored is refused before they judge it; creation counts them again when it
    // inserts, which also catches a concurrent write, so a creation no module judges skips this.
    if !already_pending && (mode == Mode::DryRun || !plans.is_empty()) {
        let used = resolved
            .storage
            .viable_request_bytes(&account_id, &tail.commitment, next_nonce)
            .await
            .map_err(GuardianError::StorageError)?;
        let limit = u64::from(state.execution.config.max_account_request_bytes);
        if used.saturating_add(request_bytes) > limit {
            return Err(GuardianError::AccountRequestCapacityExceeded { limit, used });
        }
    }

    let mut evaluations = Vec::new();
    if let Some((_, inputs)) = applied {
        let proposal = ProposalContext {
            proposer: proposer_id.clone(),
            metadata: delta_payload
                .get("metadata")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        };
        for plan in plans {
            let network_id = plan.network_id();
            plan.run(|| {
                request::transaction_request(TransactionInput {
                    network_id,
                    account_id: &account_id,
                    submitter: &proposer_id,
                    submitter_session: credentials_session,
                    auth: &resolved.metadata.auth,
                    network_config: &resolved.metadata.network_config,
                    inputs: inputs.clone(),
                    proposal: Some(proposal.clone()),
                    accounting_time: state.clock.now(),
                })
            })
            .await
            .map(|evaluation| evaluations.push(evaluation))
            .inspect_err(|error| {
                if matches!(
                    error,
                    GuardianError::ModuleDenied { .. } | GuardianError::ModuleDeniedGeneric
                ) && let Some(slot) = creation_slot.take()
                {
                    slot.denied();
                }
            })?;
        }
    }
    if mode == Mode::DryRun {
        tracing::info!(
            account_id = %account_id,
            signer = %proposer_id,
            complete,
            "Proposal dry-run check passed"
        );
        return Ok(Outcome::Checked(CheckProposalResult { complete }));
    }
    // Create delta object with Pending status including any provided signatures
    let timestamp = state.clock.now_rfc3339();
    let delta_proposal = DeltaObject {
        account_id: account_id.clone(),
        nonce,
        prev_commitment: tail.commitment.clone(),
        new_commitment: None,
        delta_payload,
        ack_sig: String::new(),
        ack_pubkey: String::new(),
        ack_scheme: String::new(),
        status: DeltaStatus::Pending {
            timestamp,
            proposer_id,
            cosigner_sigs,
        },
        metadata: None,
    };

    let written = resolved
        .storage
        .admit_delta_proposal(ProposalAdmission {
            commitment: commitment.clone(),
            proposal: delta_proposal.clone(),
            request_bytes,
            max_viable_proposals: max_pending_proposals,
            viable_nonce: next_nonce,
            max_account_request_bytes: u64::from(state.execution.config.max_account_request_bytes),
        })
        .await
        .map_err(GuardianError::StorageError)?;
    let delta = match written {
        ProposalWrite::Stored => {
            metrics::counter!(
                crate::metrics::names::PROPOSALS_TOTAL,
                crate::metrics::names::LABEL_EVENT =>
                    crate::metrics::labels::ProposalEvent::Created.as_str()
            )
            .increment(1);
            tracing::info!("Delta proposal created");
            if let DeltaStatus::Pending { proposer_id, .. } = &delta_proposal.status {
                for evaluation in &evaluations {
                    evaluation.audit_failed_open(
                        state.auditor.as_ref(),
                        HookName::BeforeProposalCreated,
                        &account_id,
                        proposer_id,
                        [("proposal_id".to_string(), commitment.clone().into())]
                            .into_iter()
                            .collect(),
                    );
                }
            }
            delta_proposal
        }
        ProposalWrite::AlreadyStored => {
            already_stored(resolved.storage.as_ref(), &commitment, &delta_proposal).await?
        }
        ProposalWrite::PendingLimit { limit } => {
            return Err(GuardianError::PendingProposalsLimit { limit });
        }
        ProposalWrite::AccountRequestBytesLimit { limit, used } => {
            return Err(GuardianError::AccountRequestCapacityExceeded { limit, used });
        }
        ProposalWrite::TailMoved => {
            tracing::info!(
                account_id = %account_id,
                nonce,
                pinned_commitment = %delta_proposal.prev_commitment,
                "The queue tail moved after this request read it; refusing the proposal as \
                 pending-delta conflict"
            );
            return Err(GuardianError::ConflictPendingDelta);
        }
    };

    Ok(Outcome::Created(Box::new(PushDeltaProposalResult {
        delta,
        commitment,
    })))
}

/// A proposal is identified by its summary alone, so pushing it again stores nothing: the
/// answer is the proposal as stored. A push whose transaction request differs from the stored
/// one is refused, because the request Guardian would execute is the stored one.
async fn already_stored(
    storage: &dyn crate::storage::StorageBackend,
    commitment: &str,
    pushed: &DeltaObject,
) -> Result<DeltaObject> {
    let stored = storage
        .pull_delta_proposal(&pushed.account_id, commitment)
        .await
        .map_err(GuardianError::StorageError)?;
    if stored.delta_payload.get("transaction_request")
        != pushed.delta_payload.get("transaction_request")
    {
        return Err(GuardianError::InvalidDelta(format!(
            "proposal {commitment} already exists with a different transaction_request; push \
             the stored request or delete the proposal first"
        )));
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delta_object::DeltaStatus;
    use crate::metadata::AccountMetadata;
    use crate::metadata::auth::Auth;
    use crate::state_object::StateObject;
    use crate::testing::fixtures;
    use crate::testing::helpers::{TestSigner, create_test_app_state_with_mocks};
    use crate::testing::mocks::{MockMetadataStore, MockNetworkClient, MockStorageBackend};
    use chrono::TimeZone;
    use guardian_shared::{EcdsaMessageFormat, FromJson, ProposalSignature};
    use miden_protocol::Word;
    use miden_protocol::transaction::TransactionSummary;
    use miden_standards::account::auth::Eip712TransactionSummary;
    use std::sync::Arc;

    fn create_test_state() -> (
        AppState,
        MockStorageBackend,
        MockNetworkClient,
        MockMetadataStore,
    ) {
        let storage = MockStorageBackend::new();
        let network = MockNetworkClient::new();
        let metadata = MockMetadataStore::new();

        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata.clone()),
        );

        (state, storage, network, metadata)
    }

    fn create_account_metadata(account_id: String, auth: Auth) -> AccountMetadata {
        AccountMetadata {
            account_id,
            auth,
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2024-11-14T12:00:00Z".to_string(),
            updated_at: "2024-11-14T12:00:00Z".to_string(),
            has_pending_candidate: false,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        }
    }

    fn create_state_object(
        account_id: String,
        commitment: String,
        state_json: serde_json::Value,
    ) -> StateObject {
        StateObject {
            account_id,
            commitment,
            nonce: None,
            state_json,
            created_at: "2024-11-14T12:00:00Z".to_string(),
            updated_at: "2024-11-14T12:00:00Z".to_string(),
            auth_scheme: String::new(),
        }
    }

    fn create_pending_proposal(account_id: &str, nonce: u64) -> DeltaObject {
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();

        DeltaObject {
            account_id: account_id.to_string(),
            nonce,
            prev_commitment: "0x123".to_string(),
            new_commitment: None,
            delta_payload: serde_json::json!({
                "tx_summary": delta_fixture["delta_payload"].clone(),
                "signatures": []
            }),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: DeltaStatus::Pending {
                timestamp: "2024-11-14T12:00:00Z".to_string(),
                proposer_id: "0xproposer".to_string(),
                cosigner_sigs: vec![],
            },
            metadata: None,
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_success() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let test_commitment = "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";

        // Generate valid Falcon signature
        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            test_commitment.to_string(),
            account_json.clone(),
        )));

        let network = network.with_verify_delta(Ok(()));
        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex.clone()]
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(
                test_pubkey.clone(),
                test_signature.clone(),
                test_timestamp,
            ),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_ok(), "Expected success, got: {:?}", result);
        let result = result.unwrap();
        assert_eq!(
            result.commitment,
            "0xabababababababababababababababababababababababababababababababab"
        );
        assert_eq!(result.delta.account_id, account_id);
        assert_eq!(result.delta.nonce, 1);

        match &result.delta.status {
            DeltaStatus::Pending {
                proposer_id,
                cosigner_sigs,
                ..
            } => {
                assert_eq!(*proposer_id, test_commitment_hex);
                assert_eq!(cosigner_sigs.len(), 0);
            }
            _ => panic!("Expected Pending status"),
        }

        let submit_calls = storage.get_submit_delta_proposal_calls();
        assert_eq!(submit_calls.len(), 1);
        assert_eq!(
            submit_calls[0].0,
            "0xabababababababababababababababababababababababababababababababab"
        );
        assert!(
            storage.reserved_nothing(),
            "creating a ready proposal never reserves the account for execution"
        );
    }

    #[tokio::test]
    async fn test_push_delta_proposal_with_eip712_proposer() {
        use crate::metadata::auth::RequestAuthFormat;
        use guardian_shared::auth_request_eip712::request_digest;
        use guardian_shared::auth_request_message::AuthRequestMessage;
        use guardian_shared::auth_request_payload::AuthRequestPayload;
        use miden_protocol::crypto::dsa::ecdsa_k256_keccak::SigningKey;
        use miden_protocol::utils::serde::Serializable;

        let (state, storage, network, metadata) = create_test_state();
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let key = SigningKey::new();
        let public_key = key.public_key();
        let public_key_hex = format!("0x{}", hex::encode(public_key.to_bytes()));
        let proposer_id = format!("0x{}", hex::encode(public_key.to_commitment().to_bytes()));
        let summary = TransactionSummary::from_json(&delta_fixture["delta_payload"]).unwrap();
        let approval = format!(
            "0x{}",
            hex::encode(
                key.sign_prehash(summary.eip712_hash().into_bytes())
                    .to_bytes()
            )
        );

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenEcdsa {
                cosigner_commitments: vec![proposer_id.clone()],
            },
        ))));
        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            "0x123".to_string(),
            account_json,
        )));
        let _network = network.with_verify_delta(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"],
            "signatures": [{
                "signer_id": proposer_id,
                "signature": {
                    "scheme": "ecdsa",
                    "signature": approval,
                    "public_key": public_key_hex,
                    "message_format": "eip712"
                }
            }],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [proposer_id]
            }
        });
        let body = serde_json::json!({
            "account_id": account_id,
            "nonce": 1,
            "delta_payload": delta_payload,
        });
        let payload = AuthRequestPayload::from_json_serializable(&body).unwrap();
        let timestamp = state.clock.now().timestamp_millis();
        let request_hash =
            AuthRequestMessage::from_account_id_hex(&account_id, timestamp, payload.clone())
                .unwrap()
                .to_word();
        let signature = key.sign_prehash(request_digest(request_hash));

        let result = push_delta_proposal(
            &state,
            PushDeltaProposalParams {
                account_id,
                nonce: 1,
                delta_payload,
                credentials: Credentials::signature(
                    public_key_hex.clone(),
                    format!("0x{}", hex::encode(signature.to_bytes())),
                    timestamp,
                )
                .with_auth_format(RequestAuthFormat::Eip712)
                .with_request_payload(payload),
            },
        )
        .await
        .unwrap();

        match result.delta.status {
            DeltaStatus::Pending {
                proposer_id: actual,
                cosigner_sigs,
                ..
            } => {
                assert_eq!(actual, proposer_id);
                assert_eq!(cosigner_sigs.len(), 1);
                assert_eq!(
                    cosigner_sigs[0].signature,
                    ProposalSignature::Ecdsa {
                        signature: approval,
                        public_key: Some(public_key_hex),
                        message_format: EcdsaMessageFormat::Eip712,
                    }
                );
            }
            _ => panic!("expected pending proposal"),
        }
        assert_eq!(storage.get_submit_delta_proposal_calls().len(), 1);
    }

    #[tokio::test]
    async fn test_push_delta_proposal_accepts_custom_proposal_type() {
        // Issue #266: a proposal_type outside the first-party set (e.g. an
        // agglayer bridge note) must be accepted at ingress — the old
        // VALID_PROPOSAL_TYPES allowlist used to reject it here.
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let test_commitment = "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            test_commitment.to_string(),
            account_json.clone(),
        )));

        let network = network.with_verify_delta(Ok(()));
        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "b2agg",
                "description": "agglayer bridge note"
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(
                test_pubkey.clone(),
                test_signature.clone(),
                test_timestamp,
            ),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(
            result.is_ok(),
            "custom proposal_type should be accepted, got: {:?}",
            result
        );
        let result = result.unwrap();
        assert_eq!(result.delta.proposal_type(), Some("b2agg"));
        assert_eq!(storage.get_submit_delta_proposal_calls().len(), 1);
    }

    async fn push_with_request(
        transaction_request: serde_json::Value,
    ) -> (Result<PushDeltaProposalResult>, MockStorageBackend) {
        push_with_request_onto(transaction_request, |storage| storage).await
    }

    async fn push_with_request_onto(
        transaction_request: serde_json::Value,
        prepare: impl FnOnce(MockStorageBackend) -> MockStorageBackend,
    ) -> (Result<PushDeltaProposalResult>, MockStorageBackend) {
        let (state, storage, network, metadata) = create_test_state();
        let storage = prepare(storage);
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let (pubkey, commitment_hex, signature, timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![commitment_hex],
            },
        ))));
        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392".to_string(),
            account_json,
        )));
        let _network = network
            .with_verify_delta(Ok(()))
            .with_validate_credential(Ok(()));
        let result = push_delta_proposal(
            &state,
            PushDeltaProposalParams {
                account_id,
                nonce: 1,
                delta_payload: serde_json::json!({
                    "tx_summary": delta_fixture["delta_payload"].clone(),
                    "signatures": [],
                    "metadata": { "proposal_type": "p2id" },
                    "transaction_request": transaction_request,
                }),
                credentials: Credentials::signature(pubkey, signature, timestamp),
            },
        )
        .await;
        (result, storage)
    }

    fn envelope(bytes: &[u8]) -> serde_json::Value {
        serde_json::to_value(TransactionRequestEnvelope::seal(bytes)).unwrap()
    }

    #[tokio::test]
    async fn a_stored_request_is_kept_even_on_a_server_that_offers_no_execution() {
        let (result, storage) = push_with_request(envelope(&[7u8; 1024])).await;
        assert!(result.is_ok(), "{result:?}");
        let calls = storage.get_submit_delta_proposal_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1.delta_payload["transaction_request"],
            envelope(&[7u8; 1024]),
            "creation neither needs nor checks the execution capability"
        );
    }

    fn stored_proposal_with(transaction_request: serde_json::Value) -> DeltaObject {
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        DeltaObject {
            account_id: delta_fixture["account_id"].as_str().unwrap().to_string(),
            nonce: 1,
            prev_commitment: "0xbase".to_string(),
            new_commitment: None,
            delta_payload: serde_json::json!({
                "tx_summary": delta_fixture["delta_payload"].clone(),
                "signatures": [],
                "metadata": { "proposal_type": "p2id" },
                "transaction_request": transaction_request,
            }),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: DeltaStatus::Pending {
                timestamp: "2026-10-02T12:00:00Z".to_string(),
                proposer_id: "the first proposer".to_string(),
                cosigner_sigs: vec![],
            },
            metadata: None,
        }
    }

    #[tokio::test]
    async fn pushing_a_stored_proposal_again_answers_with_the_stored_proposal() {
        let stored = stored_proposal_with(envelope(&[7u8; 64]));
        let (result, _) = push_with_request_onto(envelope(&[7u8; 64]), |storage| {
            storage
                .with_admit_already_stored()
                .with_pull_delta_proposal(Ok(stored.clone()))
        })
        .await;
        let delta = result.unwrap().delta;
        assert_eq!(delta.prev_commitment, stored.prev_commitment);
        assert!(matches!(
            delta.status,
            DeltaStatus::Pending { ref proposer_id, .. } if proposer_id == "the first proposer"
        ));
    }

    #[tokio::test]
    async fn pushing_a_stored_proposal_again_at_full_capacity_answers_with_the_stored_proposal() {
        let base = "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";
        let stored = stored_proposal_with(envelope(&[7u8; 64]));
        let account_id = stored.account_id.clone();
        let full: Vec<DeltaObject> = (0..20u64)
            .map(|i| {
                let mut proposal = create_pending_proposal(&account_id, 1 + i);
                proposal.prev_commitment = base.to_string();
                proposal.new_commitment = Some(if i == 0 {
                    format!("0x{}", "ab".repeat(32))
                } else {
                    format!("0x{i:064x}")
                });
                proposal
            })
            .collect();
        let (result, _) = push_with_request_onto(envelope(&[7u8; 64]), |storage| {
            storage
                .with_pull_all_delta_proposals(Ok(full))
                .with_admit_already_stored()
                .with_pull_delta_proposal(Ok(stored.clone()))
        })
        .await;
        assert_eq!(
            result.unwrap().delta.prev_commitment,
            stored.prev_commitment
        );
    }

    #[tokio::test]
    async fn pushing_a_stored_proposal_with_another_request_is_refused() {
        let stored = stored_proposal_with(envelope(&[7u8; 64]));
        let (result, _) = push_with_request_onto(envelope(&[8u8; 64]), |storage| {
            storage
                .with_admit_already_stored()
                .with_pull_delta_proposal(Ok(stored.clone()))
        })
        .await;
        assert!(
            matches!(&result, Err(GuardianError::InvalidDelta(message)) if message.contains("different transaction_request")),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn an_oversized_stored_request_refuses_creation() {
        let limit = crate::config::execution::ExecutionConfig::default().max_proposal_request_bytes;
        let (result, storage) = push_with_request(envelope(&vec![7u8; limit as usize + 1])).await;
        match result {
            Err(GuardianError::ProposalRequestTooLarge { bytes, limit: cap }) => {
                assert_eq!((bytes, cap), (u64::from(limit) + 1, u64::from(limit)));
            }
            other => panic!("expected a size refusal, got {other:?}"),
        }
        assert!(storage.get_submit_delta_proposal_calls().is_empty());
    }

    #[tokio::test]
    async fn a_malformed_or_tampered_stored_request_refuses_creation() {
        let mut tampered = envelope(&[7u8; 64]);
        tampered["checksum"] = serde_json::json!(format!("0x{}", "00".repeat(32)));
        let mut unknown_format = envelope(&[7u8; 64]);
        unknown_format["format_version"] = serde_json::json!(99);
        for request in [
            serde_json::json!({ "bytes": "not an envelope" }),
            tampered,
            unknown_format,
        ] {
            let (result, storage) = push_with_request(request).await;
            assert!(
                matches!(result, Err(GuardianError::InvalidDelta(_))),
                "{result:?}"
            );
            assert!(storage.get_submit_delta_proposal_calls().is_empty());
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_success_for_ecdsa() {
        use crate::testing::helpers::TestEcdsaSigner;
        use guardian_shared::auth_request_payload::AuthRequestPayload;

        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let test_commitment = "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";
        let signer = TestEcdsaSigner::new();
        let approval = signer.sign_word(fixture_summary_commitment());

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenEcdsa {
                cosigner_commitments: vec![signer.commitment_hex.clone()],
            },
        ))));

        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            test_commitment.to_string(),
            account_json.clone(),
        )));

        let network = network.with_verify_delta(Ok(()));
        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 2,
                "required_signatures": 2,
                "signer_commitments": [signer.commitment_hex.clone()]
            },
            "signatures": [{
                "signer_id": signer.commitment_hex.clone(),
                "signature": {
                    "scheme": "ecdsa",
                    "signature": approval,
                    "public_key": signer.pubkey_hex.clone()
                }
            }]
        });
        let request_body = serde_json::json!({
            "account_id": account_id.clone(),
            "nonce": 1,
            "delta_payload": delta_payload.clone(),
        });
        let request_payload = AuthRequestPayload::from_json_serializable(&request_body).unwrap();
        let (test_signature, test_timestamp) = signer.sign_request(&account_id, &request_payload);

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(
                signer.pubkey_hex.clone(),
                test_signature,
                test_timestamp,
            )
            .with_request_payload(request_payload),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_ok(), "Expected success, got: {:?}", result);
        let result = result.unwrap();

        match &result.delta.status {
            DeltaStatus::Pending {
                proposer_id,
                cosigner_sigs,
                ..
            } => {
                assert_eq!(*proposer_id, signer.commitment_hex);
                assert_eq!(cosigner_sigs.len(), 1);
                assert_eq!(cosigner_sigs[0].signer_id, signer.commitment_hex);
                assert_eq!(
                    cosigner_sigs[0].signature,
                    ProposalSignature::Ecdsa {
                        signature: approval,
                        public_key: Some(signer.pubkey_hex.clone()),
                        message_format: EcdsaMessageFormat::Raw,
                    }
                );
            }
            _ => panic!("Expected Pending status"),
        }

        let submit_calls = storage.get_submit_delta_proposal_calls();
        assert_eq!(submit_calls.len(), 1);
        assert_eq!(
            submit_calls[0].0,
            "0xabababababababababababababababababababababababababababababababab"
        );
        assert!(
            storage.reserved_nothing(),
            "creating a ready proposal never reserves the account for execution"
        );
    }

    /// The commitment the fixture proposal's approvals sign.
    fn fixture_summary_commitment() -> Word {
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        TransactionSummary::from_json(&delta_fixture["delta_payload"])
            .unwrap()
            .to_commitment()
    }

    /// A `signatures[]` entry as the Rust SDK attaches it.
    fn falcon_signature_entry(signer_id: &str, signature: String) -> serde_json::Value {
        serde_json::json!({
            "signer_id": signer_id,
            "signature": { "scheme": "falcon", "signature": signature }
        })
    }

    /// Creates the fixture proposal as `proposer`, attaching `signatures`.
    async fn push_with_signatures(
        proposer: &TestSigner,
        cosigner: &TestSigner,
        signatures: Vec<serde_json::Value>,
    ) -> (Result<PushDeltaProposalResult>, MockStorageBackend) {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let cosigners = vec![
            proposer.commitment_hex.clone(),
            cosigner.commitment_hex.clone(),
        ];

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: cosigners.clone(),
            },
        ))));
        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392".to_string(),
            account_json,
        )));
        let network = network.with_verify_delta(Ok(()));
        let _network = network.with_validate_credential(Ok(()));

        let (request_signature, timestamp) = proposer.sign(&account_id);
        let params = PushDeltaProposalParams {
            account_id,
            nonce: 1,
            delta_payload: serde_json::json!({
                "tx_summary": delta_fixture["delta_payload"].clone(),
                "signatures": signatures,
                "metadata": {
                    "proposal_type": "change_threshold",
                    "target_threshold": 1,
                    "signer_commitments": cosigners
                }
            }),
            credentials: Credentials::signature(
                proposer.pubkey_hex.clone(),
                request_signature,
                timestamp,
            ),
        };
        (push_delta_proposal(&state, params).await, storage)
    }

    #[tokio::test]
    async fn test_push_delta_proposal_with_proposer_signature() {
        let proposer = TestSigner::new();
        let cosigner = TestSigner::new();
        let approval = proposer.sign_word(fixture_summary_commitment());
        let entry = falcon_signature_entry(&proposer.commitment_hex, approval.clone());

        let (result, _storage) = push_with_signatures(&proposer, &cosigner, vec![entry]).await;

        let result = result.unwrap();
        match &result.delta.status {
            DeltaStatus::Pending { cosigner_sigs, .. } => {
                assert_eq!(cosigner_sigs.len(), 1);
                assert_eq!(cosigner_sigs[0].signer_id, proposer.commitment_hex);
                assert_eq!(
                    cosigner_sigs[0].signature,
                    ProposalSignature::Falcon {
                        signature: approval
                    }
                );
            }
            _ => panic!("Expected Pending status"),
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_rejects_signatures_other_than_the_proposers() {
        let proposer = TestSigner::new();
        let cosigner = TestSigner::new();
        let summary_commitment = fixture_summary_commitment();
        let proposer_approval = || {
            falcon_signature_entry(
                &proposer.commitment_hex,
                proposer.sign_word(summary_commitment),
            )
        };
        let cases = [
            (
                "another cosigner's valid approval",
                vec![falcon_signature_entry(
                    &cosigner.commitment_hex,
                    cosigner.sign_word(summary_commitment),
                )],
            ),
            (
                "malformed signature under the proposer's id",
                vec![falcon_signature_entry(
                    &proposer.commitment_hex,
                    format!("0x{}", "a".repeat(666)),
                )],
            ),
            (
                "another cosigner's signature under the proposer's id",
                vec![falcon_signature_entry(
                    &proposer.commitment_hex,
                    cosigner.sign_word(summary_commitment),
                )],
            ),
            (
                "proposer's signature over another message",
                vec![falcon_signature_entry(
                    &proposer.commitment_hex,
                    proposer.sign_word(Word::default()),
                )],
            ),
            (
                "duplicate proposer approval",
                vec![proposer_approval(), proposer_approval()],
            ),
        ];

        for (label, signatures) in cases {
            let (result, storage) = push_with_signatures(&proposer, &cosigner, signatures).await;

            assert!(
                matches!(result, Err(GuardianError::InvalidProposalSignature(_))),
                "{label}: expected InvalidProposalSignature, got: {result:?}"
            );
            assert!(storage.get_submit_delta_proposal_calls().is_empty());
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_missing_tx_summary() {
        let (state, storage, _network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let _storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            "0x123".to_string(),
            account_json,
        )));

        let delta_payload = serde_json::json!({
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex]
            }
        });

        let params = PushDeltaProposalParams {
            account_id,
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            GuardianError::InvalidDelta(msg) => {
                assert!(msg.contains("tx_summary"));
            }
            e => panic!("Expected InvalidDelta error, got: {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_invalid_delta() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let _storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            "0x123".to_string(),
            account_json,
        )));

        let _network = network.with_verify_delta(Err("Invalid delta".to_string()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex]
            }
        });

        let params = PushDeltaProposalParams {
            account_id,
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            GuardianError::InvalidDelta(msg) => {
                assert_eq!(msg, "Invalid delta");
            }
            e => panic!("Expected InvalidDelta error, got: {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_state_not_found() {
        let (state, storage, _network, metadata) = create_test_state();

        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let _storage = storage.with_pull_state(Err("State not found".to_string()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex]
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            GuardianError::StateNotFound(id) => {
                assert_eq!(id, account_id);
            }
            e => panic!("Expected StateNotFound error, got: {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_blocked_by_pending_candidate() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let test_commitment = "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            test_commitment.to_string(),
            account_json.clone(),
        )));

        // Mock pull_deltas_after to return a candidate delta (this triggers has_pending_candidate)
        let candidate_delta = DeltaObject {
            account_id: account_id.clone(),
            nonce: 1,
            prev_commitment: test_commitment.to_string(),
            new_commitment: Some("0xnewcommitment".to_string()),
            delta_payload: serde_json::json!({}),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: DeltaStatus::Candidate {
                timestamp: "2024-11-14T12:00:00Z".to_string(),
                retry_count: 0,
                divergence_count: 0,
                abandon_requested_at: None,
                abandon_confirm_count: 0,
            },
            metadata: None,
        };
        let _storage = storage.with_pull_deltas_after(Ok(vec![candidate_delta]));

        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex]
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 2,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            GuardianError::ConflictPendingDelta => {
                // Expected - proposal creation blocked because there's a pending candidate
            }
            e => panic!("Expected ConflictPendingDelta error, got: {:?}", e),
        }
    }

    /// Issue #17: with queue depth to spare, a proposal is pinned to the
    /// replayed queue tail — the state its delta will have to build on —
    /// rather than refused or pinned to the canonical state.
    #[tokio::test]
    async fn test_push_delta_proposal_is_pinned_to_the_queue_tail() {
        let (state, storage, network, metadata) = create_test_state();
        let mut state = state;
        state.canonicalization = Some(
            crate::canonicalization::CanonicalizationConfig::default()
                .with_max_pending_candidates_per_account(4),
        );

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let canonical_commitment =
            "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));
        let _storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                canonical_commitment.to_string(),
                account_json.clone(),
            )))
            .with_pull_deltas_after(Ok(vec![DeltaObject {
                account_id: account_id.clone(),
                nonce: 1,
                prev_commitment: canonical_commitment.to_string(),
                new_commitment: Some("0xtail".to_string()),
                delta_payload: serde_json::json!({}),
                ack_sig: String::new(),
                ack_pubkey: String::new(),
                ack_scheme: String::new(),
                status: DeltaStatus::candidate("2024-11-14T12:00:00Z".to_string()),
                metadata: None,
            }]));
        // The queue replay reproduces the stored tail commitment.
        let _network = network
            .with_validate_credential(Ok(()))
            .with_apply_delta(Ok((account_json, "0xtail".to_string())));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "custom",
                "description": "queued behind an in-flight candidate"
            }
        });
        let result = push_delta_proposal(
            &state,
            PushDeltaProposalParams {
                account_id: account_id.clone(),
                nonce: 2,
                delta_payload,
                credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
            },
        )
        .await
        .expect("the proposal is accepted against the queue tail");
        assert_eq!(result.delta.prev_commitment, "0xtail");
        assert!(result.delta.status.is_pending());
    }

    /// Issue #17: a proposal is refused up front once the queue is full —
    /// its delta could not be admitted anyway, and refusing before
    /// cosigners sign is cheaper than refusing after.
    #[tokio::test]
    async fn test_push_delta_proposal_refused_when_the_queue_is_full() {
        let (state, storage, network, metadata) = create_test_state();
        let mut state = state;
        state.canonicalization = Some(
            crate::canonicalization::CanonicalizationConfig::default()
                .with_max_pending_candidates_per_account(2),
        );

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let canonical_commitment =
            "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));
        let queued = |nonce: u64, prev: &str, new: &str| DeltaObject {
            account_id: account_id.clone(),
            nonce,
            prev_commitment: prev.to_string(),
            new_commitment: Some(new.to_string()),
            delta_payload: serde_json::json!({}),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: DeltaStatus::candidate("2024-11-14T12:00:00Z".to_string()),
            metadata: None,
        };
        let storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                canonical_commitment.to_string(),
                account_json,
            )))
            .with_pull_deltas_after(Ok(vec![
                queued(1, canonical_commitment, "0xc1"),
                queued(2, "0xc1", "0xc2"),
            ]));
        // A replay response is registered so the assertion below can
        // prove the refusal happened before any reconstruction.
        let network = network
            .with_validate_credential(Ok(()))
            .with_apply_delta(Ok((serde_json::json!({}), "0xc2".to_string())));

        let result = push_delta_proposal(
            &state,
            PushDeltaProposalParams {
                account_id: account_id.clone(),
                nonce: 3,
                delta_payload: serde_json::json!({
                    "tx_summary": delta_fixture["delta_payload"].clone(),
                    "signatures": [],
                    "metadata": {
                        "proposal_type": "custom",
                        "description": "refused while the queue is full"
                    }
                }),
                credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
            },
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert_eq!(
            network.apply_delta_responses.lock().unwrap().len(),
            1,
            "refused before any replay"
        );
        assert!(
            storage.get_submit_delta_proposal_calls().is_empty(),
            "refused before any write"
        );
    }

    /// Issue #17 fixtures: a Falcon 1-of-1 fixture account in candidate
    /// mode at `depth`, its canonical state at `CANONICAL`, and `queue` as
    /// its candidate queue.
    const CANONICAL: &str = "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392";

    struct QueuedProposalSetup {
        state: AppState,
        storage: MockStorageBackend,
        network: MockNetworkClient,
        account_id: String,
        credentials: Credentials,
        tx_summary: serde_json::Value,
    }

    fn queued_proposal_setup(
        depth: usize,
        queue: Vec<DeltaObject>,
        pending: Vec<DeltaObject>,
    ) -> QueuedProposalSetup {
        queued_proposal_setup_with(depth, queue, pending, |network| network)
    }

    /// [`queued_proposal_setup`] with extra canned network answers, for
    /// the checks that read the replayed tail.
    fn queued_proposal_setup_with(
        depth: usize,
        queue: Vec<DeltaObject>,
        pending: Vec<DeltaObject>,
        configure_network: impl FnOnce(MockNetworkClient) -> MockNetworkClient,
    ) -> QueuedProposalSetup {
        let (state, storage, network, metadata) = create_test_state();
        let mut state = state;
        state.canonicalization = Some(
            crate::canonicalization::CanonicalizationConfig::default()
                .with_max_pending_candidates_per_account(depth),
        );
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let (pubkey, commitment_hex, signature, timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![commitment_hex],
            },
        ))));
        let storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                CANONICAL.to_string(),
                account_json.clone(),
            )))
            .with_pull_deltas_after(Ok(queue))
            .with_pull_all_delta_proposals(Ok(pending));
        // One replay response: the assertions below tell from it whether
        // the tail was ever materialized.
        let network = configure_network(
            network
                .with_validate_credential(Ok(()))
                .with_apply_delta(Ok((account_json, "0xtail".to_string()))),
        );
        QueuedProposalSetup {
            state,
            storage,
            network,
            account_id,
            credentials: Credentials::signature(pubkey, signature, timestamp),
            tx_summary: delta_fixture["delta_payload"].clone(),
        }
    }

    fn fixture_account_id() -> String {
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        delta_fixture["account_id"].as_str().unwrap().to_string()
    }

    fn queued_candidate(account_id: &str, nonce: u64, prev: &str, new: &str) -> DeltaObject {
        DeltaObject {
            account_id: account_id.to_string(),
            nonce,
            prev_commitment: prev.to_string(),
            new_commitment: Some(new.to_string()),
            delta_payload: serde_json::json!({}),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: DeltaStatus::candidate("2024-11-14T12:00:00Z".to_string()),
            metadata: None,
        }
    }

    fn pending_on(account_id: &str, nonce: u64, prev: &str) -> DeltaObject {
        let mut proposal = create_pending_proposal(account_id, nonce);
        proposal.prev_commitment = prev.to_string();
        proposal
    }

    async fn propose(setup: &QueuedProposalSetup, nonce: u64) -> Result<PushDeltaProposalResult> {
        push_delta_proposal(
            &setup.state,
            PushDeltaProposalParams {
                account_id: setup.account_id.clone(),
                nonce,
                delta_payload: serde_json::json!({
                    "tx_summary": setup.tx_summary.clone(),
                    "signatures": [],
                    "metadata": {
                        "proposal_type": "custom",
                        "description": "proposed against the queue"
                    }
                }),
                credentials: setup.credentials.clone(),
            },
        )
        .await
    }

    /// Issues #17 and #518: while a queue exists, only a proposal labelled
    /// with the tail's nonce plus one — what a client that built on the
    /// tail labels it with — is recorded. At or below the tail's nonce the
    /// proposal is doomed while the queue holds (its delta is refused while
    /// the tail's candidate holds the slot and collides with it once
    /// promoted): the cosigner that synced the canonical state and proposed
    /// on it while another device's candidate was queued, a pending
    /// conflict it waits out. Past the tail's nonce plus one the label did
    /// not come from the tail at all (a timestamp, the TypeScript SDK's
    /// default through 0.18.0), and no wait fixes it: an invalid delta.
    /// Both are refused before any cosigner signs.
    #[tokio::test]
    async fn test_push_delta_proposal_refused_unless_it_extends_the_tail_by_one() {
        let account_id = &fixture_account_id();
        for nonce in [4, 5, 7, 1_790_941_600_874] {
            let setup = queued_proposal_setup(
                4,
                vec![queued_candidate(account_id, 5, CANONICAL, "0xtail")],
                vec![],
            );
            let result = propose(&setup, nonce).await;
            if nonce <= 5 {
                assert!(
                    matches!(result, Err(GuardianError::ConflictPendingDelta)),
                    "nonce {nonce}: {result:?}"
                );
            } else {
                assert!(
                    matches!(&result, Err(GuardianError::InvalidDelta(message))
                        if message.contains("next nonce 6")),
                    "nonce {nonce}: {result:?}"
                );
            }
            assert!(
                setup.storage.get_submit_delta_proposal_calls().is_empty(),
                "nothing is stored for cosigners to sign"
            );
            assert_eq!(
                setup.network.apply_delta_responses.lock().unwrap().len(),
                1,
                "refused before any replay"
            );
            assert!(
                setup
                    .storage
                    .pull_all_delta_proposals_calls
                    .lock()
                    .unwrap()
                    .is_empty(),
                "refused before the pending set is read"
            );
        }

        // The next nonce extends the queue and is pinned to its tail.
        let setup = queued_proposal_setup(
            4,
            vec![queued_candidate(account_id, 5, CANONICAL, "0xtail")],
            vec![],
        );
        let accepted = propose(&setup, 6).await.expect("nonce 6 extends the queue");
        assert_eq!(accepted.delta.prev_commitment, "0xtail");
    }

    const TAIL: &str = "0x7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";
    const MIDDLE: &str = "0x6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b";
    const UNKNOWN: &str = "0x5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c";

    /// A queue of `candidates` (nonce, prev, new) whose replay reproduces its
    /// last candidate's post-state.
    fn queue_ending_at_tail(candidates: &[(u64, &str, &str)]) -> QueuedProposalSetup {
        let account_id = fixture_account_id();
        let queue = candidates
            .iter()
            .map(|(nonce, prev, new)| queued_candidate(&account_id, *nonce, prev, new))
            .collect();
        let replayed = candidates.last().map_or(CANONICAL, |(_, _, new)| *new);
        queued_proposal_setup_with(4, queue, vec![], |network| {
            let account_json: serde_json::Value =
                serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
            network.with_apply_delta(Ok((account_json, replayed.to_string())))
        })
    }

    async fn propose_on(
        setup: &QueuedProposalSetup,
        nonce: u64,
        base_commitment: serde_json::Value,
    ) -> Result<PushDeltaProposalResult> {
        push_delta_proposal(
            &setup.state,
            PushDeltaProposalParams {
                account_id: setup.account_id.clone(),
                nonce,
                delta_payload: serde_json::json!({
                    "tx_summary": setup.tx_summary.clone(),
                    "signatures": [],
                    "base_commitment": base_commitment,
                    "metadata": {
                        "proposal_type": "custom",
                        "description": "proposed on a named base"
                    }
                }),
                credentials: setup.credentials.clone(),
            },
        )
        .await
    }

    fn assert_nothing_recorded(setup: &QueuedProposalSetup) {
        assert!(
            setup.storage.get_submit_delta_proposal_calls().is_empty(),
            "nothing is stored for cosigners to sign"
        );
    }

    /// Issue #517: a proposal that names the tail as the state it was built
    /// on is recorded there, whatever the case of the hex it names it in.
    #[tokio::test]
    async fn a_proposal_built_on_the_tail_is_recorded_on_it() {
        for base in [
            TAIL.to_string(),
            TAIL.to_uppercase().replacen("0X", "0x", 1),
        ] {
            let setup = queue_ending_at_tail(&[(5, CANONICAL, TAIL)]);
            let accepted = propose_on(&setup, 6, serde_json::json!(base))
                .await
                .unwrap_or_else(|error| panic!("{base}: {error:?}"));
            assert_eq!(accepted.delta.prev_commitment, TAIL);
            assert_eq!(
                accepted.delta.delta_payload["base_commitment"],
                serde_json::json!(base),
                "the payload is stored as pushed"
            );
        }
    }

    /// With nothing queued the tail is the canonical state.
    #[tokio::test]
    async fn a_proposal_built_on_the_canonical_state_is_recorded_with_nothing_queued() {
        let setup = queue_ending_at_tail(&[]);
        store_canonical_nonce(&setup, 1);
        let accepted = propose_on(&setup, 2, serde_json::json!(CANONICAL))
            .await
            .expect("the canonical state is the tail");
        assert_eq!(accepted.delta.prev_commitment, CANONICAL);
    }

    /// A candidate admitted after the request read the tail moves it, which
    /// the storage admission sees under the account lock
    /// (`storage::proposal_is_on_tail`). The proposal would be pinned to a
    /// state that candidate claimed, so it is a pending conflict, whether it
    /// named its base or not, rather than stored for cosigners to sign
    /// something whose delta could never be admitted.
    #[tokio::test]
    async fn a_tail_that_moves_before_the_proposal_is_stored_is_a_pending_conflict() {
        for base in [Some(TAIL), None] {
            let setup = queue_ending_at_tail(&[(5, CANONICAL, TAIL)]);
            let _storage = setup.storage.clone().with_admit_tail_moved();
            let result = match base {
                Some(base) => propose_on(&setup, 6, serde_json::json!(base)).await,
                None => propose(&setup, 6).await,
            };
            assert!(
                matches!(result, Err(GuardianError::ConflictPendingDelta)),
                "{base:?}: {result:?}"
            );
            assert_nothing_recorded(&setup);
        }
    }

    /// A base another queued candidate already claimed competes for its
    /// slot: the canonical state, or a candidate's post-state that is not the
    /// tail. The proposer waits for the queue to drain or builds on the
    /// tail. Refused before the replay and before the pending set is read,
    /// even when the label is the tail's nonce plus one.
    #[tokio::test]
    async fn a_proposal_built_on_a_claimed_base_is_a_pending_conflict() {
        for base in [CANONICAL, MIDDLE] {
            let setup = queue_ending_at_tail(&[(5, CANONICAL, MIDDLE), (6, MIDDLE, TAIL)]);
            let result = propose_on(&setup, 7, serde_json::json!(base)).await;
            assert!(
                matches!(result, Err(GuardianError::ConflictPendingDelta)),
                "{base}: {result:?}"
            );
            assert_nothing_recorded(&setup);
            assert_eq!(
                setup.network.apply_delta_responses.lock().unwrap().len(),
                2,
                "refused before any replay"
            );
            assert!(
                setup
                    .storage
                    .pull_all_delta_proposals_calls
                    .lock()
                    .unwrap()
                    .is_empty(),
                "refused before the pending set is read"
            );
        }
    }

    /// A base this server does not know is a commitment mismatch against the
    /// canonical commitment, queued or not. That includes a sibling state at
    /// the tail's nonce, which the label alone cannot tell from the tail.
    #[tokio::test]
    async fn a_proposal_built_on_an_unknown_state_is_a_commitment_mismatch() {
        let queued: &[(u64, &str, &str)] = &[(5, CANONICAL, TAIL)];
        for (queue, nonce) in [(queued, 6), (&[], 2)] {
            let setup = queue_ending_at_tail(queue);
            store_canonical_nonce(&setup, 1);
            let result = propose_on(&setup, nonce, serde_json::json!(UNKNOWN)).await;
            assert!(
                matches!(&result, Err(GuardianError::CommitmentMismatch { expected, actual })
                    if expected == CANONICAL && actual == UNKNOWN),
                "queued {}: {result:?}",
                queue.len()
            );
            assert_nothing_recorded(&setup);
        }
    }

    /// The base is checked before the label: a proposal on the tail with a
    /// wrong label is still refused by the nonce rule.
    #[tokio::test]
    async fn a_proposal_on_the_tail_still_carries_the_next_nonce() {
        for (nonce, refused_as_conflict) in [(5, true), (7, false)] {
            let setup = queue_ending_at_tail(&[(5, CANONICAL, TAIL)]);
            let result = propose_on(&setup, nonce, serde_json::json!(TAIL)).await;
            match result {
                Err(GuardianError::ConflictPendingDelta) => assert!(refused_as_conflict),
                Err(GuardianError::InvalidDelta(message)) => {
                    assert!(!refused_as_conflict);
                    assert!(message.contains("next nonce 6"), "{message}");
                }
                other => panic!("nonce {nonce}: {other:?}"),
            }
            assert_nothing_recorded(&setup);
        }
    }

    /// A base that is not a 0x-prefixed 32-byte hex commitment is refused
    /// before the account is read.
    #[tokio::test]
    async fn a_malformed_base_commitment_is_an_invalid_delta() {
        let short = "0x7a7a";
        let unprefixed = TAIL.trim_start_matches("0x");
        let not_hex = format!("0x{}", "g".repeat(64));
        for base in [
            serde_json::json!(5),
            serde_json::json!(null),
            serde_json::json!(short),
            serde_json::json!(unprefixed),
            serde_json::json!(not_hex),
            serde_json::json!(format!("{TAIL}00")),
        ] {
            let setup = queue_ending_at_tail(&[(5, CANONICAL, TAIL)]);
            let result = propose_on(&setup, 6, base.clone()).await;
            assert!(
                matches!(&result, Err(GuardianError::InvalidDelta(message))
                    if message.contains("base_commitment")),
                "{base}: {result:?}"
            );
            assert_eq!(
                setup.storage.pull_state_responses.lock().unwrap().len(),
                1,
                "{base}: refused before the account is read"
            );
        }
    }

    /// A promotion between the state read and the queue read leaves the queue
    /// empty while the state read is stale: a base naming the promoted state
    /// is judged against it, not refused as unknown.
    #[tokio::test]
    async fn a_proposal_on_the_state_a_mid_request_promotion_reached_is_recorded() {
        let setup = queue_ending_at_tail(&[]);
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let stale = setup
            .storage
            .pull_state_responses
            .lock()
            .unwrap()
            .pop()
            .expect("setup state");
        {
            let mut responses = setup.storage.pull_state_responses.lock().unwrap();
            responses.push(Ok(create_state_object(
                setup.account_id.clone(),
                TAIL.to_string(),
                account_json,
            )));
            responses.push(stale);
        }
        let accepted = propose_on(&setup, 2, serde_json::json!(TAIL))
            .await
            .expect("judged against the promoted state");
        assert_eq!(accepted.delta.prev_commitment, TAIL);
    }

    /// The state read sees the canonical state, the queued candidate on it
    /// promotes before the queue is read, and the proposer named the state
    /// the account has just left. The empty queue makes the proposal re-read
    /// the state (nothing re-checks a proposal's base under the account lock,
    /// as the storage gate does a delta's), so it is judged against the
    /// promoted state and refused rather than recorded on the one left behind.
    #[tokio::test]
    async fn a_base_a_mid_request_promotion_left_behind_is_refused() {
        let setup = queue_ending_at_tail(&[]);
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let stale = setup
            .storage
            .pull_state_responses
            .lock()
            .unwrap()
            .pop()
            .expect("setup state");
        {
            let mut responses = setup.storage.pull_state_responses.lock().unwrap();
            responses.push(Ok(create_state_object(
                setup.account_id.clone(),
                TAIL.to_string(),
                account_json,
            )));
            responses.push(stale);
        }
        let result = propose_on(&setup, 2, serde_json::json!(CANONICAL)).await;
        assert!(
            matches!(&result, Err(GuardianError::CommitmentMismatch { expected, actual })
                if expected == TAIL && actual == CANONICAL),
            "{result:?}"
        );
        assert_nothing_recorded(&setup);
    }

    /// Proposals pinned to the tail at or below its nonce are as dead as
    /// proposals on a superseded commitment: they never consume capacity.
    #[tokio::test]
    async fn test_push_delta_proposal_doomed_tail_proposals_do_not_consume_capacity() {
        let account_id = &fixture_account_id();
        let doomed = (0..20)
            .map(|_| pending_on(account_id, 1, "0xtail"))
            .collect();
        let setup = queued_proposal_setup(
            4,
            vec![queued_candidate(account_id, 1, CANONICAL, "0xtail")],
            doomed,
        );
        let accepted = propose(&setup, 2)
            .await
            .expect("doomed proposals leave the capacity free");
        assert_eq!(accepted.delta.prev_commitment, "0xtail");
    }

    /// Issue #518: proposals an earlier release recorded against the tail
    /// with timestamp labels can no longer execute (the push of their
    /// delta is refused), so they hold no slot either.
    #[tokio::test]
    async fn test_push_delta_proposal_timestamp_labelled_tail_proposals_do_not_consume_capacity() {
        let account_id = &fixture_account_id();
        let dead = (0..20)
            .map(|i| pending_on(account_id, 1_790_941_600_874 + i, "0xtail"))
            .collect();
        let setup = queued_proposal_setup(
            4,
            vec![queued_candidate(account_id, 1, CANONICAL, "0xtail")],
            dead,
        );
        let accepted = propose(&setup, 2)
            .await
            .expect("timestamp-labelled proposals leave the capacity free");
        assert_eq!(accepted.delta.prev_commitment, "0xtail");
    }

    /// The pending-proposal limit is checked against the tail commitment
    /// before the tail is replayed: a refused proposal costs no delta
    /// applications.
    #[tokio::test]
    async fn test_push_delta_proposal_limit_is_checked_before_the_tail_replay() {
        let account_id = &fixture_account_id();
        let viable = (0..20)
            .map(|_| pending_on(account_id, 2, "0xtail"))
            .collect();
        let setup = queued_proposal_setup(
            4,
            vec![queued_candidate(account_id, 1, CANONICAL, "0xtail")],
            viable,
        );
        let result = propose(&setup, 2).await;
        assert!(
            matches!(
                result,
                Err(GuardianError::PendingProposalsLimit { limit: 20 })
            ),
            "{result:?}"
        );
        assert_eq!(
            setup.network.apply_delta_responses.lock().unwrap().len(),
            1,
            "refused before any replay"
        );
    }

    /// Gives the setup's canonical state reads a stored account nonce.
    fn store_canonical_nonce(setup: &QueuedProposalSetup, nonce: u64) {
        for state in setup
            .storage
            .pull_state_responses
            .lock()
            .unwrap()
            .iter_mut()
            .flatten()
        {
            state.nonce = Some(nonce);
        }
    }

    /// Issue #518: with nothing queued, at the default depth or deeper, a
    /// proposal is recorded only at the canonical account nonce plus one,
    /// the label its delta must carry. Below it the proposer's state is
    /// behind the canonical one; past it the label was not derived from the
    /// account (a timestamp, or a value past `i64::MAX`). Refused before the
    /// pending set is read, and before any cosigner signs.
    #[tokio::test]
    async fn test_push_delta_proposal_on_an_empty_queue_must_carry_the_next_nonce() {
        for depth in [1, 4] {
            for nonce in [0, 5, 7, 1_790_941_600_874, i64::MAX as u64 + 1, u64::MAX] {
                let setup = queued_proposal_setup(depth, vec![], vec![]);
                store_canonical_nonce(&setup, 5);
                let result = propose(&setup, nonce).await;
                assert!(
                    matches!(&result, Err(GuardianError::InvalidDelta(message))
                        if message.contains(&format!("proposal nonce {nonce} "))
                            && message.contains("next nonce 6")),
                    "depth {depth}, nonce {nonce}: {result:?}"
                );
                assert!(
                    setup.storage.get_submit_delta_proposal_calls().is_empty(),
                    "depth {depth}, nonce {nonce}: nothing is stored for cosigners to sign"
                );
                assert!(
                    setup
                        .storage
                        .pull_all_delta_proposals_calls
                        .lock()
                        .unwrap()
                        .is_empty(),
                    "depth {depth}, nonce {nonce}: refused before the pending set is read"
                );
            }
            let setup = queued_proposal_setup(depth, vec![], vec![]);
            store_canonical_nonce(&setup, 5);
            let accepted = propose(&setup, 6)
                .await
                .expect("the canonical nonce plus one is recorded");
            assert_eq!(accepted.delta.nonce, 6);
            assert_eq!(accepted.delta.prev_commitment, CANONICAL);
        }
    }

    /// A canonical row written before the server stored nonces is decoded
    /// for its nonce instead.
    #[tokio::test]
    async fn test_push_delta_proposal_decodes_the_nonce_of_a_row_that_does_not_store_it() {
        let setup = queued_proposal_setup_with(4, vec![], vec![], |network| {
            network.with_account_nonce(Ok(Some(5)))
        });
        let result = propose(&setup, 1_790_941_600_874).await;
        assert!(
            matches!(&result, Err(GuardianError::InvalidDelta(message))
                if message.contains("next nonce 6")),
            "{result:?}"
        );

        let setup = queued_proposal_setup_with(4, vec![], vec![], |network| {
            network.with_account_nonce(Ok(Some(5)))
        });
        propose(&setup, 6)
            .await
            .expect("the decoded nonce plus one is recorded");
        assert_eq!(
            setup.storage.get_backfill_state_nonce_calls(),
            vec![(setup.account_id.clone(), CANONICAL.to_string(), 5)],
            "the decoded nonce is stored onto the row for later reads"
        );
    }

    /// A candidate a server before issue #518 queued at the head under a
    /// timestamp label: a proposal at that label plus one passes the label
    /// checks but could never be pushed (its delta leaves the account at the
    /// real nonce), so the replayed tail refuses it until the candidate
    /// leaves the queue. A correctly labelled proposal is below the label
    /// and refused before the replay.
    #[tokio::test]
    async fn test_push_delta_proposal_refused_behind_a_tail_queued_under_a_timestamp() {
        let account_id = &fixture_account_id();
        let label = 1_790_941_600_874;
        let replay_to_nonce_one = |network: MockNetworkClient| {
            network.apply_delta_responses.lock().unwrap().clear();
            let account_json: serde_json::Value =
                serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
            network.with_applied_state(Ok(crate::network::AppliedState {
                state_json: account_json,
                commitment: "0xtail".to_string(),
                nonce: Some(1),
                cosigners: Vec::new(),
                guardian_commitment: None,
            }))
        };
        let setup = queued_proposal_setup_with(
            4,
            vec![queued_candidate(account_id, label, CANONICAL, "0xtail")],
            vec![],
            replay_to_nonce_one,
        );
        let result = propose(&setup, label + 1).await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert!(setup.storage.get_submit_delta_proposal_calls().is_empty());
        assert!(
            setup
                .network
                .apply_delta_responses
                .lock()
                .unwrap()
                .is_empty(),
            "judged on the replayed tail"
        );

        let setup = queued_proposal_setup_with(
            4,
            vec![queued_candidate(account_id, label, CANONICAL, "0xtail")],
            vec![],
            replay_to_nonce_one,
        );
        let result = propose(&setup, 2).await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert_eq!(
            setup.network.apply_delta_responses.lock().unwrap().len(),
            1,
            "a label below the tail's is refused before the replay"
        );
    }

    #[tokio::test]
    async fn test_push_delta_proposal_undecodable_canonical_state_is_unavailable() {
        let setup = queued_proposal_setup_with(4, vec![], vec![], |network| {
            network.with_account_nonce(Err("account version is 241".to_string()))
        });
        let result = propose(&setup, 1).await;
        assert!(
            matches!(result, Err(GuardianError::AccountDataUnavailable(_))),
            "{result:?}"
        );
        assert!(setup.storage.get_submit_delta_proposal_calls().is_empty());
    }

    /// Issue #518: proposals an earlier release recorded on the canonical
    /// state under timestamp labels can no longer execute, so they hold no
    /// slot; proposals at the next nonce do.
    #[tokio::test]
    async fn test_push_delta_proposal_only_proposals_at_the_next_nonce_consume_capacity() {
        let account_id = &fixture_account_id();
        let dead = (0..20)
            .map(|i| pending_on(account_id, 1_790_941_600_874 + i, CANONICAL))
            .collect();
        let setup = queued_proposal_setup(1, vec![], dead);
        store_canonical_nonce(&setup, 0);
        let accepted = propose(&setup, 1)
            .await
            .expect("timestamp-labelled proposals leave the capacity free");
        assert_eq!(accepted.delta.prev_commitment, CANONICAL);

        let viable = (0..20)
            .map(|_| pending_on(account_id, 1, CANONICAL))
            .collect();
        let setup = queued_proposal_setup(1, vec![], viable);
        store_canonical_nonce(&setup, 0);
        let result = propose(&setup, 1).await;
        assert!(
            matches!(
                result,
                Err(GuardianError::PendingProposalsLimit { limit: 20 })
            ),
            "{result:?}"
        );
    }

    /// The request read the state; the worker then promoted the only
    /// queued candidate before the queue read, which came back empty. The
    /// proposal must be pinned to the promoted state — the real tail — not
    /// to the stale read, where it would be non-viable on arrival (and the
    /// TypeScript SDK, which pushes the stored proposal's base, could
    /// never push it).
    #[tokio::test]
    async fn test_push_delta_proposal_pinned_to_the_state_a_mid_request_promotion_reached() {
        let setup = queued_proposal_setup(4, vec![], vec![]);
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        // Reads pop LIFO: the request's first read (queued by the setup)
        // must be the stale one, so the promoted state goes underneath it.
        let stale = setup
            .storage
            .pull_state_responses
            .lock()
            .unwrap()
            .pop()
            .expect("setup state");
        {
            let mut responses = setup.storage.pull_state_responses.lock().unwrap();
            responses.push(Ok(create_state_object(
                setup.account_id.clone(),
                "0xpromoted".to_string(),
                account_json,
            )));
            responses.push(stale);
        }
        let accepted = propose(&setup, 2)
            .await
            .expect("the proposal is admitted against the promoted state");
        assert_eq!(
            accepted.delta.prev_commitment, "0xpromoted",
            "pinned to the state the promotion reached"
        );
    }

    #[tokio::test]
    async fn test_push_delta_proposal_blocked_by_pending_proposal_limit() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let mut pending = Vec::new();
        for nonce in 1..=20u64 {
            pending.push(create_pending_proposal(&account_id, nonce));
        }

        let _storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                "0x123".to_string(),
                account_json,
            )))
            .with_pull_all_delta_proposals(Ok(pending));

        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex.clone()]
            }
        });

        let params = PushDeltaProposalParams {
            account_id,
            nonce: 21,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            GuardianError::PendingProposalsLimit { limit } => {
                assert_eq!(limit, 20);
            }
            e => panic!("Expected PendingProposalsLimit error, got: {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_push_delta_proposal_allows_when_pending_proposals_below_limit() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        let mut pending = Vec::new();
        for nonce in 1..20u64 {
            pending.push(create_pending_proposal(&account_id, nonce));
        }

        let _storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                "0x123".to_string(),
                account_json,
            )))
            .with_pull_all_delta_proposals(Ok(pending));

        let network = network.with_verify_delta(Ok(()));
        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex.clone()]
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 20,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_ok(), "Expected success, got: {:?}", result);
    }

    fn create_stale_proposal(account_id: &str, nonce: u64) -> DeltaObject {
        let mut proposal = create_pending_proposal(account_id, nonce);
        proposal.prev_commitment = "0xsuperseded".to_string();
        proposal
    }

    #[tokio::test]
    async fn test_push_delta_proposal_stale_proposals_do_not_consume_capacity() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        // A full cap's worth of proposals built on a superseded commitment:
        // none of them can ever canonicalize, so none may consume capacity.
        let mut pending = Vec::new();
        for nonce in 1..=20u64 {
            pending.push(create_stale_proposal(&account_id, nonce));
        }

        let _storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                "0x123".to_string(),
                account_json,
            )))
            .with_pull_all_delta_proposals(Ok(pending));

        let network = network.with_verify_delta(Ok(()));
        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex.clone()]
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 21,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_ok(), "Expected success, got: {:?}", result);
    }

    #[tokio::test]
    async fn test_push_delta_proposal_limit_counts_only_viable_proposals() {
        let (state, storage, network, metadata) = create_test_state();

        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _metadata = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        ))));

        // Stale proposals are ignored, but a full cap of viable proposals
        // (prev_commitment matching current state) still blocks the push.
        let mut pending = Vec::new();
        for nonce in 1..=20u64 {
            pending.push(create_stale_proposal(&account_id, nonce));
        }
        for nonce in 21..=40u64 {
            pending.push(create_pending_proposal(&account_id, nonce));
        }

        let _storage = storage
            .with_pull_state(Ok(create_state_object(
                account_id.clone(),
                "0x123".to_string(),
                account_json,
            )))
            .with_pull_all_delta_proposals(Ok(pending));

        let _network = network.with_validate_credential(Ok(()));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex.clone()]
            }
        });

        let params = PushDeltaProposalParams {
            account_id,
            nonce: 41,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let result = push_delta_proposal(&state, params).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            GuardianError::PendingProposalsLimit { limit } => {
                assert_eq!(limit, 20);
            }
            e => panic!("Expected PendingProposalsLimit error, got: {:?}", e),
        }
    }

    /// Pause-gate guard: a paused account must be rejected before
    /// any proposal-side effects fire — but only AFTER authentication
    /// succeeds, so unauthenticated probes cannot leak pause state.
    /// Asserts AccountPaused and that `submit_delta_proposal` was
    /// never called.
    #[tokio::test]
    async fn paused_account_rejected_before_proposal_submitted() {
        let (state, storage, _network, metadata) = create_test_state();

        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let (test_pubkey, test_commitment_hex, test_signature, test_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let mut paused = create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![test_commitment_hex.clone()],
            },
        );
        paused.paused_at = Some(
            chrono::Utc
                .with_ymd_and_hms(2026, 5, 19, 14, 30, 0)
                .unwrap(),
        );
        paused.paused_reason = Some("compliance".to_string());
        let _metadata = metadata.with_get(Ok(Some(paused)));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": [test_commitment_hex.clone()]
            }
        });

        let params = PushDeltaProposalParams {
            account_id: account_id.clone(),
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(test_pubkey, test_signature, test_timestamp),
        };

        let err = push_delta_proposal(&state, params)
            .await
            .expect_err("paused account must be rejected");
        assert!(
            matches!(err, GuardianError::AccountPaused { ref paused_reason, .. }
                if paused_reason.as_deref() == Some("compliance")),
            "unexpected error: {err:?}"
        );

        assert!(
            storage.get_submit_delta_proposal_calls().is_empty(),
            "no proposal should be submitted when the account is paused"
        );
    }

    /// Pause-gate ordering: unauthenticated callers MUST get an auth
    /// error, NOT `AccountPaused`. Defends against reintroducing the
    /// pre-auth chokepoint that leaked pause state to probes.
    #[tokio::test]
    async fn paused_account_returns_auth_error_for_unauthenticated_caller() {
        let (state, _storage, _network, metadata) = create_test_state();

        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();

        let mut paused = create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec!["0xc1".into()],
            },
        );
        paused.paused_at = Some(
            chrono::Utc
                .with_ymd_and_hms(2026, 5, 19, 14, 30, 0)
                .unwrap(),
        );
        paused.paused_reason = Some("compliance".to_string());
        let _metadata = metadata.with_get(Ok(Some(paused)));

        let delta_payload = serde_json::json!({
            "tx_summary": delta_fixture["delta_payload"].clone(),
            "signatures": [],
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": ["0xc1"]
            }
        });

        let params = PushDeltaProposalParams {
            account_id,
            nonce: 1,
            delta_payload,
            credentials: Credentials::signature(String::new(), String::new(), 0),
        };

        let err = push_delta_proposal(&state, params)
            .await
            .expect_err("unauthenticated paused account must be rejected with auth error");
        assert!(
            matches!(
                err,
                GuardianError::AuthenticationFailed(_) | GuardianError::TimestampOutOfWindow { .. }
            ),
            "unauthenticated caller must not learn pause state; got: {err:?}"
        );
    }

    /// Nothing is recorded behind a candidate that changes who may act on
    /// the account: judged on the replayed tail, so the refusal comes after
    /// the replay and before anything is stored. The decision matrix lives
    /// in `candidate_chain`; this proves the wiring.
    #[tokio::test]
    async fn test_push_delta_proposal_refused_behind_a_signer_changing_candidate() {
        let account_id = &fixture_account_id();
        let binding = |signers: &[&str]| crate::network::AuthBinding {
            signers: signers
                .iter()
                .map(|s| crate::metadata::auth::ChainCosigner {
                    commitment: s.to_string(),
                    scheme: None,
                })
                .collect(),
            guardian: Some("0xguardian".to_string()),
            ..Default::default()
        };
        let setup = queued_proposal_setup_with(
            4,
            vec![queued_candidate(account_id, 5, CANONICAL, "0xtail")],
            vec![],
            // Bindings pop LIFO: the canonical state is read first.
            |network| {
                network
                    .with_account_auth_binding(Ok(Some(binding(&["0xaa", "0xbb"]))))
                    .with_account_auth_binding(Ok(Some(binding(&["0xaa"]))))
            },
        );
        let result = propose(&setup, 6).await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert!(
            setup.storage.get_submit_delta_proposal_calls().is_empty(),
            "nothing is stored for cosigners to sign"
        );
        assert!(
            setup
                .network
                .apply_delta_responses
                .lock()
                .unwrap()
                .is_empty(),
            "judged on the replayed tail"
        );
    }

    async fn propose_with_module(
        module: Arc<crate::modules::testing::StubModule>,
        hook: HookName,
    ) -> (Result<PushDeltaProposalResult>, MockStorageBackend, String) {
        let (state, storage, params, commitment) = module_setup(module, hook, |_| {});
        (
            push_delta_proposal(&state, params).await,
            storage,
            commitment,
        )
    }

    /// State, storage, request and proposer for one module at `hook`, after `configure` adjusts
    /// the instance.
    fn module_setup(
        module: Arc<crate::modules::testing::StubModule>,
        hook: HookName,
        configure: impl FnOnce(&mut crate::modules::registry::Instance),
    ) -> (
        AppState,
        MockStorageBackend,
        PushDeltaProposalParams,
        String,
    ) {
        use crate::modules::catalog::OnError;
        use crate::modules::testing::{instance, pipeline};

        let (mut state, storage, network, metadata) = create_test_state();
        let account_json: serde_json::Value = serde_json::from_str(fixtures::ACCOUNT_JSON).unwrap();
        let delta_fixture: serde_json::Value =
            serde_json::from_str(fixtures::DELTA_1_JSON).unwrap();
        let account_id = delta_fixture["account_id"].as_str().unwrap().to_string();
        let (pubkey, commitment, signature, timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let _ = metadata.with_get(Ok(Some(create_account_metadata(
            account_id.clone(),
            Auth::MidenFalconRpo {
                cosigner_commitments: vec![commitment.clone()],
            },
        ))));
        let storage = storage.with_pull_state(Ok(create_state_object(
            account_id.clone(),
            "0x780aa2edb983c1baab3c81edcfe400bc54b516d5cb51f2a7cec4690667329392".into(),
            account_json,
        )));
        let _ = network
            .with_verify_delta(Ok(()))
            .with_validate_credential(Ok(()))
            .with_apply_delta(Ok((serde_json::json!({ "after": true }), "0xafter".into())))
            .with_module_views(
                guardian_module_sdk::AccountView::default(),
                guardian_module_sdk::MidenTransaction::default(),
            );
        let mut configured = instance("caps", &[hook], OnError::Deny, module);
        configure(&mut configured);
        state.modules = Some(pipeline(vec![configured]));

        let params = PushDeltaProposalParams {
            account_id,
            nonce: 1,
            delta_payload: serde_json::json!({
                "tx_summary": delta_fixture["delta_payload"].clone(),
                "signatures": [],
                "metadata": { "proposal_type": "p2id", "description": "pay rent" }
            }),
            credentials: Credentials::signature(pubkey, signature, timestamp),
        };
        (state, storage, params, commitment)
    }

    #[tokio::test]
    async fn a_check_runs_the_creation_modules_and_stores_nothing() {
        let module = crate::modules::testing::StubModule::allowing();
        let (state, storage, params, _) =
            module_setup(module.clone(), HookName::BeforeProposalCreated, |_| {});
        let result = check_proposal(&state, params).await.unwrap();
        assert!(result.complete);
        assert_eq!(module.calls(), 1);
        assert!(storage.get_submit_delta_proposal_calls().is_empty());

        let module = crate::modules::testing::StubModule::denying("amount_cap_exceeded");
        let (state, storage, params, _) =
            module_setup(module, HookName::BeforeProposalCreated, |_| {});
        assert!(matches!(
            check_proposal(&state, params).await,
            Err(GuardianError::ModuleDenied { .. })
        ));
        assert!(storage.get_submit_delta_proposal_calls().is_empty());
    }

    /// A check and a creation both read the bytes the account's viable proposals hold before
    /// the modules run, so an account at its limit (here, one whose limit was lowered below what
    /// it already holds) is refused without a module judging the request.
    #[tokio::test]
    async fn a_request_over_the_account_byte_limit_is_refused_before_the_modules_run() {
        for create in [false, true] {
            let module = crate::modules::testing::StubModule::allowing();
            let (state, storage, params, _) =
                module_setup(module.clone(), HookName::BeforeProposalCreated, |_| {});
            let limit = u64::from(state.execution.config.max_account_request_bytes);
            let storage = storage.with_viable_request_bytes(limit + 1);
            let refused = if create {
                push_delta_proposal(&state, params).await.map(|_| ())
            } else {
                check_proposal(&state, params).await.map(|_| ())
            };
            assert!(
                matches!(
                    refused,
                    Err(GuardianError::AccountRequestCapacityExceeded { used, .. }) if used == limit + 1
                ),
                "create = {create}: {refused:?}"
            );
            assert_eq!(module.calls(), 0, "create = {create}");
            assert!(storage.get_submit_delta_proposal_calls().is_empty());
        }
    }

    #[tokio::test]
    async fn a_check_runs_approval_only_rules_too_and_marks_every_request_as_a_check() {
        let module = crate::modules::testing::StubModule::denying("amount_cap_exceeded");
        let (state, storage, params, _) =
            module_setup(module.clone(), HookName::BeforeTransactionApproved, |_| {});
        assert!(matches!(
            check_proposal(&state, params).await,
            Err(GuardianError::ModuleDenied { .. })
        ));
        let request = module.last_request().expect("the approval rule ran");
        assert!(request.dry_run);
        assert_eq!(
            request.hook,
            guardian_module_sdk::Hook::BeforeTransactionApproved as i32
        );
        assert!(storage.get_submit_delta_proposal_calls().is_empty());
    }

    #[tokio::test]
    async fn an_instance_on_both_transaction_hooks_is_asked_at_each_in_a_check() {
        let module = crate::modules::testing::StubModule::allowing();
        let (state, _, params, _) = module_setup(
            module.clone(),
            HookName::BeforeProposalCreated,
            |instance| {
                instance.config.hooks = vec![
                    HookName::BeforeProposalCreated,
                    HookName::BeforeTransactionApproved,
                ];
            },
        );
        let result = check_proposal(&state, params).await.unwrap();
        assert!(result.complete);
        assert_eq!(module.calls(), 2, "it may decide differently at approval");
        assert_eq!(
            module.last_request().unwrap().hook,
            guardian_module_sdk::Hook::BeforeTransactionApproved as i32
        );
    }

    #[tokio::test]
    async fn an_opted_out_instance_makes_every_check_incomplete_even_where_it_does_not_apply() {
        let (state, _, params, _) = module_setup(
            crate::modules::testing::StubModule::allowing(),
            HookName::BeforeTransactionApproved,
            |instance| {
                instance.config.scope = crate::modules::catalog::Scope::Assigned;
                instance.config.dry_run = false;
            },
        );
        let result = check_proposal(&state, params).await.unwrap();
        assert!(
            !result.complete,
            "the answer must not reveal which accounts carry the hidden instance"
        );
    }

    #[tokio::test]
    async fn creating_a_proposal_is_not_marked_as_a_check() {
        let module = crate::modules::testing::StubModule::allowing();
        let (state, _, params, _) =
            module_setup(module.clone(), HookName::BeforeProposalCreated, |_| {});
        let _ = push_delta_proposal(&state, params).await;
        assert!(
            !module
                .last_request()
                .expect("the creation rule ran")
                .dry_run
        );
    }

    #[tokio::test]
    async fn a_module_that_opts_out_is_skipped_and_the_check_is_incomplete() {
        let module = crate::modules::testing::StubModule::denying("would_deny");
        let (state, _, params, _) = module_setup(
            module.clone(),
            HookName::BeforeProposalCreated,
            |instance| {
                instance.config.dry_run = false;
            },
        );
        let result = check_proposal(&state, params).await.unwrap();
        assert!(!result.complete, "the skip is reported, not hidden");
        assert_eq!(module.calls(), 0);

        let (state, _, params, _) =
            module_setup(module, HookName::BeforeProposalCreated, |instance| {
                instance.config.dry_run = false;
            });
        assert!(
            matches!(
                push_delta_proposal(&state, params).await,
                Err(GuardianError::ModuleDenied { .. })
            ),
            "creation still runs it"
        );
    }

    #[tokio::test]
    async fn module_denial_at_creation_stores_no_proposal() {
        let module = crate::modules::testing::StubModule::denying("amount_cap_exceeded");
        let (result, storage, _) =
            propose_with_module(module, HookName::BeforeProposalCreated).await;
        assert!(matches!(result, Err(GuardianError::ModuleDenied { .. })));
        assert!(storage.get_submit_delta_proposal_calls().is_empty());
    }

    #[tokio::test]
    async fn a_creation_in_flight_holds_its_place_in_the_denial_window() {
        let module = crate::modules::testing::StubModule::denying("recipient_blocked");
        let (state, _, params, proposer) =
            module_setup(module.clone(), HookName::BeforeProposalCreated, |_| {});
        for _ in 1..crate::modules::check_limit::CHECK_RATE_DEFAULT {
            crate::modules::check_limit::admit_creation(&params.account_id, &proposer)
                .expect("the window has room")
                .denied();
        }
        let in_flight = crate::modules::check_limit::admit_creation(&params.account_id, &proposer)
            .expect("the last place");
        assert!(
            matches!(
                push_delta_proposal(&state, params).await,
                Err(GuardianError::RateLimitExceeded { .. })
            ),
            "a creation reserves its place before the modules run, so creations in flight at once cannot all be judged against the same window"
        );
        assert_eq!(module.calls(), 0);
        drop(in_flight);
    }

    #[tokio::test]
    async fn only_a_creation_the_modules_deny_counts_toward_the_denial_window() {
        use crate::modules::check_limit::denials_counted;
        let (state, _, params, proposer) = module_setup(
            crate::modules::testing::StubModule::denying("recipient_blocked"),
            HookName::BeforeProposalCreated,
            |_| {},
        );
        let account_id = params.account_id.clone();
        assert!(matches!(
            push_delta_proposal(&state, params).await,
            Err(GuardianError::ModuleDenied { .. })
        ));
        assert_eq!(denials_counted(&account_id, &proposer), 1);

        let (state, _, params, proposer) = module_setup(
            crate::modules::testing::StubModule::allowing(),
            HookName::BeforeProposalCreated,
            |_| {},
        );
        let account_id = params.account_id.clone();
        push_delta_proposal(&state, params)
            .await
            .expect("an allowed creation");
        assert_eq!(
            denials_counted(&account_id, &proposer),
            0,
            "an allowed creation gives its reservation back"
        );

        let (state, _, params, proposer) = module_setup(
            crate::modules::testing::StubModule::denying("recipient_blocked"),
            HookName::BeforeProposalCreated,
            |_| {},
        );
        let account_id = params.account_id.clone();
        assert!(check_proposal(&state, params).await.is_err());
        assert_eq!(
            denials_counted(&account_id, &proposer),
            0,
            "a denied check counts against the check limit, not the denial window"
        );
    }

    #[tokio::test]
    async fn creation_stops_running_modules_once_they_denied_a_window_of_the_signers_proposals() {
        let module = crate::modules::testing::StubModule::denying("recipient_blocked");
        let (state, _, params, proposer) =
            module_setup(module.clone(), HookName::BeforeProposalCreated, |_| {});
        for _ in 0..crate::modules::check_limit::CHECK_RATE_DEFAULT {
            crate::modules::check_limit::admit_creation(&params.account_id, &proposer)
                .expect("the window has room")
                .denied();
        }
        let refused = push_delta_proposal(&state, params).await;
        assert!(
            matches!(
                refused,
                Err(GuardianError::RateLimitExceeded { ref scope, .. }) if scope == "proposal_denials"
            ),
            "denied creations are limited like dry-run checks, so creation is not a free check: {refused:?}"
        );
        assert_eq!(module.calls(), 0, "the modules are not asked again");
    }

    #[tokio::test]
    async fn a_failure_let_through_at_creation_is_audited_and_a_clean_creation_is_not() {
        use crate::modules::catalog::OnError;
        use crate::modules::testing::{Behaviour, StubModule};
        use crate::testing::helpers::CapturingAuditor;

        let auditor = CapturingAuditor::new();
        let (mut state, storage, params, proposer) = module_setup(
            StubModule::new(Behaviour::Fail),
            HookName::BeforeProposalCreated,
            |instance| instance.config.on_error = OnError::Allow,
        );
        state.auditor = Arc::new(auditor.clone());
        let created = push_delta_proposal(&state, params)
            .await
            .expect("a fail-open module does not stop the proposal");
        assert_eq!(storage.get_submit_delta_proposal_calls().len(), 1);
        let events = auditor.snapshot();
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        assert_eq!(event.action_kind, crate::audit::kinds::MODULES_FAILED_OPEN);
        assert_eq!(event.operator_identity, "system");
        assert_eq!(event.payload["hook"], "before_proposal_created");
        assert_eq!(event.payload["submitter"], proposer);
        assert_eq!(event.payload["proposal_id"], created.commitment);
        assert_eq!(event.payload["failed_open"][0]["module_id"], "caps");
        assert_eq!(event.payload["failed_open"][0]["failure"], "error");

        let clean = CapturingAuditor::new();
        let (mut state, _, params, _) = module_setup(
            StubModule::allowing(),
            HookName::BeforeProposalCreated,
            |_| {},
        );
        state.auditor = Arc::new(clean.clone());
        push_delta_proposal(&state, params).await.unwrap();
        assert!(clean.snapshot().is_empty());
    }

    #[tokio::test]
    async fn a_check_audits_nothing() {
        use crate::modules::catalog::OnError;
        use crate::modules::testing::{Behaviour, StubModule};
        use crate::testing::helpers::CapturingAuditor;

        let auditor = CapturingAuditor::new();
        let (mut state, storage, params, _) = module_setup(
            StubModule::new(Behaviour::Fail),
            HookName::BeforeProposalCreated,
            |instance| instance.config.on_error = OnError::Allow,
        );
        state.auditor = Arc::new(auditor.clone());
        check_proposal(&state, params).await.unwrap();
        assert!(storage.get_submit_delta_proposal_calls().is_empty());
        assert!(auditor.snapshot().is_empty());
    }

    #[tokio::test]
    async fn creation_passes_the_proposer_and_untrusted_metadata() {
        let module = crate::modules::testing::StubModule::allowing();
        let (result, storage, proposer) =
            propose_with_module(module.clone(), HookName::BeforeProposalCreated).await;
        result.expect("proposal is created");
        assert_eq!(storage.get_submit_delta_proposal_calls().len(), 1);
        let request = module.last_request().expect("module was called");
        assert_eq!(request.submitter, proposer);
        let Some(guardian_module_sdk::proto::hook_request::Subject::Transaction(tx)) =
            request.subject
        else {
            panic!("transaction subject expected");
        };
        assert_eq!(tx.proposer, proposer);
        let metadata: serde_json::Value = serde_json::from_slice(&tx.unverified_metadata).unwrap();
        assert_eq!(metadata["description"], "pay rent");
    }

    #[tokio::test]
    async fn approval_only_module_is_not_called_at_creation() {
        let module = crate::modules::testing::StubModule::denying("no");
        let (result, _, _) =
            propose_with_module(module.clone(), HookName::BeforeTransactionApproved).await;
        result.expect("creation is not evaluated by an approval-only module");
        assert_eq!(module.calls(), 0);
    }
}
