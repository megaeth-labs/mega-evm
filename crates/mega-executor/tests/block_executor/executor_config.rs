//! The configuration checks of `MegaBlockExecutor::try_new`: each mismatch between the EVM's
//! environment and the hardfork schedule is its own error, and `new` panics on it. The factory's
//! `try_create_executor*` constructors return the same errors.

use std::convert::Infallible;

use alloy_consensus::{transaction::Recovered, Signed, TxLegacy};
use alloy_evm::{
    block::{BlockExecutionError, BlockExecutor, BlockValidationError},
    EvmEnv, EvmFactory,
};
use alloy_hardforks::{EthereumHardfork, ForkCondition};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{address, Address, Bytes, Signature, TxKind, B256, U256};
use mega_evm::{
    test_utils::MemoryDatabase, MegaEvmFactory, MegaSpecId, MegaTxEnvelope, TestExternalEnvs,
    MIN_BUCKET_SIZE,
};
use mega_executor::{
    BlockLimits, ExecutorConfigError, MegaBlockExecutionCtx, MegaBlockExecutor,
    MegaBlockExecutorFactory,
};
use mega_hardforks::{alloy_op_hardforks::OpHardfork, MegaHardfork, MegaHardforkConfig};
use revm::{context::BlockEnv, database::State};

use crate::run::CallLog;

const GAS_LIMIT: u64 = 30_000_000;
const CALLER: Address = address!("2000000000000000000000000000000000000002");
const RECIPIENT: Address = address!("1000000000000000000000000000000000000001");

type Factory = MegaBlockExecutorFactory<
    MegaHardforkConfig,
    MegaEvmFactory<TestExternalEnvs<Infallible>>,
    OpAlloyReceiptBuilder,
>;

fn schedule() -> MegaHardforkConfig {
    MegaHardforkConfig::default().with_all_activated_through(Some(MegaHardfork::Rex5))
}

fn limits() -> BlockLimits {
    BlockLimits::no_limits().with_block_gas_limit(GAS_LIMIT)
}

fn evm_env(spec: MegaSpecId) -> EvmEnv<MegaSpecId> {
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = spec;
    let block_env = BlockEnv {
        number: U256::from(1_000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: GAS_LIMIT,
        ..Default::default()
    };
    EvmEnv::new(cfg_env, block_env)
}

fn ctx(limits: BlockLimits) -> MegaBlockExecutionCtx {
    MegaBlockExecutionCtx::new(B256::ZERO, None, Bytes::new(), limits)
}

fn build(
    hardforks: &MegaHardforkConfig,
    spec: MegaSpecId,
    limits: BlockLimits,
    checked: bool,
) -> Option<ExecutorConfigError> {
    let mut db = MemoryDatabase::default();
    let mut state = State::builder().with_database(&mut db).build();
    let evm = MegaEvmFactory::new()
        .with_external_env_factory(TestExternalEnvs::<Infallible>::new())
        .create_evm(&mut state, evm_env(spec));
    let ctx = ctx(limits);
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

fn executor_factory(external_envs: TestExternalEnvs<Infallible>) -> Factory {
    MegaBlockExecutorFactory::new(
        schedule(),
        MegaEvmFactory::new().with_external_env_factory(external_envs),
        OpAlloyReceiptBuilder::default(),
    )
}

fn funded_state() -> State<MemoryDatabase> {
    let mut db = MemoryDatabase::default();
    db.set_account_balance(CALLER, U256::from(10u128.pow(18)));
    State::builder().with_database(db).build()
}

/// A transfer that creates `RECIPIENT`, so its storage gas follows the bucket capacity.
fn transfer() -> Recovered<MegaTxEnvelope> {
    let tx = TxLegacy {
        chain_id: Some(8453),
        nonce: 0,
        gas_price: 1_000_000,
        gas_limit: 1_000_000,
        to: TxKind::Call(RECIPIENT),
        value: U256::from(1),
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx, Signature::test_signature(), Default::default());
    Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), CALLER)
}

/// The errors of `try_create_executor` and `try_create_executor_with_inspector`, in that order.
fn try_create(spec: MegaSpecId, limits: BlockLimits) -> [Option<ExecutorConfigError>; 2] {
    let factory = executor_factory(TestExternalEnvs::new());
    let mut state = funded_state();
    let plain = factory.try_create_executor(&mut state, ctx(limits), evm_env(spec)).err();
    let inspected = factory
        .try_create_executor_with_inspector(
            &mut state,
            ctx(limits),
            evm_env(spec),
            CallLog::default(),
        )
        .err();
    [plain, inspected]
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
fn test_try_new_rejects_a_block_before_paris() {
    let merged_at = |activation_block_number| {
        let condition = ForkCondition::TTD {
            activation_block_number,
            fork_block: None,
            total_difficulty: U256::ZERO,
        };
        schedule().with_ethereum(EthereumHardfork::Paris, condition)
    };
    let never = schedule().with_ethereum(EthereumHardfork::Paris, ForkCondition::Never);

    assert_eq!(try_new(&merged_at(1_000), MegaSpecId::REX5, limits()), None);
    for hardforks in [merged_at(1_001), never] {
        assert_eq!(
            try_new(&hardforks, MegaSpecId::REX5, limits()),
            Some(ExecutorConfigError::ParisInactive)
        );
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

#[test]
fn test_try_create_executor_runs_a_transaction_under_the_factorys_current_envs() {
    let transfer_gas = |factory: &Factory| {
        let mut state = funded_state();
        let mut executor = factory
            .try_create_executor(&mut state, ctx(limits()), evm_env(MegaSpecId::REX5))
            .unwrap();
        let gas = executor.execute_transaction(&transfer()).unwrap().tx_gas_used();
        assert!(executor.receipts()[0].status());
        gas
    };
    let mut factory = executor_factory(TestExternalEnvs::new());
    let uncrowded = transfer_gas(&factory);

    *factory.evm_factory_mut() = MegaEvmFactory::new().with_external_env_factory(
        TestExternalEnvs::new().with_default_bucket_capacity(4 * MIN_BUCKET_SIZE as u64),
    );

    assert!(transfer_gas(&factory) > uncrowded);
}

#[test]
fn test_try_create_executor_with_inspector_runs_a_transaction_the_inspector_observes() {
    let mut state = funded_state();
    let mut executor = executor_factory(TestExternalEnvs::new())
        .try_create_executor_with_inspector(
            &mut state,
            ctx(limits()),
            evm_env(MegaSpecId::REX5),
            CallLog::default(),
        )
        .unwrap();

    executor.execute_transaction(&transfer()).unwrap();

    assert!(executor.receipts()[0].status());
    let targets: Vec<_> = executor.evm().inspector.0.iter().map(|(to, _)| *to).collect();
    assert_eq!(targets, [RECIPIENT]);
}

#[test]
fn test_try_create_executors_reject_a_spec_the_schedule_does_not_resolve() {
    let expected =
        ExecutorConfigError::SpecMismatch { cfg: MegaSpecId::REX4, schedule: MegaSpecId::REX5 };

    assert_eq!(try_create(MegaSpecId::REX4, limits()), [Some(expected.clone()), Some(expected)]);
}

#[test]
fn test_try_new_rejects_op_forks_after_isthmus_once_active() {
    let timestamp = 1_800_000_000;
    for fork in [OpHardfork::Jovian, OpHardfork::Karst, OpHardfork::Lagoon] {
        let active_at = |time| schedule().with_op(fork, ForkCondition::Timestamp(time));
        assert_eq!(try_new(&active_at(timestamp + 1), MegaSpecId::REX5, limits()), None);
        assert_eq!(
            try_new(&active_at(timestamp), MegaSpecId::REX5, limits()),
            Some(ExecutorConfigError::UnsupportedOpHardfork { fork })
        );
    }
}

#[test]
fn test_a_block_number_beyond_64_bits_is_an_error() {
    let number = U256::from(u64::MAX) + U256::from(1);
    let expected = ExecutorConfigError::BlockNumberOverflow { number };
    let mut env = evm_env(MegaSpecId::REX5);
    env.block_env.number = number;

    let factory = executor_factory(TestExternalEnvs::new());
    let mut state = funded_state();
    let err = factory.try_create_executor(&mut state, ctx(limits()), env.clone()).err();
    assert_eq!(err, Some(expected.clone()));
    let err = factory
        .try_create_executor_with_inspector(&mut state, ctx(limits()), env, CallLog::default())
        .err();
    assert_eq!(err, Some(expected.clone()));

    let mut evm = MegaEvmFactory::new().create_evm(&mut state, evm_env(MegaSpecId::REX5));
    evm.block_env_mut().number = number;
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let err = MegaBlockExecutor::try_new(evm, ctx(limits()), schedule(), receipt_builder).err();
    assert_eq!(err, Some(expected.clone()));

    // The number can still change after construction.
    let ctx = MegaBlockExecutionCtx::new(B256::ZERO, Some(B256::ZERO), Bytes::new(), limits());
    let mut executor =
        factory.try_create_executor(&mut state, ctx, evm_env(MegaSpecId::REX5)).unwrap();
    executor.evm_mut().block_env_mut().number = number;
    let err = executor.pre_execution_changes().unwrap_err();
    let BlockExecutionError::Validation(BlockValidationError::Other(err)) = err else {
        panic!("expected a validation error, got: {err:?}")
    };
    assert_eq!(err.downcast_ref::<ExecutorConfigError>(), Some(&expected));
}

#[test]
fn test_a_block_timestamp_beyond_64_bits_is_an_error() {
    let timestamp = U256::from(u64::MAX) + U256::from(1);
    let expected = Some(ExecutorConfigError::TimestampOverflow { timestamp });
    let mut env = evm_env(MegaSpecId::REX5);
    env.block_env.timestamp = timestamp;
    let factory = executor_factory(TestExternalEnvs::new());
    let mut state = funded_state();

    let err = factory.try_create_executor(&mut state, ctx(limits()), env.clone()).err();
    assert_eq!(err, expected);
    let err = factory
        .try_create_executor_with_inspector(
            &mut state,
            ctx(limits()),
            env.clone(),
            CallLog::default(),
        )
        .err();
    assert_eq!(err, expected);
    let evm = MegaEvmFactory::new().create_evm(&mut state, env.clone());
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let err = MegaBlockExecutor::try_new(evm, ctx(limits()), schedule(), receipt_builder).err();
    assert_eq!(err, expected);

    env.block_env.timestamp = U256::from(u64::MAX);
    assert!(factory.try_create_executor(&mut state, ctx(limits()), env).is_ok());
}

#[test]
fn test_try_create_executors_reject_limits_for_another_gas_limit() {
    let expected = ExecutorConfigError::BlockGasLimitMismatch { limits: u64::MAX, env: GAS_LIMIT };

    assert_eq!(
        try_create(MegaSpecId::REX5, BlockLimits::no_limits()),
        [Some(expected.clone()), Some(expected)]
    );
}
