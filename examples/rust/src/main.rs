mod falcon;
mod multisig;

use std::path::Path;
use std::sync::Arc;

use clap::{Parser, ValueEnum};
use miden_client::account::Account;
use miden_client::builder::ClientBuilder;
use miden_client::keystore::FilesystemKeyStore;
use miden_client::note_transport::grpc::GrpcNoteTransportClient;
use miden_client::rpc::Endpoint;
use miden_client::{
    Client, ClientError, Deserializable, Felt, RemoteTransactionProver, Serializable, Word,
};
use miden_client_sqlite_store::SqliteStore;

use miden_protocol::account::auth::Signature as AccountSignature;
use miden_protocol::crypto::dsa::falcon512_eidos::Signature as RawFalconSignature;
use miden_standards::account::auth::{FeeConversionInfo, MultisigAuthArgs};

use guardian_client::auth_config::AuthType;
use guardian_client::{
    verify_commitment_signature, AuthConfig, FalconKeyStore, GuardianClient, MidenFalconRpoAuth,
};
use guardian_shared::hex::FromHex;
use guardian_shared::ToJson;

use tempfile::TempDir;

const CEDAR_RPC_HOST: &str = "rpc.cedar.miden.io";
const CEDAR_PROVER_ENDPOINT: &str = "https://tx-prover.cedar.miden.io";
const CEDAR_NOTE_TRANSPORT_ENDPOINT: &str = "https://transport.cedar.miden.io";

fn cedar_endpoint() -> Endpoint {
    Endpoint::new("https".to_string(), CEDAR_RPC_HOST.to_string(), None)
}

/// miden-client presets devnet, testnet and mainnet; Cedar has no upstream
/// preset, so its prover and note transport are wired here.
fn configured_client_builder(endpoint: &Endpoint) -> ClientBuilder<FilesystemKeyStore> {
    if endpoint == &Endpoint::devnet() {
        ClientBuilder::<FilesystemKeyStore>::for_devnet()
    } else if endpoint == &Endpoint::testnet() {
        ClientBuilder::<FilesystemKeyStore>::for_testnet()
    } else if endpoint == &cedar_endpoint() {
        ClientBuilder::<FilesystemKeyStore>::new()
            .grpc_client(endpoint, Some(10_000))
            .prover(Arc::new(RemoteTransactionProver::new(
                CEDAR_PROVER_ENDPOINT.to_string(),
            )))
            .note_transport(Arc::new(GrpcNoteTransportClient::new(
                CEDAR_NOTE_TRANSPORT_ENDPOINT.to_string(),
                10_000,
            )))
    } else if endpoint == &Endpoint::mainnet() {
        ClientBuilder::<FilesystemKeyStore>::for_mainnet()
    } else if endpoint == &Endpoint::localhost() {
        ClientBuilder::<FilesystemKeyStore>::for_localhost()
    } else {
        ClientBuilder::<FilesystemKeyStore>::new().grpc_client(endpoint, Some(10_000))
    }
}

#[derive(Debug, Clone, ValueEnum)]
enum Network {
    Local,
    Devnet,
    Testnet,
    Cedar,
    Mainnet,
}

#[derive(Parser, Debug)]
#[command(name = "guardian-rust-example")]
#[command(about = "GUARDIAN Multi-Client E2E Flow Example")]
struct Args {
    /// Network to connect to
    #[arg(long, value_enum, default_value = "local")]
    network: Network,
}

fn commitment_from_hex(hex_commitment: &str) -> Result<Word, String> {
    let trimmed = hex_commitment.strip_prefix("0x").unwrap_or(hex_commitment);
    let bytes = hex::decode(trimmed)
        .map_err(|err| format!("Failed to decode commitment hex '{hex_commitment}': {err}"))?;

    Word::read_from_bytes(&bytes)
        .map_err(|err| format!("Failed to deserialize commitment word '{hex_commitment}': {err}"))
}

async fn create_miden_client(
    data_dir: &Path,
    endpoint: &Endpoint,
) -> Result<Client<FilesystemKeyStore>, String> {
    let store_path = data_dir.join("miden-client.sqlite");
    let store = SqliteStore::new(store_path)
        .await
        .map_err(|err| format!("Failed to open SQLite store: {err}"))?;
    let store = Arc::new(store);

    configured_client_builder(endpoint)
        .store(store)
        .tx_discard_delta(Some(20))
        .max_block_number_delta(256)
        .build()
        .await
        .map_err(|err| format!("Failed to create Miden client: {err}"))
}

// The Err variant is upstream's `miden_client::ClientError`, propagated verbatim.
#[allow(clippy::result_large_err)]
async fn add_account_and_sync(
    client: &mut Client<FilesystemKeyStore>,
    account: &Account,
) -> Result<(), ClientError> {
    client.add_account(account, false).await?;
    client.sync_state().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    println!("=== GUARDIAN Multi-Client E2E Flow ===\n");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let keystore =
        FilesystemKeyStore::new(temp_dir.path().to_path_buf()).expect("Failed to create keystore");

    println!("Setup: Generating keys...");

    let (_client1_full_pubkey_hex, client1_commitment_hex, client1_secret_key) =
        falcon::generate_falcon_keypair(&keystore);
    let (_client2_full_pubkey_hex, client2_commitment_hex, client2_secret_key) =
        falcon::generate_falcon_keypair(&keystore);

    println!("  ✓ Client 1 commitment: {client1_commitment_hex}...");
    println!("  ✓ Client 2 commitment: {client2_commitment_hex}...");
    println!();

    let miden_endpoint = match args.network {
        Network::Local => {
            println!("Step 1: Connect to GUARDIAN and Miden node (local)...");
            Endpoint::new("http".to_string(), "localhost".to_string(), Some(57291))
        }
        Network::Devnet => {
            println!("Step 1: Connect to GUARDIAN and Miden node (devnet)...");
            Endpoint::new("https".to_string(), "rpc.devnet.miden.io".to_string(), None)
        }
        Network::Testnet => {
            println!("Step 1: Connect to GUARDIAN and Miden node (testnet)...");
            Endpoint::new(
                "https".to_string(),
                "rpc.testnet.miden.io".to_string(),
                None,
            )
        }
        Network::Cedar => {
            println!("Step 1: Connect to GUARDIAN and Miden node (cedar)...");
            cedar_endpoint()
        }
        Network::Mainnet => {
            println!("Step 1: Connect to GUARDIAN and Miden node (mainnet)...");
            Endpoint::mainnet()
        }
    };

    let client1_signer = Arc::new(FalconKeyStore::new(client1_secret_key.clone()));

    let guardian_endpoint = "http://localhost:50051".to_string();
    let mut guardian_client1 = match GuardianClient::connect(guardian_endpoint.clone()).await {
        Ok(client) => client.with_signer(client1_signer),
        Err(e) => {
            println!("  ✗ Failed to connect to GUARDIAN: {}", e);
            println!("  Hint: Start GUARDIAN server with: cargo run --package guardian-server --bin server");
            return Ok(());
        }
    };

    let server_commitment_hex = match guardian_client1.get_pubkey(None).await {
        Ok((commitment, _)) => {
            println!("  ✓ Connected to GUARDIAN server");
            println!("  ✓ Server commitment: {}...", &commitment[..18]);
            commitment
        }
        Err(e) => {
            println!("  ✗ Failed to get server commitment: {}", e);
            return Ok(());
        }
    };

    let mut miden_client = match create_miden_client(temp_dir.path(), &miden_endpoint).await {
        Ok(client) => {
            println!("  ✓ Connected to Miden node");
            client
        }
        Err(e) => {
            println!("  ✗ Failed to create Miden client: {}", e);
            if matches!(args.network, Network::Local) {
                println!("  Hint: Start Miden node on port 57291");
            }
            return Ok(());
        }
    };

    println!();

    println!("Step 2: Creating multisig GUARDIAN account...");

    // Use random seed to avoid conflicts with existing accounts
    let init_seed: [u8; 32] = rand::random();
    let account = multisig::create_multisig_guardian_account(
        &client1_commitment_hex,
        &client2_commitment_hex,
        &server_commitment_hex,
        init_seed,
    );

    let account_id = account.id();
    println!("  ✓ Account ID: {}", account_id);
    println!("  ✓ Multisig: 2-of-2 with GUARDIAN");

    if let Err(e) = add_account_and_sync(&mut miden_client, &account).await {
        println!("  ✗ Failed to add account to Miden client: {}", e);
        return Ok(());
    }
    println!("  ✓ Account synced with Miden node");
    println!(
        "  ! On a chain with a non-zero verification_base_fee, fund this account with the \
         native fee asset before the first execute below: the guarded auth procedure pays \
         the fee before the transaction summary exists, so an empty vault aborts with \
         \"the amount of the asset in the vault is less than the amount to remove\"."
    );
    println!();

    println!("Step 3: Client 1 - Configure account in GUARDIAN...");

    let auth_config = AuthConfig {
        auth_type: Some(AuthType::MidenFalconRpo(MidenFalconRpoAuth {
            cosigner_commitments: vec![
                client1_commitment_hex.clone(),
                client2_commitment_hex.clone(),
            ],
        })),
    };

    let account_bytes = guardian_shared::protobuf::ProtocolMessage::encode(&account);
    let account_base64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &account_bytes);

    let initial_state = serde_json::json!({
        "data": account_base64,
        "account_id": account_id.to_string(),
    });

    match guardian_client1
        .configure(&account_id, auth_config, initial_state)
        .await
    {
        Ok(response) => {
            println!("  ✓ {}", response.message);
        }
        Err(e) => {
            println!("  ✗ Configuration failed: {}", e);
            return Ok(());
        }
    };
    println!();

    println!("Step 4: Client 2 - Pull state from GUARDIAN...");

    let client2_signer = Arc::new(FalconKeyStore::new(client2_secret_key.clone()));

    let mut guardian_client2 = GuardianClient::connect(guardian_endpoint.clone())
        .await
        .expect("Failed to connect")
        .with_signer(client2_signer);

    let retrieved_account = match guardian_client2.get_state(&account_id).await {
        Ok(response) => {
            println!("  ✓ {}", response.message);
            if let Some(state) = response.state {
                let state_value: serde_json::Value =
                    serde_json::from_str(&state.state_json).expect("Failed to parse state_json");

                if let Some(data_str) = state_value["data"].as_str() {
                    let bytes = base64::Engine::decode(
                        &base64::engine::general_purpose::STANDARD,
                        data_str,
                    )
                    .expect("Failed to decode account data");
                    match <Account as guardian_shared::protobuf::ProtocolMessage>::decode(&bytes) {
                        Ok(account) => Some(account),
                        Err(e) => {
                            println!("  ✗ Failed to deserialize: {}", e);
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            }
        }
        Err(e) => {
            println!("  ✗ Failed to get state: {}", e);
            None
        }
    };
    println!();

    if let Some(account) = retrieved_account {
        println!("Step 5: Client 2 - Simulate transaction (update to 3-of-3)...");
        let (_new_cosigner_full_pubkey_hex, new_cosigner_commitment_hex, _new_cosigner_secret_key) =
            falcon::generate_falcon_keypair(&keystore);

        let signer_commitments = match [
            &client1_commitment_hex,
            &client2_commitment_hex,
            &new_cosigner_commitment_hex,
        ]
        .into_iter()
        .map(|hex_commitment| commitment_from_hex(hex_commitment))
        .collect::<Result<Vec<_>, _>>()
        {
            Ok(commitments) => commitments,
            Err(err) => {
                println!("  ✗ Failed to parse signer commitments: {}", err);
                return Ok(());
            }
        };

        let salt = Word::from([
            Felt::new_unchecked(42),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]);
        // Since Miden 0.17 the fee asset lives in the protocol configuration, which
        // the client stores from each sync; the auth args name its fee faucet.
        let header = match miden_client.get_latest_block_header().await {
            Ok(header) => header,
            Err(err) => {
                println!("  ✗ Failed to read the latest block header: {}", err);
                return Ok(());
            }
        };
        let fee_faucet_id = match miden_client
            .get_protocol_config(header.protocol_config_commitment())
            .await
        {
            Ok(config) => config.fee_asset_id().faucet_id(),
            Err(err) => {
                println!("  ✗ No protocol configuration stored; sync first: {}", err);
                return Ok(());
            }
        };
        let auth_args = MultisigAuthArgs::new(header.block_num(), salt)
            .with_conversion_info(FeeConversionInfo::one_to_one(fee_faucet_id));

        let (tx_request, _config_hash) = match multisig::build_update_signers_transaction_request(
            3,
            &signer_commitments,
            &auth_args,
            vec![],
        ) {
            Ok(req) => req,
            Err(err) => {
                println!("  ✗ Failed to build transaction request: {}", err);
                return Ok(());
            }
        };

        let tx_summary = match miden_client
            .execute_transaction(account.id(), tx_request)
            .await
        {
            Err(ClientError::TransactionExecutorError(
                miden_client::transaction::TransactionExecutorError::Unauthorized(tx_summary),
            )) => {
                println!("  ✓ Transaction summary created");
                tx_summary
            }
            Ok(_) => {
                println!("  ✗ Expected Unauthorized error but transaction succeeded");
                return Ok(());
            }
            Err(e) => {
                println!("  ✗ Simulation failed: {:?}", e);
                return Ok(());
            }
        };
        println!();

        // A multisig delta is acknowledged only when a matching proposal
        // on GUARDIAN carries a threshold of verified cosigner signatures
        // (issue #524), so the summary is registered as a proposal and
        // approved by both cosigners before the push.
        println!("Step 6: Register proposal and collect cosigner approvals...");

        let tx_summary_json = tx_summary.to_json();
        // Proposals and deltas carry the nonce the transaction leaves the
        // account at, one past the account's current nonce; GUARDIAN
        // refuses any other label.
        // The proposal also names the state the summary was built on; with
        // candidates queued, GUARDIAN records it only on the queue tail.
        let next_nonce = account.nonce().as_canonical_u64() + 1;
        let proposal_payload = serde_json::json!({
            "tx_summary": tx_summary_json,
            "signatures": [],
            "metadata": { "proposal_type": "add_signer" },
            "base_commitment": format!("0x{}", hex::encode(account.to_commitment().as_bytes())),
        });
        let proposal_id = match guardian_client2
            .push_delta_proposal(&account_id, next_nonce, proposal_payload)
            .await
        {
            Ok(response) => {
                println!("  ✓ Proposal registered: {}...", &response.commitment[..18]);
                response.commitment
            }
            Err(e) => {
                println!("  ✗ Failed to register proposal: {}", e);
                return Ok(());
            }
        };

        let tx_message = tx_summary.to_commitment();
        let approve =
            async |name: &str,
                   client: &mut GuardianClient,
                   secret_key: &miden_protocol::crypto::dsa::falcon512_eidos::SecretKey|
                   -> bool {
                let signature = guardian_shared::ProposalSignature::Falcon {
                    signature: format!("0x{}", hex::encode(secret_key.sign(tx_message).to_bytes())),
                };
                match client
                    .sign_delta_proposal(&account_id, &proposal_id, signature)
                    .await
                {
                    Ok(response) => {
                        println!("  ✓ {name} approved: {}", response.message);
                        true
                    }
                    Err(e) => {
                        println!("  ✗ {name} approval failed: {}", e);
                        false
                    }
                }
            };
        if !approve("Client 1", &mut guardian_client1, &client1_secret_key).await
            || !approve("Client 2", &mut guardian_client2, &client2_secret_key).await
        {
            return Ok(());
        }
        println!();

        println!("Step 7: Push transaction summary to GUARDIAN...");

        let prev_commitment = format!("0x{}", hex::encode(account.to_commitment().as_bytes()));

        let (_new_commitment, ack_sig) = match guardian_client2
            .push_delta(&account_id, next_nonce, prev_commitment, tx_summary_json)
            .await
        {
            Ok(response) => {
                println!("  ✓ {}", response.message);
                let ack_sig = response
                    .ack_sig
                    .or_else(|| response.delta.as_ref().map(|d| d.ack_sig.clone()))
                    .unwrap_or_default();

                if let Some(delta) = response.delta {
                    if !ack_sig.is_empty() {
                        (delta.new_commitment, ack_sig)
                    } else {
                        println!("  ✗ Missing ack signature");
                        return Ok(());
                    }
                } else {
                    println!("  ✗ No delta in response");
                    return Ok(());
                }
            }
            Err(e) => {
                println!("  ✗ Push failed: {}", e);
                return Ok(());
            }
        };
        println!();

        println!("Step 8: Execute transaction with signatures...");

        let tx_summary_commitment_hex =
            format!("0x{}", hex::encode(tx_summary.to_commitment().to_bytes()));

        let ack_sig_with_prefix = if ack_sig.starts_with("0x") {
            ack_sig.clone()
        } else {
            format!("0x{}", ack_sig)
        };

        let server_commitment =
            commitment_from_hex(&server_commitment_hex).expect("Failed to parse server commitment");

        match verify_commitment_signature(
            &tx_summary_commitment_hex,
            &server_commitment_hex,
            &ack_sig_with_prefix,
        ) {
            Ok(true) => {
                let tx_message = tx_summary.to_commitment();

                let ack_signature = match RawFalconSignature::from_hex(&ack_sig_with_prefix) {
                    Ok(sig) => AccountSignature::from(sig),
                    Err(err) => {
                        println!("  ✗ Failed to parse GUARDIAN signature: {}", err);
                        return Ok(());
                    }
                };

                let cosigner1_signature =
                    AccountSignature::from(client1_secret_key.sign(tx_message));
                let cosigner2_signature =
                    AccountSignature::from(client2_secret_key.sign(tx_message));

                let signature_advice = vec![
                    multisig::build_signature_advice_entry(
                        server_commitment,
                        tx_message,
                        &ack_signature,
                    ),
                    multisig::build_signature_advice_entry(
                        signer_commitments[0],
                        tx_message,
                        &cosigner1_signature,
                    ),
                    multisig::build_signature_advice_entry(
                        signer_commitments[1],
                        tx_message,
                        &cosigner2_signature,
                    ),
                ];

                let (final_tx_request, _final_config_hash) =
                    match multisig::build_update_signers_transaction_request(
                        3,
                        &signer_commitments,
                        &auth_args,
                        signature_advice,
                    ) {
                        Ok(req) => req,
                        Err(err) => {
                            println!("  ✗ Failed to build final transaction request: {}", err);
                            return Ok(());
                        }
                    };

                let tx_result = match miden_client
                    .execute_transaction(account.id(), final_tx_request)
                    .await
                {
                    Ok(result) => result,
                    Err(e) => {
                        println!("  ✗ Execution failed: {}", e);
                        return Ok(());
                    }
                };

                let final_nonce = tx_result
                    .account_patch()
                    .final_nonce()
                    .map(|nonce| nonce.as_canonical_u64().to_string())
                    .unwrap_or_else(|| "unavailable".to_owned());
                println!("  ✓ Transaction executed (final nonce: {final_nonce})");
            }
            Ok(false) => {
                println!("  ✗ Invalid GUARDIAN signature");
            }
            Err(e) => {
                println!("  ✗ Verification error: {}", e);
            }
        }
    }

    println!("\n=== Flow completed ===");
    Ok(())
}
