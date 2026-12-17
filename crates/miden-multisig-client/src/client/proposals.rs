//! Proposal workflow operations for MultisigClient.
//!
//! This module handles listing, signing, executing, and creating proposals
//! via GUARDIAN (online mode).

use guardian_client::DeltaObject;
use guardian_shared::{ProposalSignature, ToJson};
use miden_client::transaction::TransactionRequest;
use miden_protocol::Word;

use super::{MultisigClient, ProposalResult};

/// A policy GUARDIAN applies to the account, as far as its operator discloses it.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// The operator-chosen module instance id.
    pub module_id: String,
    /// The points where it runs, for example `before_proposal_created`.
    pub hooks: Vec<String>,
    /// The operator's description of the rule.
    pub description: String,
    /// The rule's parameters, where the operator discloses them.
    pub params: Option<serde_json::Value>,
    /// This account's own stricter layer on the rule, where disclosed.
    pub account_layer: Option<serde_json::Value>,
}

/// Immediate outcome of an abandon request (issue #319).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbandonRequestState {
    /// The intent is recorded; GUARDIAN's worker resolves it after the
    /// abandon quarantine. Poll [`MultisigClient::abandon_status`].
    Pending,
    /// The abandon was already resolved; the account is released.
    Abandoned,
    /// GUARDIAN had already stopped verifying the candidate and released
    /// the account slot. Unlocked, but the on-chain outcome is still
    /// uncertain: background reconciliation may promote the delta to
    /// canonical until its retention TTL expires. Sync and check the
    /// chain before replacing it.
    Retained,
}

/// An abandon request as GUARDIAN recorded it: its immediate state and the
/// delta it abandoned, which [`MultisigClient::abandon_status`] polls for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbandonRequest {
    pub state: AbandonRequestState,
    /// The abandoned delta's `new_commitment`. Another delta can later take
    /// the same nonce (a GUARDIAN execution archives the abandoned one), so
    /// the nonce alone does not identify it.
    pub commitment: String,
}

/// Resolution of an abandon request, as observed via the delta feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbandonStatus {
    /// The delta is still a candidate; the quarantine is running. Also
    /// reported while another delta holds the nonce as a candidate.
    Waiting,
    /// The transaction landed after all; the delta canonicalized.
    Landed,
    /// The abandon completed; the delta is discarded as client-abandoned
    /// and the account is released. Also reported once another delta at
    /// the same nonce is canonical: the abandoned transaction can no
    /// longer land.
    Abandoned,
    /// GUARDIAN stopped verifying and released the account slot, but the
    /// on-chain outcome is still uncertain — "unlocked but unresolved",
    /// never to be read as "the transaction did not land". Background
    /// reconciliation may promote the delta to canonical until its
    /// retention TTL expires; sync and check the chain before replacing
    /// it.
    Retained,
    /// The delta is missing or in a state no abandon flow produces.
    Unexpected,
}
use crate::account::MultisigAccount;
use crate::error::{MultisigError, Result};
use crate::execution::{
    SignatureAdvice, SignatureInput, build_final_transaction_request, collect_signature_advice,
};
use crate::keystore::{proposal_public_key_hex, word_from_hex};
use crate::proposal::{Proposal, TransactionType, is_builtin_proposal_type};
use crate::transaction::{
    ProposalBuilder, ProposalCheck, ProposalDraft, ProposalOptions,
    deserialize_transaction_request, execute_for_summary_at_tip, proposal_auth_args, word_to_hex,
};

impl MultisigClient {
    async fn get_proposal(
        &mut self,
        account_id: &miden_protocol::account::AccountId,
        proposal_id: &str,
    ) -> Result<Proposal> {
        self.get_pinned_proposal(account_id, proposal_id)
            .await
            .map(|(proposal, _)| proposal)
    }

    /// Fetches a proposal together with the account state GUARDIAN pinned it
    /// to (the delta proposal's `prev_commitment`).
    async fn get_pinned_proposal(
        &mut self,
        account_id: &miden_protocol::account::AccountId,
        proposal_id: &str,
    ) -> Result<(Proposal, Word)> {
        let (raw_proposal, pinned_base) = self
            .get_raw_pinned_proposal(account_id, proposal_id)
            .await?;
        let mut proposal = Proposal::from(&raw_proposal)?;
        self.verify_proposal_summary_binding(&mut proposal).await?;
        self.known_proposals.record(*account_id, &proposal);
        Ok((proposal, pinned_base))
    }

    /// The state GUARDIAN pinned a stored proposal to, for a caller that
    /// already holds the proposal itself (an imported document).
    pub(super) async fn get_pinned_base(
        &mut self,
        account_id: &miden_protocol::account::AccountId,
        proposal_id: &str,
    ) -> Result<Word> {
        let (_, pinned_base) = self
            .get_raw_pinned_proposal(account_id, proposal_id)
            .await?;
        Ok(pinned_base)
    }

    async fn get_raw_pinned_proposal(
        &mut self,
        account_id: &miden_protocol::account::AccountId,
        proposal_id: &str,
    ) -> Result<(DeltaObject, Word)> {
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let response = guardian_client
            .get_delta_proposal(account_id, proposal_id)
            .await
            .map_err(|e| MultisigError::GuardianServer(format!("failed to get proposal: {}", e)))?;

        let raw_proposal = response
            .proposal
            .ok_or_else(|| MultisigError::ProposalNotFound(proposal_id.to_string()))?;
        Self::ensure_proposal_account_id(&raw_proposal.account_id, account_id)?;
        let pinned_base =
            word_from_hex(&raw_proposal.prev_commitment).map_err(MultisigError::HexDecode)?;
        Ok((raw_proposal, pinned_base))
    }

    /// Refuses to execute a proposal GUARDIAN pinned to a state other than
    /// the one this client holds, as the TypeScript SDK's
    /// `assertExecutesOnPinnedBase` does. The transaction executes on this
    /// client's own record of the account, and the execution push names that
    /// record as its base, so a proposal made for another state would run on
    /// a state its signers never approved it for: one pinned to a state the
    /// account has since left would apply its intent again, and one pinned
    /// to a queued candidate's post-state this client does not hold would
    /// land without that candidate.
    pub(super) fn ensure_executes_on_pinned_base(
        account: &MultisigAccount,
        proposal_id: &str,
        pinned_base: Word,
    ) -> Result<()> {
        let local = account.commitment();
        if local != pinned_base {
            return Err(MultisigError::ProposalBaseMismatch {
                proposal_id: proposal_id.to_string(),
                pinned: word_to_hex(&pinned_base),
                local: word_to_hex(&local),
            });
        }
        Ok(())
    }

    /// Whether the account has moved past a proposal: its nonce is at or below the account's,
    /// unless the account is there because this client recorded the proposal's transaction as
    /// pending, which is still in flight.
    async fn is_superseded(&self, proposal: &Proposal, current_nonce: u64) -> bool {
        proposal.nonce <= current_nonce
            && !matches!(
                self.pending_execution_transaction_id(&proposal.id).await,
                Ok(Some(_))
            )
    }

    /// Lists pending proposals for the current account.
    ///
    /// Proposals whose nonce is not above the committed account nonce are
    /// skipped: they have already been executed or superseded, but GUARDIAN may
    /// still report them pending until canonicalization prunes them. A proposal
    /// whose transaction this client recorded as pending stays listed while it
    /// is in flight.
    ///
    /// Every listed proposal's metadata is checked against its signed summary
    /// and the outcome is recorded in [`Proposal::verification`]. One that
    /// fails is still listed, so a single stale or corrupt proposal cannot
    /// hide the others (issue #462). `Failed { retryable: true }`
    /// means a transient node error, worth listing again; `retryable: false`
    /// means the proposal cannot be reproduced and must be re-proposed.
    /// Signing and executing re-verify and refuse a failed proposal. Only a
    /// verified proposal is held for
    /// [`request_guardian_execution`](Self::request_guardian_execution); a
    /// failed one is refused there as not held until a listing verifies it.
    ///
    /// # Errors
    ///
    /// Returns an error if any proposal from GUARDIAN cannot be parsed. This ensures
    /// malformed GUARDIAN payloads are surfaced rather than silently dropped.
    pub async fn list_proposals(&mut self) -> Result<Vec<Proposal>> {
        let (account_id, current_nonce) = {
            let account = self.require_account()?;
            (account.id(), account.nonce())
        };

        let mut guardian_client = self.create_authenticated_guardian_client().await?;

        let response = guardian_client
            .get_delta_proposals(&account_id)
            .await
            .map_err(|e| {
                MultisigError::GuardianServer(format!("failed to get proposals: {}", e))
            })?;

        let mut proposals = Vec::with_capacity(response.proposals.len());
        for delta in &response.proposals {
            Self::ensure_proposal_account_id(&delta.account_id, &account_id)?;
            let proposal = Proposal::from(delta)?;

            if self.is_superseded(&proposal, current_nonce).await {
                continue;
            }
            proposals.push(proposal);
        }

        self.sync_chain_before_verifying(&proposals).await;
        for proposal in &mut proposals {
            if self
                .verify_listed_proposal_summary_binding(proposal)
                .await
                .is_ok()
            {
                self.known_proposals.record(account_id, proposal);
            }
        }

        Ok(proposals)
    }

    /// Brings the Miden client to the chain tip once before a listing's
    /// proposals are re-executed: an execution loads foreign accounts, the
    /// fee faucet among them, at the store's sync height, which a node prunes
    /// about 50 blocks later. Best effort, so a node outage shows up on each
    /// proposal as a retryable verification failure instead of failing the
    /// listing.
    async fn sync_chain_before_verifying(&mut self, proposals: &[Proposal]) {
        if proposals.is_empty() {
            return;
        }
        if let Err(error) = crate::transaction::sync_chain(&mut self.miden_client).await {
            tracing::warn!(%error, "could not sync the Miden client before verifying proposals");
        }
    }

    /// [`MultisigClient::list_proposals`] variant for the recovery flow:
    /// per-proposal failures (a payload that does not parse, a summary
    /// binding that does not verify) are isolated as skip reasons instead of
    /// failing the whole listing, so one corrupt proposal cannot block
    /// recovering notes from the healthy ones. The strict listing stays the
    /// signing-path behavior, where a malformed proposal must surface loudly.
    /// GUARDIAN being unreachable still errors — there is nothing to isolate
    /// without a listing.
    ///
    /// Returns the parsed proposals plus `(identifier, reason)` pairs for
    /// the skipped ones.
    pub(crate) async fn list_proposals_isolating_failures(
        &mut self,
    ) -> Result<(Vec<Proposal>, Vec<(String, String)>)> {
        let (account_id, current_nonce) = {
            let account = self.require_account()?;
            (account.id(), account.nonce())
        };

        let mut guardian_client = self.create_authenticated_guardian_client().await?;

        let response = guardian_client
            .get_delta_proposals(&account_id)
            .await
            .map_err(|e| {
                MultisigError::GuardianServer(format!("failed to get proposals: {}", e))
            })?;

        let mut parsed = Vec::with_capacity(response.proposals.len());
        let mut skipped = Vec::new();
        for (position, delta) in response.proposals.iter().enumerate() {
            let identifier = format!("proposal at nonce {} (#{})", delta.nonce, position);
            if let Err(e) = Self::ensure_proposal_account_id(&delta.account_id, &account_id) {
                skipped.push((identifier, e.to_string()));
                continue;
            }
            let proposal = match Proposal::from(delta) {
                Ok(proposal) => proposal,
                Err(e) => {
                    skipped.push((identifier, format!("failed to parse proposal: {}", e)));
                    continue;
                }
            };

            if self.is_superseded(&proposal, current_nonce).await {
                continue;
            }
            parsed.push(proposal);
        }

        self.sync_chain_before_verifying(&parsed).await;
        let mut proposals = Vec::with_capacity(parsed.len());
        for mut proposal in parsed {
            if let Err(e) = self
                .verify_listed_proposal_summary_binding(&mut proposal)
                .await
            {
                skipped.push((
                    format!("proposal {}", proposal.id),
                    format!("summary binding failed verification: {}", e),
                ));
                continue;
            }
            self.known_proposals.record(account_id, &proposal);
            proposals.push(proposal);
        }

        Ok((proposals, skipped))
    }

    /// Signs a proposal with the user's key.
    pub async fn sign_proposal(&mut self, proposal_id: &str) -> Result<Proposal> {
        let account = self.require_account()?;

        // Check if user is a cosigner
        let user_commitment = self.key_manager.commitment();
        if !account.is_cosigner(&user_commitment) {
            return Err(MultisigError::NotCosigner);
        }
        self.ensure_key_scheme_matches(account)?;

        let account_id = account.id();
        // Verification re-executes the proposal at the store's sync height, so
        // bring it to the tip first (see `sync_chain_before_verifying`).
        crate::transaction::sync_chain(&mut self.miden_client).await?;
        let proposal = self.get_proposal(&account_id, proposal_id).await?;

        // Check if already signed
        if proposal.has_signed(&self.key_manager.commitment_hex()) {
            return Err(MultisigError::AlreadySigned);
        }

        // Sign the transaction summary commitment
        let tx_commitment = proposal.tx_summary.to_commitment();
        let signature_hex = self.key_manager.sign_word_hex(tx_commitment);

        // Build the ProposalSignature
        let signature = ProposalSignature::from_scheme(
            self.key_manager.scheme(),
            signature_hex,
            proposal_public_key_hex(self.key_manager.as_ref()),
        );

        // Push signature to GUARDIAN
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let sign_response = guardian_client
            .sign_delta_proposal(&account_id, proposal_id, signature)
            .await
            .map_err(|e| MultisigError::guardian("failed to sign proposal", e))?;

        let updated_raw = sign_response
            .delta
            .as_ref()
            .ok_or_else(|| MultisigError::ProposalNotFound(proposal_id.to_string()))?;
        Self::ensure_proposal_account_id(&updated_raw.account_id, &account_id)?;
        // GUARDIAN's response is a fresh payload: parse it and re-verify it, so
        // the returned proposal carries a real verification outcome (and is
        // actionable once the threshold is met) rather than `Unchecked`.
        let mut updated = Proposal::from(updated_raw)?;
        self.verify_proposal_summary_binding(&mut updated).await?;
        self.known_proposals.record(account_id, &updated);
        Ok(updated)
    }

    /// Executes a proposal when it has enough signatures.
    ///
    /// This will:
    /// 1. Sync with the Miden network to get latest chain state
    /// 2. Get the proposal and verify it has enough signatures
    /// 3. Push delta to GUARDIAN to get acknowledgment signature
    /// 4. Build the transaction with all cosigner signatures + GUARDIAN ack
    /// 5. Execute the transaction on-chain
    /// 6. Sync and update local account state
    ///
    /// A proposal whose nonce is not strictly above the committed account nonce
    /// is rejected: it has already been executed or superseded, and re-executing
    /// would double-apply the intent and corrupt the nonce/delta sequence
    /// GUARDIAN tracks for canonicalization.
    ///
    /// `SwitchGuardian` carries no GUARDIAN ack in the transaction itself (the
    /// switch happens later in `finalize_transaction`), but its delta is still
    /// pushed to the pre-switch GUARDIAN so it canonicalizes like any other
    /// proposal. That push is best-effort: an unreachable GUARDIAN must not block
    /// the switch, so the ack and any error are discarded. Before the switch
    /// executes, notes embedded in pending proposals are imported from the
    /// pre-switch GUARDIAN — equally best-effort, see
    /// [`MultisigClient::preserve_pre_switch_proposal_notes`].
    pub async fn execute_proposal(&mut self, proposal_id: &str) -> Result<()> {
        // Sync with the network before executing to ensure we have latest state
        self.sync().await?;

        let account = self.require_account()?.clone();
        let account_id = account.id();

        let (proposal, pinned_base) = self.get_pinned_proposal(&account_id, proposal_id).await?;

        if proposal.nonce <= account.nonce() {
            return Err(MultisigError::InvalidConfig(format!(
                "proposal nonce {} is not greater than the current account nonce {}; \
                 it has already been executed or superseded",
                proposal.nonce,
                account.nonce()
            )));
        }

        // Verify proposal is ready (has enough signatures)
        if !proposal.status.is_ready() {
            let (collected, required) = proposal.signature_counts();
            return Err(MultisigError::ProposalNotReady {
                collected,
                required,
            });
        }

        // Custom proposals (issue #266) have no per-type reconstruction recipe,
        // so the SDK cannot build/submit them. The integration executes them
        // with its own recipe using the advice from `prepare_custom_execution`.
        if matches!(proposal.transaction_type, TransactionType::Custom) {
            return Err(MultisigError::UnsupportedTransactionType(
                "custom proposals are executed by the integration; call \
                 prepare_custom_execution to get the cosigner + GUARDIAN advice"
                    .to_string(),
            ));
        }

        Self::ensure_executes_on_pinned_base(&account, proposal_id, pinned_base)?;

        self.assert_approval_not_expired(&proposal.id, &proposal.tx_summary)
            .await?;

        let tx_summary_commitment = proposal.tx_summary.to_commitment();
        let target_signers = proposal.target_signers(&account)?;

        let mut signature_inputs: Vec<SignatureInput> = proposal
            .signatures
            .into_iter()
            .map(|signature| SignatureInput {
                signer_commitment: signature.signer_commitment,
                signature_hex: signature.signature_hex,
                scheme: signature.scheme,
                public_key_hex: signature.public_key_hex,
                message_format: signature.message_format,
            })
            .collect();

        // Deduplicate by signer commitment
        signature_inputs.sort_by(|a, b| a.signer_commitment.cmp(&b.signer_commitment));
        signature_inputs.dedup_by(|a, b| a.signer_commitment == b.signer_commitment);

        // Build signature advice from cosigner signatures
        // Important: Use CURRENT account signers for validation, not proposal's new signers.
        // The on-chain MASM verifies signatures against the currently stored public keys.
        let approvers = account.verifiable_cosigners();
        let mut signature_advice = collect_signature_advice(
            signature_inputs,
            &approvers,
            tx_summary_commitment,
            Some(&proposal.tx_summary),
        )?;
        account.ensure_threshold_met(&proposal.transaction_type, signature_advice.len())?;

        if proposal.transaction_type.requires_guardian_ack() {
            // Get GUARDIAN ack signature and add to advice
            let guardian_advice = self
                .get_guardian_ack_signature(
                    &account,
                    proposal.nonce,
                    &proposal.tx_summary,
                    tx_summary_commitment,
                )
                .await?;
            signature_advice.push(guardian_advice);
        } else if matches!(
            proposal.transaction_type,
            TransactionType::SwitchGuardian { .. }
        ) {
            // Keyed on the type, not on "ack-less", so a future ack-less
            // transaction type does not inherit these switch-only side
            // effects. Both steps are best-effort against the old GUARDIAN;
            // the #417 import runs first, before anything switch-related
            // lands there and before the switch executes.
            let _ = self.preserve_pre_switch_proposal_notes().await;

            // Then push the delta to the pre-switch GUARDIAN so it
            // canonicalizes there and the account is released (issue #305).
            // Best-effort — an unreachable GUARDIAN must not block the switch —
            // but the outcome must be observable: a silently lost push leaves
            // the old GUARDIAN serving a released account (split-brain) with
            // nothing in any log to diagnose it by.
            if let Err(error) = self
                .get_guardian_ack_signature(
                    &account,
                    proposal.nonce,
                    &proposal.tx_summary,
                    tx_summary_commitment,
                )
                .await
            {
                tracing::warn!(
                    %error,
                    "best-effort SwitchGuardian delta push to the pre-switch \
                     GUARDIAN failed; it will keep serving this account until \
                     reconciliation"
                );
            }
        }

        let auth_args = proposal_auth_args(&self.miden_client, &proposal.tx_summary).await?;

        let final_tx_request = build_final_transaction_request(
            &self.miden_client,
            &proposal.transaction_type,
            &account,
            &auth_args,
            signature_advice,
            proposal.metadata.new_threshold,
            target_signers.as_deref(),
            crate::transaction::summary_expiration_delta(&proposal.tx_summary),
        )
        .await?;

        self.finalize_transaction(account_id, final_tx_request, &proposal.transaction_type)
            .await
    }

    /// Creates a proposal from a producer-built transaction the SDK does not
    /// model (issue #266 producer API). `transaction_request_bytes` is a serialized
    /// `TransactionRequest`; `proposal_type` is a free-form, non-empty label
    /// that MUST NOT collide with a built-in type. The integration keeps its own
    /// recipe to execute later via `prepare_custom_execution`.
    pub async fn propose_custom_transaction(
        &mut self,
        transaction_request_bytes: &[u8],
        proposal_type: &str,
    ) -> Result<Proposal> {
        let draft = self
            .draft_custom_transaction(transaction_request_bytes, proposal_type)
            .await?;
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let proposal = draft
            .push(&mut guardian_client, self.key_manager.as_ref())
            .await?;
        self.known_proposals
            .record(proposal.tx_summary.account_delta().id(), &proposal);
        Ok(proposal)
    }

    /// Asks GUARDIAN whether a custom transaction would be accepted as a proposal: it is built
    /// exactly as [`Self::propose_custom_transaction`] builds it, but nothing is stored. Mirrors
    /// [`Self::check_transaction`] for the transactions the SDK does not model.
    pub async fn check_custom_transaction(
        &mut self,
        transaction_request_bytes: &[u8],
        proposal_type: &str,
    ) -> Result<ProposalCheck> {
        let draft = self
            .draft_custom_transaction(transaction_request_bytes, proposal_type)
            .await?;
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        draft.check(&mut guardian_client).await
    }

    async fn draft_custom_transaction(
        &mut self,
        transaction_request_bytes: &[u8],
        proposal_type: &str,
    ) -> Result<ProposalDraft> {
        let proposal_type = proposal_type.trim().to_lowercase();
        if proposal_type.is_empty() {
            return Err(MultisigError::InvalidConfig(
                "proposal_type must not be empty".to_string(),
            ));
        }
        if !proposal_type
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(MultisigError::InvalidConfig(format!(
                "proposal_type '{}' must be lowercase snake_case ([a-z0-9_]): no spaces, hyphens, or other characters",
                proposal_type
            )));
        }
        if is_builtin_proposal_type(&proposal_type) {
            return Err(MultisigError::UnsupportedTransactionType(format!(
                "'{}' is a built-in proposal type; use the typed proposal API instead",
                proposal_type
            )));
        }

        let account = self.require_account()?.clone();
        self.ensure_key_scheme_matches(&account)?;
        let account_id = account.id();

        let tx_request = deserialize_transaction_request(transaction_request_bytes)?;
        let tx_summary =
            execute_for_summary_at_tip(&mut self.miden_client, account_id, tx_request).await?;

        let required_signatures = account.threshold()? as usize;

        let metadata = crate::proposal::ProposalMetadata {
            tx_summary_json: Some(tx_summary.to_json()),
            proposal_type: Some(proposal_type.to_string()),
            required_signatures: Some(required_signatures),
            signers: vec![self.key_manager.commitment_hex()],
            ..Default::default()
        };

        let payload = crate::payload::ProposalPayload::new(&tx_summary)
            .with_transaction_request(
                self.execution_mode
                    .attachment_of_bytes(transaction_request_bytes),
            )
            .with_custom_metadata(proposal_type.to_string())
            .with_required_signatures(required_signatures);

        let nonce = account.nonce() + 1;
        let payload = payload.with_base_commitment(account.commitment());
        let proposal = Proposal::new(tx_summary, nonce, TransactionType::Custom, metadata);
        Ok(ProposalDraft::new(proposal, payload))
    }

    /// Assembles the validated execution advice for a threshold-met custom
    /// proposal (issue #266 producer API): the cosigner signatures and the
    /// GUARDIAN acknowledgment, keyed for the transaction's advice map. The
    /// integration injects this into its own rebuilt transaction request
    /// (`request.advice_map_mut().extend(advice)`) and submits it via its own
    /// Miden client.
    ///
    /// `transaction_request_bytes` (the serialized transaction request) is used only to verify,
    /// before the acknowledgment is requested, that it reproduces the signed
    /// proposal commitment. On a not-ready proposal or a binding mismatch this
    /// fails before requesting the acknowledgment.
    pub async fn prepare_custom_execution(
        &mut self,
        proposal_id: &str,
        transaction_request_bytes: &[u8],
    ) -> Result<Vec<SignatureAdvice>> {
        self.sync().await?;
        let account = self.require_account()?.clone();
        let account_id = account.id();

        let (proposal, pinned_base) = self.get_pinned_proposal(&account_id, proposal_id).await?;

        if !matches!(proposal.transaction_type, TransactionType::Custom) {
            return Err(MultisigError::UnsupportedTransactionType(
                "prepare_custom_execution is only for custom proposals; use execute_proposal \
                 for built-in types"
                    .to_string(),
            ));
        }

        if !proposal.status.is_ready() {
            let (collected, required) = proposal.signature_counts();
            return Err(MultisigError::ProposalNotReady {
                collected,
                required,
            });
        }

        Self::ensure_executes_on_pinned_base(&account, proposal_id, pinned_base)?;

        let tx_summary_commitment = proposal.tx_summary.to_commitment();

        // Re-derive the summary at the tip: it binds the block the producer's
        // auth args name, which the request declares, so it reproduces at any
        // sync height at or past that block.
        let probe_request = deserialize_transaction_request(transaction_request_bytes)?;
        let derived_summary = crate::transaction::execute_for_summary_at_tip(
            &mut self.miden_client,
            account_id,
            probe_request,
        )
        .await?;
        let derived_commitment = derived_summary.to_commitment();
        if derived_commitment != tx_summary_commitment {
            return Err(MultisigError::InvalidConfig(format!(
                "transaction request does not match the signed proposal commitment \
                 (expected {}, got {})",
                word_to_hex(&tx_summary_commitment),
                word_to_hex(&derived_commitment)
            )));
        }

        self.assert_approval_not_expired(&proposal.id, &proposal.tx_summary)
            .await?;

        let mut signature_inputs: Vec<SignatureInput> = proposal
            .signatures
            .into_iter()
            .map(|signature| SignatureInput {
                signer_commitment: signature.signer_commitment,
                signature_hex: signature.signature_hex,
                scheme: signature.scheme,
                public_key_hex: signature.public_key_hex,
                message_format: signature.message_format,
            })
            .collect();
        signature_inputs.sort_by(|a, b| a.signer_commitment.cmp(&b.signer_commitment));
        signature_inputs.dedup_by(|a, b| a.signer_commitment == b.signer_commitment);

        let approvers = account.verifiable_cosigners();
        let mut signature_advice = collect_signature_advice(
            signature_inputs,
            &approvers,
            tx_summary_commitment,
            Some(&derived_summary),
        )?;

        if proposal.transaction_type.requires_guardian_ack() {
            let guardian_advice = self
                .get_guardian_ack_signature(
                    &account,
                    proposal.nonce,
                    &derived_summary,
                    tx_summary_commitment,
                )
                .await?;
            signature_advice.push(guardian_advice);
        }

        Ok(signature_advice)
    }

    /// Submits an integration-built transaction on-chain (issue #266 producer
    /// API). The caller injects the advice from `prepare_custom_execution` into
    /// its own transaction request (`request.advice_map_mut().extend(advice)`)
    /// and passes it here with the proposal id to finalize. The transaction is
    /// executed at the chain tip, so the request has to declare the block its
    /// auth args bind (attach them with [`crate::TransactionRequestBuilderExt`]).
    pub async fn submit_transaction(
        &mut self,
        proposal_id: &str,
        request: TransactionRequest,
    ) -> Result<()> {
        // Refresh local state first: the account may have advanced between
        // `prepare_custom_execution` and submit, and submitting against stale
        // state would reject an otherwise-valid request.
        self.sync().await?;
        let account_id = self.require_account()?.id();
        // Fetched for its binding check: a proposal GUARDIAN serves that does
        // not verify is not submitted.
        self.get_proposal(&account_id, proposal_id).await?;
        self.submit_transaction_at_tip(account_id, request).await?;
        let _ = self.miden_client.sync_state().await;
        Ok(())
    }

    /// Creates a proposal for a transaction.
    ///
    /// This is the primary API for creating multisig transaction proposals.
    /// It handles all transaction types through a unified interface.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use miden_multisig_client::TransactionType;
    ///
    /// // Add a new cosigner
    /// let proposal = client.propose_transaction(
    ///     TransactionType::add_cosigner(new_commitment)
    /// ).await?;
    ///
    /// // Remove a cosigner
    /// let proposal = client.propose_transaction(
    ///     TransactionType::RemoveCosigner { commitment }
    /// ).await?;
    /// ```
    pub async fn propose_transaction(
        &mut self,
        transaction_type: TransactionType,
    ) -> Result<Proposal> {
        self.propose_transaction_with_options(transaction_type, ProposalOptions::default())
            .await
    }

    /// Proposes a transaction with per-proposal settings, such as an approval
    /// expiration. See [`ProposalOptions`].
    pub async fn propose_transaction_with_options(
        &mut self,
        transaction_type: TransactionType,
        options: ProposalOptions,
    ) -> Result<Proposal> {
        // Sync with the network before executing transaction
        self.sync().await?;

        let account = self.require_account()?.clone();
        self.ensure_key_scheme_matches(&account)?;
        warn_on_override_dilution(&account, &transaction_type);
        let mut guardian_client = self.create_authenticated_guardian_client().await?;

        let node_rpc = self.node_rpc_client();
        let proposal = ProposalBuilder::new(transaction_type)
            .with_options(options)
            .with_execution_mode(self.execution_mode)
            .build(
                &mut self.miden_client,
                &node_rpc,
                &mut guardian_client,
                &account,
                self.key_manager.as_ref(),
            )
            .await?;
        self.known_proposals.record(account.id(), &proposal);
        Ok(proposal)
    }

    /// Asks GUARDIAN whether `transaction_type` would be accepted as a proposal: the
    /// transaction is built exactly as [`Self::propose_transaction`] builds it, but nothing is
    /// stored and no proposal slot is taken. A policy refusal is the same
    /// [`MultisigError::ModuleDenied`] creation returns. Advisory: approval still decides,
    /// and GUARDIAN rate limits checks per account and signer.
    pub async fn check_transaction(
        &mut self,
        transaction_type: TransactionType,
    ) -> Result<ProposalCheck> {
        self.check_transaction_with_options(transaction_type, ProposalOptions::default())
            .await
    }

    /// [`Self::check_transaction`] with per-proposal settings. See [`ProposalOptions`].
    pub async fn check_transaction_with_options(
        &mut self,
        transaction_type: TransactionType,
        options: ProposalOptions,
    ) -> Result<ProposalCheck> {
        self.sync().await?;
        let account = self.require_account()?.clone();
        self.ensure_key_scheme_matches(&account)?;
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let node_rpc = self.node_rpc_client();
        ProposalBuilder::new(transaction_type)
            .with_options(options)
            .with_execution_mode(self.execution_mode)
            .check(
                &mut self.miden_client,
                &node_rpc,
                &mut guardian_client,
                &account,
                self.key_manager.as_ref(),
            )
            .await
    }

    /// The policies GUARDIAN applies to this account, as far as its operator discloses them,
    /// in the order they are evaluated.
    pub async fn get_policies(&mut self) -> Result<Vec<Policy>> {
        let account_id = self.require_account()?.id();
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let response = guardian_client
            .get_policies(&account_id)
            .await
            .map_err(|e| MultisigError::guardian("failed to get policies", e))?;
        let json = |field: &str, text: Option<String>| -> Result<Option<serde_json::Value>> {
            text.map(|text| {
                serde_json::from_str(&text).map_err(|e| {
                    MultisigError::GuardianServer(format!("policy {field} is not JSON: {e}"))
                })
            })
            .transpose()
        };
        response
            .policies
            .into_iter()
            .map(|policy| {
                Ok(Policy {
                    params: json("params", policy.params)?,
                    account_layer: json("account_layer", policy.account_layer)?,
                    module_id: policy.module_id,
                    hooks: policy.hooks,
                    description: policy.description,
                })
            })
            .collect()
    }

    /// Proposes a transaction with automatic fallback to offline mode.
    ///
    /// First attempts to create the proposal via GUARDIAN. If GUARDIAN is unavailable
    /// (connection error), falls back to offline proposal creation only when
    /// the transaction supports GUARDIAN-less execution (`SwitchGuardian`).
    ///
    /// This is useful when you want to attempt online coordination but have a
    /// graceful fallback path for offline sharing.
    ///
    /// # Returns
    ///
    /// - `ProposalResult::Online(Proposal)` if GUARDIAN succeeded
    /// - `ProposalResult::Offline(ExportedProposal)` if GUARDIAN failed and transaction is `SwitchGuardian`
    ///
    /// # Example
    ///
    /// ```ignore
    /// use miden_multisig_client::{TransactionType, ProposalResult};
    ///
    /// let tx = TransactionType::switch_guardian("https://new-guardian.example.com", new_guardian_commitment);
    /// let result = client.propose_with_fallback(
    ///     tx
    /// ).await?;
    ///
    /// match result {
    ///     ProposalResult::Online(proposal) => {
    ///         println!("Proposal {} created on GUARDIAN", proposal.id);
    ///     }
    ///     ProposalResult::Offline(exported) => {
    ///         println!("GUARDIAN unavailable, share this file with cosigners:");
    ///         std::fs::write("proposal.json", exported.to_json()?)?;
    ///     }
    /// }
    /// ```
    pub async fn propose_with_fallback(
        &mut self,
        transaction_type: TransactionType,
    ) -> Result<ProposalResult> {
        // Try online first
        match self.propose_transaction(transaction_type.clone()).await {
            Ok(proposal) => Ok(ProposalResult::Online(Box::new(proposal))),
            Err(
                error @ (MultisigError::GuardianConnection(_)
                | MultisigError::GuardianServer(_)
                | MultisigError::GuardianProposalRefused { .. }
                | MultisigError::ModuleDenied { .. }
                | MultisigError::ModuleUnavailable { .. }),
            ) => {
                if transaction_type.supports_offline_execution() {
                    let exported = self.create_proposal_offline(transaction_type).await?;
                    Ok(ProposalResult::Offline(Box::new(exported)))
                } else {
                    Err(error)
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Requests abandonment of a pending canonicalization candidate whose
    /// transaction will never land on-chain (issue #319).
    ///
    /// Call this after an approved transaction died client-side (RPC
    /// submit failure, prover timeout, crash). The request records an
    /// abandon *intent* on GUARDIAN; the account stays locked until the
    /// guardian's canonicalization worker confirms over a short
    /// quarantine (typically well under a minute) that the transaction
    /// did not land, then releases the account. Poll [`Self::abandon_status`]
    /// with the returned commitment for the resolution.
    ///
    /// `nonce` pins the exact candidate to release; it is the nonce the
    /// proposal was pushed with (committed account nonce + 1).
    /// `proposal_id` names the proposal whose transaction is abandoned: a
    /// GUARDIAN execution can archive its delta and take the nonce, and
    /// the abandon then still answers for this proposal's transaction.
    /// Retries are idempotent and preserve the original request timestamp.
    ///
    /// # Errors
    ///
    /// Returns an error if the candidate's transaction actually landed
    /// on-chain (`GUARDIAN_CANDIDATE_LANDED` — the server will
    /// canonicalize it shortly), if no candidate exists at this nonce,
    /// or if GUARDIAN cannot be reached.
    pub async fn abandon_candidate(
        &mut self,
        nonce: u64,
        proposal_id: &str,
    ) -> Result<AbandonRequest> {
        let account_id = self.require_account()?.id();

        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let response = guardian_client
            .abandon_candidate(&account_id, nonce, proposal_id)
            .await
            .map_err(|e| {
                MultisigError::GuardianServer(format!("failed to abandon candidate: {}", e))
            })?;

        let state = match response.state.as_str() {
            "abandoned" => AbandonRequestState::Abandoned,
            "retained" => AbandonRequestState::Retained,
            _ => AbandonRequestState::Pending,
        };
        Ok(AbandonRequest {
            state,
            commitment: response.commitment,
        })
    }

    /// Polls GUARDIAN for the resolution of an abandon request made with
    /// [`Self::abandon_candidate`], identified by its nonce and the
    /// commitment that request returned ([`AbandonRequest::commitment`]).
    pub async fn abandon_status(&mut self, nonce: u64, commitment: &str) -> Result<AbandonStatus> {
        let account_id = self.require_account()?.id();

        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let response = match guardian_client.get_delta(&account_id, nonce).await {
            Ok(response) => response,
            // A missing delta is unexpected for an abandon in flight: the
            // worker preserves an abandoned delta as discarded history.
            Err(e) if e.to_string().to_lowercase().contains("not found") => {
                return Ok(AbandonStatus::Unexpected);
            }
            Err(e) => {
                return Err(MultisigError::GuardianServer(format!(
                    "failed to poll abandon status: {}",
                    e
                )));
            }
        };

        let Some(delta) = response.delta else {
            return Ok(AbandonStatus::Unexpected);
        };
        let Some(status) = &delta.status else {
            return Ok(AbandonStatus::Unexpected);
        };
        if !delta.new_commitment.eq_ignore_ascii_case(commitment) {
            return Ok(classify_successor_status(status));
        }

        Ok(classify_abandon_status(status))
    }
}

/// Maps a delta's wire status onto the abandon lifecycle.
fn classify_abandon_status(status: &guardian_client::DeltaStatus) -> AbandonStatus {
    use guardian_client::delta_status::Status as ProtoStatus;
    match status.status {
        Some(ProtoStatus::CandidateAt(_)) => AbandonStatus::Waiting,
        Some(ProtoStatus::CanonicalAt(_)) => AbandonStatus::Landed,
        Some(ProtoStatus::DiscardedAt(_)) if status.discard_reason == "client_abandoned" => {
            AbandonStatus::Abandoned
        }
        // A retained delta no longer holds the account's candidate slot,
        // but its on-chain outcome is still uncertain: distinct from
        // `Abandoned`, which would wrongly imply the transaction
        // definitively did not land.
        Some(ProtoStatus::RetainedAt(_)) => AbandonStatus::Retained,
        _ => AbandonStatus::Unexpected,
    }
}

/// Maps the status of another delta that took the abandoned delta's nonce.
/// Once it is canonical the abandoned transaction can no longer land; while
/// it is a candidate the nonce is still contested.
fn classify_successor_status(status: &guardian_client::DeltaStatus) -> AbandonStatus {
    use guardian_client::delta_status::Status as ProtoStatus;
    match status.status {
        Some(ProtoStatus::CanonicalAt(_)) => AbandonStatus::Abandoned,
        Some(ProtoStatus::CandidateAt(_)) => AbandonStatus::Waiting,
        _ => AbandonStatus::Unexpected,
    }
}

/// Warns when a signer-set-growing transaction would dilute per-procedure
/// threshold overrides. Overrides are absolute signature counts and the
/// on-chain update never re-scales them, so growth silently lowers every
/// override's effective signing ratio; the fix is raising the override via
/// `update_procedure_threshold` alongside the growth.
fn warn_on_override_dilution(
    account: &crate::account::MultisigAccount,
    transaction_type: &TransactionType,
) {
    let current = account.cosigner_commitments().len() as u32;
    let Some(target) = transaction_type.target_signer_count(current) else {
        return;
    };
    let Ok(diluted) = account.overrides_diluted_by_signer_growth(target) else {
        return;
    };
    for (procedure, threshold) in diluted {
        tracing::warn!(
            %procedure,
            threshold,
            current_signers = current,
            target_signers = target,
            "growing the signer set dilutes this procedure threshold override \
             ({threshold}-of-{current} becomes {threshold}-of-{target}); consider raising it \
             via update_procedure_threshold alongside the signer update"
        );
    }
}

#[cfg(test)]
mod tests {
    use guardian_client::DeltaObject;
    use guardian_shared::ToJson;
    use miden_protocol::account::AccountCodePatch;
    use miden_protocol::account::AccountId;
    use miden_protocol::account::AccountStoragePatch;
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionSummary, TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word, ZERO};

    use super::{AbandonStatus, classify_abandon_status, classify_successor_status};
    use crate::error::{MultisigError, Result};
    use crate::proposal::Proposal;

    fn create_test_tx_summary(account_id: &str, seed: u64) -> TransactionSummary {
        let account_id = AccountId::from_hex(account_id).expect("valid account id");
        let account_delta = AccountDelta::new(
            account_id,
            AccountStoragePatch::default(),
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::ZERO,
        )
        .expect("valid delta");

        TransactionSummary::new(
            account_delta,
            InputNotes::new(Vec::new()).expect("empty input notes"),
            RawOutputNotes::new(Vec::new()).expect("empty output notes"),
            miden_protocol::block::BlockNumber::from(0),
            Word::default(),
            0,
            TransactionSummaryUserParams::new([
                ZERO,
                ZERO,
                Felt::new_unchecked(seed),
                ZERO,
                ZERO,
                ZERO,
            ]),
        )
    }

    fn proposal_delta(
        account_id: &str,
        nonce: u64,
        new_commitment: &str,
        seed: u64,
    ) -> DeltaObject {
        let payload = serde_json::json!({
            "tx_summary": create_test_tx_summary(account_id, seed).to_json(),
            "signatures": [],
            "metadata": {
                "proposal_type": "switch_guardian",
                "required_signatures": 1,
                "new_guardian_pubkey": "0x0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20",
                "new_guardian_endpoint": "http://new-guardian.example.com"
            }
        });

        DeltaObject {
            account_id: account_id.to_string(),
            nonce,
            prev_commitment: "0x000".to_string(),
            delta_payload: serde_json::to_string(&payload).expect("payload serialization"),
            new_commitment: new_commitment.to_string(),
            ack_sig: String::new(),
            ack_pubkey: None,
            ack_scheme: None,
            candidate_at: String::new(),
            canonical_at: None,
            discarded_at: None,
            status: None,
        }
    }

    #[test]
    fn inline_iteration_selects_by_unique_id_when_nonce_collides() {
        let same_nonce = 42;
        let delta_a = proposal_delta("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b", same_nonce, "0xaaa", 1);
        let delta_b = proposal_delta("0x7c7c7c7c7c7c7c017c7c7c7c7c7c7c", same_nonce, "0xbbb", 2);

        let target = Proposal::from(&delta_b).expect("proposal parses");

        let proposals = [delta_a, delta_b.clone()];
        let mut matched: Option<(&DeltaObject, Proposal)> = None;
        for raw_proposal in &proposals {
            let parsed = Proposal::from(raw_proposal).expect("parses");
            if parsed.id == target.id {
                matched = Some((raw_proposal, parsed));
            }
        }
        let (raw, parsed) = matched.expect("proposal should be found");

        assert_eq!(parsed.id, target.id);
        assert_eq!(parsed.nonce, same_nonce);
        assert_eq!(raw.new_commitment, delta_b.new_commitment);
    }

    #[test]
    fn inline_iteration_rejects_duplicate_ids() {
        let delta = proposal_delta("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b", 42, "0xaaa", 1);
        let proposal_id = Proposal::from(&delta).expect("proposal parses").id;

        let mut matched: Option<(&DeltaObject, Proposal)> = None;
        let err = (&[delta.clone(), delta] as &[DeltaObject])
            .iter()
            .try_for_each(|raw_proposal| -> Result<()> {
                let parsed = Proposal::from(raw_proposal)?;
                if parsed.id == proposal_id {
                    if matched.is_some() {
                        return Err(MultisigError::InvalidConfig(format!(
                            "multiple proposals returned with the same ID {}",
                            proposal_id
                        )));
                    }
                    matched = Some((raw_proposal, parsed));
                }
                Ok(())
            })
            .expect_err("duplicate ids should fail");

        match err {
            MultisigError::InvalidConfig(message) => {
                assert!(message.contains("multiple proposals returned with the same ID"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn abandon_status_classifies_every_wire_status() {
        use guardian_client::DeltaStatus;
        use guardian_client::delta_status::Status as ProtoStatus;

        let status = |status: Option<ProtoStatus>, discard_reason: &str| DeltaStatus {
            status,
            discard_reason: discard_reason.to_string(),
            retain_reason: String::new(),
        };

        let ts = "2026-07-28T00:00:00Z".to_string();
        assert_eq!(
            classify_abandon_status(&status(Some(ProtoStatus::CandidateAt(ts.clone())), "")),
            AbandonStatus::Waiting
        );
        assert_eq!(
            classify_abandon_status(&status(Some(ProtoStatus::CanonicalAt(ts.clone())), "")),
            AbandonStatus::Landed
        );
        assert_eq!(
            classify_abandon_status(&status(
                Some(ProtoStatus::DiscardedAt(ts.clone())),
                "client_abandoned"
            )),
            AbandonStatus::Abandoned
        );
        // A retained delta has released the account but its outcome is
        // still uncertain: "unlocked but unresolved", never `Abandoned`.
        assert_eq!(
            classify_abandon_status(&status(Some(ProtoStatus::RetainedAt(ts.clone())), "")),
            AbandonStatus::Retained
        );
        assert_eq!(
            classify_abandon_status(&status(Some(ProtoStatus::DiscardedAt(ts)), "")),
            AbandonStatus::Unexpected
        );
        assert_eq!(
            classify_abandon_status(&status(None, "")),
            AbandonStatus::Unexpected
        );
    }

    #[test]
    fn abandon_status_classifies_a_successor_at_the_nonce() {
        use guardian_client::DeltaStatus;
        use guardian_client::delta_status::Status as ProtoStatus;

        let status = |status: Option<ProtoStatus>| DeltaStatus {
            status,
            discard_reason: String::new(),
            retain_reason: String::new(),
        };

        let ts = "2026-07-28T00:00:00Z".to_string();
        assert_eq!(
            classify_successor_status(&status(Some(ProtoStatus::CanonicalAt(ts.clone())))),
            AbandonStatus::Abandoned
        );
        assert_eq!(
            classify_successor_status(&status(Some(ProtoStatus::CandidateAt(ts.clone())))),
            AbandonStatus::Waiting
        );
        assert_eq!(
            classify_successor_status(&status(Some(ProtoStatus::RetainedAt(ts.clone())))),
            AbandonStatus::Unexpected
        );
        assert_eq!(
            classify_successor_status(&status(Some(ProtoStatus::DiscardedAt(ts)))),
            AbandonStatus::Unexpected
        );
    }
}
