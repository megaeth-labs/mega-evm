use mega_evm::MegaSpecId;
use mega_executor::{spec_id_at, BlockLimits, ChainConfig};
use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, ForkCondition},
    alloy_op_hardforks::{EthereumHardforks, OpHardfork, OpHardforks},
    MegaHardfork, MegaHardforkConfig, MegaHardforks, SequencerRegistryConfig,
    SequencerRegistryRex6Config,
};

/// Returns the hardfork configuration for a given chain ID.
///
/// Delegates to the canonical per-chain schedule in `mega-hardforks`
/// ([`mega_hardforks::hardfork_schedule`]), which is the single source of truth for
/// `MegaETH` mainnet/testnet activation timestamps.
pub fn get_hardfork_config(chain_id: u64) -> MegaHardforkConfig {
    mega_hardforks::hardfork_schedule(chain_id)
}

/// The hardfork schedule a replay executes under.
///
/// Without a spec override this is the chain's real schedule, so the replay reproduces the block
/// as it happened. With `--override.spec` it is a schedule synthesized from the forced spec, which
/// makes the override a coherent what-if: the pre-block predeploys, the EIP-2935 / EIP-4788
/// gating, the block-level resource limits and the EVM semantics all come from the same spec,
/// instead of mixing the historical setup with forced semantics into a world that never existed.
///
/// The synthesized schedule is [`ChainConfig::with_fixed_spec`]: activation follows the forced
/// spec, and the chain's per-fork parameters, which are chain data rather than spec data (the
/// Rex5+ `SequencerRegistry` seeds), are kept.
#[derive(Debug, Clone)]
pub enum ReplayHardforks<'a> {
    /// The chain's published activation schedule.
    Chain(&'a MegaHardforkConfig),
    /// A schedule synthesized from a forced spec, with parameters from the chain.
    Forced(MegaHardforkConfig),
}

impl<'a> ReplayHardforks<'a> {
    /// Selects the schedule for a replay: the chain's own, or one synthesized from
    /// `spec_override`.
    pub fn resolve(chain: &'a ChainConfig, spec_override: Option<MegaSpecId>) -> Self {
        match spec_override {
            Some(spec) => Self::Forced(chain.clone().with_fixed_spec(spec).hardforks),
            None => Self::Chain(&chain.hardforks),
        }
    }

    /// The block limits a block at `timestamp` with header gas limit `gas_limit` executes under.
    ///
    /// Both the per-transaction and the block-level dimensions come from the spec the schedule
    /// resolves at `timestamp`, so a spec override moves all of them at once.
    ///
    /// The two worlds part company when no fork is active. On the chain's own schedule that is a
    /// block older than the chain's first hardfork, which has no limits to execute under, so it
    /// is an error. A forced world activates no fork only when the forced spec is `EQUIVALENCE`,
    /// and it still executes under that spec's limits.
    pub fn block_limits(&self, timestamp: u64, gas_limit: u64) -> Result<BlockLimits, String> {
        if matches!(self, Self::Chain(_)) && self.hardfork(timestamp).is_none() {
            return Err(format!("No `MegaHardfork` active at block timestamp: {timestamp}"));
        }
        Ok(BlockLimits::from_spec(spec_id_at(self, timestamp), gas_limit))
    }
}

impl EthereumHardforks for ReplayHardforks<'_> {
    fn ethereum_fork_activation(&self, fork: EthereumHardfork) -> ForkCondition {
        match self {
            Self::Chain(chain) => chain.ethereum_fork_activation(fork),
            Self::Forced(forced) => forced.ethereum_fork_activation(fork),
        }
    }
}

impl OpHardforks for ReplayHardforks<'_> {
    fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
        match self {
            Self::Chain(chain) => chain.op_fork_activation(fork),
            Self::Forced(forced) => forced.op_fork_activation(fork),
        }
    }
}

impl MegaHardforks for ReplayHardforks<'_> {
    fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition {
        match self {
            Self::Chain(chain) => chain.mega_fork_activation(fork),
            Self::Forced(forced) => forced.mega_fork_activation(fork),
        }
    }

    fn sequencer_registry_config(&self) -> Option<&SequencerRegistryConfig> {
        match self {
            Self::Chain(chain) => chain.sequencer_registry_config(),
            Self::Forced(forced) => forced.sequencer_registry_config(),
        }
    }

    fn sequencer_registry_rex6_config(&self) -> Option<&SequencerRegistryRex6Config> {
        match self {
            Self::Chain(chain) => chain.sequencer_registry_rex6_config(),
            Self::Forced(forced) => forced.sequencer_registry_rex6_config(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mega_evm::{flat_system_contract_specs, EvmTxRuntimeLimits};
    use mega_hardforks::{MAINNET_CHAIN_ID, TESTNET_CHAIN_ID};

    /// A mainnet timestamp inside the Rex4 window: Rex4 is active, Rex5 is not.
    const REX4_TIMESTAMP: u64 = 1_776_700_000;

    /// A mainnet timestamp inside the `MiniRex` window, before any Rex fork.
    const MINI_REX_TIMESTAMP: u64 = 1_764_000_000;

    /// Without an override the replay world is the chain's schedule, unchanged.
    #[test]
    fn test_without_override_the_chain_schedule_is_used() {
        let chain = ChainConfig::from_chain_id(MAINNET_CHAIN_ID);
        let world = ReplayHardforks::resolve(&chain, None);

        for timestamp in [0, MINI_REX_TIMESTAMP, REX4_TIMESTAMP, u64::MAX] {
            assert_eq!(
                spec_id_at(&world, timestamp),
                spec_id_at(&chain, timestamp),
                "at {timestamp}"
            );
            assert_eq!(world.hardfork(timestamp), chain.hardfork(timestamp), "at {timestamp}");
        }
        for fork in MegaHardfork::VARIANTS {
            assert_eq!(
                world.mega_fork_activation(*fork),
                chain.mega_fork_activation(*fork),
                "{fork:?}",
            );
        }
        assert_eq!(world.sequencer_registry_config(), chain.sequencer_registry_config(),);
    }

    /// A forced world answers every query the block executor reads at a timestamp from the forced
    /// spec alone, whatever the chain: each `MegaHardfork` is active from timestamp 0 exactly when
    /// its spec is at or below the forced one, the timestamp-scheduled Ethereum forks (Shanghai
    /// through Prague) and OP forks (Regolith through Isthmus) are active from timestamp 0, every
    /// later upstream fork never activates, and the chain's per-fork parameters are kept.
    #[test]
    fn test_forced_world_answers_follow_the_forced_spec() {
        use mega_executor::{hardfork_to_spec_id, spec_id_to_hardfork};

        let params = |world: &ReplayHardforks<'_>| {
            (
                world.sequencer_registry_config().copied(),
                world.sequencer_registry_rex6_config().copied(),
            )
        };
        let mut stamps = vec![0, u64::MAX];
        for fork in MegaHardfork::VARIANTS {
            if let ForkCondition::Timestamp(t) =
                get_hardfork_config(MAINNET_CHAIN_ID).mega_fork_activation(*fork)
            {
                stamps.extend([t.saturating_sub(1), t, t + 1]);
            }
        }

        for chain_id in [MAINNET_CHAIN_ID, TESTNET_CHAIN_ID, 0xdead_beef] {
            let chain = ChainConfig::from_chain_id(chain_id);
            let chain_params = params(&ReplayHardforks::resolve(&chain, None));
            for spec in MegaSpecId::ALL.iter().copied() {
                let world = ReplayHardforks::resolve(&chain, Some(spec));
                let at = |active: bool| {
                    if active {
                        ForkCondition::Timestamp(0)
                    } else {
                        ForkCondition::Never
                    }
                };
                let case = format!("chain {chain_id}, {spec}");

                for fork in MegaHardfork::VARIANTS {
                    assert_eq!(
                        world.mega_fork_activation(*fork),
                        at(hardfork_to_spec_id(*fork) <= spec),
                        "{case}: {fork:?}"
                    );
                }
                for fork in
                    EthereumHardfork::VARIANTS.iter().filter(|f| **f >= EthereumHardfork::Shanghai)
                {
                    assert_eq!(
                        world.ethereum_fork_activation(*fork),
                        at(*fork <= EthereumHardfork::Prague),
                        "{case}: {fork:?}"
                    );
                }
                for fork in OpHardfork::VARIANTS.iter().filter(|f| **f >= OpHardfork::Regolith) {
                    assert_eq!(
                        world.op_fork_activation(*fork),
                        at(*fork <= OpHardfork::Isthmus),
                        "{case}: {fork:?}"
                    );
                }
                for timestamp in &stamps {
                    assert_eq!(world.hardfork(*timestamp), spec_id_to_hardfork(spec), "{case}");
                    assert_eq!(spec_id_at(&world, *timestamp), spec, "{case}");
                }
                assert_eq!(params(&world), chain_params, "{case}");
            }
        }
    }

    /// A block before the first `MegaHardfork` has no active fork, and the replay must report that
    /// rather than silently pick one. Testnet's `MiniRex` activates at timestamp 0, so this is
    /// checked on a config whose first fork activates later.
    #[test]
    fn test_without_override_a_block_before_any_fork_has_no_hardfork() {
        let chain = ChainConfig {
            hardforks: MegaHardforkConfig::new()
                .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(100)),
            ..ChainConfig::from_chain_id(1)
        };
        let world = ReplayHardforks::resolve(&chain, None);

        assert_eq!(world.hardfork(99), None);
        assert_eq!(world.hardfork(100), Some(MegaHardfork::Rex));
    }

    /// With an override, the whole schedule follows the forced spec: it resolves to that spec at
    /// the block's timestamp (and at any other), so every consumer that reads the schedule —
    /// predeploys, block limits, EVM semantics — sees the same world.
    #[test]
    fn test_override_makes_the_schedule_follow_the_forced_spec() {
        let chain = ChainConfig::from_chain_id(MAINNET_CHAIN_ID);
        let world = ReplayHardforks::resolve(&chain, Some(MegaSpecId::REX5));

        assert_eq!(spec_id_at(&world, MINI_REX_TIMESTAMP), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&world, REX4_TIMESTAMP), MegaSpecId::REX5);
        assert_eq!(world.hardfork(MINI_REX_TIMESTAMP), Some(MegaHardfork::Rex5));
        assert!(world.is_rex_5_active_at_timestamp(MINI_REX_TIMESTAMP));
        assert!(!world.is_rex_6_active_at_timestamp(MINI_REX_TIMESTAMP));
    }

    /// The forced schedule keeps the chain's per-fork parameters. Without this the pre-block
    /// `SequencerRegistry` deploy fails closed on every Rex5+ override.
    #[test]
    fn test_override_keeps_the_chain_fork_params() {
        for chain_id in [MAINNET_CHAIN_ID, TESTNET_CHAIN_ID] {
            let chain = ChainConfig::from_chain_id(chain_id);
            let world = ReplayHardforks::resolve(&chain, Some(MegaSpecId::REX5));

            assert_eq!(
                world.sequencer_registry_config(),
                chain.sequencer_registry_config(),
                "chain {chain_id}",
            );
            assert!(
                world.sequencer_registry_config().is_some(),
                "chain {chain_id} must carry the Rex5 registry parameters",
            );
        }
    }

    /// Every parameter type the chain carries is delegated, not just the one the Rex5 deploy path
    /// needs today.
    #[test]
    fn test_override_delegates_every_params_type() {
        // The unknown-chain fallback carries both registry parameter types.
        let chain = ChainConfig::from_chain_id(0xdead_beef);
        let world = ReplayHardforks::resolve(&chain, Some(MegaSpecId::REX6));

        assert_eq!(world.sequencer_registry_rex6_config(), chain.sequencer_registry_rex6_config(),);
        assert!(world.sequencer_registry_rex6_config().is_some());
    }

    /// The predeploy set follows the override, in both directions: forcing a newer spec on an old
    /// block installs contracts that did not exist at that block, and forcing an older spec on a
    /// recent block withholds contracts that did.
    #[test]
    fn test_override_switches_the_predeploy_set() {
        let chain = ChainConfig::from_chain_id(MAINNET_CHAIN_ID);

        let historical = ReplayHardforks::resolve(&chain, None);
        let upgraded = ReplayHardforks::resolve(&chain, Some(MegaSpecId::REX5));
        let downgraded = ReplayHardforks::resolve(&chain, Some(MegaSpecId::MINI_REX));

        let at = |world: &ReplayHardforks<'_>, timestamp| {
            flat_system_contract_specs(spec_id_at(&world, timestamp))
                .into_iter()
                .map(|spec| spec.address)
                .collect::<Vec<_>>()
        };

        // MegaLimitControl arrives with Rex4, so a MiniRex-era block gains it under a Rex5
        // override and a Rex4-era block loses it under a MiniRex override.
        let historical_mini_rex = at(&historical, MINI_REX_TIMESTAMP);
        let forced_rex5 = at(&upgraded, MINI_REX_TIMESTAMP);
        assert!(forced_rex5.len() > historical_mini_rex.len());
        assert!(forced_rex5.contains(&mega_evm::LIMIT_CONTROL_ADDRESS));
        assert!(!historical_mini_rex.contains(&mega_evm::LIMIT_CONTROL_ADDRESS));

        let historical_rex4 = at(&historical, REX4_TIMESTAMP);
        let forced_mini_rex = at(&downgraded, REX4_TIMESTAMP);
        assert!(historical_rex4.contains(&mega_evm::LIMIT_CONTROL_ADDRESS));
        assert!(!forced_mini_rex.contains(&mega_evm::LIMIT_CONTROL_ADDRESS));

        // The registry is deployed separately from the flat predeploys; its gate reads the same
        // schedule, so a Rex5 override activates it on a MiniRex-era block.
        assert!(upgraded.is_rex_5_active_at_timestamp(MINI_REX_TIMESTAMP));
        assert!(!historical.is_rex_5_active_at_timestamp(MINI_REX_TIMESTAMP));
    }

    /// Block-level limits follow the override too, not only the per-transaction ones. The
    /// block-level dimensions are the ones a per-transaction patch cannot reach: they come from
    /// the hardfork resolved out of the schedule.
    #[test]
    fn test_override_switches_block_level_limits() {
        let chain = ChainConfig::from_chain_id(MAINNET_CHAIN_ID);
        let gas_limit = 10_000_000_000;

        let historical = ReplayHardforks::resolve(&chain, None);
        let forced = ReplayHardforks::resolve(&chain, Some(MegaSpecId::REX5));

        let historical_limits =
            BlockLimits::from_spec(spec_id_at(&historical, MINI_REX_TIMESTAMP), gas_limit);
        let forced_limits =
            BlockLimits::from_spec(spec_id_at(&forced, MINI_REX_TIMESTAMP), gas_limit);

        // State growth metering arrives with Rex: the block-level budget is unlimited under
        // MiniRex and bounded under the forced Rex5 world.
        assert_eq!(historical_limits.block_state_growth_limit, u64::MAX);
        assert_ne!(forced_limits.block_state_growth_limit, u64::MAX);
        assert_eq!(forced_limits, BlockLimits::from_spec(MegaSpecId::REX5, gas_limit),);

        // The per-transaction dimensions follow as well, which is what makes the previous
        // per-transaction patch redundant rather than merely subsumed.
        assert_eq!(
            forced_limits.to_evm_tx_runtime_limits(),
            EvmTxRuntimeLimits::from_spec(MegaSpecId::REX5),
        );

        // The helper both replay drivers build their limits through agrees with both.
        assert_eq!(historical.block_limits(MINI_REX_TIMESTAMP, gas_limit), Ok(historical_limits));
        assert_eq!(forced.block_limits(MINI_REX_TIMESTAMP, gas_limit), Ok(forced_limits));
    }

    /// Forcing `EQUIVALENCE` activates no hardfork at all: `MiniRex1` schedules its own alias
    /// rung, which sits above `EQUIVALENCE` on the ladder. The forced world still executes, under
    /// the `EQUIVALENCE` limits, and not under whatever fork the chain had active at the block.
    #[test]
    fn test_forced_world_without_an_active_fork_gets_equivalence_limits() {
        let chain = ChainConfig::from_chain_id(MAINNET_CHAIN_ID);
        let gas_limit = 10_000_000_000;
        let forced = ReplayHardforks::resolve(&chain, Some(MegaSpecId::EQUIVALENCE));

        for timestamp in [0, MINI_REX_TIMESTAMP, REX4_TIMESTAMP, u64::MAX] {
            assert_eq!(forced.hardfork(timestamp), None, "at {timestamp}");
            let limits = forced
                .block_limits(timestamp, gas_limit)
                .unwrap_or_else(|e| panic!("a forced world always has limits: {e}"));
            assert_eq!(
                limits,
                BlockLimits::from_spec(MegaSpecId::EQUIVALENCE, gas_limit),
                "at {timestamp}",
            );
            assert_eq!(limits.block_gas_limit, gas_limit);
            assert_eq!(limits.block_txs_data_limit, u64::MAX);
            assert_eq!(limits.block_kv_update_limit, u64::MAX);
            assert_eq!(limits.block_state_growth_limit, u64::MAX);
            assert_eq!(
                limits.to_evm_tx_runtime_limits(),
                EvmTxRuntimeLimits::from_spec(MegaSpecId::EQUIVALENCE),
            );
        }
    }

    /// On the chain's own schedule a block older than the first hardfork has no limits to execute
    /// under, and the replay reports that rather than inventing a world.
    #[test]
    fn test_chain_world_without_an_active_fork_has_no_limits() {
        let chain = ChainConfig {
            hardforks: MegaHardforkConfig::new()
                .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(100)),
            ..ChainConfig::from_chain_id(1)
        };
        let world = ReplayHardforks::resolve(&chain, None);

        assert_eq!(
            world.block_limits(99, 30_000_000),
            Err("No `MegaHardfork` active at block timestamp: 99".to_string()),
        );
        assert_eq!(
            world.block_limits(100, 30_000_000),
            Ok(BlockLimits::from_spec(MegaSpecId::REX, 30_000_000)),
        );
    }

    /// `--override.spec` replaces the schedule that gates execution. The replay environment comes
    /// from the block header and reads none of the upstream answers that schedule replaces, so a
    /// forced replay derives the historical environment apart from the spec, from either chain.
    /// If environment derivation starts reading one of them, this fails, and the driver must keep
    /// deriving it from the unforced chain.
    #[test]
    fn test_forced_replay_env_reads_nothing_the_override_replaces() {
        use alloy_consensus::Header as ConsensusHeader;
        use alloy_eips::eip1559::BaseFeeParams;
        use alloy_rpc_types_eth::{Block, Header as RpcHeader};
        use mega_executor::BaseFeeParamsKind;

        let late = ForkCondition::Timestamp(100);
        let mainnet = ChainConfig::from_chain_id(MAINNET_CHAIN_ID);
        let chain = ChainConfig {
            hardforks: mainnet
                .hardforks
                .clone()
                .with_op(OpHardfork::Canyon, late)
                .with_op(OpHardfork::Ecotone, late)
                .with_op(OpHardfork::Holocene, late),
            base_fee_params: BaseFeeParamsKind::Canyon {
                before: BaseFeeParams::new(50, 6),
                after: BaseFeeParams::new(250, 6),
            },
            ..mainnet
        };
        let timestamp = 50;
        let forced_chain = chain.clone().with_fixed_spec(MegaSpecId::REX6);
        assert_ne!(
            chain.base_fee_params_at_timestamp(timestamp),
            forced_chain.base_fee_params_at_timestamp(timestamp),
        );
        assert_ne!(
            chain.is_ecotone_active_at_timestamp(timestamp),
            forced_chain.is_ecotone_active_at_timestamp(timestamp),
        );
        assert_ne!(
            chain.is_holocene_active_at_timestamp(timestamp),
            forced_chain.is_holocene_active_at_timestamp(timestamp),
        );

        let block = Block::empty(RpcHeader::new(ConsensusHeader {
            number: 7,
            timestamp,
            base_fee_per_gas: Some(1_000_000),
            excess_blob_gas: Some(0),
            ..Default::default()
        }));
        // The steps of the single-transaction driver.
        let env_of = |spec_override| {
            let hardforks = ReplayHardforks::resolve(&chain, spec_override);
            let spec = spec_id_at(&hardforks, timestamp);
            super::super::world::retrieve_block_env(&block, &chain, spec).unwrap()
        };
        let historical = env_of(None);
        let forced = env_of(Some(MegaSpecId::REX6));

        assert_eq!(historical.cfg_env.spec, MegaSpecId::MINI_REX);
        assert_eq!(forced.cfg_env.spec, MegaSpecId::REX6);
        assert_eq!(forced.cfg_env.chain_id, historical.cfg_env.chain_id);
        assert_eq!(forced.block_env, historical.block_env);
        let from_forced_chain =
            super::super::world::retrieve_block_env(&block, &forced_chain, MegaSpecId::REX6)
                .unwrap();
        assert_eq!(from_forced_chain, forced);
    }
}
