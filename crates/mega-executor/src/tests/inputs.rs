//! Inputs the node's engine API and chain-spec loading reject before a block is derived or
//! assembled.

use std::{string::ToString, vec};

use alloy_consensus::Header;
use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::{b64, bytes, Bloom, Bytes, B256, B64};
use mega_hardforks::{alloy_hardforks::ForkCondition, alloy_op_hardforks::OpHardfork};
use op_alloy_consensus::EIP1559ParamError;

use crate::{
    assemble_header, derive_block_env, derive_block_env_from_header, derive_extra_data,
    BaseFeeParamsKind, BlockAttributes, BlockCommitments, ChainConfig, EnvDerivationError,
    HeaderAssemblyError,
};

const HOLOCENE_EXTRA_DATA: Bytes = bytes!("00000000fa00000006");
const BEACON_ROOT: B256 = B256::repeat_byte(0x55);

/// An unknown chain, with every OP fork through Isthmus and no later one active from genesis.
fn chain() -> ChainConfig {
    ChainConfig::from_chain_id(1337)
}

/// [`chain`] with `fork` activating at `time`.
fn chain_with(fork: OpHardfork, time: u64) -> ChainConfig {
    let mut chain = chain();
    chain.hardforks = chain.hardforks.with_op(fork, ForkCondition::Timestamp(time));
    chain
}

fn parent() -> Header {
    Header {
        number: 10,
        timestamp: 100,
        gas_limit: 30_000_000,
        gas_used: 30_000_000,
        base_fee_per_gas: Some(1_000_000_000),
        extra_data: HOLOCENE_EXTRA_DATA,
        parent_beacon_block_root: Some(BEACON_ROOT),
        ..Default::default()
    }
}

fn attributes() -> BlockAttributes {
    BlockAttributes {
        timestamp: 101,
        prev_randao: B256::ZERO,
        suggested_fee_recipient: Default::default(),
        parent_beacon_block_root: Some(BEACON_ROOT),
        gas_limit: 30_000_000,
        eip1559_params: Some(b64!("000000fa00000006")),
        min_base_fee: None,
        extra_data: None,
    }
}

fn commitments() -> BlockCommitments {
    BlockCommitments {
        state_root: B256::ZERO,
        transactions_root: B256::ZERO,
        receipts_root: B256::ZERO,
        logs_bloom: Bloom::ZERO,
        gas_used: 0,
        withdrawals_root: Some(B256::ZERO),
    }
}

#[track_caller]
fn assert_fee_params_error<T: core::fmt::Debug>(
    result: Result<T, EnvDerivationError>,
    expected: EIP1559ParamError,
) {
    assert!(
        matches!(result, Err(EnvDerivationError::FeeParams(error)) if error == expected),
        "expected {expected:?}, got {result:?}"
    );
}

#[test]
fn test_malformed_holocene_parent_extra_data_is_an_error() {
    let cases = [
        (Bytes::new(), EIP1559ParamError::InvalidExtraDataLength),
        (bytes!("01000000fa00000006"), EIP1559ParamError::InvalidVersion(1)),
        (bytes!("000000000000000006"), EIP1559ParamError::ZeroDenominator),
        (bytes!("00000000fa00000000"), EIP1559ParamError::ZeroElasticity),
    ];

    for (extra_data, expected) in cases {
        let parent = Header { extra_data, ..parent() };
        assert_fee_params_error(derive_block_env(&parent, &attributes(), &chain()), expected);
    }
    let env = derive_block_env(&parent(), &attributes(), &chain()).unwrap();
    assert_eq!(env.base_fee_per_gas, 1_020_000_000);
}

#[test]
fn test_a_parent_without_base_fee_is_an_error_in_every_fee_branch() {
    let parent = Header { base_fee_per_gas: None, ..parent() };

    // The parent is a Holocene block, then a block before Holocene.
    for chain in [chain(), chain_with(OpHardfork::Holocene, 101)] {
        let result = derive_block_env(&parent, &attributes(), &chain);
        assert!(matches!(result, Err(EnvDerivationError::MissingParentBaseFee)), "{result:?}");
    }
}

#[test]
fn test_zero_chain_fee_params_are_an_error() {
    let cases = [
        (BaseFeeParams::new(0, 6), EIP1559ParamError::ZeroDenominator),
        (BaseFeeParams::new(250, 0), EIP1559ParamError::ZeroElasticity),
    ];

    for (params, expected) in cases {
        // The base fee of a child whose parent is before Holocene reads the chain's parameters.
        let mut before_holocene = chain_with(OpHardfork::Holocene, 1_000);
        before_holocene.base_fee_params = BaseFeeParamsKind::Constant(params);
        assert_fee_params_error(
            derive_block_env(&parent(), &attributes(), &before_holocene),
            expected,
        );

        // From Holocene, all-zero payload parameters select the chain's.
        let mut holocene = chain();
        holocene.base_fee_params = BaseFeeParamsKind::Constant(params);
        let attrs = BlockAttributes { eip1559_params: Some(B64::ZERO), ..attributes() };
        assert_fee_params_error(derive_extra_data(&attrs, &holocene), expected);
    }
}

#[test]
fn test_payload_fee_params_with_one_zero_are_an_error() {
    let derive = |params| {
        let attrs = BlockAttributes { eip1559_params: params, ..attributes() };
        derive_extra_data(&attrs, &chain())
    };

    assert_fee_params_error(derive(None), EIP1559ParamError::NoEIP1559Params);
    assert_fee_params_error(
        derive(Some(b64!("0000000000000006"))),
        EIP1559ParamError::ZeroDenominator,
    );
    assert_fee_params_error(
        derive(Some(b64!("000000fa00000000"))),
        EIP1559ParamError::ZeroElasticity,
    );
    // The chain's parameters: Ethereum's denominator 8 and elasticity 2.
    assert_eq!(derive(Some(B64::ZERO)).unwrap(), bytes!("000000000800000002"));
}

#[test]
fn test_payload_extra_data_is_an_error_from_holocene() {
    let attrs = BlockAttributes { extra_data: Some(HOLOCENE_EXTRA_DATA), ..attributes() };

    let result = derive_extra_data(&attrs, &chain());

    assert!(matches!(result, Err(EnvDerivationError::UnexpectedExtraData)), "{result:?}");
}

#[test]
fn test_a_child_must_be_later_than_its_parent() {
    for timestamp in [99, 100] {
        let attrs = BlockAttributes { timestamp, ..attributes() };
        let result = derive_block_env(&parent(), &attrs, &chain());
        assert!(
            matches!(
                result,
                Err(EnvDerivationError::TimestampNotAfterParent { parent: 100, timestamp: child })
                    if child == timestamp
            ),
            "{result:?}"
        );
    }
}

#[test]
fn test_a_header_without_base_fee_is_an_error() {
    let header = Header { base_fee_per_gas: None, ..parent() };

    let result = derive_block_env_from_header(&header, &chain());

    assert!(matches!(result, Err(EnvDerivationError::MissingBaseFee)), "{result:?}");
    let env = derive_block_env_from_header(&parent(), &chain()).unwrap();
    assert_eq!(env.base_fee_per_gas, 1_000_000_000);
}

#[test]
fn test_the_parent_beacon_block_root_is_present_exactly_from_ecotone() {
    let ecotone = chain();
    let mut before = chain_with(OpHardfork::Ecotone, 1_000);
    for fork in [OpHardfork::Holocene, OpHardfork::Isthmus] {
        before.hardforks = before.hardforks.with_op(fork, ForkCondition::Timestamp(1_000));
    }
    let with_root = |root| BlockAttributes { parent_beacon_block_root: root, ..attributes() };

    let env = derive_block_env(&parent(), &with_root(Some(BEACON_ROOT)), &ecotone).unwrap();
    let env_before = derive_block_env(&parent(), &with_root(None), &before).unwrap();
    assert_eq!(env.parent_beacon_block_root, Some(BEACON_ROOT));
    assert_eq!(env_before.parent_beacon_block_root, None);
    assemble_header(&env, &commitments(), &ecotone).unwrap();
    let commitments_before = BlockCommitments { withdrawals_root: None, ..commitments() };
    assemble_header(&env_before, &commitments_before, &before).unwrap();

    let result = derive_block_env(&parent(), &with_root(None), &ecotone);
    assert!(matches!(result, Err(EnvDerivationError::MissingParentBeaconBlockRoot)), "{result:?}");
    let result = derive_block_env(&parent(), &with_root(Some(BEACON_ROOT)), &before);
    assert!(
        matches!(
            result,
            Err(EnvDerivationError::UnexpectedParentBeaconBlockRoot { supplied: BEACON_ROOT })
        ),
        "{result:?}"
    );

    let mut missing = env;
    missing.parent_beacon_block_root = None;
    let result = assemble_header(&missing, &commitments(), &ecotone);
    assert!(matches!(result, Err(HeaderAssemblyError::MissingParentBeaconBlockRoot)), "{result:?}");
    let mut unexpected = env_before;
    unexpected.parent_beacon_block_root = Some(BEACON_ROOT);
    let result = assemble_header(&unexpected, &commitments_before, &before);
    assert!(
        matches!(
            result,
            Err(HeaderAssemblyError::UnexpectedParentBeaconBlockRoot { supplied: BEACON_ROOT })
        ),
        "{result:?}"
    );
}

#[test]
fn test_op_forks_after_isthmus_are_an_error_once_active() {
    for fork in [OpHardfork::Jovian, OpHardfork::Karst, OpHardfork::Lagoon] {
        let scheduled = chain_with(fork, 102);
        let env = derive_block_env(&parent(), &attributes(), &scheduled).unwrap();
        derive_block_env_from_header(&parent(), &scheduled).unwrap();
        assemble_header(&env, &commitments(), &scheduled).unwrap();

        let active = chain_with(fork, 100);
        for error in [
            derive_block_env(&parent(), &attributes(), &active).unwrap_err(),
            derive_block_env_from_header(&parent(), &active).unwrap_err(),
            derive_extra_data(&attributes(), &active).unwrap_err(),
        ] {
            assert!(
                matches!(error, EnvDerivationError::UnsupportedOpHardfork { fork: f } if f == fork),
                "{error:?}"
            );
            assert!(error.to_string().contains(fork.name()), "{error}");
        }
        let error = assemble_header(&env, &commitments(), &active).unwrap_err();
        assert!(
            matches!(error, HeaderAssemblyError::UnsupportedOpHardfork { fork: f } if f == fork),
            "{error:?}"
        );
        assert!(error.to_string().contains(fork.name()), "{error}");
    }
}

#[test]
fn test_a_header_is_not_assembled_from_an_environment_of_another_chain() {
    let mut env = derive_block_env(&parent(), &attributes(), &chain()).unwrap();
    env.chain_id = 1;

    let result = assemble_header(&env, &commitments(), &chain());

    assert!(
        matches!(result, Err(HeaderAssemblyError::ChainIdMismatch { env: 1, chain: 1337 })),
        "{result:?}"
    );
}

#[test]
fn test_a_header_is_not_assembled_with_undecodable_holocene_extra_data() {
    let mut env = derive_block_env(&parent(), &attributes(), &chain()).unwrap();
    for (extra_data, expected) in [
        (Bytes::new(), EIP1559ParamError::InvalidExtraDataLength),
        (bytes!("000000000000000006"), EIP1559ParamError::ZeroDenominator),
    ] {
        env.extra_data = extra_data;
        let result = assemble_header(&env, &commitments(), &chain());
        assert!(
            matches!(result, Err(HeaderAssemblyError::ExtraData(error)) if error == expected),
            "{result:?}"
        );
    }
}

#[test]
fn test_extra_data_longer_than_32_bytes_is_an_error_before_holocene() {
    let chain = chain_with(OpHardfork::Holocene, 1_000);
    let with_len =
        |len| BlockAttributes { extra_data: Some(Bytes::from(vec![1; len])), ..attributes() };

    assert_eq!(derive_extra_data(&with_len(32), &chain).unwrap().len(), 32);
    for result in [
        derive_extra_data(&with_len(33), &chain).map(|_| ()),
        derive_block_env(&parent(), &with_len(33), &chain).map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(EnvDerivationError::ExtraDataTooLong { len: 33 })),
            "{result:?}"
        );
    }
}

#[test]
fn test_a_header_is_not_assembled_with_extra_data_longer_than_32_bytes() {
    let before_holocene = chain_with(OpHardfork::Holocene, 1_000);
    let mut env = derive_block_env(&parent(), &attributes(), &before_holocene).unwrap();
    let mut assemble = |len| {
        env.extra_data = Bytes::from(vec![1; len]);
        assemble_header(&env, &commitments(), &before_holocene)
    };

    assert_eq!(assemble(32).unwrap().extra_data.len(), 32);
    let result = assemble(33);
    assert!(matches!(result, Err(HeaderAssemblyError::ExtraDataTooLong { len: 33 })), "{result:?}");
}

#[test]
fn test_a_gas_limit_above_the_header_maximum_is_an_error() {
    const MAX: u64 = i64::MAX as u64;
    const TOO_HIGH: u64 = MAX + 1;
    let derive = |gas_limit| {
        derive_block_env(&parent(), &BlockAttributes { gas_limit, ..attributes() }, &chain())
    };

    let mut env = derive(MAX).unwrap();
    assert_eq!(assemble_header(&env, &commitments(), &chain()).unwrap().gas_limit, MAX);

    let result = derive(TOO_HIGH);
    assert!(
        matches!(result, Err(EnvDerivationError::GasLimitTooHigh { gas_limit: TOO_HIGH })),
        "{result:?}"
    );
    env.gas_limit = TOO_HIGH;
    let result = assemble_header(&env, &commitments(), &chain());
    assert!(
        matches!(result, Err(HeaderAssemblyError::GasLimitTooHigh { gas_limit: TOO_HIGH })),
        "{result:?}"
    );
}

#[test]
fn test_a_parent_over_its_gas_limit_is_an_error() {
    let parent = Header { gas_used: 30_000_001, ..parent() };

    let result = derive_block_env(&parent, &attributes(), &chain());

    assert!(
        matches!(
            result,
            Err(EnvDerivationError::ParentGasUsedExceedsLimit {
                gas_used: 30_000_001,
                gas_limit: 30_000_000
            })
        ),
        "{result:?}"
    );
}

/// The child's base fee after a parent with these values.
fn base_fee_after(
    base_fee: u64,
    gas_used: u64,
    gas_limit: u64,
    extra_data: Bytes,
    chain: &ChainConfig,
) -> Result<u64, EnvDerivationError> {
    let parent =
        Header { base_fee_per_gas: Some(base_fee), gas_used, gas_limit, extra_data, ..parent() };
    derive_block_env(&parent, &attributes(), chain).map(|env| env.base_fee_per_gas)
}

#[track_caller]
fn assert_base_fee_overflow(result: Result<u64, EnvDerivationError>, parent_fee: u64) {
    assert!(
        matches!(result, Err(EnvDerivationError::BaseFeeOverflow { parent }) if parent == parent_fee),
        "{result:?}"
    );
}

#[test]
fn test_a_base_fee_that_overflows_is_an_error() {
    // Denominator 250 and elasticity 6, so the gas target is a sixth of the limit.
    let after = |base_fee, gas_used, gas_limit| {
        base_fee_after(base_fee, gas_used, gas_limit, HOLOCENE_EXTRA_DATA, &chain())
    };
    assert_base_fee_overflow(after(u64::MAX, 30_000_000, 30_000_000), u64::MAX);
    assert_eq!(after(u64::MAX, 5_000_000, 30_000_000).unwrap(), u64::MAX);
    assert_eq!(after(u64::MAX, 0, 30_000_000).unwrap(), u64::MAX - u64::MAX / 250);
    assert_eq!(after(u64::MAX, 5, 5).unwrap(), u64::MAX);

    // One gas above a target this large raises the fee by the minimum of 1.
    let target = 1 << 60;
    assert_eq!(after(u64::MAX - 1, target + 1, 6 * target).unwrap(), u64::MAX);
    assert_base_fee_overflow(after(u64::MAX, target + 1, 6 * target), u64::MAX);

    // Denominator 1 and the highest elasticity: the increase alone does not fit in 64 bits.
    let steep = bytes!("0000000001ffffffff");
    let full = i64::MAX as u64;
    assert_base_fee_overflow(base_fee_after(1 << 33, full, full, steep, &chain()), 1 << 33);
}

#[test]
fn test_a_chain_denominator_that_overflows_the_base_fee_is_an_error() {
    let mut chain = chain_with(OpHardfork::Holocene, 1_000);
    chain.base_fee_params = BaseFeeParamsKind::Constant(BaseFeeParams::new(u128::MAX, 6));
    let after =
        |gas_used| base_fee_after(1_000_000_000, gas_used, 30_000_000, Bytes::new(), &chain);

    assert_base_fee_overflow(after(30_000_000), 1_000_000_000);
    assert_base_fee_overflow(after(0), 1_000_000_000);
    assert_eq!(after(5_000_000).unwrap(), 1_000_000_000);
}

#[test]
fn test_a_header_is_not_assembled_over_its_gas_limit() {
    let env = derive_block_env(&parent(), &attributes(), &chain()).unwrap();
    let assemble =
        |gas_used| assemble_header(&env, &BlockCommitments { gas_used, ..commitments() }, &chain());

    assert_eq!(assemble(30_000_000).unwrap().gas_used, 30_000_000);
    let result = assemble(30_000_001);
    assert!(
        matches!(
            result,
            Err(HeaderAssemblyError::GasUsedExceedsLimit {
                gas_used: 30_000_001,
                gas_limit: 30_000_000
            })
        ),
        "{result:?}"
    );
}
