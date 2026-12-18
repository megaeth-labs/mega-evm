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

    assert_eq!(ChainConfig::DEFAULT_MIN_BASE_FEE, 1_000_000);

    // Pin `const fn` evaluability of `ChainConfig::new` and `ChainConfig::with_min_base_fee`.
    const CUSTOM_CONST: ChainConfig = ChainConfig::new(
        42,
        MegaHardforkConfig::empty(),
        BaseFeeParamsKind::Constant(BaseFeeParams::new(50, 6)),
    )
    .with_min_base_fee(2_500_000);
    assert_eq!(CUSTOM_CONST.chain_id, 42);
    assert_eq!(CUSTOM_CONST.min_base_fee, 2_500_000);

    let mainnet = ChainConfig::mainnet();
    assert_eq!(
        ChainConfig::new(mainnet.chain_id, mainnet_hardforks(), mainnet.base_fee_params),
        mainnet
    );
    assert_eq!(mainnet.min_base_fee, ChainConfig::DEFAULT_MIN_BASE_FEE);

    let testnet = ChainConfig::testnet();
    assert_eq!(
        ChainConfig::new(testnet.chain_id, testnet_hardforks(), testnet.base_fee_params),
        testnet
    );
    assert_eq!(testnet.min_base_fee, ChainConfig::DEFAULT_MIN_BASE_FEE);

    let overridden = mainnet.clone().with_min_base_fee(500_000);
    assert_eq!(overridden.min_base_fee, 500_000);
    assert_eq!(overridden.chain_id, mainnet.chain_id);
    assert_eq!(overridden.hardforks, mainnet.hardforks);
    assert_eq!(overridden.base_fee_params, mainnet.base_fee_params);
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

    struct CustomOpHardforks {
        regolith: u64,
        canyon: u64,
    }

    impl EthereumHardforks for CustomOpHardforks {
        fn ethereum_fork_activation(&self, _fork: EthereumHardfork) -> ForkCondition {
            ForkCondition::Never
        }
    }

    impl OpHardforks for CustomOpHardforks {
        fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
            match fork {
                OpHardfork::Regolith => ForkCondition::Timestamp(self.regolith),
                OpHardfork::Canyon => ForkCondition::Timestamp(self.canyon),
                _ => ForkCondition::Never,
            }
        }
    }

    let regolith = 10;
    let canyon = 20;
    let hardforks = MegaHardforkConfig::empty()
        .with_op(OpHardfork::Regolith, ForkCondition::Timestamp(regolith))
        .with_op(OpHardfork::Canyon, ForkCondition::Timestamp(canyon));
    let chain = ChainConfig::new(
        99,
        hardforks,
        BaseFeeParamsKind::Constant(alloy_eips::eip1559::BaseFeeParams::ethereum()),
    );
    let custom = CustomOpHardforks { regolith, canyon };
    let dyn_custom: &dyn OpHardforks = &custom;

    let receipts = [OpReceipt::Deposit(OpDepositReceipt {
        inner: Receipt {
            status: Eip658Value::Eip658(true),
            cumulative_gas_used: 21_000,
            logs: Vec::<alloy_primitives::Log>::new(),
        },
        deposit_nonce: Some(7),
        deposit_receipt_version: Some(1),
    })];

    let mut roots_by_ts = Vec::new();
    for ts in [regolith - 1, regolith, canyon] {
        let from_chain = roots::calculate_receipt_root(&receipts, &chain, ts);
        let from_custom = roots::calculate_receipt_root(&receipts, &custom, ts);
        let from_dyn = roots::calculate_receipt_root(&receipts, dyn_custom, ts);
        assert_eq!(from_chain, from_custom, "timestamp={ts}");
        assert_eq!(from_chain, from_dyn, "timestamp={ts}");

        let mut enc_chain = Vec::new();
        let mut enc_custom = Vec::new();
        let mut enc_dyn = Vec::new();
        roots::encode_receipt_for_trie(&receipts[0], &chain, ts, &mut enc_chain);
        roots::encode_receipt_for_trie(&receipts[0], &custom, ts, &mut enc_custom);
        roots::encode_receipt_for_trie(&receipts[0], dyn_custom, ts, &mut enc_dyn);
        assert_eq!(enc_chain, enc_custom, "timestamp={ts}");
        assert_eq!(enc_chain, enc_dyn, "timestamp={ts}");

        roots_by_ts.push(from_chain);
    }

    // Regolith-before-Canyon strips deposit_nonce, so its root differs from pre-Regolith and
    // Canyon+.
    assert_ne!(roots_by_ts[0], roots_by_ts[1]);
    assert_ne!(roots_by_ts[1], roots_by_ts[2]);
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
