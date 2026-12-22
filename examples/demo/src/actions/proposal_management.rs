//! Unified proposal management - all proposal operations in one place.

use std::future::Future;
use std::num::NonZeroU32;
use std::path::Path;
use std::pin::Pin;

use miden_multisig_client::{
    build_p2id_transaction_request, build_transfer_asset, ensure_hex_prefix, generate_salt,
    word_from_hex, Asset, ExecutionFailureCode, ExecutionState, ExecutionTracking,
    ExecutionWaitOptions, ExpirationBound, ExportedProposal, ForeignAccountUnavailableReason,
    LocalExecutionReason, MultisigError, NoteId, P2ideHeights, ProcedureName, Proposal,
    ProposalExecution, ProposalVerification, TransactionType,
};
use miden_protocol::account::AccountId;
use miden_protocol::address::NetworkId;
use miden_protocol::note::NoteType;
use rustyline::DefaultEditor;

use crate::display::{
    print_error, print_full_hex, print_info, print_section, print_success, print_waiting,
    print_warning, shorten_hex,
};
use crate::menu::prompt_input;
use crate::state::{CustomProposalRecipe, SessionState};

type StateFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + 'a>>;

/// Proposal Management submenu - all proposal operations.
pub async fn action_proposal_management(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    loop {
        print_proposal_menu();

        let choice = prompt_input(editor, "Choice: ")?;

        match choice.as_str() {
            "1" => {
                if let Err(e) = action_create_proposal(state, editor).await {
                    print_error(&e);
                }
            }
            "2" => {
                if let Err(e) = action_view_proposals(state).await {
                    print_error(&e);
                }
            }
            "3" => {
                if let Err(e) = action_sign_proposal(state, editor).await {
                    print_error(&e);
                }
            }
            "4" => {
                if let Err(e) = action_execute_proposal(state, editor).await {
                    print_error(&e);
                }
            }
            "5" => {
                if let Err(e) = action_export_proposal(state, editor).await {
                    print_error(&e);
                }
            }
            "6" => {
                if let Err(e) = action_import_and_work(state, editor).await {
                    print_error(&e);
                }
            }
            "7" => {
                if let Err(e) = action_create_custom_proposal(state, editor).await {
                    print_error(&e);
                }
            }
            "8" => {
                if let Err(e) = action_execute_custom_proposal(state, editor).await {
                    print_error(&e);
                }
            }
            "9" => {
                if let Err(e) = action_guardian_execution_status(state, editor).await {
                    print_error(&e);
                }
            }
            "b" | "back" => return Ok(()),
            _ => print_error("Invalid choice"),
        }
    }
}

fn print_proposal_menu() {
    println!("\n┌─────────────────────────────────────────────┐");
    println!("│ Proposal Management                         │");
    println!("└─────────────────────────────────────────────┘");
    println!("  GUARDIAN Operations:");
    println!("  [1] Create proposal (via GUARDIAN)");
    println!("  [2] View pending proposals");
    println!("  [3] Sign a proposal");
    println!("  [4] Execute a proposal");
    println!();
    println!("  Offline/Export Operations:");
    println!("  [5] Export proposal to file");
    println!("  [6] Import & work with proposal file");
    println!();
    println!("  Custom (producer) Operations:");
    println!("  [7] Create custom proposal (raw)");
    println!("  [8] Execute custom proposal (raw)");
    println!();
    println!("  GUARDIAN Execution:");
    println!("  [9] Show GUARDIAN execution status");
    println!();
    println!("  [b] Back to main menu");
    println!();
}

// =============================================================================
// GUARDIAN Operations
// =============================================================================

/// Create a proposal via GUARDIAN.
async fn action_create_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Create Proposal");

    let client = state.get_client()?;
    let account = client
        .account()
        .ok_or_else(|| "No account loaded".to_string())?;
    let threshold = account.threshold().map_err(|e| e.to_string())?;
    let current_num_cosigners = account.cosigner_commitments().len();

    print_info(&format!(
        "Current config: {}-of-{}",
        threshold, current_num_cosigners
    ));

    println!();
    println!("  Select proposal type:");
    println!("    [1] Add cosigner");
    println!("    [2] Remove cosigner");
    println!("    [3] Transfer assets (P2ID)");
    println!("    [4] Consume notes");
    println!("    [5] Switch GUARDIAN provider");
    println!("    [6] Update procedure threshold override");
    println!("    [b] Back");
    println!();

    let choice = prompt_input(editor, "Choice: ")?;

    let transaction_type = match choice.as_str() {
        "1" => prompt_add_cosigner(editor)?,
        "2" => prompt_remove_cosigner(state, editor)?,
        "3" => prompt_p2id(state, editor)?,
        "4" => prompt_consume_notes(state, editor).await?,
        "5" => prompt_switch_guardian(state, editor)?,
        "6" => prompt_update_procedure_threshold(state, editor)?,
        "b" | "B" => return Ok(()),
        _ => return Err("Invalid choice".to_string()),
    };

    if !confirm_override_dilution(state, &transaction_type, editor)? {
        print_info("Proposal cancelled.");
        return Ok(());
    }

    print_waiting("Creating proposal on GUARDIAN");

    // Try to create proposal with retry for non-canonical delta pending errors
    match create_proposal_with_retry(state, transaction_type.clone(), editor).await {
        Ok(proposal) => {
            let client = state.get_client()?;
            print_success("Proposal created on GUARDIAN server");
            print_full_hex("Proposal ID", &proposal.id);
            print_success(&format!(
                "Automatically signed with your key ({})",
                shorten_hex(&client.user_commitment_hex())
            ));
            let (_, required) = proposal.signature_counts();
            print_info(&format!(
                "\nNeed {} signatures total. Use [3] to sign, [4] to execute.",
                required
            ));
            Ok(())
        }
        Err(e) => {
            // Check if this is a non-retriable error and offer offline fallback
            if !is_pending_candidate_error(&e) {
                print_error(&format!("GUARDIAN proposal creation failed: {}", e));
                print_info("\nWould you like to create this proposal offline instead? [y/N]");
                let fallback = prompt_input(editor, "Choice: ")?;

                if fallback.to_lowercase() == "y" {
                    return create_proposal_offline(state, editor, transaction_type).await;
                }
            }
            Err(e)
        }
    }
}

/// Helper to check if an error is related to pending candidate delta.
fn is_pending_candidate_error(error: &str) -> bool {
    error.contains("non-canonical delta pending")
        || error.contains("ConflictPendingDelta")
        || error.contains("Cannot push new delta")
}

/// Helper to check if an error is a commitment mismatch (account updated on-chain).
fn is_commitment_mismatch_error(error: &str) -> bool {
    error.contains("doesn't match the imported account commitment")
        || error.contains("commitment mismatch")
}

fn is_recency_condition_error(error: &str) -> bool {
    error.contains("recency condition error") || error.contains("too far behind the chain tip")
}

async fn sync_network_only_for_retry(state: &mut SessionState) -> Result<(), String> {
    print_info("  Client is behind the chain tip. Syncing with the Miden network and retrying...");
    let client = state.get_client_mut()?;
    client
        .sync_network_only()
        .await
        .map_err(|e| format!("Failed to sync with Miden network: {}", e))
}

async fn retry_on_recency_condition<T, F>(
    state: &mut SessionState,
    mut operation: F,
) -> Result<T, String>
where
    F: for<'a> FnMut(&'a mut SessionState) -> StateFuture<'a, T>,
{
    match operation(state).await {
        Ok(value) => Ok(value),
        Err(error) if is_recency_condition_error(&error) => {
            sync_network_only_for_retry(state).await?;
            operation(state).await
        }
        Err(error) => Err(error),
    }
}

/// Maximum number of retries for proposal creation when delta is pending.
const MAX_PROPOSAL_RETRIES: u32 = 6;
/// Delay between retries in seconds.
const PROPOSAL_RETRY_DELAY_SECS: u64 = 10;

/// Create a proposal with retry logic for handling non-canonical delta pending errors
/// and commitment mismatch errors.
async fn create_proposal_with_retry(
    state: &mut SessionState,
    transaction_type: TransactionType,
    _editor: &mut DefaultEditor,
) -> Result<Proposal, String> {
    let mut last_error = String::new();
    let mut commitment_mismatch_retried = false;

    for attempt in 1..=MAX_PROPOSAL_RETRIES {
        let result = retry_on_recency_condition(state, |state| {
            let transaction_type = transaction_type.clone();
            Box::pin(async move {
                let client = state.get_client_mut()?;
                client
                    .propose_transaction(transaction_type)
                    .await
                    .map_err(|e| e.to_string())
            })
        })
        .await;

        match result {
            Ok(proposal) => return Ok(proposal),
            Err(e) => {
                last_error = e;

                if is_commitment_mismatch_error(&last_error) && !commitment_mismatch_retried {
                    // Account was updated on-chain - need to re-sync and re-pull from GUARDIAN
                    print_info("  Account was updated on-chain. Re-syncing...");
                    commitment_mismatch_retried = true;

                    // Get account ID before reinitializing
                    let account_id = {
                        let client = state.get_client()?;
                        client.account().map(|a| a.id())
                    };

                    if let Some(account_id) = account_id {
                        // Reinitialize the client to clear stale state
                        if let Err(e) = state.reinitialize_client().await {
                            print_error(&format!("Failed to reinitialize client: {}", e));
                            return Err(last_error);
                        }

                        // Re-pull account from GUARDIAN
                        let client = state.get_client_mut()?;
                        if let Err(e) = client.pull_account(account_id).await {
                            print_error(&format!("Failed to re-pull account: {}", e));
                            return Err(last_error);
                        }

                        // Sync with network
                        if let Err(e) = client.sync().await {
                            print_error(&format!("Failed to sync: {}", e));
                            return Err(last_error);
                        }

                        print_success("Re-synced with latest state. Retrying...");
                        continue;
                    } else {
                        return Err(last_error);
                    }
                } else if is_pending_candidate_error(&last_error) {
                    if attempt < MAX_PROPOSAL_RETRIES {
                        print_info(&format!(
                            "  Previous transaction still pending. Waiting {} seconds before retry ({}/{})...",
                            PROPOSAL_RETRY_DELAY_SECS, attempt, MAX_PROPOSAL_RETRIES
                        ));
                        tokio::time::sleep(tokio::time::Duration::from_secs(
                            PROPOSAL_RETRY_DELAY_SECS,
                        ))
                        .await;
                    } else {
                        print_error("Previous transaction is still pending on-chain.");
                        print_info("Please wait for it to be confirmed and try again.");
                        return Err(last_error);
                    }
                } else {
                    // Non-retriable error - return the error (caller handles fallback)
                    return Err(last_error);
                }
            }
        }
    }

    Err(format!(
        "Proposal creation failed after {} attempts: {}",
        MAX_PROPOSAL_RETRIES, last_error
    ))
}

/// View pending proposals from GUARDIAN.
async fn action_view_proposals(state: &mut SessionState) -> Result<(), String> {
    print_section("View Pending Proposals");

    print_waiting("Fetching proposals from GUARDIAN");
    let proposals = retry_on_recency_condition(state, |state| {
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .list_proposals()
                .await
                .map_err(|e| format!("Failed to fetch proposals: {}", e))
        })
    })
    .await?;

    if proposals.is_empty() {
        print_info("No pending proposals found for this account");
        return Ok(());
    }

    print_info(&format!("\nFound {} pending proposal(s):", proposals.len()));
    println!();

    for (idx, proposal) in proposals.iter().enumerate() {
        let (collected, required) = proposal.signature_counts();

        println!("  [{}] Proposal", idx + 1);
        println!("      Type: {:?}", proposal.transaction_type);
        print_full_hex("      Proposal ID", &proposal.id);
        println!("      Signatures: {}/{}", collected, required);
        print_verification(proposal);

        if proposal.status.is_pending() && !proposal.metadata.signers.is_empty() {
            println!("      Signers:");
            for signer in &proposal.metadata.signers {
                println!("        - {}", shorten_hex(signer));
            }
        }
        println!();
    }

    Ok(())
}

/// Sign a proposal via GUARDIAN.
async fn action_sign_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Sign a Proposal");

    print_waiting("Fetching proposals from GUARDIAN");
    let proposals = retry_on_recency_condition(state, |state| {
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .list_proposals()
                .await
                .map_err(|e| format!("Failed to fetch proposals: {}", e))
        })
    })
    .await?;

    if proposals.is_empty() {
        print_info("No pending proposals found");
        return Ok(());
    }

    println!("\nPending Proposals:");
    for (idx, proposal) in proposals.iter().enumerate() {
        let (collected, required) = proposal.signature_counts();

        println!("  [{}] {}", idx + 1, shorten_hex(&proposal.id));
        println!("      Type: {:?}", proposal.transaction_type);
        println!("      Signatures: {}/{}", collected, required);
        print_verification(proposal);
    }

    let selection = prompt_input(editor, "\nSelect proposal to sign (number): ")?;
    let idx = selection
        .parse::<usize>()
        .map_err(|_| "Invalid selection".to_string())?
        .checked_sub(1)
        .ok_or("Invalid selection".to_string())?;

    if idx >= proposals.len() {
        return Err("Selection out of range".to_string());
    }

    let proposal_id = proposals[idx].id.clone();
    print_waiting("Signing proposal");

    let updated = retry_on_recency_condition(state, |state| {
        let proposal_id = proposal_id.clone();
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .sign_proposal(&proposal_id)
                .await
                .map_err(|e| format!("Failed to sign: {}", e))
        })
    })
    .await?;

    let client = state.get_client()?;
    print_success(&format!(
        "Signed with key {}",
        shorten_hex(&client.user_commitment_hex())
    ));

    let (collected, required) = updated.signature_counts();
    print_info(&format!("Signatures: {}/{}", collected, required));

    if updated.is_actionable() {
        print_success("All signatures collected! Ready to execute with [4].");
    }

    Ok(())
}

/// Execute a proposal via GUARDIAN.
async fn action_execute_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Execute Proposal");

    print_waiting("Fetching proposals from GUARDIAN");
    let proposals = retry_on_recency_condition(state, |state| {
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .list_proposals()
                .await
                .map_err(|e| format!("Failed to get proposals: {}", e))
        })
    })
    .await?;

    if proposals.is_empty() {
        print_info("No pending proposals found");
        return Ok(());
    }

    println!("\nPending Proposals:");
    for (idx, proposal) in proposals.iter().enumerate() {
        let (collected, required) = proposal.signature_counts();
        let ready = if proposal.is_actionable() {
            " ✓ READY"
        } else {
            ""
        };

        println!("  [{}] {}{}", idx + 1, shorten_hex(&proposal.id), ready);
        println!("      Type: {:?}", proposal.transaction_type);
        println!("      Signatures: {}/{}", collected, required);
        print_verification(proposal);
    }

    let selection = prompt_input(editor, "\nSelect proposal to execute (number): ")?;
    let idx: usize = selection
        .trim()
        .parse()
        .map_err(|_| "Invalid selection".to_string())?;

    if idx == 0 || idx > proposals.len() {
        return Err("Invalid selection".to_string());
    }

    let proposal = proposals[idx - 1].clone();
    let proposal_id = proposal.id.clone();

    // A private P2ID note must be handed to the recipient out-of-band (issue
    // #356), whoever executes the proposal.
    let creates_private_note = matches!(
        &proposal.transaction_type,
        TransactionType::P2ID {
            note_type: NoteType::Private,
            ..
        }
    );

    if state.guardian_executes() {
        match LocalExecutionReason::of(&proposal.transaction_type) {
            None => {
                execute_through_guardian(state, &proposal_id).await?;
                if creates_private_note {
                    offer_private_note_export(state, editor, &proposal).await;
                }
                return Ok(());
            }
            Some(reason) => print_info(&format!(
                "Executing this proposal here rather than through GUARDIAN: {}.",
                reason.description()
            )),
        }
    }

    print_waiting("Executing proposal");

    let execute_result = retry_on_recency_condition(state, |state| {
        let proposal_id = proposal_id.clone();
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .execute_proposal(&proposal_id)
                .await
                .map_err(|e| format!("Failed to execute: {}", e))
        })
    })
    .await;

    match execute_result {
        Ok(()) => {
            print_success("Transaction executed successfully!");

            let client = state.get_client()?;
            let account = client
                .account()
                .ok_or_else(|| "No account loaded".to_string())?;
            print_success(&format!("Account updated. New nonce: {}", account.nonce()));

            // Sync state after execution (with retry for potential SMT issues)
            print_waiting("Syncing state after execution");
            if let Err(sync_err) = crate::actions::sync_with_retry(state).await {
                print_info(&format!(
                    "  Note: Post-execution sync had issues ({}). State should still be correct.",
                    sync_err
                ));
            } else {
                print_success("State synced successfully");
            }

            if creates_private_note {
                offer_private_note_export(state, editor, &proposal).await;
            }

            Ok(())
        }
        Err(e) => {
            if is_pending_candidate_error(&e) {
                print_error("A previous transaction is still being processed on-chain.");
                print_info("Please wait for it to be confirmed before executing proposals.");
            }
            Err(e)
        }
    }
}

/// What the caller can do after a failed execution. Follows the failure code: whether the
/// proposal is still stored does not say whether executing it again can succeed.
fn failed_execution_advice(code: &ExecutionFailureCode) -> &'static str {
    match code {
        ExecutionFailureCode::ChainBehind
        | ExecutionFailureCode::NodeUnavailable
        | ExecutionFailureCode::ChainInconsistent
        | ExecutionFailureCode::ProvingFailed
        | ExecutionFailureCode::SealingFailed
        | ExecutionFailureCode::AcknowledgementFailed
        | ExecutionFailureCode::LeaseExpired
        | ExecutionFailureCode::Abandoned => "Execute it again.",
        ExecutionFailureCode::InsufficientSignatures => {
            "Collect more signatures, then execute it again."
        }
        ExecutionFailureCode::ExpirationReached(ExpirationBound::Transaction) => {
            "Execute it again: a new attempt gets a fresh transaction window."
        }
        ExecutionFailureCode::ExpirationReached(ExpirationBound::Approval) => {
            "Its approval window has passed: create and sign a new proposal."
        }
        ExecutionFailureCode::ForeignAccountUnavailable(
            ForeignAccountUnavailableReason::Unavailable,
        ) => "Execute it again once the node serves the foreign account.",
        ExecutionFailureCode::ForeignAccountUnavailable(
            ForeignAccountUnavailableReason::Private,
        ) => {
            "GUARDIAN cannot read a private foreign account: execute it from a client that holds it."
        }
        ExecutionFailureCode::BindingMismatch
        | ExecutionFailureCode::StateMismatch
        | ExecutionFailureCode::RequestCodec
        | ExecutionFailureCode::ProtocolMismatch
        | ExecutionFailureCode::InsufficientFee
        | ExecutionFailureCode::ExpirationBeyondHorizon
        | ExecutionFailureCode::AccountInadmissible => "Fix the cause before executing it again.",
        ExecutionFailureCode::RequestInvalid(_) => {
            "GUARDIAN cannot execute this request: execute it from this client instead."
        }
        ExecutionFailureCode::SubmissionNotProcessed => {
            "The node refused the transaction without processing it: execute the proposal again."
        }
        ExecutionFailureCode::SubmissionRejected
        | ExecutionFailureCode::CandidateDiscarded
        | ExecutionFailureCode::Expired => {
            "The transaction was sent and did not land: create and sign a new proposal."
        }
        ExecutionFailureCode::ModuleDenied(_) => {
            "A GUARDIAN policy refused the transaction: it cannot be executed as it stands."
        }
        ExecutionFailureCode::ModuleUnavailable { .. } => {
            "A GUARDIAN policy module could not decide: execute it again shortly."
        }
    }
}

/// Hands a threshold-met proposal to GUARDIAN, which proves and submits it, and waits for the
/// outcome. The proposal must have been created by a client in GUARDIAN-executes mode.
async fn execute_through_guardian(
    state: &mut SessionState,
    proposal_id: &str,
) -> Result<(), String> {
    print_waiting("Asking GUARDIAN to execute the proposal");
    let requested = retry_on_recency_condition(state, |state| {
        let proposal_id = proposal_id.to_string();
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .request_guardian_execution(&proposal_id)
                .await
                .map_err(describe_execution_error)
        })
    })
    .await?;
    match requested.tracking {
        ExecutionTracking::Expected { transaction_id } => print_info(&format!(
            "The local store expects the transaction as {transaction_id}"
        )),
        ExecutionTracking::Untracked(reason) => print_info(&format!(
            "The local store does not expect the transaction ({reason:?}); it catches up on sync"
        )),
    }
    let requested = requested.execution;
    if requested.newly_accepted {
        print_success("GUARDIAN accepted the execution");
    } else {
        print_info(&format!(
            "GUARDIAN is already executing this proposal ({})",
            requested.state.as_str()
        ));
    }

    print_waiting("GUARDIAN is proving and submitting the transaction");
    let finished = state
        .get_client_mut()?
        .wait_for_guardian_execution(proposal_id, ExecutionWaitOptions::default())
        .await
        .map_err(describe_execution_error)?;
    print_execution(&finished);

    match finished.state {
        ExecutionState::Committed => {
            print_success("GUARDIAN executed the proposal");
            print_waiting("Syncing state after execution");
            if let Err(sync_err) = crate::actions::sync_with_retry(state).await {
                print_info(&format!(
                    "  Note: Post-execution sync had issues ({}). State should still be correct.",
                    sync_err
                ));
            } else {
                print_success("State synced successfully");
            }
            Ok(())
        }
        ExecutionState::Failed => {
            if let Some(error) = &finished.error {
                print_info(failed_execution_advice(&error.code));
            }
            Err("GUARDIAN could not execute the proposal".to_string())
        }
        ExecutionState::Pending | ExecutionState::Proving | ExecutionState::Submitted => {
            Err(format!(
                "GUARDIAN reported a non-final state: {}",
                finished.state.as_str()
            ))
        }
    }
}

/// Shows the account's in-flight GUARDIAN execution and, on request, one proposal's latest.
async fn action_guardian_execution_status(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("GUARDIAN Execution Status");

    let current = state
        .get_client_mut()?
        .current_execution()
        .await
        .map_err(describe_execution_error)?;
    match &current {
        Some(execution) => {
            println!("\nIn flight on this account:");
            print_execution(execution);
        }
        None => print_info("No GUARDIAN execution is in flight on this account"),
    }

    let proposal_id = prompt_input(editor, "\nProposal ID to check (Enter to skip): ")?;
    let proposal_id = proposal_id.trim();
    if proposal_id.is_empty() {
        return Ok(());
    }
    let execution = state
        .get_client_mut()?
        .execution_status(proposal_id)
        .await
        .map_err(describe_execution_error)?;
    print_execution(&execution);
    Ok(())
}

fn print_execution(execution: &ProposalExecution) {
    println!("  Proposal: {}", shorten_hex(&execution.proposal_id));
    println!("  State: {}", execution.state.as_str());
    if let Some(nonce) = execution.delta_nonce {
        println!("  Delta nonce: {}", nonce);
    }
    if execution.ignored_signatures > 0 {
        println!(
            "  Signatures GUARDIAN ignored: {}",
            execution.ignored_signatures
        );
    }
    if let Some(error) = &execution.error {
        println!("  Error: {} ({})", error.message, error.code.as_str());
    }
    println!("  Proposal still stored: {}", execution.proposal_exists);
    println!("  Updated: {}", execution.updated_at);
}

fn describe_execution_error(error: MultisigError) -> String {
    match error {
        MultisigError::GuardianExecutionRefused {
            code,
            message,
            retryable,
            ..
        } => {
            let hint = match code.as_str() {
                "GUARDIAN_PROPOSAL_MISSING_TRANSACTION_REQUEST" => {
                    " The proposal was created by a client that executes itself: create it again \
                     from a session where GUARDIAN executes proposals."
                }
                "GUARDIAN_PROVING_UNAVAILABLE" => {
                    " The server offers no execution: set GUARDIAN_TX_PROVER_URL on it."
                }
                _ if retryable => " Retryable: try again shortly.",
                _ => "",
            };
            format!("{message} ({code}).{hint}")
        }
        MultisigError::GuardianExecutionWaitTimedOut {
            deadline,
            last_observed,
            ..
        } => format!(
            "GUARDIAN did not finish within {}s (last state: {}); check again with option 9",
            deadline.as_secs(),
            last_observed
                .map(|execution| execution.state.as_str())
                .unwrap_or("unknown")
        ),
        other => other.to_string(),
    }
}

/// Offer to export a just-created private P2ID note to a file for
/// out-of-band delivery to the recipient (issue #356).
///
/// Export failure is reported but never bubbled: the transaction already
/// executed, and the note can still be exported later via the SDK.
async fn offer_private_note_export(
    state: &SessionState,
    editor: &mut DefaultEditor,
    proposal: &Proposal,
) {
    let note_id = match state.get_client().and_then(|client| {
        client
            .p2id_note_id(proposal)
            .map(|id| id.to_hex())
            .map_err(|e| e.to_string())
    }) {
        Ok(note_id) => note_id,
        Err(e) => {
            print_error(&format!("Could not rebuild the private note: {}", e));
            return;
        }
    };
    print_info("\nThis proposal created a PRIVATE note: only its commitment is on chain,");
    print_info("so the recipient must receive the note file out-of-band to consume it.");
    print_info(&format!("Note ID: {}", note_id));

    let confirm = match prompt_input(editor, "Export the note file now? [Y/n]: ") {
        Ok(choice) => choice,
        Err(e) => {
            print_error(&e);
            return;
        }
    };
    if !confirm.is_empty() && confirm.to_lowercase() != "y" {
        print_info(
            "Skipped. The note can be exported later with the SDK's export_p2id_note_to_file.",
        );
        return;
    }

    let default_path = format!("note_{}.mno", shorten_hex(&note_id).replace("...", "_"));
    let path = match prompt_input(editor, &format!("File path [{}]: ", default_path)) {
        Ok(input) if input.is_empty() => default_path,
        Ok(input) => input,
        Err(e) => {
            print_error(&e);
            return;
        }
    };

    let export_result = match state.get_client() {
        Ok(client) => {
            client
                .export_p2id_note_to_file(proposal, Path::new(&path))
                .await
        }
        Err(e) => {
            print_error(&e);
            return;
        }
    };

    match export_result {
        Ok(()) => {
            print_success(&format!("Note exported to: {}", path));
            print_info("Share this file with the recipient; they import it in the");
            print_info("consume-notes flow before proposing consumption.");
        }
        Err(e) => print_error(&format!("Failed to export note: {}", e)),
    }
}

/// Import a note file received out-of-band (issue #356) and sync so the note
/// becomes consumable.
async fn import_note_file(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    let path = prompt_input(editor, "Note file path: ")?;
    if path.is_empty() {
        return Err("File path is required".to_string());
    }

    print_waiting("Importing note file");
    let client = state.get_client_mut()?;
    let note_id = client
        .import_note_from_file(Path::new(&path))
        .await
        .map_err(|e| format!("Failed to import note: {}", e))?;

    print_success(&format!("Note imported: {}", shorten_hex(&note_id)));

    print_waiting("Syncing so the note's on-chain commitment is tracked");
    client
        .sync()
        .await
        .map_err(|e| format!("Failed to sync after import: {}", e))?;

    Ok(())
}

// =============================================================================
// Offline/Export Operations
// =============================================================================

/// Export a proposal from GUARDIAN to file.
async fn action_export_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Export Proposal to File");

    print_waiting("Fetching proposals from GUARDIAN");
    let proposals = retry_on_recency_condition(state, |state| {
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .list_proposals()
                .await
                .map_err(|e| format!("Failed to get proposals: {}", e))
        })
    })
    .await?;

    if proposals.is_empty() {
        print_info("No pending proposals found");
        return Ok(());
    }

    println!("\nPending Proposals:");
    for (idx, proposal) in proposals.iter().enumerate() {
        let (collected, required) = proposal.signature_counts();

        println!("  [{}] {}", idx + 1, shorten_hex(&proposal.id));
        println!("      Type: {:?}", proposal.transaction_type);
        println!("      Signatures: {}/{}", collected, required);
        print_verification(proposal);
    }

    let choice = prompt_input(editor, "\nSelect proposal to export (number): ")?;
    let idx: usize = choice.trim().parse().map_err(|_| "Invalid selection")?;

    if idx == 0 || idx > proposals.len() {
        return Err("Invalid selection".to_string());
    }

    let proposal_id = proposals[idx - 1].id.clone();

    let default_path = format!(
        "proposal_{}.json",
        shorten_hex(&proposal_id).replace("...", "_")
    );
    let path_input = prompt_input(editor, &format!("File path [{}]: ", default_path))?;
    let path = if path_input.is_empty() {
        default_path
    } else {
        path_input
    };

    print_waiting("Exporting proposal");

    retry_on_recency_condition(state, |state| {
        let proposal_id = proposal_id.clone();
        let path = path.clone();
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .export_proposal(&proposal_id, Path::new(&path))
                .await
                .map_err(|e| format!("Failed to export: {}", e))
        })
    })
    .await?;

    print_success(&format!("Proposal exported to: {}", path));
    print_info("Share this file with other cosigners for offline signing");

    Ok(())
}

/// Import a proposal file and work with it (sign/execute).
async fn action_import_and_work(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Import & Work with Proposal File");

    // Check if we already have an imported proposal
    if let Some(existing) = state.get_imported_proposal() {
        print_info(&format!(
            "Currently loaded proposal: {}",
            shorten_hex(&existing.id)
        ));
        print_info(&format!(
            "Signatures: {}/{}",
            existing.signatures_collected(),
            existing.signatures_required
        ));

        println!("\n  [1] Work with current proposal");
        println!("  [2] Import a different proposal");
        println!("  [b] Back");

        let choice = prompt_input(editor, "\nChoice: ")?;
        match choice.as_str() {
            "1" => return work_with_imported(state, editor).await,
            "2" => { /* continue to import */ }
            "b" => return Ok(()),
            _ => return Err("Invalid choice".to_string()),
        }
    }

    let path = prompt_input(editor, "File path: ")?;
    if path.is_empty() {
        return Err("File path is required".to_string());
    }

    print_waiting("Importing proposal");

    let proposal = retry_on_recency_condition(state, |state| {
        let path = path.clone();
        Box::pin(async move {
            let client = state.get_client_mut()?;
            client
                .import_proposal(Path::new(&path))
                .await
                .map_err(|e| format!("Failed to import: {}", e))
        })
    })
    .await?;

    print_success("Proposal imported successfully!");
    print_proposal_details(&proposal);

    state.set_imported_proposal(proposal);

    work_with_imported(state, editor).await
}

/// Work with an imported proposal (sign or execute).
async fn work_with_imported(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    let proposal = state
        .get_imported_proposal()
        .ok_or_else(|| "No imported proposal".to_string())?
        .clone();

    println!("\n  [1] Sign this proposal");
    println!("  [2] Execute this proposal");
    println!("  [3] Save proposal to file");
    println!("  [b] Back");

    let choice = prompt_input(editor, "\nChoice: ")?;

    match choice.as_str() {
        "1" => sign_imported_proposal(state, editor).await,
        "2" => execute_imported_proposal(state, editor).await,
        "3" => save_imported_proposal(state, editor, &proposal),
        "b" => Ok(()),
        _ => Err("Invalid choice".to_string()),
    }
}

/// Sign an imported proposal.
async fn sign_imported_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    let mut proposal = state
        .take_imported_proposal()
        .ok_or_else(|| "No imported proposal".to_string())?;

    print_proposal_details(&proposal);

    let confirm = prompt_input(editor, "\nSign this proposal? [y/N]: ")?;
    if confirm.to_lowercase() != "y" {
        state.set_imported_proposal(proposal);
        return Err("Signing cancelled".to_string());
    }

    print_waiting("Signing proposal");

    match state
        .get_client_mut()?
        .sign_imported_proposal(&mut proposal)
        .await
    {
        Ok(()) => {}
        Err(e) if is_recency_condition_error(&e.to_string()) => {
            sync_network_only_for_retry(state).await?;
            state
                .get_client_mut()?
                .sign_imported_proposal(&mut proposal)
                .await
                .map_err(|retry_error| format!("Failed to sign: {}", retry_error))?;
        }
        Err(e) => return Err(format!("Failed to sign: {}", e)),
    }

    print_success("Proposal signed!");
    println!(
        "  Signatures: {}/{}",
        proposal.signatures_collected(),
        proposal.signatures_required
    );

    // Offer to save
    let save = prompt_input(editor, "\nSave signed proposal to file? [Y/n]: ")?;
    if save.to_lowercase() != "n" {
        let default_path = format!(
            "proposal_{}_signed.json",
            shorten_hex(&proposal.id).replace("...", "_")
        );
        let path = prompt_input(editor, &format!("File path [{}]: ", default_path))?;
        let path = if path.is_empty() { default_path } else { path };

        let json = proposal
            .to_json()
            .map_err(|e| format!("Serialize error: {}", e))?;
        std::fs::write(&path, json).map_err(|e| format!("Write error: {}", e))?;
        print_success(&format!("Saved to: {}", path));
    }

    state.set_imported_proposal(proposal);
    Ok(())
}

/// Execute an imported proposal.
async fn execute_imported_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    let proposal = state
        .get_imported_proposal()
        .ok_or_else(|| "No imported proposal".to_string())?
        .clone();

    print_proposal_details(&proposal);

    if !proposal.is_ready() {
        return Err(format!(
            "Not ready: need {} signatures, have {}",
            proposal.signatures_required,
            proposal.signatures_collected()
        ));
    }

    let confirm = prompt_input(editor, "\nExecute this proposal? [y/N]: ")?;
    if confirm.to_lowercase() != "y" {
        return Err("Execution cancelled".to_string());
    }

    print_waiting("Executing proposal");

    // Execute and get nonce in a scope to release borrow
    let nonce = {
        match state
            .get_client_mut()?
            .execute_imported_proposal(&proposal)
            .await
        {
            Ok(()) => {}
            Err(e) if is_recency_condition_error(&e.to_string()) => {
                sync_network_only_for_retry(state).await?;
                state
                    .get_client_mut()?
                    .execute_imported_proposal(&proposal)
                    .await
                    .map_err(|retry_error| format!("Failed to execute: {}", retry_error))?;
            }
            Err(e) => return Err(format!("Failed to execute: {}", e)),
        }

        let client = state.get_client()?;
        print_success("Transaction executed successfully!");

        client
            .account()
            .ok_or_else(|| "No account loaded".to_string())?
            .nonce()
    };

    // Clear imported proposal
    state.take_imported_proposal();

    print_success(&format!("Account updated. New nonce: {}", nonce));

    Ok(())
}

/// Save imported proposal to file.
fn save_imported_proposal(
    _state: &SessionState,
    editor: &mut DefaultEditor,
    proposal: &ExportedProposal,
) -> Result<(), String> {
    let default_path = format!(
        "proposal_{}.json",
        shorten_hex(&proposal.id).replace("...", "_")
    );
    let path = prompt_input(editor, &format!("File path [{}]: ", default_path))?;
    let path = if path.is_empty() { default_path } else { path };

    let json = proposal
        .to_json()
        .map_err(|e| format!("Serialize error: {}", e))?;
    std::fs::write(&path, json).map_err(|e| format!("Write error: {}", e))?;

    print_success(&format!("Proposal saved to: {}", path));
    Ok(())
}

/// Create a proposal offline (fallback when GUARDIAN fails).
async fn create_proposal_offline(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
    transaction_type: TransactionType,
) -> Result<(), String> {
    print_section("Creating Proposal Offline");

    print_waiting("Creating proposal locally");

    let client = state.get_client_mut()?;
    let proposal = client
        .create_proposal_offline(transaction_type)
        .await
        .map_err(|e| format!("Failed to create offline proposal: {}", e))?;

    print_success("Proposal created offline!");
    print_proposal_details(&proposal);

    // Ask to save
    let default_path = format!(
        "proposal_{}.json",
        shorten_hex(&proposal.id).replace("...", "_")
    );
    let path = prompt_input(editor, &format!("\nSave to file [{}]: ", default_path))?;
    let path = if path.is_empty() { default_path } else { path };

    let json = proposal
        .to_json()
        .map_err(|e| format!("Serialize error: {}", e))?;
    std::fs::write(&path, json).map_err(|e| format!("Write error: {}", e))?;

    print_success(&format!("Proposal saved to: {}", path));
    print_info("Share this file with other cosigners for signing");

    state.set_imported_proposal(proposal);

    Ok(())
}

// =============================================================================
// Helpers - Prompt for transaction type details
// =============================================================================

/// Creates a custom (producer-supplied) proposal. To get a valid serialized
/// transaction request for the demo, this builds a real P2ID transfer under the
/// hood, serializes it, and pushes it via `propose_custom_transaction` under a custom label.
/// The P2ID recipe (inputs + salt) is cached so the request can be rebuilt and
/// replayed at execution.
async fn action_create_custom_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Create Custom Proposal (raw)");

    let label = prompt_input(editor, "Custom proposal_type label (e.g. b2agg): ")?;
    let label = label.trim().to_string();
    if label.is_empty() {
        return Err("proposal_type label is required".to_string());
    }

    print_info("Building a transfer transaction to use as the custom transaction request.");
    let (recipient, faucet_id, amount, note_type, heights) = match prompt_p2id(state, editor)? {
        TransactionType::P2ID {
            recipient,
            faucet_id,
            amount,
            note_type,
            heights,
        } => (recipient, faucet_id, amount, note_type, heights),
        _ => return Err("expected a P2ID transaction".to_string()),
    };

    let client = state.get_client_mut()?;
    client
        .sync()
        .await
        .map_err(|e| format!("failed to sync before building the custom proposal: {}", e))?;
    let account = client
        .account()
        .ok_or_else(|| "No account loaded".to_string())?
        .clone();

    let asset =
        build_transfer_asset(faucet_id, amount).map_err(|e| format!("invalid asset: {}", e))?;
    let salt = generate_salt();
    let auth_args = client
        .multisig_auth_args(salt, None, None)
        .await
        .map_err(|e| format!("failed to build the multisig auth args: {}", e))?;
    let transaction_request = build_p2id_transaction_request(
        account.inner(),
        recipient,
        vec![asset.into()],
        note_type,
        heights,
        &auth_args,
        std::iter::empty(),
    )
    .map_err(|e| format!("failed to build transaction: {}", e))?;
    let transaction_request = client
        .bind_max_fee(transaction_request, &auth_args)
        .await
        .map_err(|e| format!("failed to bind the max fee: {}", e))?;
    let transaction_request_bytes = miden_client_proto::encode(&transaction_request);

    print_waiting("Pushing custom proposal to GUARDIAN");
    let proposal = client
        .propose_custom_transaction(&transaction_request_bytes, &label)
        .await
        .map_err(|e| format!("propose_custom_transaction failed: {}", e))?;
    let proposal_id = proposal.id.clone();
    let bound_block_num = proposal.tx_summary.block_number();
    let max_fee = auth_args
        .with_max_fee_from_summary(&proposal.tx_summary)
        .map_err(|e| format!("invalid signed max fee: {}", e))?
        .max_fee();

    // The integration owns its recipe (build inputs + salt + bound block), not the
    // serialized transaction; [8] rebuilds the request deterministically from these.
    state.cache_custom_recipe(
        &proposal_id,
        CustomProposalRecipe {
            recipient,
            faucet_id,
            amount,
            note_type,
            heights,
            salt,
            bound_block_num,
            max_fee,
        },
    );

    print_success(&format!("Created custom proposal: {}", proposal_id));
    print_info(&format!("Label: {}", label));
    print_info("Cosigners view & sign via [2]/[3]; execute it via [8].");
    Ok(())
}

/// Executes a custom proposal: gets the validated advice from the SDK
/// (`prepare_custom_execution`), injects it into the integration's rebuilt
/// transaction, and submits.
async fn action_execute_custom_proposal(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<(), String> {
    print_section("Execute Custom Proposal (raw)");

    let proposal_id = prompt_input(editor, "Proposal ID: ")?;
    let proposal_id = proposal_id.trim().to_string();
    if proposal_id.is_empty() {
        return Err("proposal ID is required".to_string());
    }

    let recipe = state.get_custom_recipe(&proposal_id).ok_or_else(|| {
        "no recipe cached for this proposal in the current session; create it via [7] first"
            .to_string()
    })?;

    let account = state
        .get_client()?
        .account()
        .ok_or_else(|| "No account loaded".to_string())?
        .clone();
    let asset = build_transfer_asset(recipe.faucet_id, recipe.amount)
        .map_err(|e| format!("invalid asset: {}", e))?;

    let auth_args = state
        .get_client()?
        .multisig_auth_args(recipe.salt, Some(recipe.bound_block_num), None)
        .await
        .map_err(|e| format!("failed to rebuild the multisig auth args: {}", e))?
        .with_max_fee(recipe.max_fee);
    let mut request = build_p2id_transaction_request(
        account.inner(),
        recipe.recipient,
        vec![asset.into()],
        recipe.note_type,
        recipe.heights,
        &auth_args,
        std::iter::empty(),
    )
    .map_err(|e| format!("failed to rebuild transaction: {}", e))?;

    print_waiting("Preparing custom execution (binding + advice)");
    let client = state.get_client_mut()?;
    let advice = client
        .prepare_custom_execution(&proposal_id, &miden_client_proto::encode(&request))
        .await
        .map_err(|e| format!("prepare_custom_execution failed: {}", e))?;

    request.advice_map_mut().extend(advice);

    print_waiting("Submitting custom transaction");
    client
        .submit_transaction(&proposal_id, request)
        .await
        .map_err(|e| format!("submit failed: {}", e))?;

    print_success("Custom proposal executed");
    Ok(())
}

/// Surfaces the upstream `AuthMultisig` security note before a signer-set-growing
/// proposal: per-procedure threshold overrides are absolute counts and the on-chain
/// update never re-scales them, so growth silently lowers every override's
/// effective signing ratio. Returns whether the user chose to proceed.
fn confirm_override_dilution(
    state: &SessionState,
    transaction_type: &TransactionType,
    editor: &mut DefaultEditor,
) -> Result<bool, String> {
    let client = state.get_client()?;
    let account = client
        .account()
        .ok_or_else(|| "No account loaded".to_string())?;
    let current = account.cosigner_commitments().len() as u32;
    let Some(target) = transaction_type.target_signer_count(current) else {
        return Ok(true);
    };
    let diluted = account
        .overrides_diluted_by_signer_growth(target)
        .map_err(|e| format!("Failed to read procedure threshold overrides: {}", e))?;
    if diluted.is_empty() {
        return Ok(true);
    }

    print_warning("Growing the signer set dilutes existing procedure threshold overrides.");
    print_info("Overrides are absolute signature counts and are never re-scaled on-chain:");
    for (procedure, threshold) in &diluted {
        println!(
            "    {}: {}-of-{} becomes {}-of-{}",
            procedure, threshold, current, threshold, target
        );
    }
    print_info(
        "To keep the intended security level, raise the affected overrides via\n  \
         [6] Update procedure threshold override after (or alongside) this change.",
    );
    let answer = prompt_input(editor, "Proceed anyway? [y/N]: ")?;
    Ok(matches!(answer.trim(), "y" | "Y"))
}

fn prompt_add_cosigner(editor: &mut DefaultEditor) -> Result<TransactionType, String> {
    print_info("Enter the new cosigner's commitment:");
    let hex = prompt_input(editor, "  New cosigner commitment: ")?;

    if hex.is_empty() {
        return Err("Commitment is required".to_string());
    }

    let new_commitment = word_from_hex(&ensure_hex_prefix(&hex))
        .map_err(|e| format!("Invalid commitment: {}", e))?;

    Ok(TransactionType::add_cosigner(new_commitment))
}

fn prompt_remove_cosigner(
    state: &SessionState,
    editor: &mut DefaultEditor,
) -> Result<TransactionType, String> {
    let client = state.get_client()?;
    let account = client
        .account()
        .ok_or_else(|| "No account loaded".to_string())?;

    let cosigners = account.cosigner_commitments();
    if cosigners.len() <= 1 {
        return Err("Cannot remove: only one cosigner remaining".to_string());
    }

    println!("\nCurrent cosigners:");
    for (i, commitment) in account.cosigner_commitments_hex().iter().enumerate() {
        println!("  [{}] {}", i + 1, shorten_hex(commitment));
    }

    let idx_str = prompt_input(editor, "\nSelect cosigner to remove: ")?;
    let idx: usize = idx_str.trim().parse().map_err(|_| "Invalid selection")?;

    if idx == 0 || idx > cosigners.len() {
        return Err("Invalid selection".to_string());
    }

    let commitment = cosigners[idx - 1];
    Ok(TransactionType::remove_cosigner(commitment))
}

/// Parses an account address as a `0x` hex account ID or a bech32m address
/// (e.g. `mdev1...`), the form faucets and explorers show. A bech32m address
/// names its network, which has to be the session's.
fn parse_account_address(input: &str, expected_network: &NetworkId) -> Result<AccountId, String> {
    let (network_id, account_id) =
        miden_multisig_client::parse_account_address(input).map_err(|e| e.to_string())?;
    if let Some(network_id) = network_id.filter(|network_id| network_id != expected_network) {
        return Err(format!(
            "address belongs to the {} network but the session is configured for {}",
            network_id.as_str(),
            expected_network.as_str()
        ));
    }
    Ok(account_id)
}

fn prompt_p2id(
    state: &SessionState,
    editor: &mut DefaultEditor,
) -> Result<TransactionType, String> {
    let client = state.get_client()?;
    let account = client
        .account()
        .ok_or_else(|| "No account loaded".to_string())?;

    // Get vault assets
    let vault = account.inner().vault();
    let assets: Vec<Asset> = vault.assets().collect();

    if assets.is_empty() {
        print_error("Vault is empty - no assets to transfer");
        print_info("Tip: First consume notes to add assets to your vault.");
        return Err("No assets in vault".to_string());
    }

    // Show available assets
    println!("\nAvailable assets in vault:");
    let mut fungible_assets: Vec<(usize, miden_protocol::asset::FungibleAsset)> = Vec::new();

    for (i, asset) in assets.iter().enumerate() {
        match asset.as_fungible() {
            Some(fungible) => {
                println!(
                    "  [{}] {} tokens (faucet: {})",
                    i + 1,
                    fungible.amount(),
                    shorten_hex(&fungible.faucet_id().to_hex())
                );
                fungible_assets.push((i + 1, fungible));
            }
            None => {
                println!(
                    "  [{}] NFT (faucet: {}) - NOT SUPPORTED for P2ID",
                    i + 1,
                    shorten_hex(&asset.faucet_id().to_hex())
                );
            }
        }
    }

    if fungible_assets.is_empty() {
        return Err("No fungible assets available for transfer".to_string());
    }

    // Select asset
    let selection = prompt_input(editor, "\nSelect asset to transfer (number): ")?;
    let idx: usize = selection
        .trim()
        .parse()
        .map_err(|_| "Invalid selection".to_string())?;

    let (_, selected_asset) = fungible_assets
        .iter()
        .find(|(i, _)| *i == idx)
        .ok_or_else(|| "Invalid selection".to_string())?;

    let faucet_id = selected_asset.faucet_id();
    let max_amount = selected_asset.amount().as_u64();

    println!(
        "\nSelected: {} tokens from faucet {}",
        max_amount,
        shorten_hex(&faucet_id.to_hex())
    );

    // Get recipient
    print_info("Enter the recipient address (bech32m, e.g. mdev1..., or 0x hex):");
    let recipient_input = prompt_input(editor, "  Recipient address: ")?;
    let recipient = parse_account_address(recipient_input.trim(), &state.network_id())
        .map_err(|e| format!("Invalid recipient: {}", e))?;

    // Get amount
    print_info(&format!("Enter amount to transfer (max: {}):", max_amount));
    let amount_str = prompt_input(editor, "  Amount: ")?;
    let amount: u64 = amount_str
        .trim()
        .parse()
        .map_err(|e| format!("Invalid amount: {}", e))?;

    if amount > max_amount {
        return Err(format!(
            "Amount {} exceeds available balance {}",
            amount, max_amount
        ));
    }

    if amount == 0 {
        return Err("Amount must be greater than 0".to_string());
    }

    // Get note visibility (issue #322)
    let note_type_input = prompt_input(
        editor,
        "  Note visibility [public/private] (default public): ",
    )?;
    let note_type = match note_type_input.trim().to_lowercase().as_str() {
        "" | "public" => NoteType::Public,
        "private" => NoteType::Private,
        other => return Err(format!("Invalid note visibility '{}'", other)),
    };

    // Get optional P2IDE heights (issue #366)
    let heights = P2ideHeights {
        reclaim: prompt_p2ide_height(editor, "  Reclaim block height (blank = none): ")?,
        timelock: prompt_p2ide_height(editor, "  Timelock block height (blank = none): ")?,
    };

    println!("\nTransfer details:");
    println!("  Recipient: {}", shorten_hex(recipient_input.trim()));
    println!("  Faucet:    {}", shorten_hex(&faucet_id.to_hex()));
    println!("  Amount:    {} / {} available", amount, max_amount);
    println!("  Note:      {}", note_type);
    if let Some(height) = heights.reclaim {
        println!("  Reclaim:   block {}", height);
    }
    if let Some(height) = heights.timelock {
        println!("  Timelock:  block {}", height);
    }

    let confirm = prompt_input(editor, "\nConfirm? [y/N]: ")?;
    if confirm.to_lowercase() != "y" {
        return Err("Cancelled".to_string());
    }

    Ok(TransactionType::transfer_p2ide(
        recipient, faucet_id, amount, note_type, heights,
    ))
}

/// Prompts for an optional P2IDE block height (issue #366). Blank => none;
/// `0` is rejected because it encodes "no constraint" on-chain.
fn prompt_p2ide_height(
    editor: &mut DefaultEditor,
    prompt: &str,
) -> Result<Option<NonZeroU32>, String> {
    let input = prompt_input(editor, prompt)?;
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    match input.parse::<u32>() {
        Ok(0) => Err("Block height must be greater than 0".to_string()),
        Ok(height) => Ok(NonZeroU32::new(height)),
        Err(_) => Err(format!("Invalid block height '{}'", input)),
    }
}

async fn prompt_consume_notes(
    state: &mut SessionState,
    editor: &mut DefaultEditor,
) -> Result<TransactionType, String> {
    let (notes, selection) = loop {
        print_waiting("Fetching consumable notes...");
        let notes = state
            .get_client_mut()?
            .list_consumable_notes()
            .await
            .map_err(|e| format!("Failed to list notes: {}", e))?;

        if notes.is_empty() {
            print_info("No consumable notes in local cache.");
            println!("  [1] Sync account and retry");
            println!("  [2] Import a note file received out-of-band (private notes)");
            println!("  [b] Cancel");

            let choice = prompt_input(editor, "\nChoice: ")?;
            match choice.to_lowercase().as_str() {
                "1" => {
                    print_waiting("Syncing account state from network...");
                    state
                        .get_client_mut()?
                        .sync()
                        .await
                        .map_err(|e| format!("Failed to sync: {}", e))?;
                }
                "2" => {
                    if let Err(e) = import_note_file(state, editor).await {
                        print_error(&e);
                    }
                }
                "b" => return Err("Cancelled".to_string()),
                _ => print_error("Invalid choice"),
            }
            continue;
        }

        println!("\nConsumable notes:");
        for (idx, note) in notes.iter().enumerate() {
            println!("  [{}] {}", idx + 1, shorten_hex(&note.id.to_hex()));

            for asset in &note.assets {
                match asset.as_fungible() {
                    Some(f) => {
                        println!(
                            "      - {} tokens (faucet: {})",
                            f.amount(),
                            shorten_hex(&f.faucet_id().to_hex())
                        );
                    }
                    None => {
                        println!(
                            "      - NFT (faucet: {})",
                            shorten_hex(&asset.faucet_id().to_hex())
                        );
                    }
                }
            }
        }

        print_info("\nEnter note numbers to consume (comma-separated, e.g., 1,2,3),");
        print_info("or 'i' to import a note file received out-of-band (private notes):");
        let selection = prompt_input(editor, "  Notes: ")?;

        if selection.trim().eq_ignore_ascii_case("i") {
            if let Err(e) = import_note_file(state, editor).await {
                print_error(&e);
            }
            continue;
        }

        break (notes, selection);
    };

    let indices: Vec<usize> = selection
        .split(',')
        .filter_map(|s| s.trim().parse::<usize>().ok())
        .collect();

    if indices.is_empty() {
        return Err("No valid notes selected".to_string());
    }

    let note_ids: Vec<NoteId> = indices
        .iter()
        .filter_map(|&i| notes.get(i.saturating_sub(1)).map(|n| n.id))
        .collect();

    if note_ids.is_empty() {
        return Err("No valid notes selected".to_string());
    }

    println!("\nSelected {} note(s)", note_ids.len());
    let confirm = prompt_input(editor, "Confirm? [y/N]: ")?;
    if confirm.to_lowercase() != "y" {
        return Err("Cancelled".to_string());
    }

    Ok(TransactionType::consume_notes(note_ids))
}

fn prompt_switch_guardian(
    state: &SessionState,
    editor: &mut DefaultEditor,
) -> Result<TransactionType, String> {
    let client = state.get_client()?;
    print_info(&format!("Current GUARDIAN: {}", client.guardian_endpoint()));

    print_info("\nEnter new GUARDIAN server details:");
    let new_endpoint = prompt_input(editor, "  New GUARDIAN endpoint: ")?;
    if new_endpoint.is_empty() {
        return Err("Endpoint is required".to_string());
    }

    let pubkey_hex = prompt_input(editor, "  New GUARDIAN pubkey commitment: ")?;
    if pubkey_hex.is_empty() {
        return Err("Pubkey commitment is required".to_string());
    }

    let new_commitment = word_from_hex(&ensure_hex_prefix(&pubkey_hex))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;

    println!("\nGuardian switch details:");
    println!("  New endpoint: {}", new_endpoint);
    println!("  New pubkey:   {}", shorten_hex(&pubkey_hex));

    print_info("\n⚠️  WARNING: After execution, all future transactions use the new GUARDIAN.");

    let confirm = prompt_input(editor, "\nConfirm GUARDIAN switch? [y/N]: ")?;
    if confirm.to_lowercase() != "y" {
        return Err("Cancelled".to_string());
    }

    Ok(TransactionType::switch_guardian(
        new_endpoint,
        new_commitment,
    ))
}

fn prompt_update_procedure_threshold(
    state: &SessionState,
    editor: &mut DefaultEditor,
) -> Result<TransactionType, String> {
    let client = state.get_client()?;
    let account = client
        .account()
        .ok_or_else(|| "No account loaded".to_string())?;
    let num_signers = account.cosigner_commitments().len() as u32;

    println!("\nAvailable procedures:");
    for (idx, procedure) in ProcedureName::all().iter().enumerate() {
        let current = account
            .procedure_threshold(*procedure)
            .map_err(|e| format!("Failed to read procedure threshold: {}", e))?;
        match current {
            Some(threshold) => println!(
                "  [{}] {} (current override: {})",
                idx + 1,
                procedure,
                threshold
            ),
            None => println!("  [{}] {} (current override: none)", idx + 1, procedure),
        }
    }

    let choice = prompt_input(editor, "\nSelect procedure: ")?;
    let idx: usize = choice
        .trim()
        .parse()
        .map_err(|_| "Invalid selection".to_string())?;
    if idx == 0 || idx > ProcedureName::all().len() {
        return Err("Invalid selection".to_string());
    }

    let procedure = ProcedureName::all()[idx - 1];
    let threshold_input = prompt_input(
        editor,
        &format!(
            "  New threshold override for {} (0 clears, max {}): ",
            procedure, num_signers
        ),
    )?;
    let new_threshold: u32 = threshold_input
        .trim()
        .parse()
        .map_err(|_| "Invalid threshold".to_string())?;

    if new_threshold > num_signers {
        return Err(format!(
            "Threshold override {} exceeds number of signers {}",
            new_threshold, num_signers
        ));
    }

    Ok(TransactionType::update_procedure_threshold(
        procedure,
        new_threshold,
    ))
}

/// Print details of an exported proposal.
fn print_proposal_details(proposal: &ExportedProposal) {
    let (collected, required) = proposal.signature_counts();
    let proposal_type = if proposal.metadata.proposal_type.is_empty() {
        "<unknown>"
    } else {
        proposal.metadata.proposal_type.as_str()
    };

    println!("\nProposal Details:");
    println!("  ID:           {}", shorten_hex(&proposal.id));
    println!("  Account:      {}", shorten_hex(&proposal.account_id));
    println!("  Type:         {}", proposal_type);
    println!("  Nonce:        {}", proposal.nonce);
    println!("  Signatures:   {}/{}", collected, required);

    let needed = proposal.signatures_needed();
    if needed == 0 {
        println!("  Status:       ✓ Ready for execution");
    } else {
        println!("  Status:       Pending ({} more needed)", needed);
    }

    let signers = proposal.signed_by();
    if !signers.is_empty() {
        println!("  Signers:");
        for signer in signers {
            println!("    - {}", shorten_hex(signer));
        }
    }
}

/// One line under a listed proposal when its summary-binding check failed:
/// a transient node error is worth listing again, anything else means the
/// proposal cannot be reproduced and has to be re-proposed.
fn print_verification(proposal: &Proposal) {
    if let ProposalVerification::Failed { retryable, message } = &proposal.verification {
        let hint = if *retryable {
            "transient node error, list again"
        } else {
            "cannot be signed or executed, re-propose"
        };
        println!("      ⚠ UNVERIFIABLE ({}): {}", hint, message);
    }
}
