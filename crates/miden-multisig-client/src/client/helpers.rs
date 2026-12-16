//! Internal helper functions for GUARDIAN client interactions.

use crate::guardian_endpoint::verify_endpoint_commitment;
use guardian_client::GuardianClient;
#[cfg(test)]
use guardian_shared::FromJson;
use guardian_shared::SignatureScheme;
use guardian_shared::ToJson;
use miden_client::account::Account;
use miden_client::rpc::domain::account::GetAccountRequest;
use miden_client::rpc::{GrpcError, RpcError};
use miden_client::transaction::{TransactionRequest, TransactionSummary};
use miden_protocol::Word;
use miden_protocol::account::AccountId;
use miden_protocol::utils::serde::Serializable;

use super::{MultisigClient, UntrackedSubmission};
use crate::account::MultisigAccount;
use crate::builder::create_miden_client;
use crate::error::{MultisigError, Result, error_chain};
use crate::execution::build_final_transaction_request;
use crate::keystore::word_from_hex;
use crate::proposal::{Proposal, ProposalVerification, TransactionType};
use crate::transaction::word_to_hex;
use crate::transaction::{proposal_auth_args, summary_approval_expiration_block_num, summary_salt};

/// True for note-less storage-config transactions, whose post-submit state miden-client persists
/// incorrectly for private accounts, so local state must be rebuilt from the proven delta instead.
fn rebuilds_local_state_from_delta(transaction_type: &TransactionType) -> bool {
    match transaction_type {
        TransactionType::AddCosigner { .. }
        | TransactionType::RemoveCosigner { .. }
        | TransactionType::UpdateSigners { .. }
        | TransactionType::UpdateProcedureThreshold { .. }
        | TransactionType::SwitchGuardian { .. } => true,
        TransactionType::P2ID { .. }
        | TransactionType::ConsumeNotes { .. }
        | TransactionType::Custom => false,
    }
}

impl MultisigClient {
    /// Creates a GUARDIAN client (unauthenticated).
    pub(crate) async fn create_guardian_client(&self) -> Result<GuardianClient> {
        GuardianClient::connect(&self.guardian_endpoint)
            .await
            .map_err(|e| MultisigError::GuardianConnection(e.to_string()))
    }

    /// Creates an authenticated GUARDIAN client that shares this client's
    /// Guardian session, if one is active.
    pub(crate) async fn create_authenticated_guardian_client(&self) -> Result<GuardianClient> {
        let client = self.create_guardian_client().await?;
        Ok(client
            .with_signer(self.key_manager.clone())
            .with_session_slot(self.guardian_session.clone()))
    }

    pub(crate) async fn get_on_chain_account_commitment(
        &self,
        account_id: AccountId,
    ) -> Result<Word> {
        let rpc_client = self.node_rpc_client();
        let (_, proof) = rpc_client
            .get_account(GetAccountRequest::new(account_id))
            .await
            .map_err(|e| match e {
                RpcError::RequestError {
                    error_kind: GrpcError::NotFound,
                    ..
                } => {
                    MultisigError::MidenClient(format!("account {} not found on chain", account_id))
                }
                other => MultisigError::miden_rpc_with_context(
                    format!("failed to fetch on-chain commitment for account {account_id}"),
                    other,
                ),
            })?;

        Ok(proof.account_witness().state_commitment())
    }

    pub(crate) async fn try_get_on_chain_account_commitment(
        &self,
        account_id: AccountId,
    ) -> Result<Option<Word>> {
        let rpc_client = self.node_rpc_client();
        match rpc_client
            .get_account(GetAccountRequest::new(account_id))
            .await
        {
            Ok((_, proof)) => {
                let commitment = proof.account_witness().state_commitment();
                if commitment == Word::default() {
                    Ok(None)
                } else {
                    Ok(Some(commitment))
                }
            }
            Err(RpcError::RequestError {
                error_kind: GrpcError::NotFound,
                ..
            }) => Ok(None),
            Err(e) => Err(MultisigError::miden_rpc_with_context(
                format!("failed to fetch on-chain commitment for account {account_id}"),
                e,
            )),
        }
    }

    /// Returns a reference to the current account, or error if none loaded.
    pub(crate) fn require_account(&self) -> Result<&MultisigAccount> {
        self.account
            .as_ref()
            .ok_or_else(|| MultisigError::MissingConfig("no account loaded".to_string()))
    }

    pub(crate) fn ensure_proposal_account_id(
        proposal_account_id: &str,
        expected_account_id: &AccountId,
    ) -> Result<()> {
        if proposal_account_id.eq_ignore_ascii_case(&expected_account_id.to_string()) {
            return Ok(());
        }

        Err(MultisigError::InvalidConfig(format!(
            "proposal is for account {} instead of {}",
            proposal_account_id, expected_account_id
        )))
    }

    /// Refuses to propose or sign for an account that stores this client's
    /// key under another scheme than the key's own, or under none it
    /// supports: the approval could not verify on chain, GUARDIAN refuses
    /// it, and execution would not count it. A client that is not a cosigner
    /// is left to the checks that refuse it.
    pub(crate) fn ensure_key_scheme_matches(&self, account: &MultisigAccount) -> Result<()> {
        let own = self.key_manager.commitment();
        if !account.is_cosigner(&own) {
            return Ok(());
        }
        let key = self.key_manager.scheme();
        match account.cosigner_scheme(&own) {
            Some(stored) if stored == key => Ok(()),
            stored => Err(MultisigError::KeySchemeMismatch {
                commitment: word_to_hex(&own),
                key,
                stored,
            }),
        }
    }

    /// Gets the GUARDIAN acknowledgment signature for a transaction.
    ///
    /// This pushes the delta to GUARDIAN and retrieves the server's signature.
    pub(crate) async fn get_guardian_ack_signature(
        &mut self,
        account: &MultisigAccount,
        nonce: u64,
        tx_summary: &TransactionSummary,
        tx_summary_commitment: Word,
    ) -> Result<crate::execution::SignatureAdvice> {
        let account_id = account.id();
        let prev_commitment = format!(
            "0x{}",
            hex::encode(Serializable::to_bytes(&account.commitment()))
        );

        // Push delta to GUARDIAN to get acknowledgment signature
        let mut guardian_client = self.create_authenticated_guardian_client().await?;
        let delta_payload = tx_summary.to_json();

        let push_response = guardian_client
            .push_delta(&account_id, nonce, &prev_commitment, &delta_payload)
            .await
            .map_err(|e| MultisigError::guardian("failed to push delta", e))?;

        // Get GUARDIAN ack signature
        let ack_sig = push_response.ack_sig.ok_or_else(|| {
            MultisigError::GuardianServer(
                "GUARDIAN did not return acknowledgment signature".to_string(),
            )
        })?;
        let ack_scheme = push_response
            .delta
            .as_ref()
            .and_then(|delta| delta.ack_scheme.as_deref())
            .ok_or_else(|| {
                MultisigError::GuardianServer(
                    "GUARDIAN did not return acknowledgment scheme".to_string(),
                )
            })
            .and_then(|ack_scheme| {
                SignatureScheme::from(ack_scheme).map_err(MultisigError::GuardianServer)
            })?;

        let (guardian_commitment_hex, raw_pubkey) = guardian_client
            .get_pubkey(Some(ack_scheme.as_str()))
            .await
            .map_err(|e| {
                MultisigError::GuardianServer(format!("failed to get GUARDIAN commitment: {}", e))
            })?;

        let guardian_commitment =
            word_from_hex(&guardian_commitment_hex).map_err(MultisigError::HexDecode)?;
        let expected_guardian_commitment = account.guardian_commitment()?;
        if guardian_commitment != expected_guardian_commitment {
            return Err(MultisigError::GuardianServer(format!(
                "GUARDIAN public key commitment {} does not match account commitment {}",
                word_to_hex(&guardian_commitment),
                word_to_hex(&expected_guardian_commitment)
            )));
        }

        let ack_signature = ack_scheme
            .parse_signature_hex(&ack_sig)
            .map_err(MultisigError::Signature)?;
        ack_scheme
            .build_signature_advice_entry(
                guardian_commitment,
                tx_summary_commitment,
                &ack_signature,
                push_response
                    .delta
                    .as_ref()
                    .and_then(|delta| delta.ack_pubkey.as_deref())
                    .or(raw_pubkey.as_deref()),
            )
            .map_err(MultisigError::Signature)
    }

    /// Verifies that a proposal's metadata reconstructs the same tx_summary
    /// commitment, and records the outcome on the proposal: `Verified`, or
    /// `Failed` with the message and whether the failure looked transient.
    /// Returns the error as well, so strict callers keep failing closed and
    /// listings can keep going with the outcome recorded.
    pub(crate) async fn verify_proposal_summary_binding(
        &mut self,
        proposal: &mut Proposal,
    ) -> Result<()> {
        self.record_proposal_summary_binding(proposal, true).await
    }

    /// [`Self::verify_proposal_summary_binding`] for a listing, which synced
    /// the chain once before verifying its proposals: a proposal bound to a
    /// block above that height fails as retryable at once rather than costing
    /// another sync per proposal.
    pub(crate) async fn verify_listed_proposal_summary_binding(
        &mut self,
        proposal: &mut Proposal,
    ) -> Result<()> {
        self.record_proposal_summary_binding(proposal, false).await
    }

    async fn record_proposal_summary_binding(
        &mut self,
        proposal: &mut Proposal,
        sync_to_bound_block: bool,
    ) -> Result<()> {
        let outcome = self
            .check_proposal_summary_binding(proposal, sync_to_bound_block)
            .await;
        proposal.verification = match &outcome {
            Ok(()) => ProposalVerification::Verified,
            Err(e) => ProposalVerification::Failed {
                retryable: crate::rpc::is_transient_multisig_error(e)
                    || crate::transaction::is_stale_chain_error(e),
                message: e.to_string(),
            },
        };
        outcome
    }

    async fn check_proposal_summary_binding(
        &mut self,
        proposal: &Proposal,
        sync_to_bound_block: bool,
    ) -> Result<()> {
        let tx_summary_commitment = proposal.tx_summary.to_commitment();

        let proposal_id_commitment = word_to_hex(&tx_summary_commitment);
        if !proposal.id.eq_ignore_ascii_case(&proposal_id_commitment) {
            return Err(MultisigError::InvalidConfig(format!(
                "proposal id {} does not match tx_summary commitment {}",
                proposal.id, proposal_id_commitment
            )));
        }

        // The bound block needs no check of its own: the summary commitment
        // covers its number and commitment, and the kernel authenticates that
        // block under the tip, so only a rebuild at it reproduces the signed
        // summary. `bound_block_num` is unsigned and TypeScript custom
        // producers rebuild with it, so both SDKs refuse one that disagrees.
        let bound_block = proposal.tx_summary.block_number();
        if let Some(declared) = proposal.metadata.bound_block_num
            && declared != bound_block.as_u32()
        {
            return Err(MultisigError::BoundBlockMismatch {
                proposal_id: proposal.id.clone(),
                declared,
                bound: bound_block,
            });
        }

        // Custom proposal types (issue #266) have no per-type reconstruction
        // recipe; the id ↔ tx_summary commitment match above is the only
        // available integrity guarantee for an opaque proposal. Guard the one
        // piece of transport metadata that gates readiness: a malformed payload
        // must not declare fewer required signatures than the account threshold,
        // or it could mark a custom proposal ready with too few cosigners.
        if matches!(proposal.transaction_type, TransactionType::Custom) {
            let account_threshold = self.require_account()?.threshold()? as usize;
            let declared = proposal
                .metadata
                .required_signatures
                .unwrap_or(account_threshold);
            if declared < account_threshold {
                return Err(MultisigError::InvalidConfig(format!(
                    "custom proposal {} declares {} required signatures, below the account threshold {}",
                    proposal.id, declared, account_threshold
                )));
            }
            return Ok(());
        }

        let account = self.require_account()?.clone();
        let salt = proposal.metadata.salt()?;
        if summary_salt(&proposal.tx_summary) != salt {
            return Err(MultisigError::InvalidConfig(format!(
                "proposal {} metadata salt does not match the salt bound into its tx_summary",
                proposal.id
            )));
        }
        let target_signers = proposal.target_signers(&account)?;
        if self
            .pending_execution_transaction_id(&proposal.id)
            .await
            .ok()
            .flatten()
            .is_some()
        {
            return Ok(());
        }
        // The rebuild reads the chain's fee faucet from the synced protocol
        // configuration and executes at the tip, so the store has to have
        // synced to the block the summary binds; a cosigner that has only
        // just pulled the account has not.
        if sync_to_bound_block {
            crate::transaction::sync_to_block(&mut self.miden_client, bound_block).await?;
        } else {
            let synced = self.miden_client.get_sync_height().await.map_err(|e| {
                MultisigError::miden_client_with_context("failed to read the sync height", e)
            })?;
            if synced < bound_block {
                return Err(MultisigError::ChainBehindBoundBlock {
                    synced,
                    bound_block_num: bound_block,
                });
            }
        }
        let auth_args = proposal_auth_args(&self.miden_client, &proposal.tx_summary).await?;

        // A consume-notes summary commits to *authenticated* consumption
        // (see `ensure_notes_authenticated`), which miden-client decides
        // from this store alone. Put the store in that mode before the
        // rebuild, or a cosigner that never held these notes reproduces a
        // different commitment (issue #409).
        if let TransactionType::ConsumeNotes {
            metadata_version: Some(crate::proposal::CONSUME_NOTES_METADATA_VERSION_V2),
            notes,
            ..
        } = &proposal.transaction_type
        {
            let decoded = notes
                .iter()
                .map(crate::proposal::SerializedNote::to_note)
                .collect::<Result<Vec<_>>>()?;
            let node_rpc = self.node_rpc_client();
            crate::transaction::ensure_notes_authenticated(
                &mut self.miden_client,
                &node_rpc,
                &decoded,
            )
            .await?;
        }

        let tx_request = build_final_transaction_request(
            &self.miden_client,
            &proposal.transaction_type,
            &account,
            &auth_args,
            Vec::new(),
            proposal.metadata.new_threshold,
            target_signers.as_deref(),
            crate::transaction::summary_expiration_delta(&proposal.tx_summary),
        )
        .await?;

        let reconstructed = crate::transaction::execute_for_summary_at_tip(
            &mut self.miden_client,
            account.id(),
            tx_request,
        )
        .await?;

        if reconstructed.to_commitment() != tx_summary_commitment {
            return Err(MultisigError::InvalidConfig(format!(
                "proposal {} metadata does not match tx_summary",
                proposal.id
            )));
        }

        Ok(())
    }

    /// An expired approval aborts in the auth procedure only at execution.
    /// The summary carries the deadline, so callers check it against the sync
    /// height before assembling advice or requesting the GUARDIAN ack.
    pub(crate) async fn assert_approval_not_expired(
        &self,
        proposal_id: &str,
        summary: &TransactionSummary,
    ) -> Result<()> {
        let Some(expiration) = summary_approval_expiration_block_num(summary) else {
            return Ok(());
        };
        let sync_height = self.miden_client.get_sync_height().await.map_err(|e| {
            MultisigError::miden_client_with_context("failed to read the sync height", e)
        })?;
        if sync_height >= expiration {
            return Err(MultisigError::InvalidConfig(format!(
                "proposal {proposal_id} approval expired at block {expiration}; the chain is at \
                 block {sync_height}, so the collected signatures no longer authorize it"
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn proposal_id_from_delta_payload(delta_payload: &str) -> Result<String> {
        let payload_json: serde_json::Value = serde_json::from_str(delta_payload).map_err(|e| {
            MultisigError::InvalidConfig(format!("failed to parse proposal delta payload: {}", e))
        })?;
        let tx_summary_json = payload_json.get("tx_summary").ok_or_else(|| {
            MultisigError::InvalidConfig("missing tx_summary in delta payload".to_string())
        })?;
        let tx_summary = TransactionSummary::from_json(tx_summary_json).map_err(|e| {
            MultisigError::InvalidConfig(format!("failed to parse tx_summary: {}", e))
        })?;
        Ok(word_to_hex(&tx_summary.to_commitment()))
    }

    /// Finalizes a transaction by executing it on-chain and updating local state.
    ///
    /// This handles the common post-execution logic for all proposal types. The
    /// transaction executes at the chain tip; the request declares the block its
    /// summary binds (see [`crate::transaction::execute_for_summary_at_tip`]).
    ///
    /// Note-less storage-config changes on private accounts take a manual
    /// execute/prove/submit pipeline and rebuild the account from the proven
    /// delta: the standard submit path otherwise leaves stale local state
    /// (cleared storage-map entries linger) and stages SMT roots that block a
    /// corrective overwrite. Note-bearing transactions keep the standard path to
    /// preserve note tracking. A full-state delta (private accounts) converts
    /// directly into the account; an incremental delta is applied onto the base.
    ///
    /// For a `SwitchGuardian` the new endpoint is registered only when it
    /// actually differs from the current one. On an unchanged endpoint the
    /// pushed switch delta canonicalizes normally; re-registering would overwrite
    /// the pre-switch base and double-apply the delta. Post-submit `sync_state`
    /// failures are ignored because GUARDIAN may not have canonicalized yet.
    pub(crate) async fn finalize_transaction(
        &mut self,
        account_id: AccountId,
        tx_request: TransactionRequest,
        transaction_type: &TransactionType,
    ) -> Result<()> {
        if let TransactionType::SwitchGuardian {
            new_endpoint,
            new_commitment,
        } = transaction_type
        {
            let guardian_scheme = self.require_account()?.guardian_scheme()?;
            verify_endpoint_commitment(new_endpoint, *new_commitment, guardian_scheme).await?;
        }

        let new_guardian_endpoint =
            if let TransactionType::SwitchGuardian { new_endpoint, .. } = transaction_type {
                Some(new_endpoint.clone())
            } else {
                None
            };

        let updated_account: Account = if rebuilds_local_state_from_delta(transaction_type) {
            let base_account: Account = self
                .miden_client
                .get_account(account_id)
                .await
                .map_err(|e| {
                    MultisigError::miden_client_with_context(
                        "failed to get account before execution",
                        e,
                    )
                })?
                .ok_or_else(|| {
                    MultisigError::MissingConfig("account not found before execution".to_string())
                })?;

            crate::transaction::prepare_tip_execution(&mut self.miden_client, &tx_request).await?;
            let tx_result = self
                .miden_client
                .execute_transaction(account_id, tx_request)
                .await
                .map_err(|e| {
                    MultisigError::transaction_execution_with_context(
                        "transaction execution failed",
                        e,
                    )
                })?;

            let proven = self
                .miden_client
                .prove_transaction(&tx_result)
                .await
                .map_err(|e| {
                    MultisigError::transaction_execution_with_context(
                        "transaction proving failed",
                        e,
                    )
                })?;

            let expiration_block_num = proven.expiration_block_num();
            let submission_height = self
                .miden_client
                .submit_proven_transaction(proven, &tx_result)
                .await
                .map_err(|e| {
                    MultisigError::transaction_execution_with_context(
                        "transaction submission failed",
                        e,
                    )
                })?;

            let account_patch = tx_result.account_patch();
            let rebuilt: Account = if base_account.is_new() && !account_patch.code().is_empty() {
                account_patch.try_to_new_account().map_err(|e| {
                    MultisigError::MidenClient(format!(
                        "failed to build account from full state patch: {}",
                        e
                    ))
                })?
            } else {
                let mut acc = base_account;
                acc.apply_patch(account_patch).map_err(|e| {
                    MultisigError::MidenClient(format!(
                        "failed to apply transaction patch to account: {}",
                        e
                    ))
                })?;
                acc
            };

            self.add_or_update_account(&rebuilt, true).await?;
            self.untracked_submission = Some(UntrackedSubmission {
                commitment: rebuilt.to_commitment(),
                submission_height,
                expiration_block_num,
            });

            let _ = self.miden_client.sync_state().await;

            rebuilt
        } else {
            self.submit_transaction_at_tip(account_id, tx_request)
                .await?;

            let _ = self.miden_client.sync_state().await;

            self.miden_client
                .get_account(account_id)
                .await
                .map_err(|e| {
                    MultisigError::MidenClient(format!("failed to get updated account: {}", e))
                })?
                .ok_or_else(|| {
                    MultisigError::MissingConfig("account not found after execution".to_string())
                })?
        };

        if let Some(endpoint) = new_guardian_endpoint {
            let switching_endpoint = endpoint != self.guardian_endpoint;
            self.leave_guardian_session().await;
            self.point_at_guardian(endpoint);
            self.account = Some(MultisigAccount::new(updated_account.clone()));

            if switching_endpoint {
                self.wait_for_on_chain_state(account_id, updated_account.to_commitment())
                    .await
                    .map_err(|e| {
                        MultisigError::GuardianServer(format!(
                            "transaction executed successfully but failed to register on new GUARDIAN: {}",
                            e
                        ))
                    })?;
                self.register_on_guardian().await.map_err(|e| {
                    MultisigError::GuardianServer(format!(
                        "transaction executed successfully but failed to register on new GUARDIAN: {}",
                        e
                    ))
                })?;
            }
        } else {
            let multisig_account = MultisigAccount::new(updated_account);
            self.account = Some(multisig_account);
        }

        Ok(())
    }

    /// Executes a transaction at the chain tip, proves it, submits it, and
    /// applies the resulting store update, syncing first when the store is
    /// still below the block the request binds. Otherwise the same pipeline as
    /// miden-client's `submit_new_transaction`.
    pub(crate) async fn submit_transaction_at_tip(
        &mut self,
        account_id: AccountId,
        tx_request: TransactionRequest,
    ) -> Result<()> {
        crate::transaction::prepare_tip_execution(&mut self.miden_client, &tx_request).await?;
        let tx_result = self
            .miden_client
            .execute_transaction(account_id, tx_request)
            .await
            .map_err(|e| {
                MultisigError::transaction_execution_with_context("transaction execution failed", e)
            })?;

        let proven = self
            .miden_client
            .prove_transaction(&tx_result)
            .await
            .map_err(|e| {
                MultisigError::transaction_execution_with_context("transaction proving failed", e)
            })?;

        let submission_height = self
            .miden_client
            .submit_proven_transaction(proven, &tx_result)
            .await
            .map_err(|e| {
                MultisigError::transaction_execution_with_context(
                    "transaction submission failed",
                    e,
                )
            })?;

        let tx_update = self
            .miden_client
            .get_transaction_store_update(&tx_result, submission_height)
            .await
            .map_err(|e| {
                MultisigError::MidenClient(format!(
                    "failed to build store update for submitted transaction: {e}"
                ))
            })?;
        self.miden_client
            .apply_transaction_update(tx_update)
            .await
            .map_err(|e| {
                MultisigError::transaction_execution_with_context(
                    "failed to apply store update for submitted transaction",
                    e,
                )
            })?;

        Ok(())
    }

    /// Resets the miden-client by creating a new instance with a fresh database,
    /// on the same node RPC client.
    pub async fn reset_miden_client(&mut self) -> Result<()> {
        let (miden_client, miden_store, miden_store_path) = self.fresh_miden_client().await?;
        self.miden_client = miden_client;
        let replaced = std::mem::replace(&mut self.miden_store, miden_store);
        self.replaced_stores.insert(0, replaced);
        self.miden_store_path = miden_store_path;
        Ok(())
    }

    /// A new miden-client on a fresh database and the same node RPC client,
    /// not yet installed, with the database's file.
    pub(crate) async fn fresh_miden_client(
        &self,
    ) -> Result<(
        crate::MidenSdkClient,
        std::sync::Arc<dyn miden_client::store::Store>,
        std::path::PathBuf,
    )> {
        create_miden_client(
            &self.account_dir,
            &self.miden_endpoint,
            self.node_rpc_client(),
            self.note_transport_endpoint.as_deref(),
            &self.prover_config,
            &self.rpc_config,
        )
        .await
    }

    /// Adds an account to miden-client if it doesn't exist, or updates it if it does.
    ///
    /// `overwrite` is forwarded to miden-client's `add_account` (its
    /// parameter of the same name), but is currently inert: upstream only
    /// consults it for already-tracked accounts, and the existence pre-check
    /// here routes those through the update path, which always overwrites.
    /// This helper never surfaces upstream's `overwrite: false` protection
    /// (`AccountAlreadyTracked`).
    pub(crate) async fn add_or_update_account(
        &mut self,
        account: &Account,
        overwrite: bool,
    ) -> Result<()> {
        let account_id = account.id();

        let existing = self
            .miden_client
            .get_account(account_id)
            .await
            .map_err(|e| {
                MultisigError::MidenClient(format!("failed to check account: {}", error_chain(&e)))
            })?;

        if existing.is_some() {
            self.miden_client
                .add_account(account, true)
                .await
                .map_err(|e| {
                    MultisigError::MidenClient(format!(
                        "failed to update account: {}",
                        error_chain(&e)
                    ))
                })?;
        } else {
            self.miden_client
                .add_account(account, overwrite)
                .await
                .map_err(|e| {
                    MultisigError::MidenClient(format!(
                        "failed to add account: {}",
                        error_chain(&e)
                    ))
                })?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use guardian_shared::FromJson;
    use guardian_shared::ToJson;
    use miden_protocol::account::AccountCodePatch;
    use miden_protocol::account::AccountId;
    use miden_protocol::account::AccountStoragePatch;
    use miden_protocol::account::delta::{AccountDelta, AccountVaultDelta};
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionSummary, TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word};

    use super::MultisigClient;

    fn tx_summary_json() -> serde_json::Value {
        let account_id = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();
        let delta = AccountDelta::new(
            account_id,
            AccountStoragePatch::default(),
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::ZERO,
        )
        .unwrap();
        TransactionSummary::new(
            delta,
            InputNotes::new(Vec::new()).unwrap(),
            RawOutputNotes::new(Vec::new()).unwrap(),
            miden_protocol::block::BlockNumber::from(0),
            Word::default(),
            0,
            TransactionSummaryUserParams::new([Felt::ZERO; 6]),
        )
        .to_json()
    }

    #[test]
    fn proposal_id_from_delta_payload_returns_tx_summary_commitment() {
        let tx_summary = TransactionSummary::from_json(&tx_summary_json()).unwrap();
        let expected_id = crate::transaction::word_to_hex(&tx_summary.to_commitment());
        let delta_payload = serde_json::json!({
            "tx_summary": tx_summary_json(),
            "metadata": {
                "proposal_type": "change_threshold",
                "target_threshold": 1,
                "signer_commitments": []
            }
        })
        .to_string();

        let proposal_id = MultisigClient::proposal_id_from_delta_payload(&delta_payload).unwrap();

        assert_eq!(proposal_id, expected_id);
    }

    #[test]
    fn proposal_id_from_delta_payload_rejects_missing_tx_summary() {
        let result = MultisigClient::proposal_id_from_delta_payload("{\"metadata\":{}}");

        assert!(result.is_err());
    }

    #[test]
    fn ensure_proposal_account_id_accepts_matching_account() {
        let account_id = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();

        let result = MultisigClient::ensure_proposal_account_id(
            "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b",
            &account_id,
        );

        assert!(result.is_ok());
    }

    #[test]
    fn ensure_proposal_account_id_rejects_mismatched_account() {
        let account_id = AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap();

        let error = MultisigClient::ensure_proposal_account_id(
            "0x8a8a8a8a8a8a8a010a8a8a8a8a8a8a",
            &account_id,
        )
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "invalid configuration: proposal is for account 0x8a8a8a8a8a8a8a010a8a8a8a8a8a8a instead of 0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b"
        );
    }
}
