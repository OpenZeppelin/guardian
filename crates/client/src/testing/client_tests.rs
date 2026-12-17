use crate::proto::auth_config::AuthType;
use crate::testing::mocks::{
    MockGuardianService, create_mock_account_state, create_mock_delta, start_mock_server,
};
use crate::{
    AccountRef, AccountState, AuthConfig, ClientError, ConfigureResponse, FalconKeyStore,
    GetAccountByKeyCommitmentResponse, GetCanonicalNonceResponse, GetDeltaHistoryResponse,
    GetDeltaProposalResponse, GetDeltaProposalsResponse, GetDeltaResponse, GetDeltaSinceResponse,
    GetStateResponse, GetStateTailResponse, GuardianClient, HistoryEntry, HistoryNote,
    HistoryNoteAsset, MAX_SESSION_TTL, MIN_SESSION_TTL, MidenFalconRpoAuth,
    PushDeltaProposalResponse, PushDeltaResponse, QueuedCandidate, SignDeltaProposalResponse,
    Signer, StartSessionOptions,
};
use guardian_shared::ProposalSignature as JsonProposalSignature;
use guardian_shared::hex::FromHex;
use miden_protocol::account::AccountId;
use miden_protocol::crypto::dsa::falcon512_poseidon2::SecretKey;
use std::sync::Arc;
use tonic::Status;

fn create_test_account_id() -> AccountId {
    AccountId::from_hex("0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b").unwrap()
}

fn create_test_signer() -> Arc<dyn Signer> {
    Arc::new(FalconKeyStore::new(SecretKey::new()))
}

fn guardian_auth_status(code: &str, retryable: bool) -> Status {
    let details = serde_json::json!({
        "code": code,
        "message": "test",
        "meta": { "retryable": retryable }
    })
    .to_string()
    .into_bytes();
    Status::with_details(tonic::Code::Unauthenticated, "test", details.into())
}

#[tokio::test]
async fn test_get_pubkey_success() {
    let service = MockGuardianService::default().with_get_pubkey(Ok("test_pubkey_123".to_string()));

    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint).await.unwrap();

    let result = client.get_pubkey(None).await;

    assert!(result.is_ok());
    assert_eq!(result.unwrap().0, "test_pubkey_123");
}

#[tokio::test]
async fn test_get_pubkey_error() {
    let service =
        MockGuardianService::default().with_get_pubkey(Err(Status::internal("Server error")));

    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint).await.unwrap();

    let result = client.get_pubkey(None).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        ClientError::Status(_) => {}
        e => panic!("Expected Status error, got: {:?}", e),
    }
}

#[tokio::test]
async fn rate_limit_rejection_round_trips_retry_classification() {
    // The exact Status shape the server's gRPC rate-limit layer produces,
    // sent over a real channel so the retry-after metadata and the details
    // envelope survive actual HTTP/2 encoding.
    let details = serde_json::json!({
        "code": "rate_limit_exceeded",
        "message": "Too many requests — please try again shortly.",
        "meta": { "retryable": true, "retry_after_secs": 1 }
    })
    .to_string()
    .into_bytes();
    let mut status = Status::with_details(
        tonic::Code::ResourceExhausted,
        "Too many requests — please try again shortly.",
        details.into(),
    );
    status.metadata_mut().insert("retry-after", 1.into());

    let service = MockGuardianService::default().with_get_pubkey(Err(status));
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint).await.unwrap();

    let err = client.get_pubkey(None).await.unwrap_err();
    assert_eq!(err.guardian_code().as_deref(), Some("rate_limit_exceeded"));
    assert!(err.is_retryable());
    assert_eq!(err.retry_after(), Some(std::time::Duration::from_secs(1)));
}

#[tokio::test]
async fn test_configure_success() {
    let service = MockGuardianService::default().with_configure(Ok(ConfigureResponse {
        success: true,
        message: "Account configured".to_string(),
        ack_pubkey: "test_pubkey_123".to_string(),
        ack_commitment: String::new(),
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();
    let initial_state = serde_json::json!({"balance": 1000});
    let auth_config = AuthConfig {
        auth_type: Some(AuthType::MidenFalconRpo(crate::proto::MidenFalconRpoAuth {
            cosigner_commitments: vec!["0xabc".to_string()],
        })),
    };

    let result = client
        .configure(&account_id, auth_config, initial_state)
        .await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert_eq!(response.message, "Account configured");
    assert_eq!(response.ack_pubkey, "test_pubkey_123");
}

/// A per-signer-scheme auth (issue #563) reaches the server as sent: each
/// cosigner with its scheme, and the GUARDIAN's scheme.
#[tokio::test]
async fn test_configure_sends_a_per_signer_scheme_auth() {
    let service = MockGuardianService::default();
    let requests = service.configure_requests_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let auth_config = AuthConfig {
        auth_type: Some(AuthType::Miden(crate::proto::MidenAuth {
            cosigners: vec![
                crate::proto::MidenCosigner {
                    commitment: format!("0x{}", "aa".repeat(32)),
                    scheme: "falcon".to_string(),
                },
                crate::proto::MidenCosigner {
                    commitment: format!("0x{}", "bb".repeat(32)),
                    scheme: "ecdsa".to_string(),
                },
            ],
            guardian_scheme: "ecdsa".to_string(),
        })),
    };
    client
        .configure(
            &create_test_account_id(),
            auth_config.clone(),
            serde_json::json!({"balance": 1000}),
        )
        .await
        .expect("configure succeeds");

    let received = requests.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].auth, Some(auth_config));
}

#[tokio::test]
async fn test_configure_server_error() {
    let service = MockGuardianService::default().with_configure(Ok(ConfigureResponse {
        success: false,
        message: "Account already exists".to_string(),
        ack_pubkey: String::new(),
        ack_commitment: String::new(),
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();
    let initial_state = serde_json::json!({"balance": 1000});
    let auth_config = AuthConfig {
        auth_type: Some(AuthType::MidenFalconRpo(crate::proto::MidenFalconRpoAuth {
            cosigner_commitments: vec!["0xabc".to_string()],
        })),
    };

    let result = client
        .configure(&account_id, auth_config, initial_state)
        .await;

    assert!(result.is_err());
    match result.unwrap_err() {
        ClientError::ServerError(msg) => {
            assert_eq!(msg, "Account already exists");
        }
        e => panic!("Expected ServerError, got: {:?}", e),
    }
}

#[tokio::test]
async fn test_push_delta_proposal_success() {
    let mock_delta = create_mock_delta();
    let service =
        MockGuardianService::default().with_push_delta_proposal(Ok(PushDeltaProposalResponse {
            success: true,
            message: String::new(),
            commitment: "proposal_commitment_123".to_string(),
            delta: Some(mock_delta.clone()),
        }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();
    let delta_payload = serde_json::json!({"tx_summary": {}, "signatures": []});

    let result = client
        .push_delta_proposal(&account_id, 1, delta_payload)
        .await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert_eq!(response.commitment, "proposal_commitment_123");
    assert!(response.delta.is_some());
}

#[tokio::test]
async fn a_proposal_refused_by_a_policy_module_surfaces_as_a_typed_refusal() {
    let details = serde_json::json!({
        "code": "GUARDIAN_MODULE_DENIED",
        "message": "This Guardian's policy doesn't allow this request.",
        "meta": {
            "retryable": false,
            "module": "caps",
            "reason_code": "amount_cap_exceeded",
            "layer": "global"
        }
    })
    .to_string()
    .into_bytes();
    let service = MockGuardianService::default().with_push_delta_proposal(Err(
        Status::with_details(tonic::Code::PermissionDenied, "denied", details.into()),
    ));
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let error = client
        .push_delta_proposal(
            &create_test_account_id(),
            1,
            serde_json::json!({"tx_summary": {}, "signatures": []}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.module_refusal(),
        Some(crate::ModuleRefusal::Denied {
            module: Some("caps".into()),
            reason_code: "amount_cap_exceeded".into(),
            layer: Some("global".into()),
            client_message: None,
        })
    );
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn test_get_delta_proposals_success() {
    let mock_delta1 = create_mock_delta();
    let mut mock_delta2 = create_mock_delta();
    mock_delta2.nonce = 2;

    let service =
        MockGuardianService::default().with_get_delta_proposals(Ok(GetDeltaProposalsResponse {
            success: true,
            message: String::new(),
            proposals: vec![mock_delta1, mock_delta2],
        }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_delta_proposals(&account_id).await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert_eq!(response.proposals.len(), 2);
}

#[tokio::test]
async fn test_get_delta_proposals_empty() {
    let service =
        MockGuardianService::default().with_get_delta_proposals(Ok(GetDeltaProposalsResponse {
            success: true,
            message: String::new(),
            proposals: vec![],
        }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_delta_proposals(&account_id).await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert_eq!(response.proposals.len(), 0);
}

#[tokio::test]
async fn test_get_delta_proposal_success() {
    let mock_delta = create_mock_delta();
    let service =
        MockGuardianService::default().with_get_delta_proposal(Ok(GetDeltaProposalResponse {
            success: true,
            message: String::new(),
            proposal: Some(mock_delta),
        }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client
        .get_delta_proposal(&account_id, "proposal_commitment_123")
        .await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert!(response.proposal.is_some());
}

#[tokio::test]
async fn test_sign_delta_proposal_success() {
    let mock_delta = create_mock_delta();
    let service =
        MockGuardianService::default().with_sign_delta_proposal(Ok(SignDeltaProposalResponse {
            success: true,
            message: "Signature added".to_string(),
            delta: Some(mock_delta),
        }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();
    let signature = JsonProposalSignature::Falcon {
        signature: "0xabcd".to_string(),
    };

    let result = client
        .sign_delta_proposal(&account_id, "commitment_123", signature)
        .await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert_eq!(response.message, "Signature added");
    assert!(response.delta.is_some());
}

#[tokio::test]
async fn test_push_delta_success() {
    let mock_delta = create_mock_delta();
    let service = MockGuardianService::default().with_push_delta(Ok(PushDeltaResponse {
        success: true,
        message: "Delta pushed".to_string(),
        delta: Some(mock_delta),
        ack_sig: Some("0xsig".to_string()),
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();
    let delta_payload = serde_json::json!({"updates": []});

    let result = client
        .push_delta(&account_id, 1, "0x123", delta_payload)
        .await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert_eq!(response.message, "Delta pushed");
    assert!(response.delta.is_some());
}

#[tokio::test]
async fn test_get_delta_success() {
    let mock_delta = create_mock_delta();
    let service = MockGuardianService::default().with_get_delta(Ok(GetDeltaResponse {
        success: true,
        message: String::new(),
        delta: Some(mock_delta),
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_delta(&account_id, 1).await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert!(response.delta.is_some());
    assert_eq!(response.delta.unwrap().nonce, 1);
}

#[tokio::test]
async fn test_get_delta_not_found() {
    let service = MockGuardianService::default().with_get_delta(Ok(GetDeltaResponse {
        success: false,
        message: "Delta not found".to_string(),
        delta: None,
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_delta(&account_id, 999).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        ClientError::ServerError(msg) => {
            assert_eq!(msg, "Delta not found");
        }
        e => panic!("Expected ServerError, got: {:?}", e),
    }
}

#[tokio::test]
async fn test_get_delta_since_success() {
    let mock_delta = create_mock_delta();
    let service = MockGuardianService::default().with_get_delta_since(Ok(GetDeltaSinceResponse {
        success: true,
        message: String::new(),
        merged_delta: Some(mock_delta),
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_delta_since(&account_id, 1).await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert!(response.merged_delta.is_some());
}

#[tokio::test]
async fn test_get_delta_history_success() {
    let service =
        MockGuardianService::default().with_get_delta_history(Ok(GetDeltaHistoryResponse {
            success: true,
            message: String::new(),
            entries: vec![HistoryEntry {
                nonce: 3,
                status: "canonical".to_string(),
                timestamp: "2026-08-01T12:00:03Z".to_string(),
                new_commitment: Some("0xnew0003".to_string()),
                input_notes: vec![],
                output_notes: vec![HistoryNote {
                    note_id: "0xnote".to_string(),
                    tag: "p2id".to_string(),
                    note_type: "public".to_string(),
                    assets: vec![HistoryNoteAsset {
                        asset_id: "0xfaucet".to_string(),
                        kind: "fungible".to_string(),
                        amount: Some("100".to_string()),
                    }],
                    sender: None,
                    recipient: Some("0xrecipient".to_string()),
                }],
                decode_warnings: vec![],
            }],
            next_cursor: Some("cursor-token".to_string()),
        }));

    let requests = service.get_delta_history_requests_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let response = client
        .get_delta_history(&account_id, Some(10), Some("prev-cursor".to_string()))
        .await
        .expect("get_delta_history should succeed");
    assert!(response.success);
    assert_eq!(response.entries.len(), 1);
    assert_eq!(response.entries[0].nonce, 3);
    assert_eq!(response.entries[0].output_notes[0].tag, "p2id");
    assert_eq!(response.next_cursor.as_deref(), Some("cursor-token"));

    // The mock records what actually went over the wire: the request
    // message and its auth metadata, not just the mapped response.
    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let (request, timestamp, signature) = &recorded[0];
    assert_eq!(request.account_id, account_id.to_string());
    assert_eq!(request.limit, Some(10));
    assert_eq!(request.cursor.as_deref(), Some("prev-cursor"));
    assert!(*timestamp > 0, "auth timestamp metadata must be attached");
    assert!(
        signature.starts_with("0x") && signature.len() > 2,
        "auth signature metadata must be attached"
    );
}

#[tokio::test]
async fn test_get_state_success() {
    let mock_state = create_mock_account_state();
    let service = MockGuardianService::default().with_get_state(Ok(GetStateResponse {
        success: true,
        message: String::new(),
        state: Some(mock_state),
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_state(&account_id).await;

    assert!(result.is_ok());
    let response = result.unwrap();
    assert!(response.success);
    assert!(response.state.is_some());
    assert!(response.state.unwrap().state_json.contains("balance"));
}

#[tokio::test]
async fn replay_rejections_are_retried_with_fresh_timestamp_and_signature_each_attempt() {
    // Two queued replay errors force the client to use its entire retry
    // budget; the mock then serves its default success, so a passing result
    // proves both retries happened.
    let service = MockGuardianService::default()
        .with_get_state(Err(guardian_auth_status("authentication_replay", true)))
        .with_get_state(Err(guardian_auth_status("authentication_replay", true)));
    let recorded_headers = service.get_state_auth_headers_handle();

    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let response = client
        .get_state(&create_test_account_id())
        .await
        .expect("replay rejections within the retry budget must be retried to success");
    assert!(response.success);

    let attempts = recorded_headers.lock().unwrap().clone();
    assert_eq!(attempts.len(), 3, "one initial attempt plus two retries");
    assert!(
        attempts[0].0 < attempts[1].0 && attempts[1].0 < attempts[2].0,
        "every attempt must mint a strictly increasing timestamp: {attempts:?}"
    );
    let signatures: std::collections::HashSet<&String> =
        attempts.iter().map(|(_, signature)| signature).collect();
    assert_eq!(
        signatures.len(),
        3,
        "every attempt must carry a fresh signature over the new timestamp"
    );
}

#[tokio::test]
async fn replay_retries_stop_at_the_bounded_budget() {
    // Three queued replay errors exceed the two-retry budget. If the client
    // sent a fourth attempt it would hit the mock's default success, so the
    // surfaced replay error proves the bound is exact.
    let service = MockGuardianService::default()
        .with_get_state(Err(guardian_auth_status("authentication_replay", true)))
        .with_get_state(Err(guardian_auth_status("authentication_replay", true)))
        .with_get_state(Err(guardian_auth_status("authentication_replay", true)));
    let recorded_headers = service.get_state_auth_headers_handle();

    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let error = client
        .get_state(&create_test_account_id())
        .await
        .expect_err("a replay condition outlasting the retry budget must surface");
    assert!(error.is_replay_rejection());
    assert_eq!(
        recorded_headers.lock().unwrap().len(),
        3,
        "one initial attempt plus exactly two retries"
    );
}

#[tokio::test]
async fn terminal_authentication_failure_is_not_retried() {
    // Same mock semantics as above: a retry would hit the default success
    // response, so the surfaced error proves the client gave up immediately.
    let service = MockGuardianService::default()
        .with_get_state(Err(guardian_auth_status("authentication_failed", false)));

    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let error = client
        .get_state(&create_test_account_id())
        .await
        .expect_err("a terminal authentication failure must not be retried");
    assert_eq!(
        error.guardian_code().as_deref(),
        Some("authentication_failed")
    );
    assert!(!error.is_replay_rejection());
}

#[tokio::test]
async fn policies_and_proposal_checks_round_trip() {
    let service = MockGuardianService::default();
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    let account_id = create_test_account_id();

    let policies = client.get_policies(&account_id).await.unwrap();
    assert_eq!(policies.policies[0].module_id, "caps");
    assert!(policies.policies[0].params.is_some());

    let passed = client
        .check_delta_proposal(&account_id, 1, serde_json::json!({ "tx_summary": {} }))
        .await
        .unwrap();
    assert!(passed.allowed);
    assert!(!passed.complete);

    let refused = client
        .check_delta_proposal(&account_id, 0, serde_json::json!({ "tx_summary": {} }))
        .await
        .unwrap_err();
    assert!(matches!(
        refused.module_refusal(),
        Some(crate::ModuleRefusal::Denied { module: None, ref reason_code, .. }) if reason_code == "policy_denied"
    ));
    assert_eq!(
        handle.calls(),
        vec![
            "get_policies",
            "check_delta_proposal",
            "check_delta_proposal"
        ]
    );
}

#[tokio::test]
async fn test_get_canonical_nonce_success() {
    let service =
        MockGuardianService::default().with_get_canonical_nonce(Ok(GetCanonicalNonceResponse {
            success: true,
            message: String::new(),
            account_id: "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string(),
            nonce: 9,
            commitment: "0x123".to_string(),
            error_code: String::new(),
        }));
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();

    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);
    let account_id = create_test_account_id();
    let response = client
        .get_canonical_nonce(&account_id)
        .await
        .expect("canonical nonce should resolve");

    assert_eq!(response.nonce, 9);
    assert_eq!(response.commitment, "0x123");
    assert_eq!(handle.calls(), vec!["get_canonical_nonce".to_string()]);
}

#[tokio::test]
async fn test_get_canonical_nonce_server_error() {
    let service =
        MockGuardianService::default().with_get_canonical_nonce(Ok(GetCanonicalNonceResponse {
            success: false,
            message: "State not found".to_string(),
            account_id: String::new(),
            nonce: 0,
            commitment: String::new(),
            error_code: "state_not_found".to_string(),
        }));
    let endpoint = start_mock_server(service).await.unwrap();

    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);
    let err = client
        .get_canonical_nonce(&create_test_account_id())
        .await
        .expect_err("unsuccessful response should be an error");
    assert!(err.to_string().contains("State not found"), "{err}");
}

#[tokio::test]
async fn test_get_canonical_nonce_defaults_to_the_persistent_state() {
    let service = MockGuardianService::default();
    let handle = service.handle();
    handle.set_persistent_get_state(GetStateResponse {
        success: true,
        message: String::new(),
        state: Some(AccountState {
            commitment: "0xfeed".to_string(),
            ..create_mock_account_state()
        }),
    });
    let endpoint = start_mock_server(service).await.unwrap();

    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);
    let response = client
        .get_canonical_nonce(&create_test_account_id())
        .await
        .expect("derived head should resolve");

    assert_eq!(response.commitment, "0xfeed");
    assert_eq!(response.nonce, 0, "non-account blobs derive nonce 0");
}

#[tokio::test]
async fn test_get_state_tail_returns_the_tail_and_the_queue_behind_it() {
    let tail_state = AccountState {
        commitment: "0xc1".to_string(),
        ..create_mock_account_state()
    };
    let service = MockGuardianService::default().with_get_state_tail(Ok(GetStateTailResponse {
        success: true,
        message: String::new(),
        state: Some(tail_state.clone()),
        queue: vec![QueuedCandidate {
            nonce: 5,
            prev_commitment: "0xc0".to_string(),
            new_commitment: "0xc1".to_string(),
        }],
        error_code: String::new(),
        accepts_submissions: true,
    }));
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let response = client
        .get_state_tail(&create_test_account_id())
        .await
        .expect("the tail is served");

    assert_eq!(response.state, Some(tail_state));
    assert_eq!(response.queue.len(), 1);
    assert_eq!(response.queue[0].nonce, 5);
    assert_eq!(response.queue[0].new_commitment, "0xc1");
    assert!(response.accepts_submissions);
}

/// A server before 0.19.0 has no `GetStateTail`: the call fails with the
/// gRPC status, not as a refused signature.
#[tokio::test]
async fn test_get_state_tail_on_an_older_server_is_unimplemented() {
    let endpoint = start_mock_server(MockGuardianService::default())
        .await
        .unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let error = client
        .get_state_tail(&create_test_account_id())
        .await
        .expect_err("an older server cannot serve the tail");

    assert!(
        matches!(&error, ClientError::Status(status) if status.code() == tonic::Code::Unimplemented),
        "{error:?}"
    );
}

#[tokio::test]
async fn test_get_state_tail_is_signed_by_an_active_session() {
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_get_state_tail(Ok(GetStateTailResponse {
            success: true,
            message: String::new(),
            state: Some(create_mock_account_state()),
            queue: vec![],
            error_code: String::new(),
            accepts_submissions: true,
        }));
    let request_auth = service.get_state_tail_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    client
        .get_state_tail(&create_test_account_id())
        .await
        .unwrap();
    assert_eq!(
        request_auth.lock().unwrap().last().unwrap().0,
        "",
        "the wallet signs while no session is active"
    );

    let info = client.start_session(session_options()).await.unwrap();
    client
        .get_state_tail(&create_test_account_id())
        .await
        .unwrap();
    assert_eq!(
        request_auth.lock().unwrap().last().unwrap(),
        &("session-v2".to_string(), info.session_public_key.clone())
    );
}

#[tokio::test]
async fn test_get_state_not_found() {
    let service = MockGuardianService::default().with_get_state(Ok(GetStateResponse {
        success: false,
        message: "State not found".to_string(),
        state: None,
    }));

    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let account_id = create_test_account_id();

    let result = client.get_state(&account_id).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        ClientError::ServerError(msg) => {
            assert_eq!(msg, "State not found");
        }
        e => panic!("Expected ServerError, got: {:?}", e),
    }
}

#[tokio::test]
async fn test_signer_pubkey_hex_without_signer() {
    let service = MockGuardianService::default();
    let endpoint = start_mock_server(service).await.unwrap();
    let client = GuardianClient::connect(endpoint).await.unwrap();

    let result = client.signer_pubkey_hex();

    assert!(result.is_err());
    match result.unwrap_err() {
        ClientError::InvalidResponse(msg) => {
            assert!(msg.contains("no signer configured"));
        }
        e => panic!("Expected InvalidResponse, got: {:?}", e),
    }
}

#[tokio::test]
async fn test_signer_pubkey_hex_with_signer() {
    let service = MockGuardianService::default();
    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let expected_pubkey = signer.public_key_hex();
    let client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let result = client.signer_pubkey_hex();

    assert!(result.is_ok());
    assert_eq!(result.unwrap(), expected_pubkey);
}

// --- lookup_account_by_key_commitment -

fn lookup_test_signer() -> (Arc<dyn Signer>, String) {
    let signer = Arc::new(FalconKeyStore::new(SecretKey::new())) as Arc<dyn Signer>;
    let commitment_hex = signer.commitment_hex();
    (signer, commitment_hex)
}

#[tokio::test]
async fn test_lookup_account_by_key_commitment_single_match() {
    let service = MockGuardianService::default().with_get_account_by_key_commitment(Ok(
        GetAccountByKeyCommitmentResponse {
            accounts: vec![AccountRef {
                account_id: "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b".to_string(),
            }],
        },
    ));

    let endpoint = start_mock_server(service).await.unwrap();
    let (signer, commitment_hex) = lookup_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let response = client
        .lookup_account_by_key_commitment(&commitment_hex)
        .await
        .expect("happy path returns Ok");
    assert_eq!(response.accounts.len(), 1);
    assert_eq!(
        response.accounts[0].account_id,
        "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b"
    );
}

#[tokio::test]
async fn test_lookup_account_by_key_commitment_empty_result() {
    // Empty list MUST surface as a successful response (not an error) so the
    // SDK matches the server contract: the multisig recoverByKey helper relies
    // on this to distinguish "no matches" from a real RPC failure.
    let service = MockGuardianService::default().with_get_account_by_key_commitment(Ok(
        GetAccountByKeyCommitmentResponse { accounts: vec![] },
    ));

    let endpoint = start_mock_server(service).await.unwrap();
    let (signer, commitment_hex) = lookup_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let response = client
        .lookup_account_by_key_commitment(&commitment_hex)
        .await
        .expect("empty list is a successful response");
    assert!(response.accounts.is_empty());
}

#[tokio::test]
async fn test_lookup_account_by_key_commitment_multi_match() {
    let service = MockGuardianService::default().with_get_account_by_key_commitment(Ok(
        GetAccountByKeyCommitmentResponse {
            accounts: vec![
                AccountRef {
                    account_id: "0xaaaaaaaaaaaaaa012aaaaaaaaaaaaa".to_string(),
                },
                AccountRef {
                    account_id: "0xbbbbbbbabbbbbb013bbbbbbbbbbbbb".to_string(),
                },
            ],
        },
    ));

    let endpoint = start_mock_server(service).await.unwrap();
    let (signer, commitment_hex) = lookup_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let response = client
        .lookup_account_by_key_commitment(&commitment_hex)
        .await
        .expect("multi-match returns all entries");
    assert_eq!(response.accounts.len(), 2);
    let ids: Vec<&str> = response
        .accounts
        .iter()
        .map(|a| a.account_id.as_str())
        .collect();
    assert!(ids.contains(&"0xaaaaaaaaaaaaaa012aaaaaaaaaaaaa"));
    assert!(ids.contains(&"0xbbbbbbbabbbbbb013bbbbbbbbbbbbb"));
}

#[tokio::test]
async fn test_lookup_account_by_key_commitment_unauthenticated_error_propagates() {
    let service = MockGuardianService::default().with_get_account_by_key_commitment(Err(
        Status::unauthenticated(
            "submitted public key does not derive to the queried key_commitment",
        ),
    ));

    let endpoint = start_mock_server(service).await.unwrap();
    let (signer, commitment_hex) = lookup_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let result = client
        .lookup_account_by_key_commitment(&commitment_hex)
        .await;
    let err = result.expect_err("unauthenticated must propagate as ClientError");
    match err {
        ClientError::Status(status) => {
            assert_eq!(status.code(), tonic::Code::Unauthenticated);
        }
        other => panic!("expected Status error, got {other:?}"),
    }
}

#[tokio::test]
async fn test_lookup_account_by_key_commitment_rejects_invalid_commitment_hex() {
    // The client SHOULD fail-fast on a malformed commitment before issuing
    // the gRPC call, so misconfigured callers get a clear local error.
    let service = MockGuardianService::default();
    let endpoint = start_mock_server(service).await.unwrap();
    let (signer, _commitment_hex) = lookup_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer);

    let result = client.lookup_account_by_key_commitment("not-hex").await;
    let err = result.expect_err("malformed hex must fail locally");
    match err {
        ClientError::InvalidResponse(msg) => {
            assert!(msg.contains("Invalid key_commitment hex"), "{msg}");
        }
        other => panic!("expected InvalidResponse, got {other:?}"),
    }
}

const TEST_GUARDIAN_COMMITMENT: &str =
    "0x0500000000000000060000000000000007000000000000000800000000000000";

fn session_options() -> StartSessionOptions {
    StartSessionOptions {
        network: "devnet".to_string(),
        ttl: std::time::Duration::from_secs(3600),
    }
}

#[tokio::test]
async fn test_start_session_signs_grant_with_wallet_and_signs_requests_with_session_key() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let grants = service.create_session_requests_handle();
    let request_auth = service.get_state_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer.clone());

    let info = client.start_session(session_options()).await.unwrap();

    let request = grants.lock().unwrap()[0].clone();
    let fields = request.grant.clone().expect("grant fields");
    assert_eq!(request.scheme, "falcon");
    assert_eq!(
        request.public_key, None,
        "Falcon embeds the key in the signature"
    );
    assert_eq!(fields.network, "devnet");
    assert_eq!(fields.guardian_commitment, TEST_GUARDIAN_COMMITMENT);
    assert_eq!(fields.signer_commitment, signer.commitment_hex());
    assert_eq!(fields.session_public_key, info.session_public_key);
    assert_eq!(fields.expires_at - fields.issued_at, 3600);

    // The wallet signature verifies over the grant digest.
    let session_key = guardian_shared::session_grant::parse_session_public_key(
        &hex::decode(fields.session_public_key.trim_start_matches("0x")).unwrap(),
    )
    .unwrap();
    assert_eq!(fields.origin, "", "a native client names no origin");
    let grant = guardian_shared::session_grant::SessionGrant::new(
        signer.commitment(),
        &session_key,
        "",
        fields.issued_at,
        fields.expires_at,
        miden_protocol::Word::from_hex(TEST_GUARDIAN_COMMITMENT).unwrap(),
        "devnet",
    )
    .unwrap();
    let signature =
        miden_protocol::crypto::dsa::falcon512_poseidon2::Signature::from_hex(&request.signature)
            .unwrap();
    assert!(signature.public_key().verify(grant.to_word(), &signature));

    client.get_state(&create_test_account_id()).await.unwrap();
    assert_eq!(
        request_auth.lock().unwrap().last().unwrap(),
        &("session-v2".to_string(), info.session_public_key.clone())
    );
}

#[tokio::test]
async fn test_configure_keeps_using_the_wallet_while_a_session_is_active() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let configure_auth = service.configure_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    let auth = AuthConfig {
        auth_type: Some(AuthType::MidenFalconRpo(MidenFalconRpoAuth {
            cosigner_commitments: vec![],
        })),
    };
    client
        .configure(&create_test_account_id(), auth, serde_json::json!({}))
        .await
        .unwrap();

    assert_eq!(configure_auth.lock().unwrap().as_slice(), [String::new()]);
}

#[tokio::test]
async fn test_push_delta_uses_the_session_and_abandon_the_wallet() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let formats = service.push_and_abandon_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    let account_id = create_test_account_id();
    client
        .push_delta(&account_id, 1, "0x00", serde_json::json!({}))
        .await
        .unwrap();
    client
        .abandon_candidate(&account_id, 1, "0x00")
        .await
        .unwrap();

    assert_eq!(
        formats.lock().unwrap().as_slice(),
        [
            ("push_delta".to_string(), "session-v2".to_string()),
            ("abandon_delta_candidate".to_string(), String::new()),
        ]
    );
}

#[tokio::test]
async fn test_a_push_guardian_takes_only_from_the_wallet_is_re_signed_by_the_wallet() {
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_push_delta(Err(guardian_auth_status(
            "wallet_signature_required",
            false,
        )));
    let formats = service.push_and_abandon_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    client
        .push_delta(&create_test_account_id(), 1, "0x00", serde_json::json!({}))
        .await
        .unwrap();

    assert_eq!(
        formats.lock().unwrap().as_slice(),
        [
            ("push_delta".to_string(), "session-v2".to_string()),
            ("push_delta".to_string(), String::new()),
        ]
    );
    assert!(client.session().is_some());
}

#[tokio::test]
async fn test_execute_delta_proposal_uses_the_session() {
    let envelope = crate::ExecutionEnvelope {
        account_id: create_test_account_id().to_string(),
        proposal_id: "0x2222".to_string(),
        state: "pending".to_string(),
        error: None,
        delta_nonce: None,
        newly_accepted: true,
        proposal_exists: true,
        ignored_signatures: 0,
        updated_at: "2026-09-30T12:00:00Z".to_string(),
        attempt: 1,
    };
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_execution(Ok(envelope.clone()))
        .with_execution(Ok(envelope));
    let formats = service.push_and_abandon_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    let account_id = create_test_account_id();
    client
        .execute_delta_proposal(&account_id, "0x2222")
        .await
        .unwrap();
    client
        .execute_delta_proposal(&account_id, "0x2222")
        .await
        .unwrap();

    assert_eq!(
        formats.lock().unwrap().as_slice(),
        [
            (
                "execute_delta_proposal".to_string(),
                "session-v2".to_string()
            ),
            (
                "execute_delta_proposal".to_string(),
                "session-v2".to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn test_session_signs_the_grpc_envelope_of_the_operation() {
    let envelope = crate::ExecutionEnvelope {
        account_id: create_test_account_id().to_string(),
        proposal_id: "0x2222".to_string(),
        state: "pending".to_string(),
        error: None,
        delta_nonce: None,
        newly_accepted: true,
        proposal_exists: true,
        ignored_signatures: 0,
        updated_at: "2026-09-30T12:00:00Z".to_string(),
        attempt: 1,
    };
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_execution(Ok(envelope));
    let handle = service.handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    let info = client.start_session(session_options()).await.unwrap();
    let account_id = create_test_account_id();
    client
        .execute_delta_proposal(&account_id, "0x2222")
        .await
        .unwrap();

    let signed = handle.execute_requests().pop().expect("execute recorded");
    let message = guardian_shared::auth_request_message::AuthRequestMessage::new(
        account_id,
        signed.timestamp,
        guardian_shared::auth_request_payload::AuthRequestPayload::for_operation(
            guardian_shared::auth_request_payload::SignedOperation::ExecuteDeltaProposal,
            &prost::Message::encode_to_vec(&signed.request),
        ),
    );
    let public_key = hex::decode(info.session_public_key.trim_start_matches("0x")).unwrap();
    let signature = hex::decode(signed.signature_hex.trim_start_matches("0x")).unwrap();
    let verifies_as = |transport, operation| {
        let envelope = guardian_shared::session_request::SessionRequestEnvelope::new(
            transport, operation, &message,
        );
        guardian_shared::session_key::verify_bytes(&public_key, &envelope.to_bytes(), &signature)
            .is_ok()
    };
    use guardian_shared::session_request::{SessionOperation, SessionTransport};
    assert!(verifies_as(
        SessionTransport::Grpc,
        SessionOperation::ExecuteDeltaProposal
    ));
    assert!(!verifies_as(
        SessionTransport::Http,
        SessionOperation::ExecuteDeltaProposal
    ));
    assert!(!verifies_as(
        SessionTransport::Grpc,
        SessionOperation::PushDelta
    ));
}

#[tokio::test]
async fn test_session_writes_to_one_account_take_turns_across_clients_sharing_the_session() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let endpoint = start_mock_server(service).await.unwrap();
    let wallet = create_test_signer();
    let mut first = GuardianClient::connect(endpoint.clone())
        .await
        .unwrap()
        .with_signer(wallet.clone());
    first.start_session(session_options()).await.unwrap();
    let slot = first.session_slot();
    let second = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(wallet)
        .with_session_slot(slot);
    let account = create_test_account_id();
    let other_account = AccountId::from_hex("0x7c7c7c7c7c7c7c017c7c7c7c7c7c7c").unwrap();

    let turn = first
        .session_write_turn(&account)
        .await
        .expect("active session");
    let waiting = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        second.session_write_turn(&account),
    )
    .await;
    assert!(waiting.is_err(), "the second write waits for the first");
    let other_turn = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        second.session_write_turn(&other_account),
    )
    .await;
    assert!(
        matches!(other_turn, Ok(Some(_))),
        "another account is not held up"
    );
    drop(other_turn);
    drop(turn);
    assert!(
        matches!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                second.session_write_turn(&account)
            )
            .await,
            Ok(Some(_))
        ),
        "its turn comes once the first write is done"
    );
}

#[tokio::test]
async fn test_a_write_queued_on_a_replaced_session_waits_for_the_new_session_turn() {
    let service = MockGuardianService::default();
    let handle = service.handle();
    handle.set_persistent_get_pubkey(TEST_GUARDIAN_COMMITMENT);
    let endpoint = start_mock_server(service).await.unwrap();
    let wallet = create_test_signer();
    let mut first = GuardianClient::connect(endpoint.clone())
        .await
        .unwrap()
        .with_signer(wallet.clone());
    first.start_session(session_options()).await.unwrap();
    let mut second = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(wallet)
        .with_session_slot(first.session_slot());
    let account = create_test_account_id();
    let pushes = || {
        handle
            .calls()
            .iter()
            .filter(|call| *call == "push_delta_proposal")
            .count()
    };

    let replaced_turn = first.session_write_turn(&account).await.unwrap();
    let queued = tokio::spawn(async move {
        second
            .push_delta_proposal(&account, 1, serde_json::json!({}))
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    first.start_session(session_options()).await.unwrap();
    let current_turn = first.session_write_turn(&account).await.unwrap();
    drop(replaced_turn);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(pushes(), 0, "the write waits for the new session's turn");

    drop(current_turn);
    queued.await.unwrap().unwrap();
    assert_eq!(pushes(), 1);
}

#[tokio::test]
async fn test_start_session_refuses_a_server_without_session_request_version_2() {
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_session_request_auth_version(0);
    let logouts = service.revoke_session_auth_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());

    let error = client
        .start_session(session_options())
        .await
        .expect_err("a server that signs no version 2 requests is refused");
    assert!(error.is_unsupported_auth_version(), "{error}");
    assert!(client.session().is_none(), "no session is kept");
    assert_eq!(
        logouts.lock().unwrap().len(),
        1,
        "the session it registered is logged out"
    );
}

#[tokio::test]
async fn test_revoke_all_sessions_is_wallet_signed_and_drops_the_active_session() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let calls = service.revoke_all_sessions_calls_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer.clone());
    client.start_session(session_options()).await.unwrap();

    assert_eq!(client.revoke_all_sessions().await.unwrap(), 2);
    assert!(client.session().is_none());

    let (request, pubkey, signature, timestamp) = calls.lock().unwrap()[0].clone();
    assert_eq!(request.signer_commitment, signer.commitment_hex());
    assert_eq!(pubkey, signer.public_key_hex());
    let digest = guardian_shared::session_grant::SessionRevokeAllMessage::new(
        signer.commitment(),
        timestamp,
    )
    .to_word();
    let signature =
        miden_protocol::crypto::dsa::falcon512_poseidon2::Signature::from_hex(&signature).unwrap();
    assert!(signature.public_key().verify(digest, &signature));
}

#[tokio::test]
async fn test_an_ended_session_is_dropped_and_the_wallet_takes_over() {
    for code in ["session_revoked", "session_expired"] {
        let service = MockGuardianService::default()
            .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
            .with_get_state(Err(guardian_auth_status(code, false)));
        let request_auth = service.get_state_auth_formats_handle();
        let endpoint = start_mock_server(service).await.unwrap();
        let signer = create_test_signer();
        let mut client = GuardianClient::connect(endpoint)
            .await
            .unwrap()
            .with_signer(signer.clone());
        client.start_session(session_options()).await.unwrap();

        let error = client
            .get_state(&create_test_account_id())
            .await
            .expect_err("the server ended the session");
        assert!(error.is_ended_session(), "{code}");
        assert!(client.session().is_none(), "{code}: session dropped");

        client.get_state(&create_test_account_id()).await.unwrap();
        assert_eq!(
            request_auth.lock().unwrap().last().unwrap(),
            &(String::new(), signer.public_key_hex()),
            "{code}: the wallet signs the next request"
        );
    }
}

#[tokio::test]
async fn test_a_session_not_accepted_by_guardian_is_dropped() {
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_get_state(Err(guardian_auth_status("authentication_failed", false)));
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    client
        .get_state(&create_test_account_id())
        .await
        .expect_err("Guardian no longer knows the session key");
    assert!(client.session().is_none());
}

#[tokio::test]
async fn test_a_session_survives_an_account_its_wallet_does_not_cosign() {
    let service = MockGuardianService::default()
        .with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()))
        .with_get_state(Err(guardian_auth_status("authorization_failed", false)));
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    client
        .get_state(&create_test_account_id())
        .await
        .expect_err("the wallet does not cosign this account");
    assert!(
        client.session().is_some(),
        "the session still works for the wallet's other accounts"
    );
}

#[tokio::test]
async fn test_a_session_only_signs_for_the_wallet_that_granted_it() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let request_auth = service.get_state_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(create_test_signer());
    client.start_session(session_options()).await.unwrap();

    let other = create_test_signer();
    let mut client = client.with_signer(other.clone());
    assert!(
        client.session().is_none(),
        "the session belongs to the first wallet"
    );
    client.get_state(&create_test_account_id()).await.unwrap();
    assert_eq!(
        request_auth.lock().unwrap().last().unwrap(),
        &(String::new(), other.public_key_hex())
    );
}

#[tokio::test]
async fn test_start_session_rejects_a_lifetime_guardian_never_accepts() {
    let mut client = GuardianClient::connect(
        start_mock_server(MockGuardianService::default())
            .await
            .unwrap(),
    )
    .await
    .unwrap()
    .with_signer(create_test_signer());
    for ttl in [
        MIN_SESSION_TTL,
        MIN_SESSION_TTL + std::time::Duration::from_millis(500),
        MAX_SESSION_TTL + std::time::Duration::from_secs(1),
    ] {
        let options = StartSessionOptions {
            ttl,
            ..session_options()
        };
        assert!(client.start_session(options).await.is_err(), "{ttl:?}");
    }
}

#[tokio::test]
async fn test_revoke_session_signs_logout_with_session_key_then_falls_back_to_wallet() {
    let service =
        MockGuardianService::default().with_get_pubkey(Ok(TEST_GUARDIAN_COMMITMENT.to_string()));
    let logouts = service.revoke_session_auth_handle();
    let request_auth = service.get_state_auth_formats_handle();
    let endpoint = start_mock_server(service).await.unwrap();
    let signer = create_test_signer();
    let mut client = GuardianClient::connect(endpoint)
        .await
        .unwrap()
        .with_signer(signer.clone());
    let info = client.start_session(session_options()).await.unwrap();

    assert!(client.revoke_session().await.unwrap());
    assert!(client.session().is_none());

    let (pubkey, signature, timestamp) = logouts.lock().unwrap()[0].clone();
    assert_eq!(pubkey, info.session_public_key);
    let key = hex::decode(pubkey.trim_start_matches("0x")).unwrap();
    let key = guardian_shared::session_grant::parse_session_public_key(&key).unwrap();
    let digest =
        guardian_shared::session_grant::SessionLogoutMessage::new(&key, timestamp).to_word();
    let signature = hex::decode(signature.trim_start_matches("0x")).unwrap();
    guardian_shared::session_key::verify(&key, digest, &signature).unwrap();

    client.get_state(&create_test_account_id()).await.unwrap();
    assert_eq!(
        request_auth.lock().unwrap().last().unwrap(),
        &(String::new(), signer.public_key_hex())
    );
    assert!(
        !client.revoke_session().await.unwrap(),
        "no session left to revoke"
    );
}
