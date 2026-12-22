#[cfg(feature = "e2e")]
mod fixtures {
    use guardian_shared::{FromJson, ToJson};
    use miden_client::account::Account;
    use miden_client::{Deserializable, Serializable, Word};
    use miden_confidential_contracts::multisig_guardian::{
        MultisigGuardianBuilder, MultisigGuardianConfig,
    };
    use miden_protocol::account::AccountCodePatch;
    use miden_protocol::account::AccountDelta;
    use miden_protocol::account::delta::AccountVaultDelta;
    use miden_protocol::account::{
        AccountStoragePatch, StorageMapPatch, StorageSlotPatch, StorageValuePatch,
    };
    use miden_protocol::account::{StorageMapKey, StorageSlotName};
    use miden_protocol::crypto::dsa::falcon512_eidos::SecretKey;
    use miden_protocol::transaction::{
        InputNotes, RawOutputNotes, TransactionLogs, TransactionSummary,
        TransactionSummaryUserParams,
    };
    use miden_protocol::{Felt, Word as MidenWord, ZERO};
    use std::fs;

    // Storage slot names (matching multisig_guardian.rs)
    const THRESHOLD_CONFIG_SLOT: &str = "miden::standards::auth::multisig::threshold_config";
    const SIGNER_PUBKEYS_SLOT: &str = "miden::standards::auth::multisig::approver_public_keys";
    const EXECUTED_TXS_SLOT: &str = "miden::standards::auth::multisig::executed_transactions";

    fn create_multisig_guardian_account(
        threshold: u64,
        cosigner_commitments: &[&str],
        guardian_server_pubkey_hex: &str,
        init_seed: [u8; 32],
    ) -> Account {
        let guardian_pubkey_bytes = hex::decode(&guardian_server_pubkey_hex[2..])
            .expect("Failed to decode GUARDIAN pubkey");
        let guardian_commitment = Word::read_from_bytes(&guardian_pubkey_bytes)
            .expect("Failed to convert GUARDIAN commitment to Word");

        let signer_commitments: Vec<Word> = cosigner_commitments
            .iter()
            .enumerate()
            .map(|(i, commitment_hex)| {
                let pubkey_bytes = hex::decode(&commitment_hex[2..])
                    .unwrap_or_else(|_| panic!("Failed to decode cosigner {} pubkey", i));
                Word::read_from_bytes(&pubkey_bytes).unwrap_or_else(|_| {
                    panic!("Failed to convert cosigner {} commitment to Word", i)
                })
            })
            .collect();

        let config =
            MultisigGuardianConfig::new(threshold as u32, signer_commitments, guardian_commitment);

        MultisigGuardianBuilder::new(config)
            .with_seed(init_seed)
            .build()
            .expect("Failed to build MultisigGuardian account")
    }

    #[tokio::test]
    #[ignore]
    async fn generate_multisig_fixtures() {
        println!("\n🔧 Generating Multisig GUARDIAN Fixtures...\n");

        let secret_key_1 = SecretKey::new();
        let secret_key_2 = SecretKey::new();
        let secret_key_3 = SecretKey::new();

        let pub_key_1 = secret_key_1.public_key();
        let pub_key_2 = secret_key_2.public_key();
        let pub_key_3 = secret_key_3.public_key();

        let commitment_1 = pub_key_1.to_commitment();
        let commitment_2 = pub_key_2.to_commitment();
        let commitment_3 = pub_key_3.to_commitment();

        let commitment_1_hex = format!("0x{}", hex::encode(commitment_1.as_bytes()));
        let commitment_2_hex = format!("0x{}", hex::encode(commitment_2.as_bytes()));
        let commitment_3_hex = format!("0x{}", hex::encode(commitment_3.as_bytes()));

        let guardian_secret_key = SecretKey::new();
        let guardian_pubkey = guardian_secret_key.public_key();
        let guardian_commitment = guardian_pubkey.to_commitment();
        let guardian_commitment_hex = format!("0x{}", hex::encode(guardian_commitment.as_bytes()));

        println!("Generated Keys:");
        println!("  GUARDIAN:     {}", guardian_commitment_hex);
        println!("  Signer 1: {}", commitment_1_hex);
        println!("  Signer 2: {}", commitment_2_hex);
        println!("  Signer 3: {}", commitment_3_hex);

        let threshold = 2u64;
        let cosigner_refs = vec![
            commitment_1_hex.as_str(),
            commitment_2_hex.as_str(),
            commitment_3_hex.as_str(),
        ];

        let account = create_multisig_guardian_account(
            threshold,
            &cosigner_refs,
            &guardian_commitment_hex,
            [0xff; 32],
        );

        let account_json = account.to_json();
        let account_id = account.id();
        let mut current_commitment = account.to_commitment();

        println!("\n📦 Generated Multisig Account:");
        println!("  Account ID: {}", account_id);
        println!(
            "  Commitment: 0x{}",
            hex::encode(current_commitment.as_bytes())
        );
        println!(
            "  Config: {}/{} multisig + GUARDIAN",
            threshold,
            cosigner_refs.len()
        );

        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("testing")
            .join("fixtures")
            .join("account.json");

        fs::write(
            &fixture_path,
            serde_json::to_string_pretty(&account_json).unwrap(),
        )
        .expect("Failed to write account.json");

        println!("✅ Saved account.json");

        let mut commitments = vec![(
            "initial_commitment".to_string(),
            format!("0x{}", hex::encode(current_commitment.as_bytes())),
        )];

        let secret_key_4 = SecretKey::new();
        let pub_key_4 = secret_key_4.public_key();
        let commitment_4 = pub_key_4.to_commitment();
        let commitment_4_hex = format!("0x{}", hex::encode(commitment_4.as_bytes()));

        println!("\n🔄 Delta 1: Add 4th signer");
        println!("  New signer: {}", commitment_4_hex);

        let threshold_config_name =
            StorageSlotName::new(THRESHOLD_CONFIG_SLOT).expect("invalid slot name");
        let signer_pubkeys_name =
            StorageSlotName::new(SIGNER_PUBKEYS_SLOT).expect("invalid slot name");
        let executed_txs_name = StorageSlotName::new(EXECUTED_TXS_SLOT).expect("invalid slot name");

        let storage_delta_1 = AccountStoragePatch::from_entries([
            (
                signer_pubkeys_name.clone(),
                StorageSlotPatch::Map(StorageMapPatch::from_iters(
                    [],
                    [(
                        StorageMapKey::new(MidenWord::from([
                            Felt::new_unchecked(3),
                            ZERO,
                            ZERO,
                            ZERO,
                        ])),
                        commitment_4,
                    )],
                )),
            ),
            (
                threshold_config_name.clone(),
                StorageSlotPatch::Value(StorageValuePatch::Update {
                    value: MidenWord::from([
                        Felt::new_unchecked(threshold),
                        Felt::new_unchecked(4),
                        ZERO,
                        ZERO,
                    ]),
                }),
            ),
        ])
        .expect("Failed to build storage patch for delta 1");

        let delta_1 = AccountDelta::new(
            account_id,
            storage_delta_1,
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::new_unchecked(1),
        )
        .expect("Failed to create delta 1");

        let tx_summary_1 = TransactionSummary::new(
            delta_1,
            InputNotes::new(Vec::new()).unwrap(),
            RawOutputNotes::new(Vec::new()).unwrap(),
            miden_protocol::transaction::TransactionCodePatch::default(),
            miden_protocol::block::BlockNumber::from(0),
            MidenWord::from([ZERO; 4]),
            0,
            TransactionSummaryUserParams::new([ZERO; 6]),
            TransactionLogs::default(),
        );

        let mut account_state: Account =
            Account::from_json(&account_json).expect("Failed to deserialize");
        let prev_commitment_1 = current_commitment;
        guardian_shared::account_delta::apply_account_delta(
            &mut account_state,
            tx_summary_1.account_delta(),
        )
        .expect("Failed to apply delta 1");

        // Apply replay protection (matches what apply_delta does for GUARDIAN accounts)
        let tx_commitment_1 = tx_summary_1.to_commitment();
        account_state
            .storage_mut()
            .set_map_item(
                &executed_txs_name,
                StorageMapKey::new(tx_commitment_1),
                MidenWord::from([Felt::new_unchecked(1), ZERO, ZERO, ZERO]),
            )
            .expect("Failed to apply replay protection");

        current_commitment = account_state.to_commitment();

        println!(
            "  New commitment: 0x{}",
            hex::encode(current_commitment.as_bytes())
        );

        let delta_1_fixture = serde_json::json!({
            "account_id": format!("{}", account_id),
            "nonce": 1,
            "prev_commitment": format!("0x{}", hex::encode(prev_commitment_1.as_bytes())),
            "new_commitment": format!("0x{}", hex::encode(current_commitment.as_bytes())),
            "delta_payload": tx_summary_1.to_json()
        });

        fs::write(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("testing")
                .join("fixtures")
                .join("delta_1.json"),
            serde_json::to_string_pretty(&delta_1_fixture).unwrap(),
        )
        .expect("Failed to write delta_1.json");

        commitments.push((
            "commitment_after_delta_1".to_string(),
            format!("0x{}", hex::encode(current_commitment.as_bytes())),
        ));

        println!("✅ Saved delta_1.json");

        let secret_key_5 = SecretKey::new();
        let pub_key_5 = secret_key_5.public_key();
        let commitment_5 = pub_key_5.to_commitment();
        let commitment_5_hex = format!("0x{}", hex::encode(commitment_5.as_bytes()));

        println!("\n🔄 Delta 2: Add 5th signer");
        println!("  New signer: {}", commitment_5_hex);

        let storage_delta_2 = AccountStoragePatch::from_entries([
            (
                signer_pubkeys_name.clone(),
                StorageSlotPatch::Map(StorageMapPatch::from_iters(
                    [],
                    [(
                        StorageMapKey::new(MidenWord::from([
                            Felt::new_unchecked(4),
                            ZERO,
                            ZERO,
                            ZERO,
                        ])),
                        commitment_5,
                    )],
                )),
            ),
            (
                threshold_config_name.clone(),
                StorageSlotPatch::Value(StorageValuePatch::Update {
                    value: MidenWord::from([
                        Felt::new_unchecked(threshold),
                        Felt::new_unchecked(5),
                        ZERO,
                        ZERO,
                    ]),
                }),
            ),
        ])
        .expect("Failed to build storage patch for delta 2");

        let delta_2 = AccountDelta::new(
            account_id,
            storage_delta_2,
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::new_unchecked(1),
        )
        .expect("Failed to create delta 2");

        let tx_summary_2 = TransactionSummary::new(
            delta_2,
            InputNotes::new(Vec::new()).unwrap(),
            RawOutputNotes::new(Vec::new()).unwrap(),
            miden_protocol::transaction::TransactionCodePatch::default(),
            miden_protocol::block::BlockNumber::from(0),
            MidenWord::from([ZERO; 4]),
            0,
            TransactionSummaryUserParams::new([ZERO; 6]),
            TransactionLogs::default(),
        );

        let prev_commitment_2 = current_commitment;
        guardian_shared::account_delta::apply_account_delta(
            &mut account_state,
            tx_summary_2.account_delta(),
        )
        .expect("Failed to apply delta 2");

        // Apply replay protection
        let tx_commitment_2 = tx_summary_2.to_commitment();
        account_state
            .storage_mut()
            .set_map_item(
                &executed_txs_name,
                StorageMapKey::new(tx_commitment_2),
                MidenWord::from([Felt::new_unchecked(1), ZERO, ZERO, ZERO]),
            )
            .expect("Failed to apply replay protection");

        current_commitment = account_state.to_commitment();

        println!(
            "  New commitment: 0x{}",
            hex::encode(current_commitment.as_bytes())
        );

        let delta_2_fixture = serde_json::json!({
            "account_id": format!("{}", account_id),
            "nonce": 2,
            "prev_commitment": format!("0x{}", hex::encode(prev_commitment_2.as_bytes())),
            "new_commitment": format!("0x{}", hex::encode(current_commitment.as_bytes())),
            "delta_payload": tx_summary_2.to_json()
        });

        fs::write(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("testing")
                .join("fixtures")
                .join("delta_2.json"),
            serde_json::to_string_pretty(&delta_2_fixture).unwrap(),
        )
        .expect("Failed to write delta_2.json");

        commitments.push((
            "commitment_after_delta_2".to_string(),
            format!("0x{}", hex::encode(current_commitment.as_bytes())),
        ));

        println!("✅ Saved delta_2.json");

        println!("\n🔄 Delta 3: Increase threshold to 3");

        let storage_delta_3 = AccountStoragePatch::from_entries([(
            threshold_config_name.clone(),
            StorageSlotPatch::Value(StorageValuePatch::Update {
                value: MidenWord::from([
                    Felt::new_unchecked(3),
                    Felt::new_unchecked(5),
                    ZERO,
                    ZERO,
                ]),
            }),
        )])
        .expect("Failed to build storage patch for delta 3");

        let delta_3 = AccountDelta::new(
            account_id,
            storage_delta_3,
            AccountVaultDelta::default(),
            AccountCodePatch::default(),
            Felt::new_unchecked(1),
        )
        .expect("Failed to create delta 3");

        let tx_summary_3 = TransactionSummary::new(
            delta_3,
            InputNotes::new(Vec::new()).unwrap(),
            RawOutputNotes::new(Vec::new()).unwrap(),
            miden_protocol::transaction::TransactionCodePatch::default(),
            miden_protocol::block::BlockNumber::from(0),
            MidenWord::from([ZERO; 4]),
            0,
            TransactionSummaryUserParams::new([ZERO; 6]),
            TransactionLogs::default(),
        );

        let prev_commitment_3 = current_commitment;
        guardian_shared::account_delta::apply_account_delta(
            &mut account_state,
            tx_summary_3.account_delta(),
        )
        .expect("Failed to apply delta 3");

        // Apply replay protection
        let tx_commitment_3 = tx_summary_3.to_commitment();
        account_state
            .storage_mut()
            .set_map_item(
                &executed_txs_name,
                StorageMapKey::new(tx_commitment_3),
                MidenWord::from([Felt::new_unchecked(1), ZERO, ZERO, ZERO]),
            )
            .expect("Failed to apply replay protection");

        current_commitment = account_state.to_commitment();

        println!("  New threshold: 3/5");
        println!(
            "  New commitment: 0x{}",
            hex::encode(current_commitment.as_bytes())
        );

        let delta_3_fixture = serde_json::json!({
            "account_id": format!("{}", account_id),
            "nonce": 3,
            "prev_commitment": format!("0x{}", hex::encode(prev_commitment_3.as_bytes())),
            "new_commitment": format!("0x{}", hex::encode(current_commitment.as_bytes())),
            "delta_payload": tx_summary_3.to_json()
        });

        fs::write(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("testing")
                .join("fixtures")
                .join("delta_3.json"),
            serde_json::to_string_pretty(&delta_3_fixture).unwrap(),
        )
        .expect("Failed to write delta_3.json");

        commitments.push((
            "commitment_after_delta_3".to_string(),
            format!("0x{}", hex::encode(current_commitment.as_bytes())),
        ));

        println!("✅ Saved delta_3.json");

        let mut commitments_map = serde_json::Map::new();
        commitments_map.insert(
            "account_id".to_string(),
            serde_json::json!(format!("{}", account_id)),
        );
        for (key, value) in commitments {
            commitments_map.insert(key, serde_json::json!(value));
        }

        fs::write(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("testing")
                .join("fixtures")
                .join("commitments.json"),
            serde_json::to_string_pretty(&commitments_map).unwrap(),
        )
        .expect("Failed to write commitments.json");

        println!("✅ Saved commitments.json");

        let keys_fixture = serde_json::json!({
            "guardian_secret_key": hex::encode(guardian_secret_key.to_bytes()),
            "guardian_commitment": guardian_commitment_hex,
            "signer_1_secret_key": hex::encode(secret_key_1.to_bytes()),
            "signer_1_commitment": commitment_1_hex,
            "signer_2_secret_key": hex::encode(secret_key_2.to_bytes()),
            "signer_2_commitment": commitment_2_hex,
            "signer_3_secret_key": hex::encode(secret_key_3.to_bytes()),
            "signer_3_commitment": commitment_3_hex,
            "signer_4_secret_key": hex::encode(secret_key_4.to_bytes()),
            "signer_4_commitment": commitment_4_hex,
            "signer_5_secret_key": hex::encode(secret_key_5.to_bytes()),
            "signer_5_commitment": commitment_5_hex,
        });

        fs::write(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("testing")
                .join("fixtures")
                .join("keys.json"),
            serde_json::to_string_pretty(&keys_fixture).unwrap(),
        )
        .expect("Failed to write keys.json");

        println!("✅ Saved keys.json");

        println!("\n🎉 All fixtures generated successfully!");
        println!("\nGenerated files:");
        println!(
            "  ✓ account.json (initial: {}/{} + GUARDIAN)",
            threshold,
            cosigner_refs.len()
        );
        println!("  ✓ delta_1.json (add 4th signer)");
        println!("  ✓ delta_2.json (add 5th signer)");
        println!("  ✓ delta_3.json (increase threshold to 3)");
        println!("  ✓ commitments.json (commitment history)");
        println!("  ✓ keys.json (secret keys for testing)");

        // The queue chain is derived from the account just written, so one
        // run leaves a consistent fixture set.
        derive_roster_preserving_queue_fixtures();
    }

    /// Derives `queue_1.json`, `queue_2.json` and `queue_3.json` from the
    /// committed `account.json`: three chained deltas that change only the
    /// threshold, so the signer set (GUARDIAN's auth) and the guardian key
    /// stay what the account was created with. `delta_1` and `delta_2`
    /// each add a signer, and nothing may chain behind a candidate that
    /// changes the signer set (issue #17), so the candidate-queue tests
    /// chain these instead. Deterministic: no new keys are drawn, so
    /// `account.json`, `keys.json` and `delta_*.json` are left as they
    /// are and `commitments.json` only gains `commitment_after_queue_N`.
    /// `generate_multisig_fixtures` runs this at its end, so one command
    /// yields a consistent set; this entry point re-derives the queue
    /// chain alone:
    ///
    /// ```text
    /// cargo test -p guardian-server --features e2e generate_roster_preserving_queue_fixtures -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore]
    async fn generate_roster_preserving_queue_fixtures() {
        derive_roster_preserving_queue_fixtures();
    }

    /// The post-states are computed by the server's own `apply_delta`
    /// (the replay-protection entry included), so the pinned commitments
    /// agree with what the server computes by construction.
    #[cfg(test)]
    fn derive_roster_preserving_queue_fixtures() {
        use crate::network::NetworkClient;

        let fixtures_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("testing")
            .join("fixtures");
        let read = |name: &str| -> serde_json::Value {
            serde_json::from_str(
                &fs::read_to_string(fixtures_dir.join(name))
                    .unwrap_or_else(|e| panic!("reading {name}: {e}")),
            )
            .unwrap_or_else(|e| panic!("parsing {name}: {e}"))
        };
        let account_json = read("account.json");
        let mut commitments = match read("commitments.json") {
            serde_json::Value::Object(map) => map,
            other => panic!("commitments.json is not an object: {other}"),
        };

        let account = Account::from_json(&account_json).expect("account.json decodes");
        let account_id = account.id();
        let initial_commitment_hex =
            format!("0x{}", hex::encode(account.to_commitment().as_bytes()));
        assert_eq!(
            initial_commitment_hex,
            commitments["initial_commitment"]
                .as_str()
                .expect("initial_commitment"),
            "account.json must be the state commitments.json was derived from"
        );

        let threshold_config_name =
            StorageSlotName::new(THRESHOLD_CONFIG_SLOT).expect("invalid slot name");
        let threshold_config = account
            .storage()
            .get_item(&threshold_config_name)
            .expect("the multisig threshold slot is present");
        let signer_count = threshold_config[1].as_canonical_u64();
        let initial_threshold = threshold_config[0].as_canonical_u64();
        println!(
            "\nDeriving roster-preserving queue fixtures from account {account_id} \
             ({initial_threshold}/{signer_count} + GUARDIAN)\n"
        );

        let client = crate::network::miden::MidenNetworkClient::lazy_for_test(
            crate::network::NetworkType::MidenLocal,
        );
        let mut state_json = account_json;
        let mut prev_commitment_hex = initial_commitment_hex;
        // Threshold-only changes, each valid for the signer count the
        // account keeps throughout.
        for (index, threshold) in [signer_count, 1, initial_threshold].into_iter().enumerate() {
            let nonce = index as u64 + 1;
            let storage_patch = AccountStoragePatch::from_entries([(
                threshold_config_name.clone(),
                StorageSlotPatch::Value(StorageValuePatch::Update {
                    value: MidenWord::from([
                        Felt::new_unchecked(threshold),
                        Felt::new_unchecked(signer_count),
                        ZERO,
                        ZERO,
                    ]),
                }),
            )])
            .expect("threshold patch");
            let delta = AccountDelta::new(
                account_id,
                storage_patch,
                AccountVaultDelta::default(),
                AccountCodePatch::default(),
                Felt::new_unchecked(1),
            )
            .expect("threshold-only delta");
            let tx_summary = TransactionSummary::new(
                delta,
                InputNotes::new(Vec::new()).unwrap(),
                RawOutputNotes::new(Vec::new()).unwrap(),
                miden_protocol::transaction::TransactionCodePatch::default(),
                miden_protocol::block::BlockNumber::from(0),
                MidenWord::from([ZERO; 4]),
                0,
                TransactionSummaryUserParams::new([ZERO; 6]),
                TransactionLogs::default(),
            )
            .to_json();

            let applied = client
                .apply_delta(&state_json, &tx_summary)
                .expect("the server applies the threshold-only delta");
            assert_eq!(
                applied.nonce,
                Some(nonce),
                "the delta advances the nonce by one"
            );

            let fixture = serde_json::json!({
                "account_id": format!("{}", account_id),
                "nonce": nonce,
                "prev_commitment": prev_commitment_hex,
                "new_commitment": applied.commitment,
                "delta_payload": tx_summary
            });
            let file_name = format!("queue_{nonce}.json");
            fs::write(
                fixtures_dir.join(&file_name),
                serde_json::to_string_pretty(&fixture).unwrap(),
            )
            .unwrap_or_else(|e| panic!("writing {file_name}: {e}"));
            commitments.insert(
                format!("commitment_after_queue_{nonce}"),
                serde_json::json!(applied.commitment),
            );
            println!(
                "Saved {file_name} (threshold {threshold}/{signer_count}): {}",
                applied.commitment
            );
            prev_commitment_hex = applied.commitment;
            state_json = applied.state_json;
        }

        fs::write(
            fixtures_dir.join("commitments.json"),
            serde_json::to_string_pretty(&serde_json::Value::Object(commitments)).unwrap(),
        )
        .expect("writing commitments.json");
        println!("Updated commitments.json");
    }
}
