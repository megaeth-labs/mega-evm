//! The configuration checks of `MegaBlockExecutor::try_new`: each mismatch between the EVM's
//! environment and the hardfork schedule is its own error, and `new` panics on it.

use std::convert::Infallible;

use alloy_evm::{EvmEnv, EvmFactory};
use alloy_hardforks::ForkCondition;
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{Bytes, B256, U256};
use mega_evm::{test_utils::MemoryDatabase, MegaEvmFactory, MegaSpecId, TestExternalEnvs};
use mega_executor::{BlockLimits, ExecutorConfigError, MegaBlockExecutionCtx, MegaBlockExecutor};
use mega_hardforks::{alloy_op_hardforks::OpHardfork, MegaHardfork, MegaHardforkConfig};
use revm::{context::BlockEnv, database::State};

const GAS_LIMIT: u64 = 30_000_000;

fn schedule() -> MegaHardforkConfig {
    MegaHardforkConfig::default().with_all_activated_through(Some(MegaHardfork::Rex5))
}

fn limits() -> BlockLimits {
    BlockLimits::no_limits().with_block_gas_limit(GAS_LIMIT)
}

fn build(
    hardforks: &MegaHardforkConfig,
    spec: MegaSpecId,
    limits: BlockLimits,
    checked: bool,
) -> Option<ExecutorConfigError> {
    let mut db = MemoryDatabase::default();
    let mut state = State::builder().with_database(&mut db).build();
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = spec;
    let block_env = BlockEnv {
        number: U256::from(1_000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: GAS_LIMIT,
        ..Default::default()
    };
    let evm = MegaEvmFactory::new()
        .with_external_env_factory(TestExternalEnvs::<Infallible>::new())
        .create_evm(&mut state, EvmEnv::new(cfg_env, block_env));
    let ctx = MegaBlockExecutionCtx::new(B256::ZERO, None, Bytes::new(), limits);
    let receipt_builder = OpAlloyReceiptBuilder::default();

    if checked {
        MegaBlockExecutor::new(evm, ctx, hardforks, receipt_builder);
        return None;
    }
    MegaBlockExecutor::try_new(evm, ctx, hardforks, receipt_builder).err()
}

fn try_new(
    hardforks: &MegaHardforkConfig,
    spec: MegaSpecId,
    limits: BlockLimits,
) -> Option<ExecutorConfigError> {
    build(hardforks, spec, limits, false)
}

#[test]
fn test_try_new_accepts_an_environment_that_fits_the_schedule() {
    assert_eq!(try_new(&schedule(), MegaSpecId::REX5, limits()), None);
}

#[test]
fn test_try_new_rejects_a_spec_the_schedule_does_not_resolve() {
    assert_eq!(
        try_new(&schedule(), MegaSpecId::REX4, limits()),
        Some(ExecutorConfigError::SpecMismatch {
            cfg: MegaSpecId::REX4,
            schedule: MegaSpecId::REX5
        })
    );
}

#[test]
fn test_try_new_rejects_an_inactive_op_fork() {
    let cases = [
        (OpHardfork::Regolith, ExecutorConfigError::RegolithInactive),
        (OpHardfork::Canyon, ExecutorConfigError::CanyonInactive),
        (OpHardfork::Isthmus, ExecutorConfigError::IsthmusInactive),
    ];

    for (fork, expected) in cases {
        let hardforks = schedule().with_op(fork, ForkCondition::Never);
        assert_eq!(try_new(&hardforks, MegaSpecId::REX5, limits()), Some(expected), "{fork:?}");
    }
}

#[test]
fn test_try_new_rejects_limits_for_another_gas_limit() {
    assert_eq!(
        try_new(&schedule(), MegaSpecId::REX5, BlockLimits::no_limits()),
        Some(ExecutorConfigError::BlockGasLimitMismatch { limits: u64::MAX, env: GAS_LIMIT })
    );
}

#[test]
#[should_panic(expected = "invalid block executor configuration: spec")]
fn test_new_panics_on_a_configuration_try_new_rejects() {
    build(&schedule(), MegaSpecId::REX4, limits(), true);
}
