#[cfg(feature = "genesis")]
mod genesis;
mod golden;
mod inputs;
mod mainnet;
#[cfg(feature = "genesis")]
mod schedule;

use alloy_primitives::B256;
use mega_hardforks::alloy_op_hardforks::OpHardforks;

use crate::ChainConfig;

/// The message passer root a commitment engine reports: from Isthmus on, the recomputed root
/// when the passer's storage changed and the parent's otherwise; nothing before Isthmus.
fn message_passer_root(
    chain: &ChainConfig,
    timestamp: u64,
    parent_root: Option<B256>,
    computed_root: Option<B256>,
) -> Option<B256> {
    chain.is_isthmus_active_at_timestamp(timestamp).then(|| computed_root.or(parent_root)).flatten()
}

#[test]
fn test_unknown_chains_use_ethereum_fees() {
    use alloy_eips::eip1559::BaseFeeParams;

    use crate::{BaseFeeParamsKind, ChainConfig};

    let chain = ChainConfig::from_chain_id(1337);

    assert_eq!(chain.base_fee_params, BaseFeeParamsKind::Constant(BaseFeeParams::ethereum()));
}

#[test]
fn test_chain_config_new_and_with_min_base_fee() {
    use alloy_eips::eip1559::BaseFeeParams;
    use mega_hardforks::{mainnet_hardforks, testnet_hardforks, MegaHardforkConfig};

    use crate::{BaseFeeParamsKind, ChainConfig};

    const CUSTOM: ChainConfig = ChainConfig::new(
        42,
        MegaHardforkConfig::empty(),
        BaseFeeParamsKind::Constant(BaseFeeParams::new(50, 6)),
    )
    .with_min_base_fee(2_500_000);
    assert_eq!(
        (ChainConfig::DEFAULT_MIN_BASE_FEE, CUSTOM.chain_id, CUSTOM.min_base_fee),
        (1_000_000, 42, 2_500_000)
    );

    for (cfg, hf) in [
        (ChainConfig::mainnet(), mainnet_hardforks()),
        (ChainConfig::testnet(), testnet_hardforks()),
    ] {
        assert_eq!(ChainConfig::new(cfg.chain_id, hf, cfg.base_fee_params), cfg);
        assert_eq!(cfg.min_base_fee, ChainConfig::DEFAULT_MIN_BASE_FEE);
    }
    let mainnet = ChainConfig::mainnet();
    let overridden = mainnet.clone().with_min_base_fee(500_000);
    assert_eq!(overridden.min_base_fee, 500_000);
    assert_eq!(
        (overridden.chain_id, overridden.hardforks, overridden.base_fee_params),
        (mainnet.chain_id, mainnet.hardforks, mainnet.base_fee_params)
    );
}

#[test]
fn test_roots_accept_chain_config_and_custom_op_hardforks() {
    use alloc::vec::Vec;
    use alloy_consensus::{Eip658Value, Receipt};
    use mega_hardforks::{
        alloy_hardforks::{EthereumHardfork, EthereumHardforks, ForkCondition},
        alloy_op_hardforks::{OpHardfork, OpHardforks},
        MegaHardforkConfig,
    };
    use op_alloy_consensus::{OpDepositReceipt, OpReceipt};

    use crate::{roots, BaseFeeParamsKind, ChainConfig};

    struct CustomOp {
        regolith: u64,
        canyon: u64,
    }
    impl EthereumHardforks for CustomOp {
        fn ethereum_fork_activation(&self, _: EthereumHardfork) -> ForkCondition {
            ForkCondition::Never
        }
    }
    impl OpHardforks for CustomOp {
        fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
            match fork {
                OpHardfork::Regolith => ForkCondition::Timestamp(self.regolith),
                OpHardfork::Canyon => ForkCondition::Timestamp(self.canyon),
                _ => ForkCondition::Never,
            }
        }
    }

    let (regolith, canyon) = (10, 20);
    let chain = ChainConfig::new(
        99,
        MegaHardforkConfig::empty()
            .with_op(OpHardfork::Regolith, ForkCondition::Timestamp(regolith))
            .with_op(OpHardfork::Canyon, ForkCondition::Timestamp(canyon)),
        BaseFeeParamsKind::Constant(alloy_eips::eip1559::BaseFeeParams::ethereum()),
    );
    let custom = CustomOp { regolith, canyon };
    let receipts = [OpReceipt::Deposit(OpDepositReceipt {
        inner: Receipt {
            status: Eip658Value::Eip658(true),
            cumulative_gas_used: 21_000,
            logs: Vec::<alloy_primitives::Log>::new(),
        },
        deposit_nonce: Some(7),
        deposit_receipt_version: Some(1),
    })];

    let roots_by_ts: Vec<_> = [regolith - 1, regolith, canyon]
        .into_iter()
        .map(|ts| {
            let from_chain = roots::calculate_receipt_root(&receipts, &chain, ts);
            assert_eq!(from_chain, roots::calculate_receipt_root(&receipts, &custom, ts));
            assert_eq!(
                from_chain,
                roots::calculate_receipt_root(&receipts, &custom as &dyn OpHardforks, ts)
            );
            let (mut a, mut b, mut c) = (Vec::new(), Vec::new(), Vec::new());
            roots::encode_receipt_for_trie(&receipts[0], &chain, ts, &mut a);
            roots::encode_receipt_for_trie(&receipts[0], &custom, ts, &mut b);
            roots::encode_receipt_for_trie(&receipts[0], &custom as &dyn OpHardforks, ts, &mut c);
            assert_eq!((&a, &a), (&b, &c));
            from_chain
        })
        .collect();
    // Regolith-before-Canyon strips deposit_nonce, so its root differs from pre-Regolith and
    // Canyon+.
    assert_ne!(roots_by_ts[0], roots_by_ts[1]);
    assert_eq!(roots_by_ts[0], roots_by_ts[2]);
}

/// A fixed-spec chain executes the forced spec at every timestamp, keeps the chain's identity,
/// fee policy and per-fork parameters, and is a valid schedule.
#[cfg(feature = "evm")]
#[test]
fn test_with_fixed_spec_executes_the_spec_everywhere() {
    use mega_evm::MegaSpecId;
    use mega_hardforks::{MegaHardforks, MAINNET_CHAIN_ID, TESTNET_CHAIN_ID};

    use crate::{hardfork_to_spec_id, spec_id_at, spec_id_to_hardfork, ChainConfig};

    for chain in [MAINNET_CHAIN_ID, TESTNET_CHAIN_ID, 1337].map(ChainConfig::from_chain_id) {
        for spec in MegaSpecId::ALL {
            let fixed = chain.clone().with_fixed_spec(*spec);

            assert_eq!(fixed.chain_id, chain.chain_id);
            assert_eq!(fixed.base_fee_params, chain.base_fee_params);
            assert_eq!(fixed.min_base_fee, chain.min_base_fee);
            assert_eq!(
                fixed.hardforks.sequencer_registry_config(),
                chain.hardforks.sequencer_registry_config()
            );
            assert_eq!(
                fixed.hardforks.sequencer_registry_rex6_config(),
                chain.hardforks.sequencer_registry_rex6_config()
            );
            for timestamp in [0, 1_764_000_000, u64::MAX] {
                assert_eq!(spec_id_at(&fixed, timestamp), *spec, "{spec:?} at {timestamp}");
                assert_eq!(fixed.hardfork(timestamp), spec_id_to_hardfork(*spec));
            }
            for fork in mega_hardforks::MegaHardfork::VARIANTS {
                assert_eq!(
                    fixed.has_reached(*fork, 0),
                    hardfork_to_spec_id(*fork) <= *spec,
                    "{spec:?}: {fork:?}"
                );
            }
            assert_eq!(fixed.validate_schedule(), Ok(()), "{spec:?}");
        }
    }
}

/// A fixed-spec chain is post-merge from block zero: no pre-merge block reward is credited at the
/// end of a block, whatever the block number.
#[cfg(feature = "evm")]
#[test]
fn test_with_fixed_spec_credits_no_block_reward() {
    use alloy_evm::block::state_changes::post_block_balance_increments;
    use alloy_primitives::{Address, U256};
    use mega_evm::{revm::context::BlockEnv, MegaSpecId};

    use crate::ChainConfig;

    for spec in MegaSpecId::ALL {
        let fixed = ChainConfig::mainnet().with_fixed_spec(*spec);
        for number in [0u64, 1, 18_000_000] {
            let block = BlockEnv {
                number: U256::from(number),
                beneficiary: Address::repeat_byte(0x11),
                ..Default::default()
            };
            let increments =
                post_block_balance_increments::<alloy_consensus::Header>(&fixed, &block, &[], None);
            assert!(increments.is_empty(), "{spec:?} at block {number}: {increments:?}");
        }
    }
}
