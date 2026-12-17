use crate::api::grpc::guardian::{self, network_config};
use crate::network::NetworkType;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NetworkConfig {
    Miden { network_type: MidenNetworkType },
}

#[derive(
    Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MidenNetworkType {
    Local,
    Devnet,
    Testnet,
    Cedar,
    Mainnet,
}

impl MidenNetworkType {
    /// The network's name as stored and as policy modules receive it in `network_id`.
    pub fn as_str(self) -> &'static str {
        match self {
            MidenNetworkType::Local => "local",
            MidenNetworkType::Devnet => "devnet",
            MidenNetworkType::Testnet => "testnet",
            MidenNetworkType::Cedar => "cedar",
            MidenNetworkType::Mainnet => "mainnet",
        }
    }

    /// Bech32 human-readable prefix of Cedar addresses. Today the same string
    /// as the protocol's mainnet prefix, kept separate so Cedar stays on `mm`
    /// if mainnet moves.
    const CEDAR_ADDRESS_PREFIX: &'static str = "mm";

    /// Map to the Miden protocol's [`NetworkId`] used by
    /// `AccountId::to_bech32` / `from_bech32`. `Local` maps to
    /// `Devnet` since Miden's bech32 HRP set has no dedicated local
    /// variant; local accounts share Devnet's `mdev` prefix. `Cedar` uses
    /// [`Self::CEDAR_ADDRESS_PREFIX`].
    pub fn to_miden_network_id(self) -> miden_protocol::address::NetworkId {
        use miden_protocol::address::NetworkId;
        match self {
            Self::Local | Self::Devnet => NetworkId::Devnet,
            Self::Testnet => NetworkId::Testnet,
            Self::Cedar => NetworkId::new(Self::CEDAR_ADDRESS_PREFIX)
                .expect("Cedar address prefix is a valid network ID"),
            Self::Mainnet => NetworkId::Mainnet,
        }
    }
}

impl NetworkConfig {
    pub fn miden_default() -> Self {
        Self::Miden {
            network_type: MidenNetworkType::from(NetworkType::MidenLocal),
        }
    }

    /// A Miden account id is accepted only in its canonical form, the
    /// lowercase hex of `AccountId::to_hex`.
    pub fn ensure_canonical_account_id(&self, account_id: &str) -> Result<(), String> {
        match self {
            Self::Miden { .. } => {
                let expected = miden_protocol::account::AccountId::from_hex(account_id)
                    .map_err(|e| format!("'{account_id}' is not a Miden account id: {e}"))?
                    .to_hex();
                if account_id != expected {
                    return Err(format!("must be '{expected}', got '{account_id}'"));
                }
                Ok(())
            }
        }
    }
}

impl From<NetworkType> for MidenNetworkType {
    fn from(value: NetworkType) -> Self {
        match value {
            NetworkType::MidenLocal => Self::Local,
            NetworkType::MidenDevnet => Self::Devnet,
            NetworkType::MidenTestnet => Self::Testnet,
            NetworkType::MidenCedar => Self::Cedar,
            NetworkType::MidenMainnet => Self::Mainnet,
        }
    }
}

impl From<MidenNetworkType> for NetworkType {
    fn from(value: MidenNetworkType) -> Self {
        match value {
            MidenNetworkType::Local => Self::MidenLocal,
            MidenNetworkType::Devnet => Self::MidenDevnet,
            MidenNetworkType::Testnet => Self::MidenTestnet,
            MidenNetworkType::Cedar => Self::MidenCedar,
            MidenNetworkType::Mainnet => Self::MidenMainnet,
        }
    }
}

impl std::fmt::Display for MidenNetworkType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
            Self::Devnet => f.write_str("devnet"),
            Self::Testnet => f.write_str("testnet"),
            Self::Cedar => f.write_str("cedar"),
            Self::Mainnet => f.write_str("mainnet"),
        }
    }
}

impl TryFrom<guardian::NetworkConfig> for NetworkConfig {
    type Error = String;

    fn try_from(config: guardian::NetworkConfig) -> Result<Self, Self::Error> {
        match config.network_type {
            Some(network_config::NetworkType::Miden(miden)) => {
                let network_type = match miden.network_type.to_ascii_lowercase().as_str() {
                    "local" | "midenlocal" => MidenNetworkType::Local,
                    "devnet" | "midendevnet" => MidenNetworkType::Devnet,
                    "testnet" | "midentestnet" => MidenNetworkType::Testnet,
                    "cedar" | "midencedar" => MidenNetworkType::Cedar,
                    "mainnet" | "midenmainnet" => MidenNetworkType::Mainnet,
                    other => return Err(format!("unsupported Miden network_type: {other}")),
                };
                Ok(Self::Miden { network_type })
            }
            None => Err("Network type not specified".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_non_canonical_miden_account_id() {
        let canonical = "0x7b7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let other = "0x7B7b7b7a7b7b7b017b7b7b7b7b7b7b";
        let config = NetworkConfig::miden_default();

        config
            .ensure_canonical_account_id(canonical)
            .expect("the canonical form is accepted");
        let refusal = config
            .ensure_canonical_account_id(other)
            .expect_err("a non-canonical form is refused");

        assert!(refusal.contains(canonical), "{refusal}");
    }

    #[test]
    fn refuses_a_malformed_miden_account_id() {
        let config = NetworkConfig::miden_default();

        for malformed in ["0x", "not-an-account-id"] {
            let refusal = config
                .ensure_canonical_account_id(malformed)
                .expect_err("a malformed id is refused");

            assert!(refusal.contains(malformed), "{refusal}");
        }
    }
}
