use std::collections::HashMap;
use std::sync::Arc;

use miden_multisig_client::{
    ExportedProposal, MidenCedar, MultisigClient, MultisigClientBuilder, P2ideHeights,
    ProposalExecutionMode, SignatureScheme,
};
use miden_protocol::account::AccountId;
use miden_protocol::address::NetworkId;
use miden_protocol::asset::AssetAmount;
use miden_protocol::block::BlockNumber;
use miden_protocol::note::NoteType;
use miden_protocol::Word;
use tempfile::TempDir;

/// Producer-owned inputs for a custom P2ID proposal. The serialized transaction
/// is not stored — it is rebuilt deterministically from these at execution.
#[derive(Clone)]
pub struct CustomProposalRecipe {
    pub recipient: AccountId,
    pub faucet_id: AccountId,
    pub amount: u64,
    pub note_type: NoteType,
    /// P2IDE heights (issue #366); the default => plain P2ID note.
    pub heights: P2ideHeights,
    pub salt: Word,
    /// The block the signed summary binds: the proposal's `bound_block_num`.
    pub bound_block_num: BlockNumber,
    /// The max fee the signed summary binds.
    pub max_fee: AssetAmount,
}

/// Simplified session state using the MultisigClient SDK.
pub struct SessionState {
    pub client: Option<MultisigClient>,
    pub account_directory: Arc<TempDir>,
    /// Imported proposal for offline workflow.
    pub imported_proposal: Option<ExportedProposal>,
    /// Producer-owned custom proposal recipes, kept in-session so the creating
    /// tab can rebuild and execute without re-supplying the transaction.
    custom_recipes: HashMap<String, CustomProposalRecipe>,
    /// Signature scheme used by this demo session.
    signature_scheme: SignatureScheme,
    /// Network the configured Miden endpoint belongs to, used to render account
    /// IDs as bech32m addresses (the format faucets expect).
    network: DemoNetwork,
    /// Who proves and submits this session's proposals: the demo itself, or GUARDIAN.
    execution_mode: ProposalExecutionMode,
}

/// Miden network the demo talks to. Cedar and mainnet share the `mm` address
/// prefix, so the prefix alone cannot name the Guardian network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoNetwork {
    Devnet,
    Testnet,
    Cedar,
    Mainnet,
}

impl DemoNetwork {
    pub fn network_id(self) -> NetworkId {
        match self {
            DemoNetwork::Devnet => NetworkId::Devnet,
            DemoNetwork::Testnet => NetworkId::Testnet,
            DemoNetwork::Cedar => MidenCedar::network_id(),
            DemoNetwork::Mainnet => NetworkId::Mainnet,
        }
    }

    /// The Guardian `/status` environment a server on this network reports.
    pub fn guardian_environment(self) -> &'static str {
        match self {
            DemoNetwork::Devnet => "devnet",
            DemoNetwork::Testnet => "testnet",
            DemoNetwork::Cedar => "cedar",
            DemoNetwork::Mainnet => "mainnet",
        }
    }
}

impl SessionState {
    pub fn new() -> Result<Self, String> {
        let account_directory =
            TempDir::new().map_err(|e| format!("Failed to create account directory: {}", e))?;

        Ok(SessionState {
            client: None,
            account_directory: Arc::new(account_directory),
            imported_proposal: None,
            custom_recipes: HashMap::new(),
            signature_scheme: SignatureScheme::Falcon,
            network: DemoNetwork::Devnet,
            execution_mode: ProposalExecutionMode::SelfExecuted,
        })
    }

    /// Whether this session's proposals are proved and submitted by GUARDIAN.
    pub fn guardian_executes(&self) -> bool {
        match self.execution_mode {
            ProposalExecutionMode::GuardianExecutable => true,
            ProposalExecutionMode::SelfExecuted => false,
        }
    }

    /// Initializes the MultisigClient from `builder`, which carries every
    /// connection setting the prompts collected, with a fresh key for
    /// `signature_scheme`.
    pub async fn initialize_client(
        &mut self,
        builder: MultisigClientBuilder,
        signature_scheme: SignatureScheme,
        network: DemoNetwork,
        execution_mode: ProposalExecutionMode,
    ) -> Result<(), String> {
        self.signature_scheme = signature_scheme;
        self.network = network;
        self.execution_mode = execution_mode;

        let builder = builder
            .account_dir(self.account_directory.path().to_path_buf())
            .execution_mode(execution_mode);
        let mut client = match signature_scheme {
            SignatureScheme::Falcon => builder.generate_key(),
            SignatureScheme::Ecdsa => builder.generate_ecdsa_key(),
        }
        .build()
        .await
        .map_err(|e| format!("Failed to create multisig client: {}", e))?;

        client
            .reset_miden_client()
            .await
            .map_err(|e| format!("Failed to reset miden client: {}", e))?;

        self.client = Some(client);
        Ok(())
    }

    /// Reinitializes the MultisigClient with fresh database connections.
    ///
    /// This is useful when the connection pool gets poisoned due to panics.
    /// It preserves the key manager and account state but creates a new miden-client.
    pub async fn reinitialize_client(&mut self) -> Result<(), String> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| "Client not initialized".to_string())?;

        // Reset the miden client (creates a fresh SQLite connection)
        client
            .reset_miden_client()
            .await
            .map_err(|e| format!("Failed to reinitialize client: {}", e))?;

        Ok(())
    }

    pub fn has_client(&self) -> bool {
        self.client.is_some()
    }

    pub fn has_account(&self) -> bool {
        self.client
            .as_ref()
            .map(|c| c.has_account())
            .unwrap_or(false)
    }

    pub fn get_client(&self) -> Result<&MultisigClient, String> {
        self.client
            .as_ref()
            .ok_or_else(|| "Client not initialized".to_string())
    }

    pub fn get_client_mut(&mut self) -> Result<&mut MultisigClient, String> {
        self.client
            .as_mut()
            .ok_or_else(|| "Client not initialized".to_string())
    }

    pub fn user_commitment_hex(&self) -> Result<String, String> {
        self.get_client().map(|c| c.user_commitment_hex())
    }

    pub fn signature_scheme_name(&self) -> &'static str {
        match self.signature_scheme {
            SignatureScheme::Falcon => "Falcon",
            SignatureScheme::Ecdsa => "ECDSA",
        }
    }

    pub fn is_ecdsa(&self) -> bool {
        matches!(self.signature_scheme, SignatureScheme::Ecdsa)
    }

    pub fn network_id(&self) -> NetworkId {
        self.network.network_id()
    }

    pub fn network(&self) -> DemoNetwork {
        self.network
    }

    /// Sets the imported proposal.
    pub fn set_imported_proposal(&mut self, proposal: ExportedProposal) {
        self.imported_proposal = Some(proposal);
    }

    /// Gets a reference to the imported proposal.
    pub fn get_imported_proposal(&self) -> Option<&ExportedProposal> {
        self.imported_proposal.as_ref()
    }

    /// Takes ownership of the imported proposal.
    pub fn take_imported_proposal(&mut self) -> Option<ExportedProposal> {
        self.imported_proposal.take()
    }

    /// Normalizes a proposal id to a stable cache key: lowercase first (so a
    /// pasted `0X` prefix is handled the same as `0x`), then strip the prefix.
    fn normalize_recipe_key(proposal_id: &str) -> String {
        proposal_id
            .trim()
            .to_lowercase()
            .trim_start_matches("0x")
            .to_string()
    }

    pub fn cache_custom_recipe(&mut self, proposal_id: &str, recipe: CustomProposalRecipe) {
        self.custom_recipes
            .insert(Self::normalize_recipe_key(proposal_id), recipe);
    }

    pub fn get_custom_recipe(&self, proposal_id: &str) -> Option<CustomProposalRecipe> {
        self.custom_recipes
            .get(&Self::normalize_recipe_key(proposal_id))
            .cloned()
    }
}
