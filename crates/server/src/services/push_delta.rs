use crate::delta_object::DeltaObject;
use crate::error::{GuardianError, Result};
use crate::metadata::auth::{Credentials, RequestAuthFormat};
use crate::network::{AppliedState, ModuleInputs, NetworkClient};
use crate::services::account_status::ensure_account_active_metadata;
use crate::services::ack_delta_internal::{
    ApprovalPlan, ProposalMatch, Submitter, acknowledge_applied,
    ensure_labelled_with_applied_nonce, lookup_matching_proposal,
};
use crate::services::candidate_chain::{self, CandidateChain};
use crate::services::delta_commit::{CommitContext, DeltaCommitStrategy};
use crate::services::multisig_admission::TailAccount;
use crate::services::resolve_account_allowing_session;
use crate::state::AppState;
use crate::storage::ChainPosition;
use miden_protocol::account::Account;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct PushDeltaParams {
    pub delta: DeltaObject,
    pub credentials: Credentials,
}

#[derive(Debug, Clone)]
pub struct PushDeltaResult {
    pub delta: DeltaObject,
}

#[tracing::instrument(
    level = "info",
    skip(state, params),
    fields(account_id = %params.delta.account_id)
)]
pub async fn push_delta(state: &AppState, params: PushDeltaParams) -> Result<PushDeltaResult> {
    tracing::debug!("Pushing delta");

    let resolved = resolve_account_allowing_session(
        state,
        &params.delta.account_id,
        &params.credentials,
        guardian_shared::session_request::SessionOperation::PushDelta,
    )
    .await?;
    ensure_account_active_metadata(&resolved.metadata)?;
    if resolved.metadata.network_config.is_evm() {
        return Err(GuardianError::UnsupportedForNetwork {
            network: "evm".to_string(),
            operation: "push_delta".to_string(),
        });
    }
    crate::network::miden::paid_fee::ensure_unsettled(&params.delta.delta_payload)
        .map_err(GuardianError::InvalidDelta)?;

    let mut current_state = resolved
        .storage
        .pull_state(&params.delta.account_id)
        .await
        .map_err(|e| {
            tracing::error!(
                account_id = %params.delta.account_id,
                error = %e,
                "Failed to fetch account state in push_delta"
            );
            GuardianError::StorageError(format!("Failed to fetch account state: {e}"))
        })?;

    if state.canonicalization.is_some()
        && let Some(active) = resolved
            .storage
            .load_active_execution(&params.delta.account_id)
            .await
            .map_err(GuardianError::StorageError)?
    {
        return Err(GuardianError::ExecutionConflict {
            blocking_proposal_id: active.reservation.proposal_id,
        });
    }

    // Queue admission (issue #17), in the order the storage gate applies
    // under the account lock (`storage::gate_candidate_submission`), so
    // two racing submissions cannot both extend the tail:
    // - a full queue refuses every delta (409, wait for it to drain);
    //   checked first, so depth 1 is exactly the historical one
    //   in-flight candidate gate, whatever the delta's base;
    // - the delta must extend the chain at its tail: building on the
    //   canonical state or on a non-tail candidate while a later
    //   candidate already occupies that slot is a competing submission
    //   (409); building on a state this server does not know is a
    //   commitment mismatch against the canonical commitment the client
    //   can resync to (400);
    // - its nonce must exceed the tail's: a lower one collides with a
    //   queued candidate's slot (409, like the in-lock gate);
    // - the tail must not change who may act on the account: nothing
    //   chains behind a candidate that changes the signer set or the
    //   guardian key until it promotes (409; `ensure_tail_keeps_auth`,
    //   judged on the replayed tail, so it runs after the replay and in
    //   the request path only; its docs say why that is race-safe);
    // - at every depth, its nonce must be the nonce the delta leaves the
    //   account at (400 `invalid_delta`, issue #518): the nonce is the
    //   row's key and the order of the history, `/delta/since` and the
    //   queue, so a timestamp label would sort past every real nonce
    //   (and, behind a queued candidate, refuse each correctly labelled
    //   successor until it promoted). Waiting does not fix a label, so
    //   this is not a pending conflict. Request path only, after
    //   `apply_delta`, like the auth binding: the storage gate does not
    //   repeat it, and a delta that fails it never reaches the lock. A
    //   candidate admitted after the queue was read moves the tail, so
    //   the lock-side position check refuses this delta as competing.
    let chain = CandidateChain::load_for_admission(
        resolved.storage.as_ref(),
        &params.delta.account_id,
        &mut current_state,
        Some(&params.delta.prev_commitment),
    )
    .await?;
    let max_pending_candidates = candidate_chain::max_pending_candidates(state);
    if chain.len() >= max_pending_candidates {
        tracing::info!(
            account_id = %params.delta.account_id,
            nonce = params.delta.nonce,
            queued = chain.len(),
            max_pending_candidates,
            "Candidate queue is full; rejecting as pending-delta conflict"
        );
        return Err(GuardianError::ConflictPendingDelta);
    }
    match chain.position(&current_state.commitment, &params.delta.prev_commitment) {
        ChainPosition::Tail => {}
        ChainPosition::Competing => {
            tracing::debug!(
                account_id = %params.delta.account_id,
                nonce = params.delta.nonce,
                queued = chain.len(),
                "Delta competes with a queued candidate for its base state"
            );
            return Err(GuardianError::ConflictPendingDelta);
        }
        ChainPosition::Unrelated => {
            return Err(GuardianError::CommitmentMismatch {
                expected: current_state.commitment.clone(),
                actual: params.delta.prev_commitment.clone(),
            });
        }
    }
    if let Some(tail_nonce) = chain.tail_nonce()
        && params.delta.nonce <= tail_nonce
    {
        tracing::info!(
            account_id = %params.delta.account_id,
            nonce = params.delta.nonce,
            tail_nonce,
            "Delta nonce does not extend the candidate queue; rejecting as pending-delta conflict"
        );
        return Err(GuardianError::ConflictPendingDelta);
    }
    let tail = chain.reconstruct_tail(state, &current_state).await?;
    candidate_chain::ensure_tail_keeps_auth(state, &current_state, &tail).await?;

    let proposal_match = lookup_matching_proposal(
        state,
        &params.delta.account_id,
        params.delta.nonce,
        &params.delta.delta_payload,
    )
    .await;
    let plan = ApprovalPlan::for_account(state, &params.delta.account_id).await?;
    let admission = TailAdmission {
        client: state.network_client.clone(),
        tail_commitment: tail.commitment,
        tail_json: tail.state_json,
        delta_payload: params.delta.delta_payload.clone(),
        session: params.credentials.auth_format() == RequestAuthFormat::Session,
        proposal: proposal_match.clone(),
        with_module_inputs: plan.wants_inputs(),
    };
    let (applied, inputs) = crate::network::reconstructor()
        .run(move || Ok(admission.run()))
        .await??;
    ensure_labelled_with_applied_nonce(&params.delta, &applied)?;
    let applied = plan.applied(applied, inputs)?;
    // The account verifies acknowledgements under its GUARDIAN's scheme.
    let scheme = resolved.metadata.auth.guardian_scheme();
    let acknowledged = acknowledge_applied(
        state,
        &scheme,
        &params.delta,
        applied,
        Submitter {
            commitment: &resolved.signer_commitment,
            session: params.credentials.auth_format() == RequestAuthFormat::Session,
            account: &resolved.metadata,
        },
        &proposal_match,
    )
    .await?;
    let matched_proposal = acknowledged.matched_proposal;
    let mut result_delta = acknowledged.delta;
    let applied = acknowledged.applied;

    let now = state.clock.now_rfc3339();
    let commit_strategy = DeltaCommitStrategy::from_app_state(state);
    commit_strategy
        .commit(
            CommitContext {
                state,
                resolved: &resolved,
                current_state: &current_state,
                now,
            },
            &mut result_delta,
            applied,
        )
        .await?;
    // Caveat: on a single-key account a storage fault during the
    // proposal lookup is non-fatal, so that push can be labeled
    // `direct`. A multisig account never reaches this point on that
    // fault. The underlying fault is visible via
    // storage_operations_total{outcome="error"}.
    let kind = if matched_proposal {
        crate::metrics::labels::DeltaKind::ProposalCommit
    } else {
        crate::metrics::labels::DeltaKind::Direct
    };
    metrics::counter!(
        crate::metrics::names::DELTAS_SUBMITTED_TOTAL,
        crate::metrics::names::LABEL_KIND => kind.as_str()
    )
    .increment(1);

    Ok(PushDeltaResult {
        delta: result_delta,
    })
}

/// Everything one push checks and applies on its tail, run as one task on
/// the reconstruction gate: the tail is decoded once, the decoded account
/// serves every check and then the verify-and-apply, and the push waits for
/// one permit on the shared CPU gate. The matching proposal is looked up
/// before the task, as it only reads.
///
/// A delegated signer may push only onto a multisig tail (FR-009 of #219).
/// A multisig tail is acknowledged only when the matching proposal meets the
/// threshold of the procedures the delta invokes; a miss or a storage fault
/// refuses the push before the delta is verified or applied. A single-key
/// tail is not gated: a miss is metadata-only and a storage fault does not
/// block the push. A tail that does not decode is treated as single-key and
/// refused by the verify-and-apply on its JSON.
struct TailAdmission {
    client: Arc<dyn NetworkClient>,
    tail_commitment: String,
    tail_json: serde_json::Value,
    delta_payload: serde_json::Value,
    session: bool,
    proposal: ProposalMatch,
    with_module_inputs: bool,
}

impl TailAdmission {
    /// The applied tail, with the policy module inputs built from the same
    /// decode when `with_module_inputs`, or why the push is refused. A delta
    /// that does not verify or apply is `invalid_delta`, as before.
    fn run(self) -> Result<(AppliedState, Option<ModuleInputs>)> {
        match TailAccount::decode(&self.tail_json) {
            TailAccount::Multisig(multisig) => {
                let proposal = match &self.proposal {
                    ProposalMatch::Found(proposal) => Some(proposal.as_ref()),
                    ProposalMatch::Missing => None,
                    ProposalMatch::Unavailable(error) => {
                        return Err(GuardianError::StorageError(format!(
                            "Failed to load the proposal authorizing this delta: {error}"
                        )));
                    }
                };
                multisig.authorize(&self.delta_payload, proposal)?;
                self.apply_to(multisig.into_account())
            }
            TailAccount::SingleKey(_) | TailAccount::Undecodable if self.session => {
                Err(GuardianError::WalletSignatureRequired)
            }
            TailAccount::SingleKey(account) => self.apply_to(account),
            TailAccount::Undecodable if self.with_module_inputs => self
                .client
                .apply_delta_with_module_inputs(
                    Some(&self.tail_commitment),
                    &self.tail_json,
                    &self.delta_payload,
                )
                .map(|(applied, inputs)| (applied, Some(inputs)))
                .map_err(GuardianError::InvalidDelta),
            TailAccount::Undecodable => self
                .client
                .verify_and_apply_delta(&self.tail_commitment, &self.tail_json, &self.delta_payload)
                .map(|applied| (applied, None))
                .map_err(GuardianError::InvalidDelta),
        }
    }

    fn apply_to(&self, account: Account) -> Result<(AppliedState, Option<ModuleInputs>)> {
        let applied = if self.with_module_inputs {
            self.client
                .verify_and_apply_delta_to_account_with_module_inputs(
                    &self.tail_commitment,
                    account,
                    &self.delta_payload,
                )
                .map(|(applied, inputs)| (applied, Some(inputs)))
        } else {
            self.client
                .verify_and_apply_delta_to_account(
                    &self.tail_commitment,
                    account,
                    &self.delta_payload,
                )
                .map(|applied| (applied, None))
        };
        applied.map_err(GuardianError::InvalidDelta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::AccountMetadata;
    use crate::metadata::auth::Auth;
    use crate::modules::HookName;
    use crate::testing::helpers::create_test_app_state_with_mocks;
    use crate::testing::mocks::{MockMetadataStore, MockNetworkClient, MockStorageBackend};
    use chrono::TimeZone;
    use guardian_shared::SignatureScheme;
    use std::sync::Arc;

    fn paused_metadata(account_id: &str, cosigner_commitment: String) -> AccountMetadata {
        AccountMetadata {
            account_id: account_id.to_string(),
            auth: Auth::MidenFalconRpo {
                cosigner_commitments: vec![cosigner_commitment],
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: false,
            paused_at: Some(
                chrono::Utc
                    .with_ymd_and_hms(2026, 5, 19, 14, 30, 0)
                    .unwrap(),
            ),
            paused_reason: Some("compliance".to_string()),
            released_at: None,
        }
    }

    /// Pause-gate guard: `push_delta` MUST reject before touching
    /// storage or the network — but only AFTER authentication
    /// succeeds, so unauthenticated probes cannot leak pause state.
    #[tokio::test]
    async fn paused_account_rejected_before_side_effects() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let storage = MockStorageBackend::new();
        let network = MockNetworkClient::new();
        let metadata = MockMetadataStore::new()
            .with_get(Ok(Some(paused_metadata(&account_id, signer_commitment))));

        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata.clone()),
        );

        let params = PushDeltaParams {
            delta: DeltaObject {
                account_id: account_id.clone(),
                ..Default::default()
            },
            credentials: Credentials::signature(signer_pubkey, signer_signature, signer_timestamp),
        };

        let err = push_delta(&state, params)
            .await
            .expect_err("paused account must be rejected");
        assert!(
            matches!(err, GuardianError::AccountPaused { ref paused_reason, .. }
                if paused_reason.as_deref() == Some("compliance")),
            "unexpected error: {err:?}"
        );

        assert!(
            storage.get_submit_delta_calls().is_empty(),
            "no delta should be submitted when the account is paused"
        );
    }

    #[tokio::test]
    async fn a_client_recorded_paid_fee_is_refused_before_side_effects() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let mut metadata_record = paused_metadata(&account_id, signer_commitment);
        metadata_record.paused_at = None;
        metadata_record.paused_reason = None;

        let storage = MockStorageBackend::new();
        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(MockNetworkClient::new()),
            Arc::new(MockMetadataStore::new().with_get(Ok(Some(metadata_record)))),
        );

        let mut delta_payload = crate::testing::helpers::create_test_delta_payload(&account_id);
        delta_payload["paid_fee"] = serde_json::json!({
            "faucet_id": "0x0000000000000000000000000000",
            "amount": "999",
        });
        let params = PushDeltaParams {
            delta: DeltaObject {
                account_id: account_id.clone(),
                delta_payload,
                ..Default::default()
            },
            credentials: Credentials::signature(signer_pubkey, signer_signature, signer_timestamp),
        };

        let err = push_delta(&state, params)
            .await
            .expect_err("a client-recorded paid fee must be refused");
        assert!(
            matches!(&err, GuardianError::InvalidDelta(message) if message.contains("paid_fee")),
            "unexpected error: {err:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
    }

    /// Push-time metadata pipeline: decode TransactionSummary, look up
    /// the matching proposal, lift its `proposal_type` into the typed
    /// `DeltaMetadata`, persist on the candidate row, and verify the
    /// dashboard projection surfaces it.
    #[tokio::test]
    async fn push_delta_persists_metadata_with_proposal_from_matching_proposal_lookup() {
        use crate::delta_object::DeltaStatus;
        use crate::delta_summary::DashboardDeltaCategory;
        use crate::state_object::StateObject;
        use crate::testing::helpers::create_test_delta_payload;

        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let candidate_payload = create_test_delta_payload(&account_id);

        let proposal_wrapper = serde_json::json!({
            "tx_summary": create_test_delta_payload(&account_id),
            "metadata": {
                "proposal_type": "consume_notes",
                "note_ids": ["0xnote0000000000000000000000000001"],
                "consume_notes_metadata_version": 2,
                "consume_notes_notes": ["c29tZWJhc2U2NA=="],
                "required_signatures": 2,
            },
            "signatures": [],
        });
        let prev_commitment = "0xprev".to_string();
        let stored_state = StateObject {
            account_id: account_id.clone(),
            state_json: serde_json::json!({}),
            commitment: prev_commitment.clone(),
            nonce: None,
            created_at: "2026-05-25T08:00:00Z".into(),
            updated_at: "2026-05-25T08:00:00Z".into(),
            auth_scheme: String::new(),
        };
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(stored_state))
            .with_pull_deltas_after(Ok(Vec::new()))
            .with_pull_delta_proposal(Ok(DeltaObject {
                account_id: account_id.clone(),
                nonce: 1,
                prev_commitment: prev_commitment.clone(),
                new_commitment: None,
                delta_payload: proposal_wrapper,
                ack_sig: String::new(),
                ack_pubkey: String::new(),
                ack_scheme: String::new(),
                status: DeltaStatus::Pending {
                    timestamp: "2026-05-25T07:59:00Z".to_string(),
                    proposer_id: "0xproposer".to_string(),
                    cosigner_sigs: vec![],
                },
                metadata: None,
            }))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));

        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((
                serde_json::json!({"new_state": true}),
                "0xnew_commitment".to_string(),
            )));

        let metadata = MockMetadataStore::new().with_get(Ok(Some(AccountMetadata {
            account_id: account_id.clone(),
            auth: Auth::MidenFalconRpo {
                cosigner_commitments: vec![signer_commitment],
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: false,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        })));

        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata.clone()),
        );

        let params = PushDeltaParams {
            delta: DeltaObject {
                account_id: account_id.clone(),
                nonce: 1,
                prev_commitment: prev_commitment.clone(),
                new_commitment: None,
                delta_payload: candidate_payload,
                ack_sig: String::new(),
                ack_pubkey: String::new(),
                ack_scheme: String::new(),
                status: DeltaStatus::default(),
                metadata: None,
            },
            credentials: Credentials::signature(signer_pubkey, signer_signature, signer_timestamp),
        };

        let result = push_delta(&state, params)
            .await
            .expect("push succeeds with valid inputs");

        let persisted = storage
            .get_submit_delta_calls()
            .into_iter()
            .last()
            .expect("submit_delta was called");
        let lifted = persisted
            .plain_metadata()
            .expect("metadata persisted on candidate row");
        assert_eq!(lifted.category, DashboardDeltaCategory::NoteConsumption);
        let proposal = lifted
            .proposal
            .as_ref()
            .expect("proposal block lifted from matching delta_proposals row");
        assert_eq!(proposal.proposal_type, "consume_notes");
        assert_eq!(proposal.required_signatures, Some(2));
        assert_eq!(proposal.note_ids.len(), 1);
        assert_eq!(proposal.consume_notes_metadata_version, Some(2));

        assert!(result.delta.metadata.is_some());
        assert_eq!(result.delta.proposal_type(), Some("consume_notes"));
    }

    /// Direct push path: no matching proposal in storage. Candidate is
    /// still persisted with derived metadata; `proposal` absent. This
    /// is the regression guard for "push_delta does not require
    /// push_delta_proposal".
    #[tokio::test]
    async fn direct_push_delta_succeeds_without_existing_proposal() {
        use crate::delta_object::DeltaStatus;
        use crate::delta_summary::DashboardDeltaCategory;
        use crate::state_object::StateObject;
        use crate::testing::helpers::create_test_delta_payload;

        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);

        let candidate_payload = create_test_delta_payload(&account_id);
        let prev_commitment = "0xprev".to_string();
        let stored_state = StateObject {
            account_id: account_id.clone(),
            state_json: serde_json::json!({}),
            commitment: prev_commitment.clone(),
            nonce: None,
            created_at: "2026-05-25T08:00:00Z".into(),
            updated_at: "2026-05-25T08:00:00Z".into(),
            auth_scheme: String::new(),
        };
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(stored_state))
            .with_pull_deltas_after(Ok(Vec::new()))
            .with_pull_delta_proposal(Err("no matching proposal".to_string()))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));

        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((
                serde_json::json!({"new_state": true}),
                "0xnew_commitment".to_string(),
            )));

        let metadata = MockMetadataStore::new().with_get(Ok(Some(AccountMetadata {
            account_id: account_id.clone(),
            auth: Auth::MidenFalconRpo {
                cosigner_commitments: vec![signer_commitment],
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: false,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        })));

        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata.clone()),
        );

        let params = PushDeltaParams {
            delta: DeltaObject {
                account_id: account_id.clone(),
                nonce: 1,
                prev_commitment: prev_commitment.clone(),
                new_commitment: None,
                delta_payload: candidate_payload,
                ack_sig: String::new(),
                ack_pubkey: String::new(),
                ack_scheme: String::new(),
                status: DeltaStatus::default(),
                metadata: None,
            },
            credentials: Credentials::signature(signer_pubkey, signer_signature, signer_timestamp),
        };

        push_delta(&state, params)
            .await
            .expect("push succeeds with valid inputs");

        let persisted = storage
            .get_submit_delta_calls()
            .into_iter()
            .last()
            .expect("submit_delta was called");
        let lifted = persisted
            .plain_metadata()
            .expect("metadata persisted from on-chain summary alone");
        assert_eq!(
            lifted.category,
            DashboardDeltaCategory::AccountStorageChange
        );
        assert!(
            lifted.proposal.is_none(),
            "no matching proposal → no proposal block"
        );
        assert!(persisted.proposal_type().is_none());
        assert!(
            storage.get_submit_delta_proposal_calls().is_empty(),
            "direct push must not create a delta proposal"
        );
        assert!(
            storage.get_update_delta_proposal_calls().is_empty(),
            "direct push must not update a delta proposal"
        );
        assert!(
            storage.get_delete_delta_proposal_calls().is_empty(),
            "direct push must not delete a delta proposal"
        );
        assert!(
            !storage.get_pull_delta_proposal_calls().is_empty(),
            "direct push may probe for matching proposal metadata, but misses are non-fatal"
        );
    }

    /// A Falcon cosigner of an account with an ECDSA GUARDIAN pushes, and the
    /// delta is acknowledged with the ECDSA key the account verifies.
    #[tokio::test]
    async fn mixed_account_delta_is_acknowledged_with_the_guardian_scheme() {
        use crate::delta_object::DeltaStatus;
        use crate::state_object::StateObject;
        use crate::testing::helpers::create_test_delta_payload;

        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(StateObject {
                account_id: account_id.clone(),
                state_json: serde_json::json!({}),
                commitment: "0xprev".to_string(),
                nonce: None,
                created_at: "2026-05-25T08:00:00Z".into(),
                updated_at: "2026-05-25T08:00:00Z".into(),
                auth_scheme: String::new(),
            }))
            .with_pull_deltas_after(Ok(Vec::new()))
            .with_pull_delta_proposal(Err("no matching proposal".to_string()))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));
        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((
                serde_json::json!({"new_state": true}),
                "0xnew_commitment".to_string(),
            )));
        let metadata = MockMetadataStore::new().with_get(Ok(Some(AccountMetadata {
            account_id: account_id.clone(),
            auth: Auth::Miden {
                cosigners: vec![crate::metadata::auth::MidenCosigner {
                    commitment: signer_commitment,
                    scheme: SignatureScheme::Falcon,
                }],
                guardian_scheme: SignatureScheme::Ecdsa,
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: false,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        })));
        let state = create_test_app_state_with_mocks(
            Arc::new(storage),
            Arc::new(network),
            Arc::new(metadata),
        );

        let result = push_delta(
            &state,
            PushDeltaParams {
                delta: DeltaObject {
                    account_id: account_id.clone(),
                    nonce: 1,
                    prev_commitment: "0xprev".to_string(),
                    new_commitment: None,
                    delta_payload: create_test_delta_payload(&account_id),
                    ack_sig: String::new(),
                    ack_pubkey: String::new(),
                    ack_scheme: String::new(),
                    status: DeltaStatus::default(),
                    metadata: None,
                },
                credentials: Credentials::signature(
                    signer_pubkey,
                    signer_signature,
                    signer_timestamp,
                ),
            },
        )
        .await
        .expect("the Falcon cosigner's push is acknowledged");
        assert_eq!(result.delta.ack_scheme, "ecdsa");
        assert_eq!(
            result.delta.ack_pubkey,
            state.ack.pubkey(&SignatureScheme::Ecdsa)
        );
        assert!(
            state
                .ack
                .acked_with_current_key(&result.delta, &SignatureScheme::Ecdsa),
            "the ack is an ECDSA signature by this server's key"
        );
    }

    #[tokio::test]
    async fn paused_account_returns_auth_error_for_unauthenticated_caller() {
        let storage = MockStorageBackend::new();
        let network = MockNetworkClient::new();
        let metadata = MockMetadataStore::new()
            .with_get(Ok(Some(paused_metadata("acc-paused", "0xc1".into()))));

        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata.clone()),
        );

        let params = PushDeltaParams {
            delta: DeltaObject {
                account_id: "acc-paused".to_string(),
                ..Default::default()
            },
            credentials: Credentials::signature(String::new(), String::new(), 0),
        };

        let err = push_delta(&state, params)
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

    // ------------------------------------------------------------------
    // Issue #17: per-account candidate queue admission.
    // ------------------------------------------------------------------

    fn candidate_mode_state(
        storage: MockStorageBackend,
        network: MockNetworkClient,
        metadata: MockMetadataStore,
        max_pending_candidates: usize,
    ) -> AppState {
        let mut state = create_test_app_state_with_mocks(
            Arc::new(storage),
            Arc::new(network),
            Arc::new(metadata),
        );
        state.canonicalization = Some(
            crate::canonicalization::CanonicalizationConfig::default()
                .with_max_pending_candidates_per_account(max_pending_candidates),
        );
        state
    }

    fn active_metadata(account_id: &str, signer_commitment: &str) -> AccountMetadata {
        AccountMetadata {
            account_id: account_id.to_string(),
            auth: Auth::MidenFalconRpo {
                cosigner_commitments: vec![signer_commitment.to_string()],
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: true,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        }
    }

    fn stored_state(account_id: &str, commitment: &str) -> crate::state_object::StateObject {
        crate::state_object::StateObject {
            account_id: account_id.to_string(),
            state_json: serde_json::json!({"step": 0}),
            commitment: commitment.to_string(),
            nonce: None,
            created_at: "2026-05-25T08:00:00Z".into(),
            updated_at: "2026-05-25T08:00:00Z".into(),
            auth_scheme: String::new(),
        }
    }

    fn queued(account_id: &str, nonce: u64, prev: &str, new: &str) -> DeltaObject {
        DeltaObject {
            account_id: account_id.to_string(),
            nonce,
            prev_commitment: prev.to_string(),
            new_commitment: Some(new.to_string()),
            delta_payload: crate::testing::helpers::create_test_delta_payload(account_id),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: crate::delta_object::DeltaStatus::candidate("2026-05-25T08:00:00Z".into()),
            metadata: None,
        }
    }

    fn request(account_id: &str, nonce: u64, prev: &str) -> DeltaObject {
        DeltaObject {
            account_id: account_id.to_string(),
            nonce,
            prev_commitment: prev.to_string(),
            new_commitment: None,
            delta_payload: crate::testing::helpers::create_test_delta_payload(account_id),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status: Default::default(),
            metadata: None,
        }
    }

    /// One queued candidate (nonce 1, base → 0xc1) on a canonical state
    /// at 0xbase; the request under test is applied against the mocks.
    async fn push_against_queue(
        max_pending_candidates: usize,
        queue: Vec<DeltaObject>,
        delta: DeltaObject,
    ) -> (
        Result<PushDeltaResult>,
        MockStorageBackend,
        MockNetworkClient,
    ) {
        push_against_queue_with(max_pending_candidates, queue, delta, |network| network).await
    }

    /// [`push_against_queue`] with extra canned network answers, for the
    /// checks that read the replayed tail.
    async fn push_against_queue_with(
        max_pending_candidates: usize,
        queue: Vec<DeltaObject>,
        delta: DeltaObject,
        configure_network: impl FnOnce(MockNetworkClient) -> MockNetworkClient,
    ) -> (
        Result<PushDeltaResult>,
        MockStorageBackend,
        MockNetworkClient,
    ) {
        let account_id = delta.account_id.clone();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        // Two canned state reads: the admission path re-reads the state
        // once when the queue does not chain, to tolerate a promotion
        // racing the request.
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(stored_state(&account_id, "0xbase")))
            .with_pull_state(Ok(stored_state(&account_id, "0xbase")))
            .with_pull_candidate_deltas(Ok(queue.clone()))
            .with_pull_candidate_deltas(Ok(queue))
            .with_pull_delta_proposal(Err("no matching proposal".to_string()))
            .with_submit_delta(Ok(()));
        // Responses pop LIFO: the new delta's application is queued
        // first, the queue replay (candidate 1) last.
        let network = configure_network(
            MockNetworkClient::new()
                .with_validate_credential(Ok(()))
                .with_verify_delta(Ok(()))
                .with_apply_delta(Ok((serde_json::json!({"step": 2}), "0xc2".to_string())))
                .with_apply_delta(Ok((serde_json::json!({"step": 1}), "0xc1".to_string()))),
        );
        let metadata = MockMetadataStore::new()
            .with_get(Ok(Some(active_metadata(&account_id, &signer_commitment))))
            .with_get(Ok(Some(active_metadata(&account_id, &signer_commitment))));
        let state = candidate_mode_state(
            storage.clone(),
            network.clone(),
            metadata,
            max_pending_candidates,
        );
        let result = push_delta(
            &state,
            PushDeltaParams {
                delta,
                credentials: Credentials::signature(
                    signer_pubkey,
                    signer_signature,
                    signer_timestamp,
                ),
            },
        )
        .await;
        (result, storage, network)
    }

    #[tokio::test]
    async fn chained_delta_extends_the_candidate_queue_tail() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, _) = push_against_queue(
            4,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xc1"),
        )
        .await;
        let result = result.expect("a delta chained from the tail is admitted");
        assert!(result.delta.status.is_candidate());
        assert_eq!(result.delta.prev_commitment, "0xc1");
        assert_eq!(
            result.delta.new_commitment.as_deref(),
            Some("0xc2"),
            "applied on the replayed tail state, not the canonical one"
        );
        let persisted = storage
            .get_submit_delta_calls()
            .pop()
            .expect("candidate persisted");
        assert_eq!(persisted.nonce, 2);
        assert!(persisted.status.is_candidate());
    }

    #[tokio::test]
    async fn competing_delta_is_refused_while_a_candidate_holds_its_base() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, network) = push_against_queue(
            4,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xbase"),
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
        assert_eq!(
            network.apply_delta_responses.lock().unwrap().len(),
            2,
            "refused before any reconstruction"
        );
    }

    #[tokio::test]
    async fn full_queue_refuses_a_correctly_chained_delta() {
        // Depth 1 is the historical single-candidate gate.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, _) = push_against_queue(
            1,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xc1"),
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
    }

    #[tokio::test]
    async fn chained_delta_must_extend_the_queue_in_nonce_order() {
        // A nonce at or below the tail's collides with a queued
        // candidate's slot: the same conflict the in-lock gate returns.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        for nonce in [4, 5] {
            let (result, storage, network) = push_against_queue(
                4,
                vec![queued(account_id, 5, "0xbase", "0xc1")],
                request(account_id, nonce, "0xc1"),
            )
            .await;
            assert!(
                matches!(result, Err(GuardianError::ConflictPendingDelta)),
                "nonce {nonce}: {result:?}"
            );
            assert!(storage.get_submit_delta_calls().is_empty());
            assert_eq!(
                network.apply_delta_responses.lock().unwrap().len(),
                2,
                "refused before any reconstruction"
            );
        }
    }

    fn applied(
        state_json: serde_json::Value,
        commitment: &str,
        nonce: u64,
    ) -> crate::network::AppliedState {
        crate::network::AppliedState {
            state_json,
            commitment: commitment.to_string(),
            nonce: Some(nonce),
            cosigners: Vec::new(),
            guardian_commitment: None,
        }
    }

    /// Network answers where the delta under test leaves the account at
    /// `nonce`, replacing the canned ones. Answers pop LIFO: the new
    /// delta's application first, the queued candidate's replay last.
    fn producing_nonce(nonce: u64) -> impl FnOnce(MockNetworkClient) -> MockNetworkClient {
        move |network| {
            network.apply_delta_responses.lock().unwrap().clear();
            network
                .with_applied_state(Ok(applied(serde_json::json!({"step": 2}), "0xc2", nonce)))
                .with_apply_delta(Ok((serde_json::json!({"step": 1}), "0xc1".to_string())))
        }
    }

    #[tokio::test]
    async fn chained_delta_labelled_with_another_nonce_is_refused() {
        // A timestamp label behind a queued candidate would sort past
        // every real nonce and become the tail. Waiting for the queue does
        // not fix a label, so it is an invalid delta, not a conflict.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        for label in [3, 1_791_279_079_000] {
            let (result, storage, _) = push_against_queue_with(
                4,
                vec![queued(account_id, 1, "0xbase", "0xc1")],
                request(account_id, label, "0xc1"),
                producing_nonce(2),
            )
            .await;
            assert!(
                matches!(&result, Err(GuardianError::InvalidDelta(message))
                    if message.contains(&format!("delta nonce {label} "))
                        && message.contains("account nonce 2 ")),
                "label {label}: {result:?}"
            );
            assert!(storage.get_submit_delta_calls().is_empty());
        }
    }

    #[tokio::test]
    async fn chained_delta_labelled_with_the_nonce_it_produces_is_admitted() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, _) = push_against_queue_with(
            4,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xc1"),
            producing_nonce(2),
        )
        .await;
        result.expect("a correctly labelled chained delta is admitted");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    /// Network answers for a delta on the canonical state, with nothing
    /// queued, that leaves the account at nonce 1.
    fn head_producing_nonce_one(network: MockNetworkClient) -> MockNetworkClient {
        network.apply_delta_responses.lock().unwrap().clear();
        network.with_applied_state(Ok(applied(serde_json::json!({"step": 1}), "0xc1", 1)))
    }

    #[tokio::test]
    async fn head_delta_labelled_with_another_nonce_is_refused() {
        // Issue #518: with nothing queued the label is checked too. A
        // timestamp (the TypeScript SDK's default through 0.18.0), a gap,
        // the base's own nonce, and labels past `i64::MAX`, which Postgres
        // would store as negative and sort first, are all refused.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        for label in [0, 2, 1_791_279_079_000, i64::MAX as u64 + 1, u64::MAX] {
            let (result, storage, _) = push_against_queue_with(
                4,
                Vec::new(),
                request(account_id, label, "0xbase"),
                head_producing_nonce_one,
            )
            .await;
            assert!(
                matches!(&result, Err(GuardianError::InvalidDelta(message))
                    if message.contains(&format!("delta nonce {label} "))
                        && message.contains("account nonce 1 ")),
                "label {label}: {result:?}"
            );
            assert!(
                storage.get_submit_delta_calls().is_empty(),
                "label {label}: nothing is stored"
            );
        }
    }

    #[tokio::test]
    async fn head_delta_labelled_with_the_nonce_it_produces_is_admitted() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, _) = push_against_queue_with(
            4,
            Vec::new(),
            request(account_id, 1, "0xbase"),
            head_producing_nonce_one,
        )
        .await;
        let result = result.expect("a correctly labelled head delta is admitted");
        assert_eq!(result.delta.nonce, 1);
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    #[tokio::test]
    async fn head_delta_label_is_checked_without_canonicalization() {
        // Optimistic mode writes the delta canonical at once, so the rule
        // holds there too, before the state or the delta row is written.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(account_id);
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(stored_state(account_id, "0xbase")))
            .with_pull_delta_proposal(Err("no matching proposal".to_string()))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));
        let network = head_producing_nonce_one(
            MockNetworkClient::new()
                .with_validate_credential(Ok(()))
                .with_verify_delta(Ok(())),
        );
        let metadata = MockMetadataStore::new()
            .with_get(Ok(Some(active_metadata(account_id, &signer_commitment))))
            .with_get(Ok(Some(active_metadata(account_id, &signer_commitment))));
        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network),
            Arc::new(metadata),
        );
        assert!(state.canonicalization.is_none(), "optimistic mode");
        let result = push_delta(
            &state,
            PushDeltaParams {
                delta: request(account_id, 1_791_279_079_000, "0xbase"),
                credentials: Credentials::signature(
                    signer_pubkey,
                    signer_signature,
                    signer_timestamp,
                ),
            },
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::InvalidDelta(_))),
            "{result:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
        assert!(storage.get_submit_state_calls().is_empty());
    }

    fn binding(signers: &[&str]) -> crate::network::AuthBinding {
        crate::network::AuthBinding {
            signers: signers
                .iter()
                .map(|s| crate::metadata::auth::ChainCosigner {
                    commitment: s.to_string(),
                    scheme: None,
                })
                .collect(),
            guardian: Some("0xguardian".to_string()),
            ..Default::default()
        }
    }

    /// Nothing chains behind a candidate that changes who may act on the
    /// account: the gate runs after the tail replay and before the delta
    /// itself is applied or stored. The decision matrix lives in
    /// `candidate_chain`; this proves the wiring.
    #[tokio::test]
    async fn delta_behind_a_signer_changing_candidate_is_refused() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, network) = push_against_queue_with(
            4,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xc1"),
            // Bindings pop LIFO: the canonical state is read first.
            |network| {
                network
                    .with_account_auth_binding(Ok(Some(binding(&["0xaa", "0xbb"]))))
                    .with_account_auth_binding(Ok(Some(binding(&["0xaa"]))))
            },
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
        assert_eq!(
            network.apply_delta_responses.lock().unwrap().len(),
            1,
            "refused on the replayed tail, before the delta itself is applied"
        );
    }

    #[tokio::test]
    async fn delta_behind_a_candidate_that_keeps_the_binding_is_admitted() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, _, _) = push_against_queue_with(
            4,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xc1"),
            |network| {
                network
                    .with_account_auth_binding(Ok(Some(binding(&["0xaa"]))))
                    .with_account_auth_binding(Ok(Some(binding(&["0xaa"]))))
            },
        )
        .await;
        let result = result.expect("an unchanged binding does not block the queue");
        assert_eq!(result.delta.new_commitment.as_deref(), Some("0xc2"));
    }

    #[tokio::test]
    async fn full_queue_is_a_conflict_whatever_the_base() {
        // Depth 1 with a candidate in flight behaves as before the queue
        // existed: the pending check came first, so an unknown base was a
        // conflict, never a commitment mismatch.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        for prev in ["0xzzz", "0xbase", "0xc1"] {
            let (result, storage, _) = push_against_queue(
                1,
                vec![queued(account_id, 1, "0xbase", "0xc1")],
                request(account_id, 2, prev),
            )
            .await;
            assert!(
                matches!(result, Err(GuardianError::ConflictPendingDelta)),
                "{prev}: {result:?}"
            );
            assert!(storage.get_submit_delta_calls().is_empty());
        }
    }

    #[tokio::test]
    async fn delta_on_the_tail_admitted_after_the_last_candidate_promotes_mid_request() {
        // The request read the state at 0xbase; the worker then promoted
        // the only queued candidate (state → 0xc1) before the queue read,
        // which came back empty. The delta builds on 0xc1, the real tail:
        // it must be admitted against the fresh state, not refused as
        // unrelated with the stale 0xbase as the commitment to resync to.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(account_id);
        let mut promoted = stored_state(account_id, "0xc1");
        promoted.state_json = serde_json::json!({"step": 1});
        // Reads pop LIFO: the request's first read sees 0xbase; the
        // commitment re-read peeks at, and the full re-read takes, 0xc1.
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(promoted))
            .with_pull_state(Ok(stored_state(account_id, "0xbase")))
            .with_pull_candidate_deltas(Ok(vec![]))
            .with_pull_candidate_deltas(Ok(vec![]))
            .with_pull_delta_proposal(Err("no matching proposal".to_string()))
            .with_submit_delta(Ok(()));
        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((serde_json::json!({"step": 2}), "0xc2".to_string())));
        let metadata = MockMetadataStore::new()
            .with_get(Ok(Some(active_metadata(account_id, &signer_commitment))))
            .with_get(Ok(Some(active_metadata(account_id, &signer_commitment))));
        let state = candidate_mode_state(storage.clone(), network, metadata, 4);
        let result = push_delta(
            &state,
            PushDeltaParams {
                delta: request(account_id, 2, "0xc1"),
                credentials: Credentials::signature(
                    signer_pubkey,
                    signer_signature,
                    signer_timestamp,
                ),
            },
        )
        .await
        .expect("the delta on the promoted tail is admitted");
        assert_eq!(result.delta.prev_commitment, "0xc1");
        assert_eq!(result.delta.new_commitment.as_deref(), Some("0xc2"));
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    #[tokio::test]
    async fn unknown_base_is_a_commitment_mismatch_against_the_canonical_state() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, _) = push_against_queue(
            4,
            vec![queued(account_id, 1, "0xbase", "0xc1")],
            request(account_id, 2, "0xzzz"),
        )
        .await;
        assert!(
            matches!(
                result,
                Err(GuardianError::CommitmentMismatch { ref expected, ref actual })
                    if expected == "0xbase" && actual == "0xzzz"
            ),
            "{result:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
    }

    #[tokio::test]
    async fn broken_queue_refuses_admission_until_the_worker_sweeps_it() {
        // The queued candidate does not chain from the canonical state
        // (its predecessor was parked): nothing can be admitted, not
        // even on the canonical base, until the orphan is swept.
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, storage, _) = push_against_queue(
            4,
            vec![queued(account_id, 2, "0xgone", "0xc2")],
            request(account_id, 3, "0xbase"),
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::ConflictPendingDelta)),
            "{result:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
    }

    #[tokio::test]
    async fn empty_queue_admits_the_canonical_base_only() {
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, _, _) = push_against_queue(4, vec![], request(account_id, 1, "0xc1")).await;
        assert!(
            matches!(
                result,
                Err(GuardianError::CommitmentMismatch { ref expected, .. }) if expected == "0xbase"
            ),
            "{result:?}"
        );
    }

    fn word_from_hex(value: &str) -> miden_protocol::Word {
        use miden_protocol::utils::serde::Deserializable;
        let bytes = hex::decode(value.trim_start_matches("0x")).expect("commitment hex");
        miden_protocol::Word::read_from_bytes(&bytes).expect("commitment word")
    }

    /// A multisig state whose approvers carry `approver_schemes` in the
    /// approver scheme map; an empty list leaves the map out.
    fn multisig_state(
        approver_commitments: &[String],
        approver_schemes: &[guardian_shared::SignatureScheme],
        threshold: u32,
        procedure_overrides: &[(miden_protocol::Word, u32)],
    ) -> serde_json::Value {
        use guardian_shared::ToJson;
        use miden_protocol::account::{
            Account, AccountId, AccountIdVersion, AccountStorage, AccountType, StorageMap,
            StorageMapKey, StorageSlot, StorageSlotName,
        };
        use miden_protocol::asset::AssetVault;
        use miden_standards::account::auth::AuthGuardedMultisig;

        fn slot_name(name: &str) -> StorageSlotName {
            StorageSlotName::new(name).expect("slot name")
        }

        let approvers: Vec<miden_protocol::Word> = approver_commitments
            .iter()
            .map(|commitment| word_from_hex(commitment))
            .collect();
        let signer_entries = approvers.iter().enumerate().map(|(index, pubkey)| {
            (
                StorageMapKey::new(miden_protocol::Word::from([index as u32, 0, 0, 0])),
                *pubkey,
            )
        });
        let mut slots = vec![
            StorageSlot::with_value(
                slot_name(AuthGuardedMultisig::threshold_config_slot().as_str()),
                miden_protocol::Word::from([threshold, approvers.len() as u32, 0, 0]),
            ),
            StorageSlot::with_map(
                slot_name(AuthGuardedMultisig::approver_public_keys_slot().as_str()),
                StorageMap::with_entries(signer_entries).expect("signer map"),
            ),
        ];
        if !approver_schemes.is_empty() {
            let entries = approver_schemes.iter().enumerate().map(|(index, scheme)| {
                (
                    StorageMapKey::new(miden_protocol::Word::from([index as u32, 0, 0, 0])),
                    miden_protocol::Word::from([scheme.auth_scheme_id() as u32, 0, 0, 0]),
                )
            });
            slots.push(StorageSlot::with_map(
                slot_name(AuthGuardedMultisig::approver_scheme_ids_slot().as_str()),
                StorageMap::with_entries(entries).expect("approver schemes"),
            ));
        }
        if !procedure_overrides.is_empty() {
            let entries = procedure_overrides.iter().map(|(root, threshold)| {
                (
                    StorageMapKey::new(*root),
                    miden_protocol::Word::from([*threshold, 0, 0, 0]),
                )
            });
            slots.push(StorageSlot::with_map(
                slot_name(AuthGuardedMultisig::procedure_thresholds_slot().as_str()),
                StorageMap::with_entries(entries).expect("procedure thresholds"),
            ));
        }
        let account_id = AccountId::dummy(
            [3u8; 15],
            AccountIdVersion::Version1,
            AccountType::Private,
            miden_protocol::account::AssetCallbackFlag::Disabled,
        );
        Account::new_existing(
            account_id,
            AssetVault::new(&[]).expect("vault"),
            AccountStorage::new(slots).expect("storage"),
            wallet_code(),
            miden_protocol::Felt::new_unchecked(1),
        )
        .to_json()
    }

    fn wallet_code() -> miden_protocol::account::AccountCode {
        use miden_protocol::testing::noop_auth_component::NoopAuthComponent;
        use miden_standards::account::wallets::BasicWallet;

        miden_protocol::account::AccountCode::from_components(&[
            NoopAuthComponent.into(),
            BasicWallet.into(),
        ])
        .expect("wallet code")
    }

    fn pushed_summary() -> miden_protocol::transaction::TransactionSummary {
        use guardian_shared::FromJson;
        miden_protocol::transaction::TransactionSummary::from_json(
            &crate::testing::helpers::create_test_delta_payload("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b"),
        )
        .expect("summary")
    }

    fn falcon_approval(
        signer: &crate::testing::helpers::TestSigner,
        summary: &miden_protocol::transaction::TransactionSummary,
    ) -> crate::delta_object::CosignerSignature {
        use crate::delta_object::ProposalSignature;
        crate::delta_object::CosignerSignature {
            signature: ProposalSignature::Falcon {
                signature: signer.sign_word(summary.to_commitment()),
            },
            timestamp: "2026-05-25T07:59:00Z".into(),
            signer_id: signer.commitment_hex.clone(),
        }
    }

    fn ecdsa_approval(
        signer: &crate::testing::helpers::TestEcdsaSigner,
        summary: &miden_protocol::transaction::TransactionSummary,
    ) -> crate::delta_object::CosignerSignature {
        use crate::delta_object::ProposalSignature;
        use guardian_shared::EcdsaMessageFormat;
        crate::delta_object::CosignerSignature {
            signature: ProposalSignature::Ecdsa {
                signature: signer.sign_word(summary.to_commitment()),
                public_key: Some(signer.pubkey_hex.clone()),
                message_format: EcdsaMessageFormat::Raw,
            },
            timestamp: "2026-05-25T07:59:00Z".into(),
            signer_id: signer.commitment_hex.clone(),
        }
    }

    enum ProposalLookup {
        Missing,
        Signatures(Vec<crate::delta_object::CosignerSignature>),
        NonPending,
        OtherSummary {
            tx_summary: serde_json::Value,
            signatures: Vec<crate::delta_object::CosignerSignature>,
        },
        Error(String),
    }

    fn pending_status(
        proposer_id: &str,
        cosigner_sigs: Vec<crate::delta_object::CosignerSignature>,
    ) -> crate::delta_object::DeltaStatus {
        crate::delta_object::DeltaStatus::Pending {
            timestamp: "2026-05-25T07:59:00Z".into(),
            proposer_id: proposer_id.to_string(),
            cosigner_sigs,
        }
    }

    fn stored_proposal(
        storage: MockStorageBackend,
        account_id: &str,
        prev_commitment: &str,
        tx_summary: &serde_json::Value,
        status: crate::delta_object::DeltaStatus,
    ) -> MockStorageBackend {
        storage.with_pull_delta_proposal(Ok(DeltaObject {
            account_id: account_id.to_string(),
            nonce: 1,
            prev_commitment: prev_commitment.to_string(),
            new_commitment: None,
            delta_payload: serde_json::json!({
                "tx_summary": tx_summary,
                "metadata": { "proposal_type": "p2id" },
                "signatures": [],
            }),
            ack_sig: String::new(),
            ack_pubkey: String::new(),
            ack_scheme: String::new(),
            status,
            metadata: None,
        }))
    }

    /// Which key signs the push request: the caller's wallet key, or a
    /// delegated signer holding a session granted by that wallet.
    #[derive(Clone, Copy)]
    enum RequestSigner {
        Wallet,
        Session,
    }

    /// Registers a live session for `signer_commitment` and returns
    /// credentials its delegated signer signs for `account_id`.
    async fn session_credentials(
        state: &AppState,
        signer_commitment: &str,
        account_id: &str,
    ) -> Credentials {
        use guardian_shared::auth_request_message::AuthRequestMessage;
        use guardian_shared::auth_request_payload::AuthRequestPayload;
        use guardian_shared::session_key::SessionKey;

        let session_key = SessionKey::generate();
        let now = state.clock.now();
        let secs = now.timestamp() as u64;
        state
            .miden_sessions
            .register(
                &session_key.public_key(),
                crate::session::MidenSession {
                    signer_commitment: signer_commitment.to_string(),
                    origin: String::new(),
                    guardian_commitment: state.ack.commitment(&SignatureScheme::Falcon),
                    network: state.dashboard.environment().to_string(),
                },
                secs,
                secs + 600,
                now,
            )
            .await
            .expect("session registers");
        let timestamp = now.timestamp_millis();
        let message = AuthRequestMessage::from_account_id_hex(
            account_id,
            timestamp,
            AuthRequestPayload::empty(),
        )
        .expect("valid account ID");
        let envelope = guardian_shared::session_request::SessionRequestEnvelope::new(
            guardian_shared::session_request::SessionTransport::Http,
            guardian_shared::session_request::SessionOperation::PushDelta,
            &message,
        );
        Credentials::signature(
            session_key.public_key_hex(),
            session_key.sign_bytes_hex(&envelope.to_bytes()),
            timestamp,
        )
        .with_auth_format(RequestAuthFormat::Session)
    }

    async fn push_on_multisig(
        approvers: &[String],
        threshold: u32,
        procedure_overrides: &[(miden_protocol::Word, u32)],
        lookup: ProposalLookup,
    ) -> (Result<PushDeltaResult>, MockStorageBackend) {
        push_on_multisig_with_schemes(approvers, &[], threshold, procedure_overrides, lookup).await
    }

    async fn push_on_multisig_with_schemes(
        approvers: &[String],
        approver_schemes: &[guardian_shared::SignatureScheme],
        threshold: u32,
        procedure_overrides: &[(miden_protocol::Word, u32)],
        lookup: ProposalLookup,
    ) -> (Result<PushDeltaResult>, MockStorageBackend) {
        push_on_multisig_signed_by(
            RequestSigner::Wallet,
            approvers,
            approver_schemes,
            threshold,
            procedure_overrides,
            lookup,
        )
        .await
    }

    async fn push_on_multisig_signed_by(
        request_signer: RequestSigner,
        approvers: &[String],
        approver_schemes: &[guardian_shared::SignatureScheme],
        threshold: u32,
        procedure_overrides: &[(miden_protocol::Word, u32)],
        lookup: ProposalLookup,
    ) -> (Result<PushDeltaResult>, MockStorageBackend) {
        push_on_multisig_gated_by(
            request_signer,
            approvers,
            approver_schemes,
            threshold,
            procedure_overrides,
            lookup,
            None,
        )
        .await
    }

    /// As `push_on_multisig_signed_by`, with `modules` evaluating the push.
    async fn push_on_multisig_gated_by(
        request_signer: RequestSigner,
        approvers: &[String],
        approver_schemes: &[guardian_shared::SignatureScheme],
        threshold: u32,
        procedure_overrides: &[(miden_protocol::Word, u32)],
        lookup: ProposalLookup,
        modules: Option<Arc<crate::modules::pipeline::ModulePipeline>>,
    ) -> (Result<PushDeltaResult>, MockStorageBackend) {
        let (result, storage, _network) = push_on_multisig_observed(
            request_signer,
            approvers,
            approver_schemes,
            threshold,
            procedure_overrides,
            lookup,
            modules,
        )
        .await;
        (result, storage)
    }

    async fn push_on_multisig_observed(
        request_signer: RequestSigner,
        approvers: &[String],
        approver_schemes: &[guardian_shared::SignatureScheme],
        threshold: u32,
        procedure_overrides: &[(miden_protocol::Word, u32)],
        lookup: ProposalLookup,
        modules: Option<Arc<crate::modules::pipeline::ModulePipeline>>,
    ) -> (
        Result<PushDeltaResult>,
        MockStorageBackend,
        MockNetworkClient,
    ) {
        use crate::delta_object::DeltaStatus;
        use crate::state_object::StateObject;
        use crate::testing::helpers::TestSigner;

        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let tx_summary = crate::testing::helpers::create_test_delta_payload(&account_id);
        let caller = TestSigner::new();
        let prev_commitment = "0xprev".to_string();
        let storage = MockStorageBackend::new().with_pull_state(Ok(StateObject {
            account_id: account_id.clone(),
            state_json: multisig_state(approvers, approver_schemes, threshold, procedure_overrides),
            commitment: prev_commitment.clone(),
            nonce: None,
            created_at: "2026-05-25T08:00:00Z".into(),
            updated_at: "2026-05-25T08:00:00Z".into(),
            auth_scheme: String::new(),
        }));
        let storage = match lookup {
            ProposalLookup::Missing => storage,
            ProposalLookup::Error(error) => storage.with_pull_delta_proposal(Err(error)),
            ProposalLookup::Signatures(cosigner_sigs) => stored_proposal(
                storage,
                &account_id,
                &prev_commitment,
                &tx_summary,
                pending_status(&caller.commitment_hex, cosigner_sigs),
            ),
            ProposalLookup::NonPending => stored_proposal(
                storage,
                &account_id,
                &prev_commitment,
                &tx_summary,
                DeltaStatus::Candidate {
                    timestamp: "2026-05-25T07:59:00Z".into(),
                    retry_count: 0,
                    divergence_count: 0,
                    abandon_requested_at: None,
                    abandon_confirm_count: 0,
                },
            ),
            ProposalLookup::OtherSummary {
                tx_summary: proposal_summary,
                signatures,
            } => stored_proposal(
                storage,
                &account_id,
                &prev_commitment,
                &proposal_summary,
                pending_status(&caller.commitment_hex, signatures),
            ),
        };
        let storage = storage
            .with_pull_deltas_after(Ok(Vec::new()))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));
        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((
                serde_json::json!({"new_state": true}),
                "0xnew_commitment".to_string(),
            )))
            .with_module_views(
                guardian_module_sdk::AccountView {
                    signer_commitments: approvers.to_vec(),
                    signer_schemes: approvers
                        .iter()
                        .map(|approver| (approver.clone(), "falcon".to_string()))
                        .collect(),
                    default_threshold: Some(threshold),
                    ..Default::default()
                },
                guardian_module_sdk::MidenTransaction::default(),
            );
        let metadata = MockMetadataStore::new().with_get(Ok(Some(AccountMetadata {
            account_id: account_id.clone(),
            auth: Auth::MidenFalconRpo {
                cosigner_commitments: vec![caller.commitment_hex.clone()],
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: false,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        })));
        let mut state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata),
        );
        state.modules = modules;
        let credentials = match request_signer {
            RequestSigner::Wallet => {
                let (signature, timestamp) = caller.sign(&account_id);
                Credentials::signature(caller.pubkey_hex, signature, timestamp)
            }
            RequestSigner::Session => {
                session_credentials(&state, &caller.commitment_hex, &account_id).await
            }
        };
        let result = push_delta(
            &state,
            PushDeltaParams {
                delta: DeltaObject {
                    account_id,
                    nonce: 1,
                    prev_commitment,
                    new_commitment: None,
                    delta_payload: tx_summary,
                    ack_sig: String::new(),
                    ack_pubkey: String::new(),
                    ack_scheme: String::new(),
                    status: DeltaStatus::default(),
                    metadata: None,
                },
                credentials,
            },
        )
        .await;
        (result, storage, network)
    }

    fn assert_not_committed(storage: &MockStorageBackend) {
        assert!(
            storage.get_submit_delta_calls().is_empty(),
            "a refused multisig push must not be stored"
        );
        assert!(
            storage.get_submit_state_calls().is_empty(),
            "a refused multisig push must not move account state"
        );
    }

    fn assert_refused(
        result: &Result<PushDeltaResult>,
        storage: &MockStorageBackend,
        expected_required: usize,
        expected_got: usize,
    ) {
        assert!(
            matches!(
                result,
                Err(GuardianError::InsufficientSignatures { required, got })
                    if *required == expected_required && *got == expected_got
            ),
            "{result:?}"
        );
        assert_not_committed(storage);
    }

    #[tokio::test]
    async fn multisig_push_without_a_proposal_is_rejected() {
        let approver = crate::testing::helpers::TestSigner::new();
        let (result, storage) =
            push_on_multisig(&[approver.commitment_hex], 1, &[], ProposalLookup::Missing).await;
        assert_refused(&result, &storage, 1, 0);
    }

    #[tokio::test]
    async fn multisig_push_below_the_threshold_is_rejected() {
        use crate::testing::helpers::TestSigner;

        let first = TestSigner::new();
        let second = TestSigner::new();
        let (result, storage) = push_on_multisig(
            &[first.commitment_hex.clone(), second.commitment_hex.clone()],
            2,
            &[],
            ProposalLookup::Signatures(vec![falcon_approval(&first, &pushed_summary())]),
        )
        .await;
        assert_refused(&result, &storage, 2, 1);
    }

    #[tokio::test]
    async fn multisig_push_at_the_falcon_threshold_is_acknowledged() {
        use crate::testing::helpers::TestSigner;

        let first = TestSigner::new();
        let second = TestSigner::new();
        let summary = pushed_summary();
        let (result, storage) = push_on_multisig(
            &[first.commitment_hex.clone(), second.commitment_hex.clone()],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&first, &summary),
                falcon_approval(&second, &summary),
            ]),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    #[tokio::test]
    async fn multisig_push_verifies_and_applies_on_the_account_its_gate_decoded() {
        use crate::testing::helpers::TestSigner;

        let first = TestSigner::new();
        let second = TestSigner::new();
        let summary = pushed_summary();
        let (result, _storage, network) = push_on_multisig_observed(
            RequestSigner::Wallet,
            &[first.commitment_hex.clone(), second.commitment_hex.clone()],
            &[],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&first, &summary),
                falcon_approval(&second, &summary),
            ]),
            None,
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            network
                .verify_and_apply_delta_to_account_calls
                .lock()
                .unwrap()
                .len(),
            1,
            "the tail the multisig gate decoded is the one verified and applied"
        );
        assert_eq!(
            *network.verify_and_apply_delta_json_calls.lock().unwrap(),
            0,
            "the tail is never decoded again from its JSON"
        );
    }

    #[tokio::test]
    async fn a_gated_multisig_push_builds_module_inputs_from_the_account_its_gate_decoded() {
        use crate::testing::helpers::TestSigner;

        let first = TestSigner::new();
        let second = TestSigner::new();
        let summary = pushed_summary();
        let (result, _storage, network) = push_on_multisig_observed(
            RequestSigner::Wallet,
            &[first.commitment_hex.clone(), second.commitment_hex.clone()],
            &[],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&first, &summary),
                falcon_approval(&second, &summary),
            ]),
            Some(crate::modules::testing::pipeline(vec![
                crate::modules::testing::instance(
                    "approvals",
                    &[HookName::BeforeTransactionApproved],
                    crate::modules::catalog::OnError::Deny,
                    crate::modules::testing::StubModule::allowing(),
                ),
            ])),
        )
        .await;
        let pushed = result.expect("an allowing module acknowledges the push");
        assert!(
            pushed.delta.metadata.is_some_and(|metadata| metadata
                .plain()
                .is_some_and(|metadata| metadata.modules.is_some())),
            "the approval is recorded"
        );
        assert_eq!(
            network
                .verify_and_apply_delta_to_account_calls
                .lock()
                .unwrap()
                .len(),
            1,
            "the account the gate decoded is the one applied and viewed"
        );
        assert_eq!(
            *network.verify_and_apply_delta_json_calls.lock().unwrap(),
            0,
            "the tail is never decoded again from its JSON"
        );
        assert_eq!(
            network
                .module_decodes
                .load(std::sync::atomic::Ordering::SeqCst),
            3
        );
    }

    #[tokio::test]
    async fn multisig_push_counts_a_verified_ecdsa_approver() {
        let approver = crate::testing::helpers::TestEcdsaSigner::new();
        let (result, storage) = push_on_multisig(
            std::slice::from_ref(&approver.commitment_hex),
            1,
            &[],
            ProposalLookup::Signatures(vec![ecdsa_approval(&approver, &pushed_summary())]),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    /// A mixed account's approvers are each counted under the scheme the
    /// state stores for them.
    #[tokio::test]
    async fn multisig_push_counts_mixed_approvers_under_their_stored_schemes() {
        use crate::testing::helpers::{TestEcdsaSigner, TestSigner};
        use guardian_shared::SignatureScheme;

        let falcon = TestSigner::new();
        let ecdsa = TestEcdsaSigner::new();
        let summary = pushed_summary();
        let (result, storage) = push_on_multisig_with_schemes(
            &[falcon.commitment_hex.clone(), ecdsa.commitment_hex.clone()],
            &[SignatureScheme::Falcon, SignatureScheme::Ecdsa],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&falcon, &summary),
                ecdsa_approval(&ecdsa, &summary),
            ]),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    /// An approval under another scheme than the state stores for its
    /// approver (an ECDSA key registered as Falcon) would be refused on
    /// chain, so it is not counted.
    #[tokio::test]
    async fn multisig_push_does_not_count_an_approval_under_the_wrong_scheme() {
        use crate::testing::helpers::{TestEcdsaSigner, TestSigner};
        use guardian_shared::SignatureScheme;

        let falcon = TestSigner::new();
        let ecdsa = TestEcdsaSigner::new();
        let summary = pushed_summary();
        let (result, storage) = push_on_multisig_with_schemes(
            &[falcon.commitment_hex.clone(), ecdsa.commitment_hex.clone()],
            &[SignatureScheme::Falcon, SignatureScheme::Falcon],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&falcon, &summary),
                ecdsa_approval(&ecdsa, &summary),
            ]),
        )
        .await;
        assert_refused(&result, &storage, 2, 1);
    }

    /// An approver the state's scheme map stores no scheme for can never
    /// sign on chain (an unsupported scheme id aborts), so its approval is
    /// not counted; only a state without the map counts on signatures.
    #[tokio::test]
    async fn multisig_push_does_not_count_an_approver_without_a_stored_scheme() {
        use crate::testing::helpers::{TestEcdsaSigner, TestSigner};
        use guardian_shared::SignatureScheme;

        let falcon = TestSigner::new();
        let ecdsa = TestEcdsaSigner::new();
        let summary = pushed_summary();
        let (result, storage) = push_on_multisig_with_schemes(
            &[falcon.commitment_hex.clone(), ecdsa.commitment_hex.clone()],
            &[SignatureScheme::Falcon],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&falcon, &summary),
                ecdsa_approval(&ecdsa, &summary),
            ]),
        )
        .await;
        assert_refused(&result, &storage, 2, 1);
    }

    #[tokio::test]
    async fn multisig_push_does_not_count_a_non_approver() {
        use crate::testing::helpers::TestSigner;

        let approver = TestSigner::new();
        let outsider = TestSigner::new();
        let (result, storage) = push_on_multisig(
            &[approver.commitment_hex],
            1,
            &[],
            ProposalLookup::Signatures(vec![falcon_approval(&outsider, &pushed_summary())]),
        )
        .await;
        assert_refused(&result, &storage, 1, 0);
    }

    #[tokio::test]
    async fn multisig_push_counts_each_approver_once() {
        let approver = crate::testing::helpers::TestSigner::new();
        let summary = pushed_summary();
        let other = crate::testing::helpers::TestSigner::new();
        let (result, storage) = push_on_multisig(
            &[approver.commitment_hex.clone(), other.commitment_hex],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&approver, &summary),
                falcon_approval(&approver, &summary),
            ]),
        )
        .await;
        assert_refused(&result, &storage, 2, 1);
    }

    #[tokio::test]
    async fn multisig_push_fails_closed_when_the_proposal_lookup_fails() {
        let approver = crate::testing::helpers::TestSigner::new();
        let (result, storage) = push_on_multisig(
            &[approver.commitment_hex],
            1,
            &[],
            ProposalLookup::Error("database unavailable".to_string()),
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::StorageError(_))),
            "{result:?}"
        );
        assert_not_committed(&storage);
    }

    /// The chain enforces the threshold of the procedures a transaction
    /// calls; the gate only asks for the fewest signatures any transaction
    /// on the account can need, so a lower override sets the floor for
    /// every push.
    #[tokio::test]
    async fn multisig_push_requires_the_lowest_threshold_the_account_permits() {
        use miden_standards::account::wallets::BasicWallet;

        let first = crate::testing::helpers::TestSigner::new();
        let second = crate::testing::helpers::TestSigner::new();
        let receive = BasicWallet::receive_asset_root().into();
        let (result, storage) = push_on_multisig(
            &[first.commitment_hex.clone(), second.commitment_hex],
            2,
            &[(receive, 1)],
            ProposalLookup::Signatures(vec![falcon_approval(&first, &pushed_summary())]),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    /// An override of zero is no override, on chain as in the gate.
    #[tokio::test]
    async fn multisig_push_ignores_a_zero_override() {
        use miden_standards::account::wallets::BasicWallet;

        let first = crate::testing::helpers::TestSigner::new();
        let second = crate::testing::helpers::TestSigner::new();
        let receive = BasicWallet::receive_asset_root().into();
        let (result, storage) = push_on_multisig(
            &[first.commitment_hex.clone(), second.commitment_hex],
            2,
            &[(receive, 0)],
            ProposalLookup::Signatures(vec![falcon_approval(&first, &pushed_summary())]),
        )
        .await;
        assert_refused(&result, &storage, 2, 1);
    }

    /// The chain skips the auth procedure and never calls a root the
    /// account code does not export, so overrides on either never lower
    /// the floor.
    #[tokio::test]
    async fn multisig_push_ignores_overrides_outside_the_callable_procedures() {
        let first = crate::testing::helpers::TestSigner::new();
        let second = crate::testing::helpers::TestSigner::new();
        let auth = (*wallet_code().procedures()[0].mast_root(), 1);
        let unknown = (miden_protocol::Word::from([7u32, 7, 7, 7]), 1);
        let (result, storage) = push_on_multisig(
            &[first.commitment_hex.clone(), second.commitment_hex],
            2,
            &[auth, unknown],
            ProposalLookup::Signatures(vec![falcon_approval(&first, &pushed_summary())]),
        )
        .await;
        assert_refused(&result, &storage, 2, 1);
    }

    /// An override above the default raises what some transactions need
    /// on chain, never the floor.
    #[tokio::test]
    async fn multisig_push_floor_never_exceeds_the_default() {
        use miden_standards::account::wallets::BasicWallet;

        let first = crate::testing::helpers::TestSigner::new();
        let second = crate::testing::helpers::TestSigner::new();
        let receive = BasicWallet::receive_asset_root().into();
        let (result, storage) = push_on_multisig(
            &[first.commitment_hex.clone(), second.commitment_hex],
            1,
            &[(receive, 2)],
            ProposalLookup::Signatures(vec![falcon_approval(&first, &pushed_summary())]),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    #[tokio::test]
    async fn multisig_push_rejects_a_proposal_for_a_different_summary() {
        use crate::testing::helpers::TestSigner;
        use guardian_shared::ToJson;
        use miden_protocol::account::{
            AccountCodePatch, AccountDelta, AccountId, AccountVaultDelta,
        };
        use miden_protocol::transaction::{
            InputNotes, RawOutputNotes, TransactionLogs, TransactionSummary,
            TransactionSummaryUserParams,
        };
        use miden_protocol::{Felt, Word, ZERO};

        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let approver = TestSigner::new();
        let delta = AccountDelta::new(
            AccountId::from_hex(account_id).expect("account id"),
            miden_protocol::account::AccountStoragePatch::default(),
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::ZERO,
        )
        .expect("delta");
        let other = TransactionSummary::new(
            delta,
            InputNotes::new(Vec::new()).unwrap(),
            RawOutputNotes::new(Vec::new()).unwrap(),
            miden_protocol::transaction::TransactionCodePatch::default(),
            miden_protocol::block::BlockNumber::from(1),
            Word::from([ZERO; 4]),
            0,
            TransactionSummaryUserParams::new([ZERO; 6]),
            TransactionLogs::default(),
        );
        let (result, storage) = push_on_multisig(
            std::slice::from_ref(&approver.commitment_hex),
            1,
            &[],
            ProposalLookup::OtherSummary {
                tx_summary: other.to_json(),
                signatures: vec![falcon_approval(&approver, &other)],
            },
        )
        .await;
        assert_ne!(other.to_commitment(), pushed_summary().to_commitment());
        assert_refused(&result, &storage, 1, 0);
    }

    #[tokio::test]
    async fn multisig_push_counts_no_signatures_on_a_non_pending_proposal() {
        let approver = crate::testing::helpers::TestSigner::new();
        let (result, storage) = push_on_multisig(
            std::slice::from_ref(&approver.commitment_hex),
            1,
            &[],
            ProposalLookup::NonPending,
        )
        .await;
        assert_refused(&result, &storage, 1, 0);
    }

    #[tokio::test]
    async fn multisig_push_rejects_a_zero_threshold() {
        let approver = crate::testing::helpers::TestSigner::new();
        let (result, storage) = push_on_multisig(
            std::slice::from_ref(&approver.commitment_hex),
            0,
            &[],
            ProposalLookup::Signatures(vec![falcon_approval(&approver, &pushed_summary())]),
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::InvalidDelta(_))),
            "{result:?}"
        );
        assert_not_committed(&storage);
    }

    /// A push onto a stored state, returning the network mock so a test can
    /// see which verify-and-apply path ran. `lookup_error` makes the
    /// matching-proposal lookup fail with that storage error.
    async fn push_onto(
        account_id: &str,
        state_json: serde_json::Value,
        signer: &crate::testing::helpers::TestSigner,
        request_signer: RequestSigner,
        lookup_error: Option<&str>,
    ) -> (Result<PushDeltaResult>, MockNetworkClient) {
        use crate::state_object::StateObject;
        use crate::testing::helpers::create_test_delta_payload;

        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(StateObject {
                account_id: account_id.to_string(),
                state_json,
                commitment: "0xprev".to_string(),
                nonce: None,
                created_at: "2026-05-25T08:00:00Z".into(),
                updated_at: "2026-05-25T08:00:00Z".into(),
                auth_scheme: String::new(),
            }))
            .with_pull_deltas_after(Ok(Vec::new()))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));
        let storage = match lookup_error {
            Some(error) => storage.with_pull_delta_proposal(Err(error.to_string())),
            None => storage,
        };
        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((
                serde_json::json!({"new_state": true}),
                "0xnew_commitment".to_string(),
            )));
        let metadata = MockMetadataStore::new().with_get(Ok(Some(active_metadata(
            account_id,
            &signer.commitment_hex,
        ))));
        let state = create_test_app_state_with_mocks(
            Arc::new(storage),
            Arc::new(network.clone()),
            Arc::new(metadata),
        );
        let credentials = match request_signer {
            RequestSigner::Wallet => {
                let (signature, timestamp) = signer.sign(account_id);
                Credentials::signature(signer.pubkey_hex.clone(), signature, timestamp)
            }
            RequestSigner::Session => {
                session_credentials(&state, &signer.commitment_hex, account_id).await
            }
        };
        let result = push_delta(
            &state,
            PushDeltaParams {
                delta: DeltaObject {
                    account_id: account_id.to_string(),
                    nonce: 1,
                    prev_commitment: "0xprev".to_string(),
                    delta_payload: create_test_delta_payload(account_id),
                    ..Default::default()
                },
                credentials,
            },
        )
        .await;
        (result, network)
    }

    fn decoded_path_calls(network: &MockNetworkClient) -> (Vec<String>, usize) {
        (
            network
                .verify_and_apply_delta_to_account_calls
                .lock()
                .unwrap()
                .clone(),
            *network.verify_and_apply_delta_json_calls.lock().unwrap(),
        )
    }

    fn single_key_account(
        signer: &crate::testing::helpers::TestSigner,
    ) -> miden_protocol::account::Account {
        use crate::testing::helpers::{build_single_key_account, word_from_commitment_hex};
        build_single_key_account(
            [7u8; 32],
            (
                word_from_commitment_hex(&signer.commitment_hex),
                guardian_shared::SignatureScheme::Falcon,
            ),
        )
    }

    #[tokio::test]
    async fn single_key_push_verifies_and_applies_on_the_account_it_decoded() {
        use guardian_shared::ToJson;

        let signer = crate::testing::helpers::TestSigner::new();
        let account = single_key_account(&signer);
        let account_id = account.id().to_hex();
        let (result, network) = push_onto(
            &account_id,
            account.to_json(),
            &signer,
            RequestSigner::Wallet,
            None,
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            decoded_path_calls(&network),
            (vec![account.to_commitment().to_hex()], 0),
            "the stored tail is decoded once and never again from its JSON"
        );
    }

    #[tokio::test]
    async fn single_key_push_is_not_blocked_by_a_failed_proposal_lookup() {
        use guardian_shared::ToJson;

        let signer = crate::testing::helpers::TestSigner::new();
        let account = single_key_account(&signer);
        let account_id = account.id().to_hex();
        let (result, _network) = push_onto(
            &account_id,
            account.to_json(),
            &signer,
            RequestSigner::Wallet,
            Some("connection reset"),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
    }

    #[tokio::test]
    async fn a_tail_that_does_not_decode_is_verified_and_applied_from_its_json() {
        let signer = crate::testing::helpers::TestSigner::new();
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, network) = push_onto(
            account_id,
            serde_json::json!({}),
            &signer,
            RequestSigner::Wallet,
            None,
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(decoded_path_calls(&network), (Vec::new(), 1));
    }

    #[tokio::test]
    async fn session_push_onto_a_tail_that_does_not_decode_requires_the_wallet() {
        let signer = crate::testing::helpers::TestSigner::new();
        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let (result, network) = push_onto(
            account_id,
            serde_json::json!({}),
            &signer,
            RequestSigner::Session,
            None,
        )
        .await;
        assert!(
            matches!(result, Err(GuardianError::WalletSignatureRequired)),
            "{result:?}"
        );
        assert_eq!(decoded_path_calls(&network), (Vec::new(), 0));
    }

    /// FR-009 of #219: an account stored before `/configure` required a
    /// multisig is acknowledged without cosigner approvals, so a delegated
    /// signer cannot push onto it.
    #[tokio::test]
    async fn session_push_onto_a_stored_non_multisig_account_requires_the_wallet() {
        use crate::state_object::StateObject;
        use crate::testing::helpers::{
            TestSigner, build_single_key_account, create_test_delta_payload,
            word_from_commitment_hex,
        };
        use guardian_shared::ToJson;

        let signer = TestSigner::new();
        let account = build_single_key_account(
            [7u8; 32],
            (
                word_from_commitment_hex(&signer.commitment_hex),
                guardian_shared::SignatureScheme::Falcon,
            ),
        );
        let account_id = account.id().to_hex();
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(StateObject {
                account_id: account_id.clone(),
                state_json: account.to_json(),
                commitment: "0xprev".to_string(),
                nonce: None,
                created_at: "2026-05-25T08:00:00Z".into(),
                updated_at: "2026-05-25T08:00:00Z".into(),
                auth_scheme: String::new(),
            }))
            .with_pull_deltas_after(Ok(Vec::new()));
        let metadata = MockMetadataStore::new().with_get(Ok(Some(active_metadata(
            &account_id,
            &signer.commitment_hex,
        ))));
        let state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(MockNetworkClient::new()),
            Arc::new(metadata),
        );
        let credentials = session_credentials(&state, &signer.commitment_hex, &account_id).await;

        let err = push_delta(
            &state,
            PushDeltaParams {
                delta: DeltaObject {
                    account_id: account_id.clone(),
                    nonce: 1,
                    prev_commitment: "0xprev".to_string(),
                    delta_payload: create_test_delta_payload(&account_id),
                    ..Default::default()
                },
                credentials,
            },
        )
        .await
        .expect_err("a session cannot push onto a non-multisig account");
        assert!(
            matches!(err, GuardianError::WalletSignatureRequired),
            "unexpected error: {err:?}"
        );
        assert_not_committed(&storage);
    }

    /// A delegated signer's push onto a multisig tail meets the same gate
    /// as the wallet's: without enough verified approvals it is refused.
    #[tokio::test]
    async fn session_push_onto_a_multisig_tail_needs_the_approvals() {
        use crate::testing::helpers::TestSigner;

        let approver = TestSigner::new();
        let (result, storage) = push_on_multisig_signed_by(
            RequestSigner::Session,
            std::slice::from_ref(&approver.commitment_hex),
            &[],
            1,
            &[],
            ProposalLookup::Missing,
        )
        .await;
        assert_refused(&result, &storage, 1, 0);
    }

    /// FR-009 of issue #219: once the proposal carries enough verified
    /// approvals, a delegated signer's push onto a multisig tail is
    /// acknowledged like the wallet's.
    #[tokio::test]
    async fn session_push_onto_an_approved_multisig_tail_is_acknowledged() {
        use crate::testing::helpers::TestSigner;

        let first = TestSigner::new();
        let second = TestSigner::new();
        let summary = pushed_summary();
        let (result, storage) = push_on_multisig_signed_by(
            RequestSigner::Session,
            &[first.commitment_hex.clone(), second.commitment_hex.clone()],
            &[],
            2,
            &[],
            ProposalLookup::Signatures(vec![
                falcon_approval(&first, &summary),
                falcon_approval(&second, &summary),
            ]),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    #[tokio::test]
    async fn modules_learn_whether_the_submitter_signed_through_a_session() {
        use crate::modules::testing::{StubModule, instance, pipeline};
        use crate::testing::helpers::TestSigner;

        for (request_signer, through_session) in [
            (RequestSigner::Wallet, false),
            (RequestSigner::Session, true),
        ] {
            let first = TestSigner::new();
            let second = TestSigner::new();
            let summary = pushed_summary();
            let module = StubModule::allowing();
            let (result, _) = push_on_multisig_gated_by(
                request_signer,
                &[first.commitment_hex.clone(), second.commitment_hex.clone()],
                &[],
                2,
                &[],
                ProposalLookup::Signatures(vec![
                    falcon_approval(&first, &summary),
                    falcon_approval(&second, &summary),
                ]),
                Some(pipeline(vec![instance(
                    "caps",
                    &[HookName::BeforeTransactionApproved],
                    crate::modules::catalog::OnError::Deny,
                    module.clone(),
                )])),
            )
            .await;
            assert!(result.is_ok(), "{result:?}");
            let request = module.last_request().expect("the module was called");
            assert_eq!(request.submitter_session, through_session);
            assert_eq!(request.network_id, "local");
        }
    }

    async fn push_with_modules(
        module: Arc<crate::modules::testing::StubModule>,
    ) -> (Result<PushDeltaResult>, MockStorageBackend, String) {
        push_with_modules_when(
            module,
            |_| Err("proposal not found".to_string()),
            crate::modules::catalog::OnError::Deny,
        )
        .await
    }

    /// `proposal` builds the proposal lookup's result from the account id.
    async fn push_with_modules_when(
        module: Arc<crate::modules::testing::StubModule>,
        proposal: impl FnOnce(&str) -> std::result::Result<DeltaObject, String>,
        on_error: crate::modules::catalog::OnError,
    ) -> (Result<PushDeltaResult>, MockStorageBackend, String) {
        push_through(
            crate::modules::testing::instance(
                "caps",
                &[HookName::BeforeTransactionApproved],
                on_error,
                module,
            ),
            guardian_module_sdk::MidenTransaction::default(),
            proposal,
        )
        .await
    }

    /// Pushes a delta whose decoded effect is `projection` to a Guardian running `module`.
    async fn push_through(
        module: crate::modules::registry::Instance,
        projection: guardian_module_sdk::MidenTransaction,
        proposal: impl FnOnce(&str) -> std::result::Result<DeltaObject, String>,
    ) -> (Result<PushDeltaResult>, MockStorageBackend, String) {
        let (result, storage, signer, _) = push_on(Some(module), projection, proposal).await;
        (result, storage, signer)
    }

    async fn push_on(
        module: Option<crate::modules::registry::Instance>,
        projection: guardian_module_sdk::MidenTransaction,
        proposal: impl FnOnce(&str) -> std::result::Result<DeltaObject, String>,
    ) -> (
        Result<PushDeltaResult>,
        MockStorageBackend,
        String,
        MockNetworkClient,
    ) {
        push_on_projected(module, Some(projection), proposal, None).await
    }

    /// [`push_on`] where the network decodes the transaction to `projection`, or fails to
    /// project it when `None`.
    async fn push_on_projected(
        module: Option<crate::modules::registry::Instance>,
        projection: Option<guardian_module_sdk::MidenTransaction>,
        proposal: impl FnOnce(&str) -> std::result::Result<DeltaObject, String>,
        auditor: Option<crate::testing::helpers::CapturingAuditor>,
    ) -> (
        Result<PushDeltaResult>,
        MockStorageBackend,
        String,
        MockNetworkClient,
    ) {
        use crate::delta_object::DeltaStatus;
        use crate::modules::testing::pipeline;
        use crate::state_object::StateObject;
        use crate::testing::helpers::create_test_delta_payload;

        let account_id = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string();
        let (signer_pubkey, signer_commitment, signer_signature, signer_timestamp) =
            crate::testing::helpers::generate_falcon_signature(&account_id);
        let storage = MockStorageBackend::new()
            .with_pull_state(Ok(StateObject {
                account_id: account_id.clone(),
                state_json: serde_json::json!({}),
                commitment: "0xprev".into(),
                nonce: None,
                created_at: "2026-05-25T08:00:00Z".into(),
                updated_at: "2026-05-25T08:00:00Z".into(),
                auth_scheme: String::new(),
            }))
            .with_pull_deltas_after(Ok(Vec::new()))
            .with_pull_delta_proposal(proposal(&account_id))
            .with_submit_state(Ok(()))
            .with_submit_delta(Ok(()));
        let network = MockNetworkClient::new()
            .with_validate_credential(Ok(()))
            .with_verify_delta(Ok(()))
            .with_apply_delta(Ok((
                serde_json::json!({"new_state": true}),
                "0xnew".to_string(),
            )))
            .with_module_views(
                guardian_module_sdk::AccountView {
                    signer_commitments: vec![signer_commitment.clone()],
                    ..Default::default()
                },
                projection.clone().unwrap_or_default(),
            );
        if projection.is_none() {
            *network.module_projection.lock().unwrap() = None;
        }
        let metadata = MockMetadataStore::new().with_get(Ok(Some(AccountMetadata {
            account_id: account_id.clone(),
            auth: Auth::MidenFalconRpo {
                cosigner_commitments: vec![signer_commitment.clone()],
            },
            network_config: crate::metadata::NetworkConfig::miden_default(),
            created_at: "2026-05-01T00:00:00Z".into(),
            updated_at: "2026-05-01T00:00:00Z".into(),
            has_pending_candidate: false,
            paused_at: None,
            paused_reason: None,
            released_at: None,
        })));
        let mut state = create_test_app_state_with_mocks(
            Arc::new(storage.clone()),
            Arc::new(network.clone()),
            Arc::new(metadata),
        );
        state.modules = module.map(|module| pipeline(vec![module]));
        if let Some(auditor) = auditor {
            state.auditor = Arc::new(auditor);
        }
        let params = PushDeltaParams {
            delta: DeltaObject {
                account_id: account_id.clone(),
                nonce: 1,
                prev_commitment: "0xprev".into(),
                new_commitment: None,
                delta_payload: create_test_delta_payload(&account_id),
                ack_sig: String::new(),
                ack_pubkey: String::new(),
                ack_scheme: String::new(),
                status: DeltaStatus::default(),
                metadata: None,
            },
            credentials: Credentials::signature(signer_pubkey, signer_signature, signer_timestamp),
        };
        (
            push_delta(&state, params).await,
            storage,
            signer_commitment,
            network,
        )
    }

    #[tokio::test]
    async fn without_modules_a_push_builds_no_view_or_projection_and_records_no_approval() {
        let (result, storage, _, network) =
            push_on(None, paying(5_000), stored_proposal_labelled("p2id")).await;
        let pushed = result.expect("acknowledged as before modules existed");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
        assert_eq!(
            network
                .module_decodes
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(pushed.delta.metadata.is_none_or(|metadata| {
            metadata
                .plain()
                .is_none_or(|metadata| metadata.modules.is_none())
        }));
        let (_, _, _, gated) = push_on(
            Some(cap_of_1000()),
            paying(500),
            stored_proposal_labelled("p2id"),
        )
        .await;
        assert_eq!(
            gated
                .module_decodes
                .load(std::sync::atomic::Ordering::SeqCst),
            3,
            "the same push with a module builds both views and the projection, once each"
        );
        let (_, _, _, elsewhere) = push_on(
            Some(crate::modules::testing::instance(
                "proposals-only",
                &[HookName::BeforeProposalCreated],
                crate::modules::catalog::OnError::Deny,
                crate::modules::testing::StubModule::allowing(),
            )),
            paying(500),
            stored_proposal_labelled("p2id"),
        )
        .await;
        assert_eq!(
            elsewhere
                .module_decodes
                .load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a module on another hook builds nothing for a push"
        );
    }

    /// A transaction the network cannot project for the modules is refused as unavailable, a
    /// retryable module refusal rather than a hard error of the push, and a fail-open instance
    /// does not let it through: the requester shapes the transaction.
    #[tokio::test]
    async fn a_transaction_that_cannot_be_projected_is_refused_even_by_a_fail_open_module() {
        let (refused, storage, _, _) = push_on_projected(
            Some(cap_of_1000()),
            None,
            stored_proposal_labelled("p2id"),
            None,
        )
        .await;
        assert!(
            matches!(refused, Err(GuardianError::ModuleUnavailable { .. })),
            "{refused:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());

        let mut lenient = cap_of_1000();
        lenient.config.on_error = crate::modules::catalog::OnError::Allow;
        let (still_refused, storage, _, _) =
            push_on_projected(Some(lenient), None, stored_proposal_labelled("p2id"), None).await;
        assert!(
            matches!(still_refused, Err(GuardianError::ModuleUnavailable { .. })),
            "{still_refused:?}"
        );
        assert!(storage.get_submit_delta_calls().is_empty());
    }

    const USDC: &str = "0x00000000000000000000000000aa00";

    fn cap_of_1000() -> crate::modules::registry::Instance {
        crate::modules::testing::instance_with_params(
            "caps",
            &[HookName::BeforeTransactionApproved],
            Arc::new(guardian_module_sdk::policies::SpendingLimit),
            serde_json::json!({ "max_per_transaction": { USDC: "1000" } }),
        )
    }

    fn paying(amount: u64) -> guardian_module_sdk::MidenTransaction {
        guardian_module_sdk::MidenTransaction {
            output_notes: vec![guardian_module_sdk::OutputNote {
                note_id: "0xnote".into(),
                assets: vec![guardian_module_sdk::Asset {
                    faucet_id: USDC.into(),
                    value: Some(guardian_module_sdk::proto::asset::Value::FungibleAmount(
                        amount.to_string(),
                    )),
                }],
                p2id_target: Some("0xrecipient".into()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn stored_proposal_labelled(
        proposal_type: &'static str,
    ) -> impl FnOnce(&str) -> std::result::Result<DeltaObject, String> {
        move |account_id| {
            Ok(DeltaObject {
                account_id: account_id.to_string(),
                nonce: 1,
                status: crate::delta_object::DeltaStatus::Pending {
                    timestamp: "2026-05-25T08:00:00Z".into(),
                    proposer_id: "0xproposer".into(),
                    cosigner_sigs: Vec::new(),
                },
                delta_payload: serde_json::json!({ "metadata": { "proposal_type": proposal_type } }),
                ..Default::default()
            })
        }
    }

    fn no_stored_proposal(_: &str) -> std::result::Result<DeltaObject, String> {
        Err("proposal not found".to_string())
    }

    fn assert_refused_by_the_cap(result: &Result<PushDeltaResult>, storage: &MockStorageBackend) {
        assert!(
            matches!(
                result,
                Err(GuardianError::ModuleDenied { module, reason_code, layer, .. })
                    if module == "caps" && reason_code == "amount_cap_exceeded" && layer == "global"
            ),
            "{result:?}"
        );
        assert!(
            storage.get_submit_delta_calls().is_empty(),
            "nothing signed or stored"
        );
    }

    #[tokio::test]
    async fn a_payment_under_a_mandatory_cap_is_acknowledged_as_without_modules() {
        let (result, storage, _) =
            push_through(cap_of_1000(), paying(500), stored_proposal_labelled("p2id")).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
    }

    #[tokio::test]
    async fn a_payment_over_a_mandatory_cap_is_refused_through_a_stored_proposal() {
        let (result, storage, _) = push_through(
            cap_of_1000(),
            paying(5_000),
            stored_proposal_labelled("p2id"),
        )
        .await;
        assert_refused_by_the_cap(&result, &storage);
    }

    #[tokio::test]
    async fn a_payment_over_a_mandatory_cap_signed_offline_is_refused_without_a_proposal() {
        let (result, storage, _) =
            push_through(cap_of_1000(), paying(5_000), no_stored_proposal).await;
        assert_refused_by_the_cap(&result, &storage);
    }

    #[tokio::test]
    async fn the_decision_follows_the_effect_not_the_proposal_label() {
        let (result, storage, _) = push_through(
            cap_of_1000(),
            paying(5_000),
            stored_proposal_labelled("change_threshold"),
        )
        .await;
        assert_refused_by_the_cap(&result, &storage);
    }

    #[tokio::test]
    async fn a_failed_proposal_lookup_is_a_module_failure_not_an_empty_proposer() {
        use crate::modules::catalog::OnError;
        let lookup_fails = |_: &str| Err("connection reset by peer".to_string());

        let module = crate::modules::testing::StubModule::allowing();
        let (result, storage, _) =
            push_with_modules_when(module.clone(), lookup_fails, OnError::Deny).await;
        assert!(matches!(
            result,
            Err(GuardianError::ModuleUnavailable { module }) if module.as_deref() == Some("caps")
        ));
        assert_eq!(
            module.calls(),
            0,
            "the module never sees a request without its proposer"
        );
        assert!(storage.get_submit_delta_calls().is_empty());

        let module = crate::modules::testing::StubModule::allowing();
        let (result, storage, _) =
            push_with_modules_when(module.clone(), lookup_fails, OnError::Allow).await;
        assert!(
            matches!(result, Err(GuardianError::ModuleUnavailable { .. })),
            "a request that cannot be built is refused even by a fail-open module: {result:?}"
        );
        assert_eq!(module.calls(), 0);
        assert!(storage.get_submit_delta_calls().is_empty());
    }

    #[tokio::test]
    async fn the_one_proposal_read_gives_modules_the_proposer() {
        use crate::delta_object::DeltaStatus;
        let module = crate::modules::testing::StubModule::allowing();
        let pending = |account_id: &str| {
            Ok(DeltaObject {
                account_id: account_id.to_string(),
                nonce: 1,
                status: DeltaStatus::Pending {
                    timestamp: "2026-05-25T08:00:00Z".into(),
                    proposer_id: "0xproposer".into(),
                    cosigner_sigs: Vec::new(),
                },
                delta_payload: serde_json::json!({ "metadata": { "proposal_type": "p2id" } }),
                ..Default::default()
            })
        };
        let (result, storage, _) = push_with_modules_when(
            module.clone(),
            pending,
            crate::modules::catalog::OnError::Deny,
        )
        .await;
        let pushed = result.expect("allowed push succeeds");
        assert_eq!(
            pushed
                .delta
                .metadata
                .and_then(|metadata| metadata
                    .plain()
                    .and_then(|metadata| metadata.modules.clone()))
                .map(|approval| approval.proposer),
            Some("0xproposer".to_string()),
            "the approval records the proposer the modules saw"
        );
        assert_eq!(
            storage.get_pull_delta_proposal_calls().len(),
            2,
            "one read for metadata and modules, one by the optimistic commit to delete the proposal"
        );
        let request = module.last_request().expect("module was called");
        match request.subject {
            Some(guardian_module_sdk::proto::hook_request::Subject::Transaction(subject)) => {
                assert_eq!(subject.proposer, "0xproposer");
            }
            other => panic!("unexpected subject {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_failure_let_through_at_approval_is_audited_when_the_guardian_signs() {
        use crate::modules::catalog::OnError;
        use crate::modules::testing::{Behaviour, StubModule};
        use crate::testing::helpers::CapturingAuditor;

        let auditor = CapturingAuditor::new();
        let (result, _, signer, _) = push_on_projected(
            Some(crate::modules::testing::instance(
                "caps",
                &[HookName::BeforeTransactionApproved],
                OnError::Allow,
                StubModule::new(Behaviour::Fail),
            )),
            Some(guardian_module_sdk::MidenTransaction::default()),
            |_| Err("proposal not found".to_string()),
            Some(auditor.clone()),
        )
        .await;
        result.expect("a fail-open module does not stop the push");
        let events = auditor.snapshot();
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        assert_eq!(event.action_kind, crate::audit::kinds::MODULES_FAILED_OPEN);
        assert_eq!(event.payload["hook"], "before_transaction_approved");
        assert_eq!(event.payload["submitter"], signer);
        assert_eq!(event.payload["nonce"], 1);
        assert_eq!(event.payload["failed_open"][0]["module_id"], "caps");
    }

    #[tokio::test]
    async fn module_denial_refuses_the_ack_and_stores_nothing() {
        let module = crate::modules::testing::StubModule::denying("amount_cap_exceeded");
        let (result, storage, _) = push_with_modules(module.clone()).await;
        assert!(matches!(
            result,
            Err(GuardianError::ModuleDenied { module, reason_code, .. })
                if module == "caps" && reason_code == "amount_cap_exceeded"
        ));
        assert!(storage.get_submit_delta_calls().is_empty());
        assert_eq!(module.calls(), 1);
    }

    #[tokio::test]
    async fn module_allow_acks_and_receives_the_submitter_and_views() {
        let module = crate::modules::testing::StubModule::allowing();
        let (result, storage, signer) = push_with_modules(module.clone()).await;
        let pushed = result.expect("allowed push succeeds");
        assert_eq!(storage.get_submit_delta_calls().len(), 1);
        let approval = pushed
            .delta
            .metadata
            .and_then(|metadata| {
                metadata
                    .plain()
                    .and_then(|metadata| metadata.modules.clone())
            })
            .expect("the approving module configuration is recorded");
        assert_eq!(approval.params_version, 0);
        assert_eq!(approval.proposer, "", "no stored proposal matched");
        assert!(approval.failed_open.is_empty());
        let request = module.last_request().expect("module was called");
        assert_eq!(request.submitter, signer);
        assert_eq!(approval.submitter, signer);
        let accounting_time = request.accounting_time.expect("accounting time is sent");
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(&approval.signed_at)
                .expect("signed_at is RFC 3339")
                .timestamp_nanos_opt(),
            Some(accounting_time.seconds * 1_000_000_000 + i64::from(accounting_time.nanos)),
            "signed_at is the accounting time the modules evaluated with"
        );
        let Some(guardian_module_sdk::proto::hook_request::Subject::Transaction(subject)) =
            &request.subject
        else {
            panic!("transaction subject expected");
        };
        assert!(
            subject.miden().is_some(),
            "the projection is tagged as Miden"
        );
        assert_eq!(
            subject.raw.as_ref().map(|raw| raw.encoding.as_str()),
            Some(guardian_module_sdk::RawTransaction::MIDEN_TRANSACTION_SUMMARY)
        );
        assert_eq!(request.after.unwrap().signer_commitments, vec![signer]);
        assert!(request.before.is_some());
    }
}
