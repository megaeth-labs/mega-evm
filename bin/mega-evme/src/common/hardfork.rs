use mega_evm::MegaSpecId;
use mega_executor::hardfork_to_spec_id;
use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, ForkCondition},
    alloy_op_hardforks::{EthereumHardforks, OpHardfork, OpHardforks},
    MegaHardfork, MegaHardforkConfig, MegaHardforks, SequencerRegistryConfig,
    SequencerRegistryRex6Config,
};

/// Fixed hardfork configuration for replay
///
/// Activation follows the fixed spec alone: every hardfork whose spec is included in `spec` is
/// active at timestamp 0, and every later hardfork never activates. This is how mega-evme
/// expresses "a chain running spec N" without a real activation schedule.
///
/// Per-fork parameters are *not* synthesized. A fixed-spec world still needs the chain's
/// parameters (the Rex5+ `SequencerRegistry` seeds are chain-specific data, not spec data), so an
/// optional parameter source can be attached with [`with_params_from`](Self::with_params_from).
/// Without one, parameter lookups return `None` as before.
#[derive(Debug, Clone, Copy)]
pub struct FixedHardfork<'a> {
    spec: MegaSpecId,
    params: Option<&'a MegaHardforkConfig>,
}

impl<'a> FixedHardfork<'a> {
    /// Create a new [`FixedHardfork`] with the given `spec`
    pub fn new(spec: MegaSpecId) -> Self {
        Self { spec, params: None }
    }

    /// Delegates per-fork parameter lookups to `config` while activation stays fixed.
    pub fn with_params_from(self, config: &'a MegaHardforkConfig) -> Self {
        Self { params: Some(config), ..self }
    }
}

impl EthereumHardforks for FixedHardfork<'_> {
    fn ethereum_fork_activation(&self, fork: EthereumHardfork) -> ForkCondition {
        if fork <= EthereumHardfork::Prague {
            ForkCondition::Timestamp(0)
        } else {
            ForkCondition::Never
        }
    }
}

impl OpHardforks for FixedHardfork<'_> {
    fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
        if fork <= OpHardfork::Isthmus {
            ForkCondition::Timestamp(0)
        } else {
            ForkCondition::Never
        }
    }
}

impl MegaHardforks for FixedHardfork<'_> {
    fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition {
        let mapped_spec = hardfork_to_spec_id(fork);
        if mapped_spec <= self.spec {
            ForkCondition::Timestamp(0)
        } else {
            ForkCondition::Never
        }
    }

    fn sequencer_registry_config(&self) -> Option<&SequencerRegistryConfig> {
        self.params?.sequencer_registry_config()
    }

    fn sequencer_registry_rex6_config(&self) -> Option<&SequencerRegistryRex6Config> {
        self.params?.sequencer_registry_rex6_config()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mega_executor::spec_id_at;
    use mega_hardforks::{hardfork_schedule, MAINNET_CHAIN_ID};

    /// A chain configuration carrying both parameter types, so the delegation can be checked for a
    /// type the published schedules do not (yet) attach.
    fn config_with_all_params() -> MegaHardforkConfig {
        // The unknown-chain fallback attaches both the Rex5 and the Rex6 registry parameters.
        hardfork_schedule(0xdead_beef)
    }

    /// Activation is a function of the fixed spec alone, in both directions: everything up to the
    /// spec is active at timestamp 0, everything above it never activates — no matter which
    /// timestamp is asked about, and no matter what the attached parameter source schedules.
    #[test]
    fn test_activation_follows_the_fixed_spec_only() {
        let chain = hardfork_schedule(MAINNET_CHAIN_ID);
        let fixed = FixedHardfork::new(MegaSpecId::REX5).with_params_from(&chain);

        for fork in MegaHardfork::VARIANTS {
            let expected = if hardfork_to_spec_id(*fork) <= MegaSpecId::REX5 {
                ForkCondition::Timestamp(0)
            } else {
                ForkCondition::Never
            };
            assert_eq!(fixed.mega_fork_activation(*fork), expected, "{fork:?}");
        }

        // The chain's own schedule puts Rex5 far in the future; the fixed world ignores it.
        assert_eq!(spec_id_at(&fixed, 0), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&fixed, u64::MAX), MegaSpecId::REX5);
    }

    /// Every spec on the ladder resolves to itself, including the patch hardforks that map back to
    /// an earlier spec.
    #[test]
    fn test_every_spec_resolves_to_itself() {
        for spec in [
            MegaSpecId::EQUIVALENCE,
            MegaSpecId::MINI_REX,
            MegaSpecId::REX,
            MegaSpecId::REX1,
            MegaSpecId::REX2,
            MegaSpecId::REX3,
            MegaSpecId::REX4,
            MegaSpecId::REX5,
            MegaSpecId::REX6,
        ] {
            assert_eq!(spec_id_at(&FixedHardfork::new(spec), 0), spec, "{spec:?}");
        }
    }

    /// Without a parameter source, parameter lookups stay empty — the behavior the `run` / `tx`
    /// commands rely on.
    #[test]
    fn test_bare_fixed_hardfork_has_no_params() {
        let fixed = FixedHardfork::new(MegaSpecId::REX6);
        assert!(fixed.sequencer_registry_config().is_none());
        assert!(fixed.sequencer_registry_rex6_config().is_none());
    }

    /// With a parameter source, lookups return the source's values verbatim — for every parameter
    /// type it carries, not just the one the current deploy path happens to need.
    #[test]
    fn test_params_are_delegated_to_the_chain_config() {
        let chain = config_with_all_params();
        let fixed = FixedHardfork::new(MegaSpecId::REX6).with_params_from(&chain);

        assert_eq!(fixed.sequencer_registry_config(), chain.sequencer_registry_config(),);
        assert_eq!(fixed.sequencer_registry_rex6_config(), chain.sequencer_registry_rex6_config(),);
        assert!(fixed.sequencer_registry_config().is_some());
        assert!(fixed.sequencer_registry_rex6_config().is_some());
    }

    /// The mainnet schedule's Rex5 parameters survive the swap: this is what keeps a Rex5+
    /// override from failing closed in the pre-block `SequencerRegistry` deploy.
    #[test]
    fn test_mainnet_rex5_params_survive_the_swap() {
        let chain = hardfork_schedule(MAINNET_CHAIN_ID);
        let fixed = FixedHardfork::new(MegaSpecId::REX5).with_params_from(&chain);

        assert_eq!(fixed.sequencer_registry_config(), chain.sequencer_registry_config(),);
        assert!(fixed.sequencer_registry_config().is_some());
    }

    /// Parameter lookups do not consult activation: a parameter attached to a fork the fixed spec
    /// never activates is still returned. Delegating wholesale therefore cannot depend on the
    /// order in which parameters and specs were chosen.
    #[test]
    fn test_params_lookup_is_independent_of_activation() {
        let chain = config_with_all_params();
        let fixed = FixedHardfork::new(MegaSpecId::EQUIVALENCE).with_params_from(&chain);

        assert_eq!(fixed.mega_fork_activation(MegaHardfork::Rex5), ForkCondition::Never);
        assert!(fixed.sequencer_registry_config().is_some());
    }
}

/// Differential between [`FixedHardfork`] and the forced world
/// [`ChainConfig::with_fixed_spec`](mega_executor::ChainConfig::with_fixed_spec) builds, kept
/// until `FixedHardfork` is removed.
#[cfg(test)]
mod fixed_spec_differential {
    use std::collections::BTreeSet;

    use alloy_primitives::{Address, U256};
    use mega_evm::{alloy_evm::block::state_changes::post_block_balance_increments, revm};
    use mega_executor::{spec_id_at, ChainConfig};
    use mega_hardforks::{MAINNET_CHAIN_ID, TESTNET_CHAIN_ID};

    use super::*;

    /// The predicates the block executor reads on the replay schedule: the OP and Ethereum gates
    /// of the pre-block system calls and of the EVM configuration, and the three block-numbered
    /// forks behind the pre-merge block reward (`post_block_balance_increments` with no
    /// withdrawals reads nothing else).
    const READ: [&str; 8] = [
        "Regolith at_timestamp",
        "Canyon at_timestamp",
        "Isthmus at_timestamp",
        "Cancun at_timestamp",
        "Prague at_timestamp",
        "Paris at_block",
        "Constantinople at_block",
        "Byzantium at_block",
    ];

    /// Every `MegaHardfork` answer, the resolved fork and spec, and the parameters agree. The
    /// Ethereum and OP answers differ only for the block-numbered forks, which `FixedHardfork`
    /// schedules by timestamp and `MegaHardforkConfig::new` by block; of those, the executor reads
    /// only the three behind the pre-merge block reward, which `FixedHardfork` credited to the
    /// coinbase in the bundle after `finish` and the forced world no longer does.
    #[test]
    fn test_with_fixed_spec_matches_fixed_hardfork() {
        let mut stamps = vec![0, 1, u64::MAX];
        for fork in MegaHardfork::VARIANTS {
            if let ForkCondition::Timestamp(t) =
                mega_hardforks::mainnet_hardforks().mega_fork_activation(*fork)
            {
                stamps.extend([t.saturating_sub(1), t, t + 1]);
            }
        }
        let blocks = [0, 1, 18_000_000, u64::MAX];
        let mut differing = BTreeSet::new();
        let mut compare = |name: String, a: ForkCondition, b: ForkCondition| {
            if stamps.iter().any(|ts| a.active_at_timestamp(*ts) != b.active_at_timestamp(*ts)) {
                differing.insert(format!("{name} at_timestamp"));
            }
            if blocks.iter().any(|n| a.active_at_block(*n) != b.active_at_block(*n)) {
                differing.insert(format!("{name} at_block"));
            }
        };

        for chain in
            [MAINNET_CHAIN_ID, TESTNET_CHAIN_ID, 0xdead_beef].map(ChainConfig::from_chain_id)
        {
            for spec in MegaSpecId::ALL {
                let fixed = FixedHardfork::new(*spec).with_params_from(&chain.hardforks);
                let forced = chain.clone().with_fixed_spec(*spec).hardforks;

                for fork in EthereumHardfork::VARIANTS {
                    compare(
                        format!("{fork:?}"),
                        fixed.ethereum_fork_activation(*fork),
                        forced.ethereum_fork_activation(*fork),
                    );
                }
                for fork in OpHardfork::VARIANTS {
                    compare(
                        format!("{fork:?}"),
                        fixed.op_fork_activation(*fork),
                        forced.op_fork_activation(*fork),
                    );
                }
                for fork in MegaHardfork::VARIANTS {
                    assert_eq!(
                        fixed.mega_fork_activation(*fork),
                        forced.mega_fork_activation(*fork),
                        "{spec:?}: {fork:?}"
                    );
                }
                for ts in &stamps {
                    assert_eq!(fixed.hardfork(*ts), forced.hardfork(*ts), "{spec:?} at {ts}");
                    assert_eq!(spec_id_at(&fixed, *ts), spec_id_at(&forced, *ts));
                }
                assert_eq!(fixed.sequencer_registry_config(), forced.sequencer_registry_config());
                assert_eq!(
                    fixed.sequencer_registry_rex6_config(),
                    forced.sequencer_registry_rex6_config()
                );
            }
        }

        let block_numbered = [
            "Frontier",
            "Homestead",
            "Dao",
            "Tangerine",
            "SpuriousDragon",
            "Byzantium",
            "Constantinople",
            "Petersburg",
            "Istanbul",
            "Berlin",
            "London",
            "Paris",
            "Bedrock",
        ];
        let mut expected: BTreeSet<String> = block_numbered
            .iter()
            .flat_map(|f| [format!("{f} at_timestamp"), format!("{f} at_block")])
            .collect();
        // Never scheduled by `MegaHardforkConfig::new`, so only their timestamp answer differs.
        for glacier in ["MuirGlacier", "ArrowGlacier", "GrayGlacier"] {
            expected.insert(format!("{glacier} at_timestamp"));
        }
        assert_eq!(differing, expected);

        let read: BTreeSet<_> = differing.iter().filter(|p| READ.contains(&p.as_str())).collect();
        assert_eq!(
            read.into_iter().cloned().collect::<Vec<_>>(),
            ["Byzantium at_block", "Constantinople at_block", "Paris at_block"]
        );

        let coinbase = Address::repeat_byte(0x11);
        let block = revm::context::BlockEnv {
            number: U256::from(18_000_000),
            beneficiary: coinbase,
            ..Default::default()
        };
        let chain = ChainConfig::mainnet();
        let fixed = FixedHardfork::new(MegaSpecId::REX6).with_params_from(&chain.hardforks);
        let forced = chain.clone().with_fixed_spec(MegaSpecId::REX6);
        let fixed_reward: Vec<_> =
            post_block_balance_increments::<alloy_consensus::Header>(&fixed, &block, &[], None)
                .into_iter()
                .collect();
        assert_eq!(fixed_reward, [(coinbase, 5_000_000_000_000_000_000)]);
        let forced_reward =
            post_block_balance_increments::<alloy_consensus::Header>(&forced, &block, &[], None);
        assert!(forced_reward.is_empty(), "{forced_reward:?}");
    }
}
