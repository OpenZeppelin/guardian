use guardian_shared::SignatureScheme;
use miden_confidential_contracts::multisig_guardian::{
    MultisigGuardianBuilder, MultisigGuardianConfig,
};
use miden_protocol::account::{
    Account, AccountType, StorageMapKey, StorageSlotName, auth::AuthSecretKey,
};
use miden_protocol::assembly::Package;
use miden_protocol::asset::FungibleAsset;
use miden_protocol::crypto::dsa::ecdsa_k256_keccak::{
    PublicKey as EcdsaPublicKey, Signature as EcdsaSignature, SigningKey as EcdsaSecretKey,
};
use miden_protocol::crypto::dsa::falcon512_eidos::{PublicKey, SecretKey};
use miden_protocol::note::NoteType;
use miden_protocol::testing::account_id::ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_UPDATABLE_CODE;
use miden_protocol::transaction::{
    RawOutputNote, TransactionScript, TransactionSummary, TransactionSummaryUserParams,
};
use miden_protocol::utils::hex_to_bytes;
use miden_protocol::utils::serde::Deserializable;
use miden_protocol::vm::{AdviceInputs, AdviceMap};
use miden_protocol::{Felt, Hasher, Word};
use miden_standards::StandardsLib;
use miden_standards::account::auth::{
    AuthGuardedMultisig, AuthMultisig, Eip712TransactionSummary, MultisigAuthArgs,
};
use miden_standards::account::wallets::BasicWallet;
use miden_standards::code_builder::CodeBuilder;
use miden_testing::{MockChain, MockChainBuilder};
use miden_tx::TransactionExecutorError;
use miden_tx::auth::{BasicAuthenticator, SigningInputs, TransactionAuthenticator};
use rand::SeedableRng;
use rand_chacha::ChaCha20Rng;
use rstest::rstest;

use super::{MultisigAuthArgsExt, auth_args_at_tip};

// Storage slot names for multisig account storage
const THRESHOLD_CONFIG_SLOT: &str = "miden::standards::auth::multisig::threshold_config";
const SIGNER_PUBKEYS_SLOT: &str = "miden::standards::auth::multisig::approver_public_keys";
const SIGNER_SCHEMES_SLOT: &str = "miden::standards::auth::multisig::approver_schemes";
const PROC_THRESHOLD_ROOTS_SLOT: &str = "miden::standards::auth::multisig::procedure_thresholds";
const GUARDIAN_PUBLIC_KEY_SLOT: &str = "miden::standards::auth::guardian::pub_key";

// ================================================================================================
// HELPER FUNCTIONS
// ================================================================================================

type MultisigPlusGuardianTestSetup = (
    Vec<SecretKey>,
    Vec<PublicKey>,
    Vec<BasicAuthenticator>,
    SecretKey,
    PublicKey,
    BasicAuthenticator,
);

type MultisigTestSetup = (Vec<SecretKey>, Vec<PublicKey>, Vec<BasicAuthenticator>);

type GuardianTestSetup = (SecretKey, PublicKey, BasicAuthenticator);

type EcdsaMultisigPlusGuardianTestSetup = (
    Vec<EcdsaSecretKey>,
    Vec<EcdsaPublicKey>,
    Vec<BasicAuthenticator>,
    EcdsaSecretKey,
    EcdsaPublicKey,
    BasicAuthenticator,
);

/// Sets up secret keys, public keys, and authenticators for multisig testing
fn setup_keys_and_authenticators(
    num_approvers: usize,
    threshold: usize,
) -> anyhow::Result<MultisigTestSetup> {
    let seed: [u8; 32] = rand::random();
    let mut rng = ChaCha20Rng::from_seed(seed);

    let mut secret_keys = Vec::new();
    let mut public_keys = Vec::new();
    let mut authenticators = Vec::new();

    for _ in 0..num_approvers {
        let sec_key = SecretKey::with_rng(&mut rng);
        let pub_key = sec_key.public_key();

        secret_keys.push(sec_key);
        public_keys.push(pub_key);
    }

    // Create authenticators for required signers
    for secret_key in secret_keys.iter().take(threshold) {
        let authenticator =
            BasicAuthenticator::new(&[AuthSecretKey::Falcon512Eidos(secret_key.clone())]);
        authenticators.push(authenticator);
    }

    Ok((secret_keys, public_keys, authenticators))
}

fn setup_keys_and_authenticators_with_guardian(
    num_approvers: usize,
    threshold: usize,
) -> anyhow::Result<MultisigPlusGuardianTestSetup> {
    let mut rng = ChaCha20Rng::from_seed([0u8; 32]);

    let mut secret_keys = Vec::new();
    let mut public_keys = Vec::new();
    let mut authenticators = Vec::new();

    for _ in 0..num_approvers {
        let sec_key = SecretKey::with_rng(&mut rng);
        let pub_key = sec_key.public_key();

        secret_keys.push(sec_key);
        public_keys.push(pub_key);
    }

    // Create authenticators only for the signers we'll actually use
    for secret_key in secret_keys.iter().take(threshold) {
        let authenticator =
            BasicAuthenticator::new(&[AuthSecretKey::Falcon512Eidos(secret_key.clone())]);
        authenticators.push(authenticator);
    }

    // Create a GUARDIAN authenticator (assuming GUARDIAN uses a single key for simplicity)
    let guardian_sec_key = SecretKey::with_rng(&mut rng);
    let guardian_pub_key = guardian_sec_key.public_key();
    let guardian_authenticator =
        BasicAuthenticator::new(&[AuthSecretKey::Falcon512Eidos(guardian_sec_key.clone())]);

    Ok((
        secret_keys,
        public_keys,
        authenticators,
        guardian_sec_key,
        guardian_pub_key,
        guardian_authenticator,
    ))
}

fn setup_keys_and_authenticator_for_guardian() -> anyhow::Result<GuardianTestSetup> {
    // Change the RNG seed to avoid key collision with other setups!!!
    let mut rng = ChaCha20Rng::from_seed([8u8; 32]);

    // Create a GUARDIAN authenticator (assuming GUARDIAN uses a single key for simplicity)
    let guardian_sec_key = SecretKey::with_rng(&mut rng);
    let guardian_pub_key = guardian_sec_key.public_key();
    let guardian_authenticator =
        BasicAuthenticator::new(&[AuthSecretKey::Falcon512Eidos(guardian_sec_key.clone())]);

    Ok((guardian_sec_key, guardian_pub_key, guardian_authenticator))
}

fn setup_ecdsa_keys_and_authenticators_with_guardian(
    num_approvers: usize,
    threshold: usize,
) -> anyhow::Result<EcdsaMultisigPlusGuardianTestSetup> {
    let mut rng = ChaCha20Rng::from_seed([1u8; 32]);

    let mut secret_keys = Vec::new();
    let mut public_keys = Vec::new();
    let mut authenticators = Vec::new();

    for _ in 0..num_approvers {
        let sec_key = EcdsaSecretKey::with_rng(&mut rng);
        let pub_key = sec_key.public_key();

        secret_keys.push(sec_key);
        public_keys.push(pub_key);
    }

    for secret_key in secret_keys.iter().take(threshold) {
        let authenticator =
            BasicAuthenticator::new(&[AuthSecretKey::EcdsaK256Keccak(secret_key.clone())]);
        authenticators.push(authenticator);
    }

    let guardian_sec_key = EcdsaSecretKey::with_rng(&mut rng);
    let guardian_pub_key = guardian_sec_key.public_key();
    let guardian_authenticator =
        BasicAuthenticator::new(&[AuthSecretKey::EcdsaK256Keccak(guardian_sec_key.clone())]);

    Ok((
        secret_keys,
        public_keys,
        authenticators,
        guardian_sec_key,
        guardian_pub_key,
        guardian_authenticator,
    ))
}

fn create_multisig_account_with_guardian_commitments(
    threshold: u32,
    signer_commitments: Vec<Word>,
    guardian_commitment: Word,
    signature_scheme: SignatureScheme,
) -> anyhow::Result<Account> {
    let config = MultisigGuardianConfig::new(threshold, signer_commitments, guardian_commitment)
        .with_account_type(AccountType::Public)
        .with_signature_scheme(signature_scheme);

    MultisigGuardianBuilder::new(config).build_existing()
}

fn create_multisig_account_with_guardian(
    threshold: u32,
    public_keys: &[PublicKey],
    guardian_public_key: PublicKey,
) -> anyhow::Result<Account> {
    let signer_commitments: Vec<Word> = public_keys.iter().map(|pk| pk.to_commitment()).collect();
    let guardian_commitment = guardian_public_key.to_commitment();

    create_multisig_account_with_guardian_commitments(
        threshold,
        signer_commitments,
        guardian_commitment,
        SignatureScheme::Falcon,
    )
}

fn build_update_procedure_threshold_script_for_scheme(
    procedure_root: Word,
    threshold: u32,
    signature_scheme: SignatureScheme,
) -> anyhow::Result<miden_protocol::transaction::TransactionScript> {
    let _ = signature_scheme;
    let multisig_library: Package = StandardsLib::default().into();
    let tx_script_code = format!(
        r#"
    use miden::standards::auth::multisig
    @transaction_script
    pub proc main
        push.{procedure_root}
        push.{threshold}
        call.multisig::set_procedure_threshold
        dropw
        drop
    end
    "#
    );

    CodeBuilder::new()
        .with_dynamically_linked_package(&multisig_library)?
        .compile_tx_script(tx_script_code)
        .map_err(Into::into)
}

fn build_update_procedure_threshold_script(
    procedure_root: Word,
    threshold: u32,
) -> anyhow::Result<miden_protocol::transaction::TransactionScript> {
    build_update_procedure_threshold_script_for_scheme(
        procedure_root,
        threshold,
        SignatureScheme::Falcon,
    )
}

// ================================================================================================
// TESTS
// ================================================================================================

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Eip712AdviceFixture {
    public_key: String,
    signature: String,
    tx_summary_hash: String,
    public_key_commitment: String,
    advice_key: String,
    witness: Vec<u32>,
}

#[test]
#[ignore = "TypeScript parity: regenerate the fixture once the web SDK ships Eidos"]
fn metamask_advice_fixture_matches_upstream_encoding() -> anyhow::Result<()> {
    let fixture: Eip712AdviceFixture = serde_json::from_str(include_str!(
        "../../../../packages/miden-multisig-client/tests/fixtures/eip712-metamask-advice.json"
    ))?;
    let public_key = EcdsaPublicKey::read_from_bytes(&hex_to_bytes::<33>(&fixture.public_key)?)?;
    let signature_bytes = hex_to_bytes::<65>(&fixture.signature)?;
    let signature = EcdsaSignature::from_sec1_bytes_and_recovery_id(
        signature_bytes[..64].try_into()?,
        signature_bytes[64] - 27,
    )?;
    let public_key_commitment =
        Word::read_from_bytes(&hex_to_bytes::<32>(&fixture.public_key_commitment)?)?;
    assert_eq!(public_key.to_commitment(), public_key_commitment);
    let summary_hash = Word::read_from_bytes(&hex_to_bytes::<32>(&fixture.tx_summary_hash)?)?;
    let raw_key = Hasher::merge(&[public_key_commitment, summary_hash]);
    let domain = Word::new([
        Felt::new_unchecked(u64::from_le_bytes(*b"EIP712\0\0")),
        Felt::ZERO,
        Felt::ZERO,
        Felt::ZERO,
    ]);
    let expected_key = Hasher::merge(&[raw_key, domain]);
    assert_eq!(
        expected_key,
        Word::read_from_bytes(&hex_to_bytes::<32>(&fixture.advice_key)?)?
    );
    let encoded = miden_core_lib::dsa::ecdsa_k256_keccak::encode_signature(&public_key, &signature);
    assert_eq!(
        encoded
            .iter()
            .map(|felt| felt.as_canonical_u64())
            .collect::<Vec<_>>(),
        fixture
            .witness
            .iter()
            .map(|value| u64::from(*value))
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Eip712WitnessCase {
    Valid,
    WrongSigner,
    WrongSummary,
    RawKey,
}

#[rstest]
#[case::valid(Eip712WitnessCase::Valid)]
#[case::wrong_signer(Eip712WitnessCase::WrongSigner)]
#[case::wrong_summary(Eip712WitnessCase::WrongSummary)]
#[case::raw_key(Eip712WitnessCase::RawKey)]
#[tokio::test]
async fn guarded_multisig_executes_mixed_raw_and_eip712_approvals(
    #[case] case: Eip712WitnessCase,
) -> anyhow::Result<()> {
    let (secret_keys, public_keys, authenticators, _, guardian_key, guardian_authenticator) =
        setup_ecdsa_keys_and_authenticators_with_guardian(2, 2)?;
    let account = create_multisig_account_with_guardian_commitments(
        2,
        public_keys.iter().map(|key| key.to_commitment()).collect(),
        guardian_key.to_commitment(),
        SignatureScheme::Ecdsa,
    )?;
    let mock_chain = MockChainBuilder::with_accounts([account.clone()])?.build()?;
    let auth_args = auth_args_at_tip(&mock_chain, Word::from([Felt::new_unchecked(17); 4]));
    let script = build_update_procedure_threshold_script_for_scheme(
        BasicWallet::move_asset_to_note_root().into(),
        1,
        SignatureScheme::Ecdsa,
    )?;
    let builder = mock_chain
        .build_transaction(account.id())
        .authenticator(None)
        .tx_script(script)
        .multisig_auth_args(&auth_args);
    let tx_summary = match builder.clone().build()?.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(effects) => effects,
        error => panic!("expected unsigned transaction summary: {error:?}"),
    };
    let summary = tx_summary.as_ref();
    let message = summary.to_commitment();
    let signing_inputs = SigningInputs::TransactionSummary(tx_summary.clone());
    let raw_signature = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &signing_inputs)
        .await?;
    let guardian_signature = guardian_authenticator
        .get_signature(guardian_key.to_commitment().into(), &signing_inputs)
        .await?;

    let digest = summary.eip712_hash().into_bytes();
    let eip712_signature = match case {
        Eip712WitnessCase::WrongSigner => secret_keys[0].sign_prehash(digest),
        Eip712WitnessCase::WrongSummary => {
            let other_summary = TransactionSummary::new(
                summary.account_delta().clone(),
                summary.input_notes().clone(),
                summary.output_notes().clone(),
                summary.code_patch().clone(),
                summary.block_number(),
                summary.block_commitment(),
                summary.expiration_delta(),
                TransactionSummaryUserParams::new(
                    [Felt::new_unchecked(42); TransactionSummaryUserParams::NUM_ELEMENTS],
                ),
                summary.logs().clone(),
            );
            secret_keys[1].sign_prehash(other_summary.eip712_hash().into_bytes())
        }
        _ => secret_keys[1].sign_prehash(digest),
    };
    let (eip712_key, witness) = summary.eip712_signature_advice(&public_keys[1], &eip712_signature);
    let advice_key = if matches!(case, Eip712WitnessCase::RawKey) {
        Hasher::merge(&[public_keys[1].to_commitment(), message])
    } else {
        eip712_key
    };
    let result = builder
        .add_signature(
            public_keys[0].to_commitment().into(),
            message,
            raw_signature,
        )
        .add_signature(
            guardian_key.to_commitment().into(),
            message,
            guardian_signature,
        )
        .add_advice_map_entry(advice_key, witness)
        .build()?
        .execute()
        .await;

    if matches!(case, Eip712WitnessCase::Valid) {
        assert!(result.is_ok(), "mixed approvals failed: {result:?}");
    } else {
        assert!(result.is_err(), "invalid EIP-712 witness was accepted");
    }
    Ok(())
}

/// Tests basic 2-of-2 multisig functionality with note creation.
///
/// This test verifies that a multisig account with 2 approvers and threshold 2
/// can successfully execute a transaction that creates an output note when both
/// required signatures are provided.
///
/// **Roles:**
/// - 2 Approvers (multisig signers)
/// - 1 Multisig Contract
/// - 1 GUARDIAN Approver
#[tokio::test]
async fn test_multisig_2_of_2_with_note_creation_with_guardian() -> anyhow::Result<()> {
    // Setup keys and authenticators with guardian
    let (
        _secret_keys,
        public_keys,
        authenticators,
        _guardian_secret_key,
        guardian_public_key,
        guardian_authenticator,
    ) = setup_keys_and_authenticators_with_guardian(2, 2)?;

    // Create multisig + guardian account with GUARDIAN enabled
    let mut multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;

    let output_note_asset = FungibleAsset::mock(0);

    let mut mock_chain_builder =
        MockChainBuilder::with_accounts([multisig_account.clone()]).unwrap();

    // Create output note using add_p2id_note for spawn note
    let output_note = mock_chain_builder.add_p2id_note(
        multisig_account.id(),
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_UPDATABLE_CODE
            .try_into()
            .unwrap(),
        &[output_note_asset],
        NoteType::Public,
    )?;

    // Create spawn note that will create the output note
    let input_note = mock_chain_builder.add_spawn_note([&output_note])?;

    let mock_chain = mock_chain_builder.build().unwrap();

    let salt = Word::from([Felt::new_unchecked(1); 4]);

    let auth_args = auth_args_at_tip(&mock_chain, salt);

    // Execute transaction without signatures - should fail
    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticated_input_notes([input_note.id()])
        .authenticator(None)
        .expected_output_notes(vec![RawOutputNote::Full(output_note.clone())])
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    // Get signatures from both approvers
    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);

    let sig_1 = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let sig_2 = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;

    // Get signature from guardian
    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    // Execute transaction with signatures - should succeed
    let tx_context_execute = mock_chain
        .build_transaction(multisig_account.id())
        .authenticated_input_notes([input_note.id()])
        .authenticator(None)
        .expected_output_notes(vec![RawOutputNote::Full(output_note)])
        .add_signature(public_keys[0].clone().into(), msg, sig_1)
        .add_signature(public_keys[1].clone().into(), msg, sig_2)
        .add_signature(guardian_public_key.clone().into(), msg, guardian_sig)
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await?;

    multisig_account.apply_patch(tx_context_execute.account_patch())?;

    Ok(())
}

/// One cosigner short of the threshold must not execute, even with GUARDIAN's
/// signature present.
///
/// The clients refuse to submit below threshold, but that is a pre-flight
/// convenience: GUARDIAN acknowledges a delta without counting cosigner
/// signatures, so the contract is the only thing actually enforcing the quorum.
/// This pins that, and pins the related property that GUARDIAN's signature does
/// not substitute for a cosigner: the failing attempt carries it and still
/// fails. The same transaction then succeeds once the missing cosigner signs,
/// so the refusal can only be the count.
#[tokio::test]
async fn test_multisig_below_threshold_is_rejected_on_chain() -> anyhow::Result<()> {
    let (
        _secret_keys,
        public_keys,
        authenticators,
        _guardian_secret_key,
        guardian_public_key,
        guardian_authenticator,
    ) = setup_keys_and_authenticators_with_guardian(2, 2)?;

    let multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;

    let output_note_asset = FungibleAsset::mock(0);
    let mut mock_chain_builder =
        MockChainBuilder::with_accounts([multisig_account.clone()]).unwrap();
    let output_note = mock_chain_builder.add_p2id_note(
        multisig_account.id(),
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_UPDATABLE_CODE
            .try_into()
            .unwrap(),
        &[output_note_asset],
        NoteType::Public,
    )?;
    let input_note = mock_chain_builder.add_spawn_note([&output_note])?;
    let mock_chain = mock_chain_builder.build().unwrap();

    let salt = Word::from([Felt::new_unchecked(1); 4]);
    let auth_args = auth_args_at_tip(&mock_chain, salt);

    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticated_input_notes([input_note.id()])
        .authenticator(None)
        .expected_output_notes(vec![RawOutputNote::Full(output_note.clone())])
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);

    let sig_1 = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let sig_2 = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;
    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    // One of two, plus GUARDIAN. GUARDIAN is a separate authorization input and
    // is not counted toward the quorum, so this is still one signature short.
    let below_threshold = mock_chain
        .build_transaction(multisig_account.id())
        .authenticated_input_notes([input_note.id()])
        .authenticator(None)
        .expected_output_notes(vec![RawOutputNote::Full(output_note.clone())])
        .add_signature(public_keys[0].clone().into(), msg, sig_1.clone())
        .add_signature(
            guardian_public_key.clone().into(),
            msg,
            guardian_sig.clone(),
        )
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await;

    assert!(
        below_threshold.is_err(),
        "a 1-of-2 transaction carrying GUARDIAN's signature executed on chain"
    );

    // The same transaction with the missing cosigner added, so the refusal
    // above can only have been the signature count.
    mock_chain
        .build_transaction(multisig_account.id())
        .authenticated_input_notes([input_note.id()])
        .authenticator(None)
        .expected_output_notes(vec![RawOutputNote::Full(output_note)])
        .add_signature(public_keys[0].clone().into(), msg, sig_1)
        .add_signature(public_keys[1].clone().into(), msg, sig_2)
        .add_signature(guardian_public_key.clone().into(), msg, guardian_sig)
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await?;

    Ok(())
}

/// Tests updating multisig signers and threshold with GUARDIAN authentication.
#[tokio::test]
async fn test_multisig_update_signers_with_guardian() -> anyhow::Result<()> {
    // This function can be implemented similarly to test_multisig_update_signers,
    // but with the addition of GUARDIAN related logic.
    let (
        _secret_keys,
        public_keys,
        authenticators,
        _guardian_secret_key,
        guardian_public_key,
        guardian_authenticator,
    ) = setup_keys_and_authenticators_with_guardian(2, 2)?;

    // Create multisig + guardian account with GUARDIAN enabled
    let multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;

    // SECTION 1: Execute a transaction script to update signers and threshold
    // ================================================================================

    let mut mock_chain_builder =
        MockChainBuilder::with_accounts([multisig_account.clone()]).unwrap();

    let output_note_asset = FungibleAsset::mock(0);

    // Create output note for spawn note
    let _output_note = mock_chain_builder.add_p2id_note(
        multisig_account.id(),
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_UPDATABLE_CODE
            .try_into()
            .unwrap(),
        &[output_note_asset],
        NoteType::Public,
    )?;

    let mock_chain = mock_chain_builder.clone().build().unwrap();

    let salt = Word::from([Felt::new_unchecked(3); 4]);

    let auth_args = auth_args_at_tip(&mock_chain, salt);

    // Setup new signers
    let mut advice_map = AdviceMap::default();
    let (_new_secret_keys, new_public_keys, _new_authenticators) =
        setup_keys_and_authenticators(4, 4)?;

    let threshold = 3u64;
    let num_of_approvers = 4u64;

    // Create vector with threshold config and public keys (4 field elements each)
    let mut config_and_pubkeys_vector = Vec::new();
    config_and_pubkeys_vector.extend_from_slice(&[
        Felt::new_unchecked(threshold),
        Felt::new_unchecked(num_of_approvers),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ]);

    // Advice layout is [CONFIG, PUB_KEY_N, SCHEME_N, ..., PUB_KEY_0, SCHEME_0]:
    // interleaved pub-key/scheme-id pairs, reversed by index. All signers are
    // Falcon512Eidos (scheme id 2).
    for public_key in new_public_keys.iter().rev() {
        let key_word: Word = public_key.to_commitment();
        config_and_pubkeys_vector.extend_from_slice(key_word.as_elements());
        config_and_pubkeys_vector.extend_from_slice(&[
            Felt::new_unchecked(2),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]);
    }

    // Hash the vector to create config hash
    let multisig_config_hash = Hasher::hash_elements(&config_and_pubkeys_vector);

    // Insert config and public keys into advice map
    advice_map.insert(multisig_config_hash, config_and_pubkeys_vector);

    // Build the multisig library for transaction script
    let multisig_library: Package = StandardsLib::default().into();

    // Use namespaced call syntax for dynamically linked library procedures
    let tx_script_code = r#"
    use miden::standards::auth::multisig
    @transaction_script
    pub proc main
        call.multisig::update_signers_and_threshold
    end
    "#;

    let tx_script = CodeBuilder::new()
        .with_dynamically_linked_package(&multisig_library)?
        .compile_tx_script(tx_script_code)?;

    let advice_inputs = AdviceInputs::default()
        .with_map(advice_map.clone().into_iter().map(|(k, v)| (k, v.to_vec())));

    // Pass the MULTISIG_CONFIG_HASH as the tx_script_args
    let tx_script_args: Word = multisig_config_hash;

    // Execute transaction without signatures first to get tx summary
    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .tx_script_args(tx_script_args)
        .extend_advice_inputs(advice_inputs.clone())
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    // Get signatures from both approvers
    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);

    let sig_1 = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let sig_2 = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;

    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    // Execute transaction with signatures - should succeed
    let update_approvers_tx = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .tx_script_args(multisig_config_hash)
        .add_signature(public_keys[0].clone().into(), msg, sig_1)
        .add_signature(public_keys[1].clone().into(), msg, sig_2)
        .add_signature(guardian_public_key.clone().into(), msg, guardian_sig)
        .multisig_auth_args(&auth_args)
        .extend_advice_inputs(advice_inputs)
        .build()?
        .execute()
        .await
        .unwrap();

    // Verify the transaction executed successfully
    assert_eq!(
        update_approvers_tx.account_patch().final_nonce(),
        Some(multisig_account.nonce() + Felt::new_unchecked(1))
    );

    // Apply the delta to get the updated account with new signers
    let mut updated_multisig_account = multisig_account.clone();
    updated_multisig_account.apply_patch(update_approvers_tx.account_patch())?;

    // Verify that the public keys were actually updated in storage
    let signer_pubkeys_name = StorageSlotName::new(SIGNER_PUBKEYS_SLOT).unwrap();
    for (i, expected_key) in new_public_keys.iter().enumerate() {
        let storage_key: Word = [
            Felt::new_unchecked(i as u64),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]
        .into();
        let storage_item = updated_multisig_account
            .storage()
            .get_map_item(&signer_pubkeys_name, StorageMapKey::new(storage_key))
            .unwrap();

        let expected_word: Word = expected_key.to_commitment();

        assert_eq!(
            storage_item, expected_word,
            "Public key {} doesn't match expected value",
            i
        );
    }

    // Verify the threshold was updated by checking storage slot 0
    let threshold_config_name = StorageSlotName::new(THRESHOLD_CONFIG_SLOT).unwrap();
    let threshold_config_storage = updated_multisig_account
        .storage()
        .get_item(&threshold_config_name)
        .unwrap();

    assert_eq!(
        threshold_config_storage[0],
        Felt::new_unchecked(threshold),
        "Threshold was not updated correctly"
    );
    assert_eq!(
        threshold_config_storage[1],
        Felt::new_unchecked(num_of_approvers),
        "Num approvers was not updated correctly"
    );
    Ok(())
}

/// Regression test for cosigner removal (2-of-2 -> 1-of-1): the locally-applied
/// account delta must drop the removed signer rather than keep it (the "1-of-2"
/// divergence). Removal must clear the removed index's public-key and scheme-id
/// map entries.
#[tokio::test]
async fn test_multisig_remove_signer_clears_storage() -> anyhow::Result<()> {
    let (
        _secret_keys,
        public_keys,
        authenticators,
        _guardian_secret_key,
        guardian_public_key,
        guardian_authenticator,
    ) = setup_keys_and_authenticators_with_guardian(2, 2)?;

    let multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;

    let mock_chain = MockChainBuilder::with_accounts([multisig_account.clone()])
        .unwrap()
        .build()
        .unwrap();

    let salt = Word::from([Felt::new_unchecked(3); 4]);

    let auth_args = auth_args_at_tip(&mock_chain, salt);

    let threshold = 1u64;
    let num_of_approvers = 1u64;
    let kept_keys = [public_keys[0].clone()];

    let mut config_and_pubkeys_vector = vec![
        Felt::new_unchecked(threshold),
        Felt::new_unchecked(num_of_approvers),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ];

    // Advice layout is [CONFIG, PUB_KEY_N, SCHEME_N, ..., PUB_KEY_0, SCHEME_0]:
    // interleaved pub-key/scheme-id pairs, reversed by index. All signers are
    // Falcon512Eidos (scheme id 2).
    for public_key in kept_keys.iter().rev() {
        let key_word: Word = public_key.to_commitment();
        config_and_pubkeys_vector.extend_from_slice(key_word.as_elements());
        config_and_pubkeys_vector.extend_from_slice(&[
            Felt::new_unchecked(2),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]);
    }

    let multisig_config_hash = Hasher::hash_elements(&config_and_pubkeys_vector);

    let mut advice_map = AdviceMap::default();
    advice_map.insert(multisig_config_hash, config_and_pubkeys_vector);

    let multisig_library: Package = StandardsLib::default().into();
    let tx_script_code = r#"
    use miden::standards::auth::multisig
    @transaction_script
    pub proc main
        call.multisig::update_signers_and_threshold
    end
    "#;
    let tx_script = CodeBuilder::new()
        .with_dynamically_linked_package(&multisig_library)?
        .compile_tx_script(tx_script_code)?;

    let advice_inputs = AdviceInputs::default()
        .with_map(advice_map.clone().into_iter().map(|(k, v)| (k, v.to_vec())));

    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .tx_script_args(multisig_config_hash)
        .extend_advice_inputs(advice_inputs.clone())
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);

    let sig_1 = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let sig_2 = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;
    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    let remove_tx = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .tx_script_args(multisig_config_hash)
        .add_signature(public_keys[0].clone().into(), msg, sig_1)
        .add_signature(public_keys[1].clone().into(), msg, sig_2)
        .add_signature(guardian_public_key.clone().into(), msg, guardian_sig)
        .multisig_auth_args(&auth_args)
        .extend_advice_inputs(advice_inputs)
        .build()?
        .execute()
        .await
        .unwrap();

    let mut updated_multisig_account = multisig_account.clone();
    updated_multisig_account.apply_patch(remove_tx.account_patch())?;

    let signer_pubkeys_name = StorageSlotName::new(SIGNER_PUBKEYS_SLOT).unwrap();
    let signer_schemes_name = StorageSlotName::new(SIGNER_SCHEMES_SLOT).unwrap();

    let key_0: Word = [
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ]
    .into();
    assert_eq!(
        updated_multisig_account
            .storage()
            .get_map_item(&signer_pubkeys_name, StorageMapKey::new(key_0))
            .unwrap(),
        public_keys[0].to_commitment(),
        "kept signer must remain at index 0"
    );
    assert_eq!(
        updated_multisig_account
            .storage()
            .get_map_item(&signer_schemes_name, StorageMapKey::new(key_0))
            .unwrap(),
        Word::from([2u32, 0, 0, 0]),
        "kept signer's scheme id must remain at index 0"
    );

    let key_1: Word = [
        Felt::new_unchecked(1),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ]
    .into();
    assert_eq!(
        updated_multisig_account
            .storage()
            .get_map_item(&signer_pubkeys_name, StorageMapKey::new(key_1))
            .unwrap(),
        Word::default(),
        "removed signer entry at index 1 must be cleared from local storage"
    );
    assert_eq!(
        updated_multisig_account
            .storage()
            .get_map_item(&signer_schemes_name, StorageMapKey::new(key_1))
            .unwrap(),
        Word::default(),
        "removed signer's scheme id at index 1 must be cleared from local storage"
    );

    let threshold_config_name = StorageSlotName::new(THRESHOLD_CONFIG_SLOT).unwrap();
    let threshold_config_storage = updated_multisig_account
        .storage()
        .get_item(&threshold_config_name)
        .unwrap();
    assert_eq!(
        threshold_config_storage[0],
        Felt::new_unchecked(threshold),
        "threshold must be updated to 1"
    );
    assert_eq!(
        threshold_config_storage[1],
        Felt::new_unchecked(num_of_approvers),
        "num approvers must be updated to 1"
    );

    Ok(())
}

#[tokio::test]
async fn test_multisig_add_signer_with_guardian_from_single_signer() -> anyhow::Result<()> {
    let (
        _secret_keys,
        public_keys,
        authenticators,
        _guardian_secret_key,
        guardian_public_key,
        guardian_authenticator,
    ) = setup_keys_and_authenticators_with_guardian(1, 1)?;

    let multisig_account =
        create_multisig_account_with_guardian(1, &public_keys, guardian_public_key.clone())?;

    let mut mock_chain_builder =
        MockChainBuilder::with_accounts([multisig_account.clone()]).unwrap();

    let output_note_asset = FungibleAsset::mock(0);
    let _output_note = mock_chain_builder.add_p2id_note(
        multisig_account.id(),
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_UPDATABLE_CODE
            .try_into()
            .unwrap(),
        &[output_note_asset],
        NoteType::Public,
    )?;

    let mock_chain = mock_chain_builder.clone().build().unwrap();

    let salt = Word::from([Felt::new_unchecked(9); 4]);

    let auth_args = auth_args_at_tip(&mock_chain, salt);
    let mut advice_map = AdviceMap::default();
    let (_new_secret_keys, new_public_keys, _new_authenticators) =
        setup_keys_and_authenticators(2, 2)?;

    let threshold = 1u64;
    let num_of_approvers = 2u64;

    let mut config_and_pubkeys_vector = Vec::new();
    config_and_pubkeys_vector.extend_from_slice(&[
        Felt::new_unchecked(threshold),
        Felt::new_unchecked(num_of_approvers),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ]);

    for public_key in new_public_keys.iter().rev() {
        let key_word: Word = public_key.to_commitment();
        config_and_pubkeys_vector.extend_from_slice(key_word.as_elements());
        // A scheme-id word follows each pubkey (Falcon512Eidos = 2).
        config_and_pubkeys_vector.extend_from_slice(&[
            Felt::new_unchecked(2),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]);
    }

    let multisig_config_hash = Hasher::hash_elements(&config_and_pubkeys_vector);
    advice_map.insert(multisig_config_hash, config_and_pubkeys_vector);

    let multisig_library: Package = StandardsLib::default().into();
    let tx_script_code = r#"
    use miden::standards::auth::multisig
    @transaction_script
    pub proc main
        call.multisig::update_signers_and_threshold
    end
    "#;

    let tx_script = CodeBuilder::new()
        .with_dynamically_linked_package(&multisig_library)?
        .compile_tx_script(tx_script_code)?;

    let advice_inputs = AdviceInputs::default()
        .with_map(advice_map.clone().into_iter().map(|(k, v)| (k, v.to_vec())));

    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .tx_script_args(multisig_config_hash)
        .extend_advice_inputs(advice_inputs.clone())
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);

    let signer_sig = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    let update_approvers_tx = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .tx_script_args(multisig_config_hash)
        .add_signature(public_keys[0].clone().into(), msg, signer_sig)
        .add_signature(guardian_public_key.clone().into(), msg, guardian_sig)
        .multisig_auth_args(&auth_args)
        .extend_advice_inputs(advice_inputs)
        .build()?
        .execute()
        .await?;

    assert_eq!(
        update_approvers_tx.account_patch().final_nonce(),
        Some(multisig_account.nonce() + Felt::new_unchecked(1))
    );

    let mut updated_multisig_account = multisig_account.clone();
    updated_multisig_account.apply_patch(update_approvers_tx.account_patch())?;

    let signer_pubkeys_name = StorageSlotName::new(SIGNER_PUBKEYS_SLOT).unwrap();
    for (i, expected_key) in new_public_keys.iter().enumerate() {
        let storage_key: Word = [
            Felt::new_unchecked(i as u64),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]
        .into();
        let storage_item = updated_multisig_account
            .storage()
            .get_map_item(&signer_pubkeys_name, StorageMapKey::new(storage_key))
            .unwrap();

        let expected_word: Word = expected_key.to_commitment();
        assert_eq!(
            storage_item, expected_word,
            "Public key {i} doesn't match expected value"
        );
    }

    let threshold_config_name = StorageSlotName::new(THRESHOLD_CONFIG_SLOT).unwrap();
    let threshold_config_storage = updated_multisig_account
        .storage()
        .get_item(&threshold_config_name)
        .unwrap();

    assert_eq!(threshold_config_storage[0], Felt::new_unchecked(threshold));
    assert_eq!(
        threshold_config_storage[1],
        Felt::new_unchecked(num_of_approvers)
    );

    Ok(())
}

/// Tests guardian public key update functionality.
///
/// This test verifies that a multisig account can:
/// 1. Execute a transaction script to update the guardian public key without needing a guardian signature
/// 2. Create a second transaction signed by the new guardian public key
/// 3. Properly handle multisig guardian authentication with the updated guardian public key.
///
/// **Roles:**
/// - 2 Original Approvers (multisig signers)
/// - 1 GUARDIAN Approver
/// - 1 Multisig Contract
/// - 1 Transaction Script calling the update_guardian_public_key procedure
#[tokio::test]
async fn test_multisig_update_guardian_public_key() -> anyhow::Result<()> {
    let (
        _secret_keys,
        public_keys,
        authenticators,
        _guardian_secret_key,
        guardian_public_key,
        _guardian_authenticator,
    ) = setup_keys_and_authenticators_with_guardian(2, 2)?;

    // Guardian-key rotation is a note-less operation, so upstream's carve-out requires only the
    // multisig threshold signatures — no current-guardian signature.
    let multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;

    // SECTION 1: Execute a transaction script to update GUARDIAN public key
    // ================================================================================

    let mut mock_chain_builder =
        MockChainBuilder::with_accounts([multisig_account.clone()]).unwrap();

    let output_note_asset = FungibleAsset::mock(0);

    // Create output note for spawn note
    let _output_note = mock_chain_builder.add_p2id_note(
        multisig_account.id(),
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_UPDATABLE_CODE
            .try_into()
            .unwrap(),
        &[output_note_asset],
        NoteType::Public,
    )?;

    let mut mock_chain = mock_chain_builder.clone().build().unwrap();

    let salt = Word::from([Felt::new_unchecked(3); 4]);

    let auth_args = auth_args_at_tip(&mock_chain, salt);

    // Setup New GUARDIAN Public Key
    let (_new_guardian_secret_key, new_guardian_public_key, _new_guardian_authenticatior) =
        setup_keys_and_authenticator_for_guardian()?;

    // `update_guardian_public_key(scheme_id: felt, new_pub_key: word)` takes its inputs as
    // stack args, so push them as literals and drop the 5 felts afterwards (the call does not
    // consume them). Scheme id 2 = Falcon512Eidos. The guardian-signature carve-out for
    // this note-less operation means only the multisig threshold signatures are required.
    let new_guardian_key_word: Word = new_guardian_public_key.to_commitment();
    let new_guardian_scheme_id = 2u32;
    let tx_script = CodeBuilder::new()
        .with_dynamically_linked_package(AuthGuardedMultisig::code())?
        .compile_tx_script(format!(
            "@transaction_script\npub proc main\n    push.{new_guardian_key_word}\n    push.{new_guardian_scheme_id}\n    call.::miden::standards::components::auth::guarded_multisig::update_guardian_public_key\n    drop\n    dropw\nend"
        ))?;

    // Execute transaction without signatures first to get tx summary
    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    // Get signatures from both approvers
    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);

    let sig_1 = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let sig_2 = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;

    // Execute transaction with signatures without a need of the GUARDIAN signature! - should succeed
    let update_guardian_public_key_tx = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .add_signature(public_keys[0].clone().into(), msg, sig_1)
        .add_signature(public_keys[1].clone().into(), msg, sig_2)
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await
        .unwrap();

    // Verify the transaction executed successfully
    assert_eq!(
        update_guardian_public_key_tx.account_patch().final_nonce(),
        Some(multisig_account.nonce() + Felt::new_unchecked(1))
    );

    mock_chain.add_pending_executed_transaction(&update_guardian_public_key_tx)?;
    mock_chain.prove_next_block()?;

    // Apply the delta to get the updated account with new guardian public key
    let mut updated_multisig_account = multisig_account.clone();
    updated_multisig_account.apply_patch(update_guardian_public_key_tx.account_patch())?;

    let storage_key: Word = [
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ]
    .into();

    // Verify the guardian public key was actually updated in storage
    let guardian_public_key_name = StorageSlotName::new(GUARDIAN_PUBLIC_KEY_SLOT).unwrap();
    let storage_item = updated_multisig_account
        .storage()
        .get_map_item(&guardian_public_key_name, StorageMapKey::new(storage_key))
        .unwrap();

    let expected_word: Word = new_guardian_public_key.to_commitment();

    assert_eq!(
        storage_item, expected_word,
        "GUARDIAN Public key doesn't match expected value"
    );

    Ok(())
}

#[tokio::test]
async fn test_multisig_update_procedure_threshold_replaces_existing_override() -> anyhow::Result<()>
{
    let (_secret_keys, public_keys, authenticators, _, guardian_public_key, guardian_authenticator) =
        setup_keys_and_authenticators_with_guardian(2, 2)?;

    let signer_commitments: Vec<Word> = public_keys.iter().map(|pk| pk.to_commitment()).collect();
    let send_asset_root: Word = BasicWallet::move_asset_to_note_root().into();
    let config =
        MultisigGuardianConfig::new(1, signer_commitments, guardian_public_key.to_commitment())
            .with_account_type(AccountType::Public)
            .with_proc_threshold_overrides(vec![
                (send_asset_root, 2),
                (AuthMultisig::set_procedure_threshold_root().into(), 2),
            ]);
    let multisig_account = MultisigGuardianBuilder::new(config).build_existing()?;

    let mock_chain = MockChainBuilder::with_accounts([multisig_account.clone()])?.build()?;
    let salt = Word::from([Felt::new_unchecked(5); 4]);
    let auth_args = auth_args_at_tip(&mock_chain, salt);
    let tx_script = build_update_procedure_threshold_script(send_asset_root, 1)?;

    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);
    let signer_sig = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let second_signer_sig = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;
    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    let executed_tx = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .add_signature(public_keys[0].to_commitment().into(), msg, signer_sig)
        .add_signature(
            public_keys[1].to_commitment().into(),
            msg,
            second_signer_sig,
        )
        .add_signature(
            guardian_public_key.to_commitment().into(),
            msg,
            guardian_sig,
        )
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await?;

    let mut updated_account = multisig_account.clone();
    updated_account.apply_patch(executed_tx.account_patch())?;

    let proc_thresholds_name = StorageSlotName::new(PROC_THRESHOLD_ROOTS_SLOT).unwrap();
    let stored_threshold = updated_account
        .storage()
        .get_map_item(&proc_thresholds_name, StorageMapKey::new(send_asset_root))
        .unwrap();

    assert_eq!(stored_threshold[0], Felt::new_unchecked(1));

    Ok(())
}

#[tokio::test]
async fn test_ecdsa_multisig_update_procedure_threshold_replaces_existing_override()
-> anyhow::Result<()> {
    let (_secret_keys, public_keys, authenticators, _, guardian_public_key, guardian_authenticator) =
        setup_ecdsa_keys_and_authenticators_with_guardian(2, 2)?;

    let signer_commitments: Vec<Word> = public_keys.iter().map(|pk| pk.to_commitment()).collect();
    let send_asset_root: Word = BasicWallet::move_asset_to_note_root().into();
    let config =
        MultisigGuardianConfig::new(1, signer_commitments, guardian_public_key.to_commitment())
            .with_account_type(AccountType::Public)
            .with_signature_scheme(SignatureScheme::Ecdsa)
            .with_proc_threshold_overrides(vec![
                (send_asset_root, 2),
                (AuthMultisig::set_procedure_threshold_root().into(), 2),
            ]);
    let multisig_account = MultisigGuardianBuilder::new(config).build_existing()?;

    let mock_chain = MockChainBuilder::with_accounts([multisig_account.clone()])?.build()?;
    let salt = Word::from([Felt::new_unchecked(7); 4]);
    let auth_args = auth_args_at_tip(&mock_chain, salt);
    let tx_script = build_update_procedure_threshold_script_for_scheme(
        send_asset_root,
        1,
        SignatureScheme::Ecdsa,
    )?;

    let tx_context_init = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .multisig_auth_args(&auth_args)
        .build()?;

    let tx_summary = match tx_context_init.execute().await.unwrap_err() {
        TransactionExecutorError::Unauthorized(tx_effects) => tx_effects,
        error => panic!("expected abort with tx effects: {error:?}"),
    };

    let msg = tx_summary.as_ref().to_commitment();
    let tx_summary = SigningInputs::TransactionSummary(tx_summary);
    let signer_sig = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &tx_summary)
        .await?;
    let second_signer_sig = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &tx_summary)
        .await?;
    let guardian_sig = guardian_authenticator
        .get_signature(guardian_public_key.to_commitment().into(), &tx_summary)
        .await?;

    let executed_tx = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .add_signature(public_keys[0].to_commitment().into(), msg, signer_sig)
        .add_signature(
            public_keys[1].to_commitment().into(),
            msg,
            second_signer_sig,
        )
        .add_signature(
            guardian_public_key.to_commitment().into(),
            msg,
            guardian_sig,
        )
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await?;

    let mut updated_account = multisig_account.clone();
    updated_account.apply_patch(executed_tx.account_patch())?;

    let proc_thresholds_name = StorageSlotName::new(PROC_THRESHOLD_ROOTS_SLOT).unwrap();
    let stored_threshold = updated_account
        .storage()
        .get_map_item(&proc_thresholds_name, StorageMapKey::new(send_asset_root))
        .unwrap();

    assert_eq!(stored_threshold[0], Felt::new_unchecked(1));

    Ok(())
}

#[tokio::test]
async fn test_multisig_update_signers_rejects_unreachable_existing_proc_override()
-> anyhow::Result<()> {
    let (_secret_keys, public_keys, _, _, guardian_public_key, _) =
        setup_keys_and_authenticators_with_guardian(2, 1)?;

    let signer_commitments: Vec<Word> = public_keys.iter().map(|pk| pk.to_commitment()).collect();
    let send_asset_root: Word = BasicWallet::move_asset_to_note_root().into();
    let config =
        MultisigGuardianConfig::new(1, signer_commitments, guardian_public_key.to_commitment())
            .with_account_type(AccountType::Public)
            .with_proc_threshold_overrides(vec![
                (send_asset_root, 2),
                (AuthMultisig::set_procedure_threshold_root().into(), 2),
            ]);
    let multisig_account = MultisigGuardianBuilder::new(config).build_existing()?;

    let mock_chain = MockChainBuilder::with_accounts([multisig_account.clone()])?.build()?;
    let salt = Word::from([Felt::new_unchecked(6); 4]);
    let auth_args = auth_args_at_tip(&mock_chain, salt);

    let new_threshold = 1u64;
    let new_num_approvers = 1u64;
    let mut config_and_pubkeys = vec![
        Felt::new_unchecked(new_threshold),
        Felt::new_unchecked(new_num_approvers),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ];
    // Well-formed advice: interleaved [PUB_KEY, SCHEME_ID] per approver (Falcon=2), so the
    // update reaches the contract's invariant check rather than failing on a malformed vector.
    config_and_pubkeys.extend_from_slice(public_keys[0].to_commitment().as_elements());
    config_and_pubkeys.extend_from_slice(&[
        Felt::new_unchecked(2),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ]);

    let multisig_config_hash = Hasher::hash_elements(&config_and_pubkeys);
    let mut advice_map = AdviceMap::default();
    advice_map.insert(multisig_config_hash, config_and_pubkeys);
    let advice_inputs =
        AdviceInputs::default().with_map(advice_map.into_iter().map(|(k, v)| (k, v.to_vec())));

    let multisig_library: Package = StandardsLib::default().into();
    let tx_script = CodeBuilder::new()
        .with_dynamically_linked_package(&multisig_library)?
        .compile_tx_script(
            r#"
    use miden::standards::auth::multisig
    @transaction_script
    pub proc main
        call.multisig::update_signers_and_threshold
    end
    "#,
        )?;

    let result = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .tx_script_args(multisig_config_hash)
        .extend_advice_inputs(advice_inputs)
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await;

    match result {
        Err(TransactionExecutorError::TransactionProgramExecutionFailed(_)) => {}
        Ok(_) => {
            panic!("expected signer update to fail when an override exceeds the new signer count")
        }
        Err(err) => panic!("unexpected error type: {err:?}"),
    }

    Ok(())
}

/// Exercises add-cosigner creation for a fresh, undeployed account.
#[tokio::test]
async fn repro_add_signer_fresh_undeployed_account() -> anyhow::Result<()> {
    let (_sk, public_keys, _auth, _gsk, guardian_public_key, _gauth) =
        setup_keys_and_authenticators_with_guardian(1, 1)?;

    let config = MultisigGuardianConfig::new(
        1,
        vec![public_keys[0].to_commitment()],
        guardian_public_key.to_commitment(),
    );
    let account = MultisigGuardianBuilder::new(config)
        .with_seed([7u8; 32])
        .build()?;
    println!(
        "REPRO account nonce = {:?}, seed_present = {}",
        account.nonce(),
        account.seed().is_some()
    );

    let mock_chain = MockChainBuilder::new().build().unwrap();

    let salt = Word::from([Felt::new_unchecked(9); 4]);

    let auth_args = auth_args_at_tip(&mock_chain, salt);
    let (_nsk, new_public_keys, _na) = setup_keys_and_authenticators(2, 2)?;
    let threshold = 1u64;
    let num_of_approvers = 2u64;
    let mut config_and_pubkeys_vector = vec![
        Felt::new_unchecked(threshold),
        Felt::new_unchecked(num_of_approvers),
        Felt::new_unchecked(0),
        Felt::new_unchecked(0),
    ];
    for public_key in new_public_keys.iter().rev() {
        let key_word: Word = public_key.to_commitment();
        config_and_pubkeys_vector.extend_from_slice(key_word.as_elements());
        // A scheme-id word follows each pubkey (Falcon512Eidos = 2).
        config_and_pubkeys_vector.extend_from_slice(&[
            Felt::new_unchecked(2),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
            Felt::new_unchecked(0),
        ]);
    }
    let multisig_config_hash = Hasher::hash_elements(&config_and_pubkeys_vector);
    let mut advice_map = AdviceMap::default();
    advice_map.insert(multisig_config_hash, config_and_pubkeys_vector);

    let multisig_library: Package = StandardsLib::default().into();
    let tx_script = CodeBuilder::new()
        .with_dynamically_linked_package(&multisig_library)?
        .compile_tx_script(
            r#"
    use miden::standards::auth::multisig
    @transaction_script
    pub proc main
        call.multisig::update_signers_and_threshold
    end
    "#,
        )?;
    let advice_inputs =
        AdviceInputs::default().with_map(advice_map.into_iter().map(|(k, v)| (k, v.to_vec())));

    let result = mock_chain
        .build_transaction(account.clone())
        .authenticator(None)
        .tx_script(tx_script)
        .tx_script_args(multisig_config_hash)
        .extend_advice_inputs(advice_inputs)
        .multisig_auth_args(&auth_args)
        .build()?
        .execute()
        .await;

    // Unauthorized (carrying the tx summary to sign) is the correct result for a fresh,
    // undeployed account with no signatures, confirming the demo's "advice map key not
    // present" abort originates in miden-client real-node execution input setup, not the
    // contract.
    match result {
        Err(TransactionExecutorError::Unauthorized(_)) => Ok(()),
        Ok(_) => anyhow::bail!("expected Unauthorized, got success"),
        Err(err) => anyhow::bail!("expected Unauthorized, got abort: {err:?}"),
    }
}

/// A multisig transaction summary commits to the block its auth args name, not
/// the reference block, so a re-execution at a later reference block reproduces
/// it and only auth args naming another block change it. This is why the SDKs
/// execute a proposal at the chain tip rather than at its anchor.
#[tokio::test]
async fn transaction_summary_binds_the_block_the_auth_args_name() -> anyhow::Result<()> {
    let (_secret_keys, public_keys, _authenticators, _, guardian_public_key, _) =
        setup_keys_and_authenticators_with_guardian(2, 2)?;

    let multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;
    let mut mock_chain = MockChainBuilder::with_accounts([multisig_account.clone()])?.build()?;

    let salt = Word::from([Felt::new_unchecked(3); 4]);
    let tx_script = build_guardian_key_rotation_script(&guardian_public_key)?;

    // Since Miden 0.17 the multisig binds a caller-chosen block rather than the
    // reference block: the same auth args at a later reference block reproduce the
    // summary, and only auth args naming another block change it.
    let bound = auth_args_at_tip(&mock_chain, salt);
    let first = summarize_unauthorized(&mock_chain, &multisig_account, &tx_script, &bound).await?;
    mock_chain.prove_next_block()?;
    let second = summarize_unauthorized(&mock_chain, &multisig_account, &tx_script, &bound).await?;
    let rebound = auth_args_at_tip(&mock_chain, salt);
    let third =
        summarize_unauthorized(&mock_chain, &multisig_account, &tx_script, &rebound).await?;

    let (a, b, c) = (first.as_ref(), second.as_ref(), third.as_ref());
    assert_eq!(
        a.account_delta().to_commitment(),
        b.account_delta().to_commitment(),
        "the account delta must not depend on the reference block"
    );
    assert_eq!(
        a.user_params().as_elements(),
        b.user_params().as_elements(),
        "the salt and expiration the summary binds must not depend on the reference block"
    );
    assert_eq!(
        a.block_commitment(),
        b.block_commitment(),
        "the summary binds the block the auth args name, not the reference block"
    );
    assert_eq!(
        a.to_commitment(),
        b.to_commitment(),
        "so the summary commitment cosigners signed is reproducible at a later reference block"
    );
    assert_ne!(
        a.block_commitment(),
        c.block_commitment(),
        "auth args naming a later block bind that block's commitment"
    );
    assert_ne!(a.to_commitment(), c.to_commitment());

    Ok(())
}

/// A signature set collected against auth args bound to one block authorizes
/// execution at a later reference block as long as the executor passes the same
/// auth args; auth args rebound to the tip invalidate the collected signatures.
#[tokio::test]
async fn signatures_authorize_at_later_reference_blocks_under_the_same_auth_args()
-> anyhow::Result<()> {
    let (_secret_keys, public_keys, authenticators, _, guardian_public_key, _) =
        setup_keys_and_authenticators_with_guardian(2, 2)?;

    let multisig_account =
        create_multisig_account_with_guardian(2, &public_keys, guardian_public_key.clone())?;
    let mut mock_chain = MockChainBuilder::with_accounts([multisig_account.clone()])?.build()?;

    let salt = Word::from([Felt::new_unchecked(3); 4]);
    let tx_script = build_guardian_key_rotation_script(&guardian_public_key)?;

    let proposed_at = mock_chain.latest_block_header().block_num();
    let bound = auth_args_at_tip(&mock_chain, salt);
    let summary =
        summarize_unauthorized(&mock_chain, &multisig_account, &tx_script, &bound).await?;

    let msg = summary.as_ref().to_commitment();
    let signing_inputs = SigningInputs::TransactionSummary(summary);
    let sig_1 = authenticators[0]
        .get_signature(public_keys[0].to_commitment().into(), &signing_inputs)
        .await?;
    let sig_2 = authenticators[1]
        .get_signature(public_keys[1].to_commitment().into(), &signing_inputs)
        .await?;

    // Cosigners take their time; the chain advances while signatures are collected.
    for _ in 0..8 {
        mock_chain.prove_next_block()?;
    }

    let rebound = auth_args_at_tip(&mock_chain, salt);
    let at_tip_rebound = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .add_signature(public_keys[0].clone().into(), msg, sig_1.clone())
        .add_signature(public_keys[1].clone().into(), msg, sig_2.clone())
        .multisig_auth_args(&rebound)
        .build()?
        .execute()
        .await;
    assert!(
        matches!(
            at_tip_rebound,
            Err(TransactionExecutorError::Unauthorized(_))
        ),
        "signatures must not authorize auth args bound to another block: {at_tip_rebound:?}"
    );

    let pinned = mock_chain
        .build_transaction(multisig_account.id())
        .reference_block(proposed_at)
        .authenticator(None)
        .tx_script(tx_script.clone())
        .add_signature(public_keys[0].clone().into(), msg, sig_1.clone())
        .add_signature(public_keys[1].clone().into(), msg, sig_2.clone())
        .multisig_auth_args(&bound)
        .build()?
        .execute()
        .await;
    assert!(
        pinned.is_ok(),
        "executing at the bound block must be authorized: {:?}",
        pinned.err()
    );

    // Executing at the tip needs the bound block in the partial blockchain, which the
    // auth-args helper carries: the kernel reads its commitment there, and a transaction
    // without it aborts with a Merkle store lookup failure rather than an authorization
    // error.
    let at_tip = mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script)
        .add_signature(public_keys[0].clone().into(), msg, sig_1)
        .add_signature(public_keys[1].clone().into(), msg, sig_2)
        .multisig_auth_args(&bound)
        .build()?
        .execute()
        .await;
    assert!(
        at_tip.is_ok(),
        "the same auth args must authorize at a later reference block: {:?}",
        at_tip.err()
    );

    Ok(())
}

/// Builds the note-less guardian key-rotation script, whose carve-out needs only the
/// multisig threshold signatures — the smallest transaction that exercises the auth path.
fn build_guardian_key_rotation_script(
    guardian_public_key: &PublicKey,
) -> anyhow::Result<TransactionScript> {
    let key_word: Word = guardian_public_key.to_commitment();
    Ok(CodeBuilder::new()
        .with_dynamically_linked_package(AuthGuardedMultisig::code())?
        .compile_tx_script(format!(
            "@transaction_script\npub proc main\n    push.{key_word}\n    push.2\n    call.::miden::standards::components::auth::guarded_multisig::update_guardian_public_key\n    drop\n    dropw\nend"
        ))?)
}

/// Runs the transaction without signatures to obtain the summary cosigners sign.
async fn summarize_unauthorized(
    mock_chain: &MockChain,
    multisig_account: &Account,
    tx_script: &TransactionScript,
    auth_args: &MultisigAuthArgs,
) -> anyhow::Result<Box<miden_protocol::transaction::TransactionSummary>> {
    match mock_chain
        .build_transaction(multisig_account.id())
        .authenticator(None)
        .tx_script(tx_script.clone())
        .multisig_auth_args(auth_args)
        .build()?
        .execute()
        .await
    {
        Err(TransactionExecutorError::Unauthorized(effects)) => Ok(effects),
        Ok(_) => anyhow::bail!("expected the unsigned transaction to abort as unauthorized"),
        Err(error) => anyhow::bail!("expected an unauthorized abort, got: {error:?}"),
    }
}
