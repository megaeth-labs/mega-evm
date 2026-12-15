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
