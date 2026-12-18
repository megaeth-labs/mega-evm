//! Chain identity, fork activations, and base-fee policy.

use alloy_eips::eip1559::BaseFeeParams;
use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, EthereumHardforks, ForkCondition},
    alloy_op_hardforks::{OpHardfork, OpHardforks},
};

use mega_hardforks::{
    mainnet_hardforks, testnet_hardforks, MegaHardfork, MegaHardforkConfig, MegaHardforks,
    SequencerRegistryConfig, SequencerRegistryRex6Config, MAINNET_CHAIN_ID, TESTNET_CHAIN_ID,
};

#[cfg(feature = "genesis")]
mod genesis;
#[cfg(feature = "genesis")]
pub use genesis::GenesisError;

/// Fee parameters selected by the child block's Canyon activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseFeeParamsKind {
    /// One set of parameters for the entire chain.
    Constant(BaseFeeParams),
    /// A change at the Canyon activation timestamp.
    Canyon {
        /// Parameters before Canyon.
        before: BaseFeeParams,
        /// Parameters from Canyon onward.
        after: BaseFeeParams,
    },
}

/// Fork schedule and fee policy for a `MegaETH` chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainConfig {
    /// EIP-155 chain identifier.
    pub chain_id: u64,
    /// Ethereum, OP, and `MegaETH` fork activations and bootstrap parameters.
    pub hardforks: MegaHardforkConfig,
    /// Fee policy used when the parent predates Holocene.
    pub base_fee_params: BaseFeeParamsKind,
    /// Lower bound on the base fee in wei.
    pub min_base_fee: u64,
}

const MIN_BASE_FEE: u64 = 1_000_000;
const MAINNET_FEE_PARAMS: BaseFeeParamsKind = BaseFeeParamsKind::Canyon {
    before: BaseFeeParams::new(1_000, 1),
    after: BaseFeeParams::new(250, 1),
};
const TESTNET_FEE_PARAMS: BaseFeeParamsKind = BaseFeeParamsKind::Canyon {
    before: BaseFeeParams::new(50, 6),
    after: BaseFeeParams::new(250, 6),
};

impl ChainConfig {
    /// Default lower bound on the base fee in wei (`1_000_000`, i.e. 0.001 gwei).
    pub const DEFAULT_MIN_BASE_FEE: u64 = MIN_BASE_FEE;

    /// Creates a chain configuration with [`Self::DEFAULT_MIN_BASE_FEE`].
    pub const fn new(
        chain_id: u64,
        hardforks: MegaHardforkConfig,
        base_fee_params: BaseFeeParamsKind,
    ) -> Self {
        Self { chain_id, hardforks, base_fee_params, min_base_fee: Self::DEFAULT_MIN_BASE_FEE }
    }

    /// Overrides the lower bound on the base fee in wei.
    pub const fn with_min_base_fee(mut self, min_base_fee: u64) -> Self {
        self.min_base_fee = min_base_fee;
        self
    }

    /// Returns the mainnet configuration.
    pub fn mainnet() -> Self {
        Self::new(MAINNET_CHAIN_ID, mainnet_hardforks(), MAINNET_FEE_PARAMS)
    }

    /// Returns the testnet v2 configuration.
    pub fn testnet() -> Self {
        Self::new(TESTNET_CHAIN_ID, testnet_hardforks(), TESTNET_FEE_PARAMS)
    }

    /// Returns the chain configuration, using the pinned local schedule for unknown chains.
    pub fn from_chain_id(chain_id: u64) -> Self {
        match chain_id {
            MAINNET_CHAIN_ID => Self::mainnet(),
            TESTNET_CHAIN_ID => Self::testnet(),
            _ => Self::new(
                chain_id,
                mega_hardforks::hardfork_schedule(chain_id),
                BaseFeeParamsKind::Constant(BaseFeeParams::ethereum()),
            ),
        }
    }

    /// Returns the execution spec active at the given timestamp.
    #[cfg(feature = "evm")]
    pub fn spec_id(&self, timestamp: alloy_primitives::BlockTimestamp) -> mega_evm::MegaSpecId {
        crate::evm::spec_id_at(self, timestamp)
    }

    /// Returns this chain with its fork schedule replaced by one that executes `spec` at every
    /// timestamp, keeping the other fields and the per-fork parameters.
    ///
    /// Every `MegaHardfork` up to the one that schedules `spec` activates at genesis and later
    /// ones never do; the Ethereum and OP forks are those of [`MegaHardforkConfig::new`]. The
    /// parameters are chain data rather than spec data, so a forced Rex5+ chain still seeds the
    /// chain's own `SequencerRegistry` roles.
    ///
    /// The result gates execution only: the spec, the pre-block setup and the block limits. Derive
    /// the block environment from the unforced chain, because the replaced Ethereum and OP forks
    /// change which fee parameters [`Self::base_fee_params_at_timestamp`] selects (through Canyon)
    /// and the Ecotone, Holocene and later OP answers that environment derivation reads. Then set
    /// the environment's `active_hardfork` to this chain's fork at its timestamp before passing
    /// both to a block-level entry point, which builds the EVM at the spec of `active_hardfork`
    /// and rejects one other than this chain's.
    #[cfg(feature = "evm")]
    pub fn with_fixed_spec(self, spec: mega_evm::MegaSpecId) -> Self {
        let mut hardforks = MegaHardforkConfig::new()
            .with_all_activated_through(crate::evm::spec_id_to_hardfork(spec));
        if let Some(params) = self.hardforks.sequencer_registry_config() {
            hardforks = hardforks.with_sequencer_registry(*params);
        }
        if let Some(params) = self.hardforks.sequencer_registry_rex6_config() {
            hardforks = hardforks.with_sequencer_registry_rex6(*params);
        }
        Self { hardforks, ..self }
    }

    /// Reads and validates a Geth-style genesis chain configuration.
    #[cfg(feature = "genesis")]
    pub fn from_genesis_json(json: &[u8]) -> Result<Self, GenesisError> {
        genesis::parse(json)
    }

    /// Selects the chain's configured fee parameters at the given timestamp.
    pub fn base_fee_params_at_timestamp(&self, timestamp: u64) -> BaseFeeParams {
        match self.base_fee_params {
            BaseFeeParamsKind::Constant(params) => params,
            BaseFeeParamsKind::Canyon { before, after } => {
                if self.is_canyon_active_at_timestamp(timestamp) {
                    after
                } else {
                    before
                }
            }
        }
    }
}

/// The first OP fork after Isthmus that is active at the given timestamp.
///
/// `MegaETH` runs on the Isthmus base layer and implements none of the later OP forks.
pub(crate) fn unsupported_op_fork(
    hardforks: &impl OpHardforks,
    timestamp: u64,
) -> Option<OpHardfork> {
    OpHardfork::VARIANTS.iter().copied().find(|fork| {
        *fork > OpHardfork::Isthmus &&
            hardforks.op_fork_activation(*fork).active_at_timestamp(timestamp)
    })
}

impl EthereumHardforks for ChainConfig {
    fn ethereum_fork_activation(&self, fork: EthereumHardfork) -> ForkCondition {
        self.hardforks.ethereum_fork_activation(fork)
    }
}

impl OpHardforks for ChainConfig {
    fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
        self.hardforks.op_fork_activation(fork)
    }
}

impl MegaHardforks for ChainConfig {
    fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition {
        self.hardforks.mega_fork_activation(fork)
    }

    fn sequencer_registry_config(&self) -> Option<&SequencerRegistryConfig> {
        self.hardforks.sequencer_registry_config()
    }

    fn sequencer_registry_rex6_config(&self) -> Option<&SequencerRegistryRex6Config> {
        self.hardforks.sequencer_registry_rex6_config()
    }
}
