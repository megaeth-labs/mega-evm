//! The block-level entry points against driving `MegaBlockExecutor` by hand.

use std::{
    convert::Infallible,
    fmt,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use alloy_consensus::{transaction::Recovered, Header, Signed, TxLegacy};
use alloy_eips::eip2718::Encodable2718;
use alloy_evm::{block::BlockExecutor, Evm, EvmEnv, FromRecoveredTx};
use alloy_hardforks::ForkCondition;
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{address, Address, Bytes, Signature, TxKind, B256, U256};
use mega_evm::{
    test_utils::{BytecodeBuilder, MemoryDatabase},
    BucketId, EmptyExternalEnv, EvmTxRuntimeLimits, ExternalEnvFactory, ExternalEnvs,
    MegaEvmFactory, MegaHaltReason, MegaSpecId, MegaTransaction, MegaTxEnvelope, TestExternalEnvs,
    MIN_BUCKET_SIZE, ORACLE_CONTRACT_ADDRESS, SEQUENCER_REGISTRY_ADDRESS,
    SEQUENCER_REGISTRY_CODE_HASH_REX6, SEQUENCER_REGISTRY_CODE_REX6,
};
use mega_executor::{
    assemble_header, build_block, build_block_on_state, build_evm_env,
    derive_block_env_from_header, execute_single_tx, hardfork_to_spec_id, new_block_executor,
    new_block_executor_with_inspector, replay_block, replay_block_on_state,
    replay_block_on_state_with_inspector, replay_block_with_inspector, roots, BlockCommitments,
    BlockExecutorFor, BlockLimits, BuildBlockError, BuildOptions, ChainConfig, CommitmentEngine,
    CommitmentOutput, DerivedBlockEnv, ExecutorConfigError, HeaderAssemblyError,
    MegaBlockExecutionCtx, MegaBlockExecutorFactory, ReplayBlockError, ReplayOptions,
    SingleTxError,
};
use mega_hardforks::{alloy_op_hardforks::OpHardfork, MegaHardfork, MegaHardforks};
use mega_system_contracts::sequencer_registry::storage_slots::CURRENT_SYSTEM_ADDRESS;
use op_alloy_consensus::OpReceiptEnvelope;
use revm::{
    bytecode::opcode::{ADD, LOG1, POP, PUSH0, SLOAD, SSTORE, TIMESTAMP},
    context::{result::ExecutionResult, BlockEnv, CfgEnv, ContextTr},
    database::{states::bundle_state::BundleRetention, BundleState, State},
    inspector::NoOpInspector,
    interpreter::{CallInputs, CallOutcome, InstructionResult, Interpreter},
    primitives::eip4844::BLOB_BASE_FEE_UPDATE_FRACTION_CANCUN,
    state::{AccountInfo, Bytecode, EvmState},
    Inspector,
};

/// An unknown chain, so the schedule is the pinned all-activated fallback (through `Rex6`).
const CHAIN_ID: u64 = 1337;
const CALLER: Address = address!("2000000000000000000000000000000000000002");
const CONTRACT: Address = address!("1000000000000000000000000000000000000001");

fn chain() -> ChainConfig {
    ChainConfig::from_chain_id(CHAIN_ID)
}

fn header() -> Header {
    Header {
        parent_hash: B256::repeat_byte(0x11),
        beneficiary: address!("4200000000000000000000000000000000000011"),
        number: 1_000,
        gas_limit: 30_000_000,
        timestamp: 1_800_000_000,
        mix_hash: B256::repeat_byte(0x22),
        base_fee_per_gas: Some(1_000_000),
        extra_data: Bytes::from_static(&[0, 0, 0, 0, 8, 0, 0, 0, 2]),
        parent_beacon_block_root: Some(B256::repeat_byte(0x33)),
        ..Default::default()
    }
}

fn env() -> DerivedBlockEnv {
    derive_block_env_from_header(&header(), &chain()).unwrap()
}

fn block_limits() -> BlockLimits {
    let env = env();
    BlockLimits::from_spec(env.spec_id(), env.gas_limit)
}

/// Replay options with the spec's default limits.
fn options(stop_at: Option<usize>) -> ReplayOptions {
    match stop_at {
        Some(stop_at) => ReplayOptions::default().with_stop_at(stop_at),
        None => ReplayOptions::default(),
    }
}

fn build_options() -> BuildOptions {
    BuildOptions::default()
}

fn single_tx_limits(env: &DerivedBlockEnv) -> EvmTxRuntimeLimits {
    EvmTxRuntimeLimits::from_spec(env.spec_id())
}

/// A contract that increments slot 0 and logs the new value, so each call changes state, emits a
/// log, and pays storage gas that depends on the SALT bucket capacity.
fn database() -> MemoryDatabase {
    let code = BytecodeBuilder::default()
        .append(PUSH0)
        .append(SLOAD)
        .push_number(1u8)
        .append(ADD)
        .append(PUSH0)
        .append(SSTORE)
        .push_number(7u8)
        .append(PUSH0)
        .append(PUSH0)
        .append(LOG1)
        .stop()
        .build();
    let mut db = MemoryDatabase::default();
    db.set_account_code(CONTRACT, code);
    db.set_account_balance(CALLER, U256::from(10u128.pow(18)));
    db
}

/// Every bucket at four times the minimum capacity, so storage gas differs from the empty envs.
fn envs() -> TestExternalEnvs<Infallible> {
    TestExternalEnvs::new().with_default_bucket_capacity(4 * MIN_BUCKET_SIZE as u64)
}

fn transaction(nonce: u64, gas_limit: u64) -> Recovered<MegaTxEnvelope> {
    transaction_from(CALLER, nonce, gas_limit)
}

fn transaction_from(sender: Address, nonce: u64, gas_limit: u64) -> Recovered<MegaTxEnvelope> {
    let tx = TxLegacy {
        chain_id: Some(CHAIN_ID),
        nonce,
        gas_price: 2_000_000,
        gas_limit,
        to: TxKind::Call(CONTRACT),
        value: U256::ZERO,
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx, Signature::test_signature(), Default::default());
    Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), sender)
}

fn transactions() -> Vec<Recovered<MegaTxEnvelope>> {
    (0..3).map(|nonce| transaction(nonce, 1_000_000)).collect()
}

/// The environment the way mega-evme and op-reth assemble it from a header.
fn reference_evm_env(env: &DerivedBlockEnv, spec: MegaSpecId) -> EvmEnv<MegaSpecId> {
    let mut cfg_env = CfgEnv::default();
    cfg_env.chain_id = env.chain_id;
    cfg_env.set_spec_and_mainnet_gas_params(spec);
    let mut block_env = BlockEnv {
        number: U256::from(env.number),
        beneficiary: env.beneficiary,
        timestamp: U256::from(env.timestamp),
        gas_limit: env.gas_limit,
        basefee: env.base_fee_per_gas,
        difficulty: U256::ZERO,
        prevrandao: Some(env.prev_randao),
        blob_excess_gas_and_price: None,
        slot_num: 0,
    };
    block_env.set_blob_excess_gas_and_price(0, BLOB_BASE_FEE_UPDATE_FRACTION_CANCUN);
    EvmEnv::new(cfg_env, block_env)
}

/// Counts interpreter steps, so an inspector that was not wired in shows up as zero.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct StepCounter(pub(crate) u64);

impl<CTX: ContextTr> Inspector<CTX> for StepCounter {
    fn step(&mut self, _interp: &mut Interpreter, _context: &mut CTX) {
        self.0 += 1;
    }
}

/// Records each call's target and how it ended.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CallLog(pub(crate) Vec<(Address, InstructionResult)>);

impl<CTX: ContextTr> Inspector<CTX> for CallLog {
    fn call_end(&mut self, _context: &mut CTX, inputs: &CallInputs, outcome: &mut CallOutcome) {
        self.0.push((inputs.target_address, *outcome.instruction_result()));
    }
}

/// What a by-hand run of the stepwise executor produced.
struct Stepwise<I> {
    receipts: Vec<OpReceiptEnvelope>,
    gas_used: u64,
    accessed_bucket_ids: Vec<BucketId>,
    bundle: BundleState,
    transactions: Vec<Vec<u8>>,
    inspector: I,
}

/// Runs pre-execution changes and `txs`, then post-execution changes only when `finish` is set.
fn stepwise<I>(
    ext: TestExternalEnvs<Infallible>,
    txs: &[Recovered<MegaTxEnvelope>],
    finish: bool,
    inspector: I,
) -> Stepwise<I>
where
    I: for<'a> Inspector<
        mega_evm::MegaContext<&'a mut State<MemoryDatabase>, TestExternalEnvs<Infallible>>,
    >,
{
    let chain = chain();
    let env = env();
    let mut state = State::builder().with_database(database()).with_bundle_update().build();
    let factory = MegaBlockExecutorFactory::new(
        chain,
        MegaEvmFactory::new().with_external_env_factory(ext),
        OpAlloyReceiptBuilder::default(),
    );
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        block_limits(),
    );
    let mut executor = factory.create_executor_with_inspector(
        &mut state,
        ctx,
        reference_evm_env(&env, MegaSpecId::REX6),
        inspector,
    );
    executor.apply_pre_execution_changes().unwrap();
    for tx in txs {
        executor.execute_transaction(tx).unwrap();
    }
    let (evm, receipts, gas_used) = if finish {
        let (evm, result) = executor.finish().unwrap();
        (evm, result.receipts, result.gas_used)
    } else {
        let gas_used = executor.receipts().last().map_or(0, |r| r.cumulative_gas_used());
        let (evm, receipts) = executor.finish_partial();
        (evm, receipts, gas_used)
    };
    let accessed_bucket_ids = evm.get_accessed_bucket_ids();
    let inspector = evm.into_inner().inspector;
    state.merge_transitions(BundleRetention::Reverts);
    Stepwise {
        receipts,
        gas_used,
        accessed_bucket_ids,
        bundle: state.take_bundle(),
        transactions: txs.iter().map(|tx| tx.inner().encoded_2718()).collect(),
        inspector,
    }
}

fn ext_envs() -> ExternalEnvs<TestExternalEnvs<Infallible>> {
    envs().external_envs(env().number)
}

/// Reports fixed roots and keeps the state changes it was handed.
#[derive(Default)]
struct FixedCommitment {
    withdrawals_root: Option<B256>,
    seen: Option<BundleState>,
}

const STATE_ROOT: B256 = B256::repeat_byte(0x44);
const MESSAGE_PASSER_ROOT: B256 = B256::repeat_byte(0x55);

impl CommitmentEngine for FixedCommitment {
    type StateDiff = BundleState;
    type Error = Infallible;

    fn compute_roots(
        &mut self,
        _env: &DerivedBlockEnv,
        state_diff: &BundleState,
    ) -> Result<CommitmentOutput, Infallible> {
        self.seen = Some(state_diff.clone());
        Ok(CommitmentOutput { state_root: STATE_ROOT, withdrawals_root: self.withdrawals_root })
    }
}

/// The header the PR's engine-neutral functions assemble from a stepwise run.
fn expected_header(run: &Stepwise<NoOpInspector>) -> Header {
    let chain = chain();
    let env = env();
    let commitments = BlockCommitments {
        state_root: STATE_ROOT,
        transactions_root: roots::calculate_raw_transactions_root(&run.transactions),
        receipts_root: roots::calculate_receipt_root(&run.receipts, &chain, env.timestamp),
        logs_bloom: roots::calculate_logs_bloom(&run.receipts),
        gas_used: run.gas_used,
        withdrawals_root: Some(MESSAGE_PASSER_ROOT),
    };
    assemble_header(&env, &commitments, &chain).unwrap()
}

#[test]
fn test_build_evm_env_matches_the_header_environment() {
    let env = env();
    let built = build_evm_env(&env);

    assert_eq!(built.cfg_env.spec, MegaSpecId::REX6);
    assert_eq!(built.cfg_env.chain_id, CHAIN_ID);
    assert_eq!(built.block_env.number, U256::from(1_000));
    assert_eq!(built.block_env.basefee, 1_000_000);
    assert_eq!(built.block_env.prevrandao, Some(B256::repeat_byte(0x22)));
    assert_eq!(built.block_env.blob_excess_gas_and_price.map(|blob| blob.blob_gasprice), Some(1));
    assert_eq!(built, reference_evm_env(&env, MegaSpecId::REX6));
}

#[test]
fn test_replay_block_matches_stepwise_execution() {
    let txs = transactions();
    let expected = stepwise(envs(), &txs, true, NoOpInspector);

    let (replayed, mut state) =
        replay_block(&env(), &chain(), database(), ext_envs(), &txs, &options(None)).unwrap();

    assert_eq!(replayed.receipts.len(), 3);
    assert_eq!(replayed.receipts, expected.receipts);
    assert_eq!(replayed.gas_used, expected.gas_used);
    assert!(!replayed.accessed_bucket_ids.is_empty());
    let mut expected_bucket_ids = expected.accessed_bucket_ids;
    expected_bucket_ids.sort_unstable();
    assert_eq!(replayed.accessed_bucket_ids, expected_bucket_ids);
    assert_eq!(state.take_bundle(), expected.bundle);
}

#[test]
fn test_replay_block_with_inspector_matches_stepwise_execution() {
    let txs = transactions();
    let expected = stepwise(envs(), &txs, true, StepCounter::default());

    let (replayed, mut state) = replay_block_with_inspector(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &options(None),
        0,
        StepCounter::default(),
    )
    .unwrap();

    assert_eq!(replayed.receipts.len(), 3);
    assert_eq!(replayed.receipts, expected.receipts);
    assert_eq!(replayed.gas_used, expected.gas_used);
    assert!(!replayed.accessed_bucket_ids.is_empty());
    let mut expected_bucket_ids = expected.accessed_bucket_ids;
    expected_bucket_ids.sort_unstable();
    assert_eq!(replayed.accessed_bucket_ids, expected_bucket_ids);
    assert_eq!(state.take_bundle(), expected.bundle);
    assert_ne!(replayed.inspector, StepCounter(0));
    assert_eq!(replayed.inspector, expected.inspector);
}

#[test]
fn test_replay_block_runs_under_the_given_external_envs() {
    let txs = transactions();
    let empty = ExternalEnvs::<EmptyExternalEnv>::default();

    let (with_envs, _) =
        replay_block(&env(), &chain(), database(), ext_envs(), &txs, &options(None)).unwrap();
    let (without, _) =
        replay_block(&env(), &chain(), database(), empty, &txs, &options(None)).unwrap();

    assert!(with_envs.gas_used > without.gas_used);
}

#[test]
fn test_replay_block_stops_before_the_given_transaction() {
    let txs = transactions();
    let expected = stepwise(envs(), &txs[..2], false, NoOpInspector);

    let (replayed, mut state) = replay_block(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &ReplayOptions::default().with_stop_at(2),
    )
    .unwrap();

    assert_eq!(replayed.receipts.len(), 2);
    assert_eq!(replayed.receipts, expected.receipts);
    assert_eq!(replayed.gas_used, expected.gas_used);
    assert_eq!(state.take_bundle(), expected.bundle);
}

#[test]
fn test_replay_block_inspects_from_the_given_transaction_as_it_ran_in_the_block() {
    // Mainnet's Rex window: before REX1, the compute-gas cap that reading the timestamp lowers
    // carries over to the next transaction of the block.
    let chain = ChainConfig::mainnet();
    let header = Header { gas_limit: 10_000_000_000, timestamp: 1_765_000_000, ..header() };
    let env = derive_block_env_from_header(&header, &chain).unwrap();
    assert_eq!(chain.spec_id(env.timestamp), MegaSpecId::REX);
    let block_limits = BlockLimits::from_spec(MegaSpecId::REX, env.gas_limit);

    let reads_timestamp = address!("1000000000000000000000000000000000000003");
    let burns_compute = address!("1000000000000000000000000000000000000004");
    let mut db = MemoryDatabase::default();
    db.set_account_code(
        reads_timestamp,
        BytecodeBuilder::default().append(TIMESTAMP).append(POP).stop().build(),
    );
    // About 26M compute gas: PUSH3 1000000; JUMPDEST; PUSH1 1; SWAP1; SUB; DUP1; PUSH1 4; JUMPI.
    db.set_account_code(
        burns_compute,
        Bytes::from_static(&[
            0x62, 0x0f, 0x42, 0x40, 0x5b, 0x60, 0x01, 0x90, 0x03, 0x80, 0x60, 0x04, 0x57, 0x00,
        ]),
    );
    db.set_account_balance(CALLER, U256::from(10u128.pow(18)));
    let call = |nonce, to, gas_limit| {
        let tx = TxLegacy {
            chain_id: Some(chain.chain_id),
            nonce,
            gas_price: 2_000_000,
            gas_limit,
            to: TxKind::Call(to),
            value: U256::ZERO,
            input: Bytes::new(),
        };
        let signed = Signed::new_unchecked(tx, Signature::test_signature(), Default::default());
        Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), CALLER)
    };
    let txs = vec![call(0, reads_timestamp, 100_000), call(1, burns_compute, 40_000_000)];

    let mut state = State::builder().with_database(db.clone()).with_bundle_update().build();
    let factory = MegaBlockExecutorFactory::new(
        chain.clone(),
        MegaEvmFactory::new().with_external_env_factory(envs()),
        OpAlloyReceiptBuilder::default(),
    );
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        block_limits,
    );
    let mut executor = factory.create_executor_with_inspector(
        &mut state,
        ctx,
        reference_evm_env(&env, MegaSpecId::REX),
        CallLog::default(),
    );
    executor.evm_mut().set_inspector_enabled(false);
    executor.apply_pre_execution_changes().unwrap();
    executor.execute_transaction(&txs[0]).unwrap();
    executor.evm_mut().set_inspector_enabled(true);
    let in_block = executor.run_transaction(&txs[1]).unwrap().inner.result_and_state.result;
    let expected = executor.finish_partial().0.into_inner().inspector;
    assert!(
        matches!(
            in_block,
            ExecutionResult::Halt { reason: MegaHaltReason::ComputeGasLimitExceeded { .. }, .. }
        ),
        "{in_block:?}"
    );

    // The replay runs under the default limits, which must be the spec's: the halt depends on them.
    let options = ReplayOptions::default().with_stop_at(2);
    let (replayed, _) = replay_block_with_inspector(
        &env,
        &chain,
        db,
        envs().external_envs(env.number),
        &txs,
        &options,
        1,
        CallLog::default(),
    )
    .unwrap();

    assert_eq!(replayed.inspector, expected);
    assert_eq!(replayed.inspector.0.iter().map(|(to, _)| *to).collect::<Vec<_>>(), [burns_compute]);
    assert!(!replayed.receipts[1].status());
    assert_eq!(
        replayed.receipts[1].cumulative_gas_used() - replayed.receipts[0].cumulative_gas_used(),
        in_block.tx_gas_used()
    );
}

#[test]
fn test_replay_options_default_to_the_limits_of_the_blocks_spec() {
    // Before Rex3 a call to the oracle caps the remaining compute gas at 1M; Rex3 raised the cap
    // to 20M. The transaction burns about 5M after the call, so the limits decide its outcome.
    let chain = ChainConfig::mainnet();
    let header = Header { gas_limit: 10_000_000_000, timestamp: 1_765_000_000, ..header() };
    let env = derive_block_env_from_header(&header, &chain).unwrap();
    assert_eq!(chain.spec_id(env.timestamp), MegaSpecId::REX);

    let calls_oracle = address!("1000000000000000000000000000000000000005");
    let mut code = vec![PUSH0, PUSH0, PUSH0, PUSH0, PUSH0, 0x73];
    code.extend_from_slice(ORACLE_CONTRACT_ADDRESS.as_slice());
    // GAS; CALL; POP; PUSH3 200000; JUMPDEST; PUSH1 1; SWAP1; SUB; DUP1; PUSH1 33; JUMPI; STOP.
    code.extend_from_slice(&[
        0x5a, 0xf1, POP, 0x62, 0x03, 0x0d, 0x40, 0x5b, 0x60, 0x01, 0x90, 0x03, 0x80, 0x60, 0x21,
        0x57, 0x00,
    ]);
    let mut db = MemoryDatabase::default();
    db.set_account_code(calls_oracle, Bytes::from(code));
    db.set_account_balance(CALLER, U256::from(10u128.pow(18)));
    let tx = TxLegacy {
        chain_id: Some(chain.chain_id),
        nonce: 0,
        gas_price: 2_000_000,
        gas_limit: 40_000_000,
        to: TxKind::Call(calls_oracle),
        value: U256::ZERO,
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx, Signature::test_signature(), Default::default());
    let txs = [Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), CALLER)];
    let replay = |options: ReplayOptions| {
        let ext_envs = envs().external_envs(env.number);
        replay_block(&env, &chain, db.clone(), ext_envs, &txs, &options).unwrap().0.receipts
    };

    let default = replay(ReplayOptions::default());
    let rex = replay(
        ReplayOptions::default()
            .with_block_limits(BlockLimits::from_spec(MegaSpecId::REX, env.gas_limit)),
    );
    let rex6 = replay(
        ReplayOptions::default()
            .with_block_limits(BlockLimits::from_spec(MegaSpecId::REX6, env.gas_limit)),
    );

    assert_eq!(default, rex);
    assert!(!default[0].status());
    assert!(rex6[0].status());
}

#[test]
fn test_replay_block_leaves_the_inspector_untouched_from_the_executed_count() {
    let txs = transactions();
    let expected = stepwise(envs(), &txs[..2], false, NoOpInspector);
    let options = ReplayOptions::default().with_stop_at(2);

    let (replayed, _) = replay_block_with_inspector(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &options,
        2,
        StepCounter::default(),
    )
    .unwrap();

    assert_eq!(replayed.receipts, expected.receipts);
    assert_eq!(replayed.inspector, StepCounter(0));
}

#[test]
fn test_replay_block_reports_a_block_limit_rejection() {
    // The second transaction asks for more gas than the per-transaction limit allows.
    let txs = vec![transaction(0, 1_000_000), transaction(1, 2_000_000)];
    let limits = block_limits().with_tx_gas_limit(1_500_000);

    let mut state = State::builder().with_database(database()).with_bundle_update().build();
    let env = env();
    let factory = MegaBlockExecutorFactory::new(
        chain(),
        MegaEvmFactory::new().with_external_env_factory(envs()),
        OpAlloyReceiptBuilder::default(),
    );
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        limits,
    );
    let mut executor =
        factory.create_executor(&mut state, ctx, reference_evm_env(&env, MegaSpecId::REX6));
    executor.apply_pre_execution_changes().unwrap();
    executor.execute_transaction(&txs[0]).unwrap();
    let expected = executor.execute_transaction(&txs[1]).unwrap_err();

    let options = ReplayOptions::default().with_block_limits(limits);
    let err = replay_block(&env, &chain(), database(), ext_envs(), &txs, &options).unwrap_err();

    let ReplayBlockError::Execution(err) = err else {
        panic!("expected an execution error: {err}")
    };
    assert_eq!(err.to_string(), expected.to_string());
    assert!(err.to_string().contains("1500000"), "{err}");
}

#[test]
fn test_build_block_enforces_the_given_block_limits() {
    let txs = vec![transaction(0, 1_000_000), transaction(1, 2_000_000)];
    let build = |options: &BuildOptions| {
        build_block(
            &env(),
            &chain(),
            database(),
            ext_envs(),
            &txs,
            options,
            &mut FixedCommitment {
                withdrawals_root: Some(MESSAGE_PASSER_ROOT),
                ..Default::default()
            },
        )
    };

    let (built, _) = build(&build_options()).unwrap();
    let err =
        build(&build_options().with_block_limits(block_limits().with_tx_gas_limit(1_500_000)))
            .unwrap_err();

    assert_eq!(built.receipts.len(), 2);
    let BuildBlockError::Execution(err) = err else { panic!("expected an execution error: {err}") };
    assert!(err.to_string().contains("1500000"), "{err}");
}

#[test]
fn test_build_block_matches_stepwise_execution_and_header_assembly() {
    let txs = transactions();
    let expected = stepwise(envs(), &txs, true, NoOpInspector);
    let mut commitment =
        FixedCommitment { withdrawals_root: Some(MESSAGE_PASSER_ROOT), ..Default::default() };

    let (built, mut state) = build_block(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &build_options(),
        &mut commitment,
    )
    .unwrap();

    assert_eq!(built.receipts, expected.receipts);
    assert_eq!(built.header, expected_header(&expected));
    assert_eq!(built.header.state_root, STATE_ROOT);
    assert_eq!(built.header.gas_used, expected.gas_used);
    assert_eq!(commitment.seen.as_ref(), Some(&expected.bundle));
    assert_eq!(state.take_bundle(), expected.bundle);
}

#[test]
fn test_build_block_requires_the_message_passer_root_from_isthmus() {
    let mut commitment = FixedCommitment::default();

    let err = build_block(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        transactions(),
        &build_options(),
        &mut commitment,
    )
    .unwrap_err();

    assert!(
        matches!(err, BuildBlockError::Header(HeaderAssemblyError::MissingWithdrawalsRoot)),
        "{err}"
    );
}

#[test]
fn test_build_block_on_state_matches_the_wrapper_and_feeds_the_callers_hook() {
    let txs = transactions();
    let mut commitment =
        FixedCommitment { withdrawals_root: Some(MESSAGE_PASSER_ROOT), ..Default::default() };
    let (expected, mut expected_state) = build_block(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &build_options(),
        &mut commitment,
    )
    .unwrap();

    let commits = Arc::new(AtomicUsize::new(0));
    let hook_commits = Arc::clone(&commits);
    let mut state = State::builder().with_database(database()).with_bundle_update().build();
    state.set_state_hook(Some(Box::new(move |_: &EvmState| {
        hook_commits.fetch_add(1, Ordering::Relaxed);
    })));
    let mut commitment =
        FixedCommitment { withdrawals_root: Some(MESSAGE_PASSER_ROOT), ..Default::default() };
    let built = build_block_on_state(
        &env(),
        &chain(),
        &mut state,
        BundleRetention::Reverts,
        ext_envs(),
        &txs,
        &build_options(),
        &mut commitment,
    )
    .unwrap();

    assert_eq!(built, expected);
    assert_eq!(state.take_bundle(), expected_state.take_bundle());
    assert!(commits.load(Ordering::Relaxed) > txs.len(), "every commit reaches the hook");
}

#[test]
fn test_build_block_on_state_rejects_a_state_without_bundle_updates() {
    let mut state = State::builder().with_database(database()).build();

    let err = build_block_on_state(
        &env(),
        &chain(),
        &mut state,
        BundleRetention::Reverts,
        ext_envs(),
        transactions(),
        &build_options(),
        &mut FixedCommitment::default(),
    )
    .unwrap_err();

    assert!(matches!(err, BuildBlockError::StateWithoutBundleUpdate), "{err}");
}

#[test]
fn test_build_block_on_state_rejects_a_state_that_already_holds_changes() {
    let build_on = |state: &mut State<MemoryDatabase>| {
        build_block_on_state(
            &env(),
            &chain(),
            state,
            BundleRetention::Reverts,
            ext_envs(),
            transactions(),
            &build_options(),
            &mut FixedCommitment {
                withdrawals_root: Some(MESSAGE_PASSER_ROOT),
                ..Default::default()
            },
        )
    };

    let mut merged = State::builder().with_database(database()).with_bundle_update().build();
    build_on(&mut merged).unwrap();
    let err = build_on(&mut merged).unwrap_err();
    assert!(matches!(err, BuildBlockError::StateNotEmpty), "{err}");

    let mut unmerged = State::builder().with_database(database()).with_bundle_update().build();
    replay_block_on_state(
        &env(),
        &chain(),
        &mut unmerged,
        None,
        ext_envs(),
        transactions(),
        &options(None),
    )
    .unwrap();
    let err = build_on(&mut unmerged).unwrap_err();
    assert!(matches!(err, BuildBlockError::StateNotEmpty), "{err}");

    let mut with_code = State::builder().with_database(database()).with_bundle_update().build();
    with_code.bundle_state.contracts.insert(B256::repeat_byte(0x77), Bytecode::default());
    let err = build_on(&mut with_code).unwrap_err();
    assert!(matches!(err, BuildBlockError::StateNotEmpty), "{err}");

    // A merged block without changes leaves a revert entry, and no account.
    let mut with_revert = State::builder().with_database(database()).with_bundle_update().build();
    with_revert.merge_transitions(BundleRetention::Reverts);
    assert!(with_revert.bundle_state.is_empty());
    let err = build_on(&mut with_revert).unwrap_err();
    assert!(matches!(err, BuildBlockError::StateNotEmpty), "{err}");
}

#[test]
fn test_build_block_on_state_builds_consecutive_blocks_on_one_state() {
    let first = env();
    let mut second = env();
    second.number += 1;
    second.timestamp += 1;
    let build_on = |state: &mut State<MemoryDatabase>, env: &DerivedBlockEnv, first_nonce: u64| {
        let txs: Vec<_> =
            (first_nonce..first_nonce + 3).map(|n| transaction(n, 1_000_000)).collect();
        build_block_on_state(
            env,
            &chain(),
            state,
            BundleRetention::Reverts,
            envs().external_envs(env.number),
            &txs,
            &build_options(),
            &mut FixedCommitment {
                withdrawals_root: Some(MESSAGE_PASSER_ROOT),
                ..Default::default()
            },
        )
    };
    let mut state = State::builder().with_database(database()).with_bundle_update().build();

    let first_block = build_on(&mut state, &first, 0).unwrap();
    state.take_bundle();
    second.parent_hash = first_block.header.hash_slow();
    let second_block = build_on(&mut state, &second, 3).unwrap();
    let bundle = state.take_bundle();

    assert_eq!(second_block.receipts.len(), 3);
    assert!(second_block.receipts.iter().all(|receipt| receipt.status()));
    let counter = bundle.account(&CONTRACT).unwrap().storage.get(&U256::ZERO).unwrap();
    assert_eq!(counter.previous_or_original_value, U256::from(3));
    assert_eq!(counter.present_value, U256::from(6));
    assert_eq!(bundle.account(&CALLER).unwrap().info.as_ref().unwrap().nonce, 6);
}

/// A chain forced to one spec runs a block through the entry points once the environment, derived
/// from the unforced chain, carries the forced chain's fork; the default limits follow it.
#[test]
fn test_replay_block_runs_a_fixed_spec_once_the_env_carries_its_fork() {
    let txs = transactions();
    let fixed = chain().with_fixed_spec(MegaSpecId::REX4);
    let unforced = env();
    assert_eq!(build_evm_env(&unforced).cfg_env.spec, MegaSpecId::REX6);

    let err =
        replay_block(&unforced, &fixed, database(), ext_envs(), &txs, &options(None)).unwrap_err();
    assert!(
        matches!(err, ReplayBlockError::Config(ExecutorConfigError::SpecMismatch { .. })),
        "{err}"
    );

    let mut forced = unforced;
    forced.active_hardfork = fixed.hardfork(forced.timestamp);
    let (replayed, _) =
        replay_block(&forced, &fixed, database(), ext_envs(), &txs, &options(None)).unwrap();
    let explicit = ReplayOptions::default()
        .with_block_limits(BlockLimits::from_spec(MegaSpecId::REX4, forced.gas_limit));
    let (expected, _) =
        replay_block(&forced, &fixed, database(), ext_envs(), &txs, &explicit).unwrap();

    assert_eq!(build_evm_env(&forced).cfg_env.spec, MegaSpecId::REX4);
    assert_eq!(replayed.receipts.len(), 3);
    assert_eq!(replayed.receipts, expected.receipts);
    assert_eq!(replayed.gas_used, expected.gas_used);
}

#[test]
fn test_replay_block_on_state_without_retention_leaves_the_transitions_to_the_caller() {
    let txs = transactions();
    let (expected, mut expected_state) =
        replay_block(&env(), &chain(), database(), ext_envs(), &txs, &options(None)).unwrap();

    let mut state = State::builder().with_database(database()).with_bundle_update().build();
    let replayed =
        replay_block_on_state(&env(), &chain(), &mut state, None, ext_envs(), &txs, &options(None))
            .unwrap();

    assert_eq!(replayed.receipts, expected.receipts);
    assert!(state.bundle_state.is_empty());
    state.merge_transitions(BundleRetention::Reverts);
    assert_eq!(state.take_bundle(), expected_state.take_bundle());
}

#[test]
fn test_entry_points_reject_an_environment_for_another_chain() {
    let mut env = env();
    env.chain_id = CHAIN_ID + 1;
    let expected = ExecutorConfigError::ChainIdMismatch { env: CHAIN_ID + 1, chain: CHAIN_ID };

    let replayed =
        replay_block(&env, &chain(), database(), ext_envs(), transactions(), &options(None));
    let built = build_block(
        &env,
        &chain(),
        database(),
        ext_envs(),
        transactions(),
        &build_options(),
        &mut FixedCommitment::default(),
    );

    assert!(matches!(replayed, Err(ReplayBlockError::Config(ref err)) if *err == expected));
    assert!(matches!(built, Err(BuildBlockError::Config(ref err)) if *err == expected));
}

#[test]
fn test_entry_points_reject_limits_for_another_gas_limit() {
    let options =
        ReplayOptions::default().with_block_limits(block_limits().with_block_gas_limit(1));

    let err = replay_block(&env(), &chain(), database(), ext_envs(), transactions(), &options)
        .unwrap_err();

    let expected = ExecutorConfigError::BlockGasLimitMismatch { limits: 1, env: 30_000_000 };
    assert!(matches!(err, ReplayBlockError::Config(ref err) if *err == expected), "{err}");
}

#[test]
fn test_build_block_rejects_a_chain_without_isthmus_instead_of_panicking() {
    let mut chain = chain();
    chain.hardforks = chain.hardforks.with_op(OpHardfork::Isthmus, ForkCondition::Never);
    let env = derive_block_env_from_header(&header(), &chain).unwrap();

    let err = build_block(
        &env,
        &chain,
        database(),
        ext_envs(),
        transactions(),
        &build_options(),
        &mut FixedCommitment::default(),
    )
    .unwrap_err();

    assert!(matches!(err, BuildBlockError::Config(ExecutorConfigError::IsthmusInactive)), "{err}");
}

#[derive(Debug)]
struct TrieUnavailable;

impl fmt::Display for TrieUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("trie unavailable")
    }
}

impl std::error::Error for TrieUnavailable {}

struct FailingCommitment;

impl CommitmentEngine for FailingCommitment {
    type StateDiff = BundleState;
    type Error = TrieUnavailable;

    fn compute_roots(
        &mut self,
        _env: &DerivedBlockEnv,
        _state_diff: &BundleState,
    ) -> Result<CommitmentOutput, TrieUnavailable> {
        Err(TrieUnavailable)
    }
}

#[test]
fn test_build_block_reports_a_commitment_failure() {
    let err = build_block(
        &env(),
        &chain(),
        database(),
        ext_envs(),
        transactions(),
        &build_options(),
        &mut FailingCommitment,
    )
    .unwrap_err();

    assert!(matches!(err, BuildBlockError::Commitment(TrieUnavailable)), "{err}");
}

#[test]
fn test_execute_single_tx_after_replay_matches_the_in_block_run_on_rex6() {
    let txs = transactions();
    let env = env();

    let mut state = State::builder().with_database(database()).with_bundle_update().build();
    let factory = MegaBlockExecutorFactory::new(
        chain(),
        MegaEvmFactory::new().with_external_env_factory(envs()),
        OpAlloyReceiptBuilder::default(),
    );
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        block_limits(),
    );
    let mut executor =
        factory.create_executor(&mut state, ctx, reference_evm_env(&env, MegaSpecId::REX6));
    executor.apply_pre_execution_changes().unwrap();
    executor.execute_transaction(&txs[0]).unwrap();
    let expected = executor.run_transaction(&txs[1]).unwrap().inner;

    let (_, mut state) = replay_block(
        &env,
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &ReplayOptions::default().with_stop_at(1),
    )
    .unwrap();
    let tx = MegaTransaction::from_recovered_tx(txs[1].inner(), txs[1].signer());
    let single = execute_single_tx(
        &env,
        &mut state,
        ext_envs(),
        single_tx_limits(&env),
        tx,
        StepCounter::default(),
    )
    .unwrap();

    assert!(single.outcome.result_and_state.result.is_success());
    assert_eq!(single.outcome.result_and_state, expected.result_and_state);
    assert_eq!(single.outcome.data_size, expected.data_size);
    assert_eq!(single.outcome.kv_updates, expected.kv_updates);
    assert_eq!(single.outcome.compute_gas_used, expected.compute_gas_used);
    assert_eq!(single.outcome.state_growth_used, expected.state_growth_used);
    assert_ne!(single.inspector, StepCounter(0));
}

#[test]
fn test_execute_single_tx_runs_under_the_given_limits() {
    let txs = transactions();
    let env = env();
    let (_, mut state) = replay_block(
        &env,
        &chain(),
        database(),
        ext_envs(),
        &txs,
        &ReplayOptions::default().with_stop_at(1),
    )
    .unwrap();
    let run = |state: &mut State<MemoryDatabase>, limits| {
        let tx = MegaTransaction::from_recovered_tx(txs[1].inner(), txs[1].signer());
        execute_single_tx(&env, state, ext_envs(), limits, tx, NoOpInspector).unwrap().outcome
    };

    let unlimited = run(&mut state, single_tx_limits(&env));
    let limited = run(&mut state, single_tx_limits(&env).with_tx_kv_updates_limit(0));

    assert!(unlimited.result_and_state.result.is_success());
    assert!(!limited.result_and_state.result.is_success(), "{:?}", limited.result_and_state.result);
}

#[test]
fn test_execute_single_tx_resolves_the_system_address_from_the_registry() {
    // The registry names another system address, so a funded transaction from it to a contract
    // outside the system whitelist is rejected instead of running as an ordinary transaction.
    const SYSTEM_ADDRESS: Address = address!("3000000000000000000000000000000000000003");
    let database = || {
        let mut db = database();
        db.set_account_balance(SYSTEM_ADDRESS, U256::from(10u128.pow(18)));
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH_REX6,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE_REX6)),
                ..Default::default()
            },
        );
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SYSTEM_ADDRESS,
            SYSTEM_ADDRESS.into_word().into(),
        )
        .unwrap();
        db
    };
    let tx = transaction_from(SYSTEM_ADDRESS, 0, 1_000_000);
    let env = env();

    let mut state = State::builder().with_database(database()).with_bundle_update().build();
    let factory = MegaBlockExecutorFactory::new(
        chain(),
        MegaEvmFactory::new().with_external_env_factory(envs()),
        OpAlloyReceiptBuilder::default(),
    );
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        block_limits(),
    );
    let mut executor =
        factory.create_executor(&mut state, ctx, reference_evm_env(&env, MegaSpecId::REX6));
    executor.apply_pre_execution_changes().unwrap();
    let expected = executor.run_transaction(&tx).unwrap_err();

    let (_, mut state) = replay_block(
        &env,
        &chain(),
        database(),
        ext_envs(),
        [&tx],
        &ReplayOptions::default().with_stop_at(0),
    )
    .unwrap();
    let single = execute_single_tx(
        &env,
        &mut state,
        ext_envs(),
        single_tx_limits(&env),
        MegaTransaction::from_recovered_tx(tx.inner(), tx.signer()),
        NoOpInspector,
    )
    .unwrap_err();

    assert!(expected.to_string().contains("not in the whitelist"), "{expected}");
    let SingleTxError::Transaction(err) = single else { panic!("expected a rejection: {single}") };
    assert!(err.to_string().contains("not in the whitelist"), "{err}");

    // The caller keeps the database through the error and can run the next transaction on it.
    let next = transaction(0, 1_000_000);
    let after = execute_single_tx(
        &env,
        &mut state,
        ext_envs(),
        single_tx_limits(&env),
        MegaTransaction::from_recovered_tx(next.inner(), next.signer()),
        NoOpInspector,
    )
    .unwrap();
    assert!(after.outcome.result_and_state.result.is_success());
}

fn bundle_state(db: MemoryDatabase) -> State<MemoryDatabase> {
    State::builder().with_database(db).with_bundle_update().build()
}

fn call_tx(tx_nonce: u64, to: Address, gas_limit: u64, input: Bytes) -> Recovered<MegaTxEnvelope> {
    let tx = TxLegacy {
        chain_id: Some(CHAIN_ID),
        nonce: tx_nonce,
        gas_price: 2_000_000,
        gas_limit,
        to: TxKind::Call(to),
        value: U256::ZERO,
        input,
    };
    Recovered::new_unchecked(
        MegaTxEnvelope::Legacy(Signed::new_unhashed(tx, Signature::test_signature())),
        CALLER,
    )
}

fn finish_executor<'a, 'c, I>(
    mut executor: BlockExecutorFor<'a, 'c, MemoryDatabase, TestExternalEnvs<Infallible>, I>,
    txs: &[Recovered<MegaTxEnvelope>],
) -> (Vec<OpReceiptEnvelope>, u64, Vec<BucketId>, std::collections::BTreeMap<u64, B256>, I)
where
    I: Inspector<
        mega_evm::MegaContext<&'a mut State<MemoryDatabase>, TestExternalEnvs<Infallible>>,
    >,
{
    executor.apply_pre_execution_changes().unwrap();
    for tx in txs {
        executor.execute_transaction(tx).unwrap();
    }
    let (evm, result) = executor.finish().unwrap();
    let mut buckets = evm.get_accessed_bucket_ids();
    buckets.sort_unstable();
    let hashes = evm.get_accessed_block_hashes();
    (result.receipts, result.gas_used, buckets, hashes, evm.into_inner().inspector)
}

#[test]
fn test_replay_block_on_state_with_inspector_skips_prior_txs_and_matches_uninspected() {
    let (txs, env, chain) = (transactions(), env(), chain());
    let (expected, mut expected_state) =
        replay_block(&env, &chain, database(), ext_envs(), &txs, &ReplayOptions::default())
            .unwrap();
    let expected_bundle = expected_state.take_bundle();
    let run = |retention, inspect_from| {
        let mut s = bundle_state(database());
        let out = replay_block_on_state_with_inspector(
            &env,
            &chain,
            &mut s,
            retention,
            ext_envs(),
            &txs,
            &ReplayOptions::default(),
            inspect_from,
            StepCounter::default(),
        )
        .unwrap();
        (out, s)
    };

    let (all, mut all_state) = run(Some(BundleRetention::Reverts), 0);
    let (tail, mut tail_state) = run(None, 2);

    assert_eq!(
        (&all.receipts, all.gas_used, &all.accessed_bucket_ids, all_state.take_bundle()),
        (
            &expected.receipts,
            expected.gas_used,
            &expected.accessed_bucket_ids,
            expected_bundle.clone()
        )
    );
    assert_eq!(
        (&tail.receipts, tail.gas_used, &tail.accessed_bucket_ids),
        (&expected.receipts, expected.gas_used, &expected.accessed_bucket_ids)
    );
    assert!(tail_state.bundle_state.is_empty());
    tail_state.merge_transitions(BundleRetention::Reverts);
    assert_eq!(tail_state.take_bundle(), expected_bundle);
    assert!(tail.inspector.0 > 0 && all.inspector.0 == tail.inspector.0 * 3);
}

#[test]
fn test_new_block_executor_constructors_and_validation() {
    struct BorrowedStepCounter<'i>(&'i mut u64);
    impl<CTX: ContextTr> Inspector<CTX> for BorrowedStepCounter<'_> {
        fn step(&mut self, _: &mut Interpreter, _: &mut CTX) {
            *self.0 += 1;
        }
    }

    // Non-HRTB inspector tied to a single concrete `&'a mut State` lifetime.
    struct ConcreteLifetimeCounter<'a>(
        u64,
        std::marker::PhantomData<&'a mut State<MemoryDatabase>>,
    );
    impl<'a>
        Inspector<
            mega_evm::MegaContext<&'a mut State<MemoryDatabase>, TestExternalEnvs<Infallible>>,
        > for ConcreteLifetimeCounter<'a>
    {
        fn step(
            &mut self,
            _: &mut Interpreter,
            _: &mut mega_evm::MegaContext<
                &'a mut State<MemoryDatabase>,
                TestExternalEnvs<Infallible>,
            >,
        ) {
            self.0 += 1;
        }
    }

    let (txs, env, chain) = (transactions(), env(), chain());
    let (expected, mut expected_state) = replay_block_with_inspector(
        &env,
        &chain,
        database(),
        ext_envs(),
        &txs,
        &ReplayOptions::default(),
        0,
        StepCounter::default(),
    )
    .unwrap();
    let expected_bundle = expected_state.take_bundle();

    // 1. Plain constructor disables inspector (`inspect: false`), matches `replay_block`, and
    //    enforces explicit limits.
    let mut state = bundle_state(database());
    let exec = new_block_executor(&env, &chain, &mut state, ext_envs(), None).unwrap();
    assert!(format!("{:?}", exec.evm()).contains("inspect: false"));
    let (receipts, gas_used, buckets, _, _) = finish_executor(exec, &txs);
    state.merge_transitions(BundleRetention::Reverts);
    assert_eq!(
        (&receipts, gas_used, &buckets, state.take_bundle()),
        (
            &expected.receipts,
            expected.gas_used,
            &expected.accessed_bucket_ids,
            expected_bundle.clone()
        )
    );

    let mut lim_state = State::builder().with_database(database()).build();
    let lim = Some(block_limits().with_tx_gas_limit(500_000));
    let mut lim_exec = new_block_executor(&env, &chain, &mut lim_state, ext_envs(), lim).unwrap();
    lim_exec.apply_pre_execution_changes().unwrap();
    assert!(lim_exec.execute_transaction(&txs[0]).unwrap_err().to_string().contains("500000"));

    // 2. Inspected constructor enables inspector (`inspect: true`) for owned, borrowed, and
    //    concrete-lifetime inspectors.
    let mut state = bundle_state(database());
    let exec = new_block_executor_with_inspector(
        &env,
        &chain,
        &mut state,
        ext_envs(),
        None,
        StepCounter::default(),
    )
    .unwrap();
    assert!(format!("{:?}", exec.evm()).contains("inspect: true"));
    let (receipts, gas_used, _, _, inspector) = finish_executor(exec, &txs);
    state.merge_transitions(BundleRetention::Reverts);
    assert_eq!(
        (&receipts, gas_used, &inspector, state.take_bundle()),
        (&expected.receipts, expected.gas_used, &expected.inspector, expected_bundle)
    );

    let (mut state, mut borrowed_steps) = (bundle_state(database()), 0u64);
    let exec = new_block_executor_with_inspector(
        &env,
        &chain,
        &mut state,
        ext_envs(),
        None,
        BorrowedStepCounter(&mut borrowed_steps),
    )
    .unwrap();
    finish_executor(exec, &txs);
    assert_eq!(borrowed_steps, expected.inspector.0);

    let mut state = bundle_state(database());
    let exec = new_block_executor_with_inspector(
        &env,
        &chain,
        &mut state,
        ext_envs(),
        None,
        ConcreteLifetimeCounter(0, std::marker::PhantomData),
    )
    .unwrap();
    assert_eq!(finish_executor(exec, &txs).4 .0, expected.inspector.0);

    // 3. Both constructors validate chain ID, spec, gas limit, and required OP forks.
    let mut wrong_chain = env.clone();
    wrong_chain.chain_id = CHAIN_ID + 1;
    let mut no_isthmus = chain.clone();
    no_isthmus.hardforks = no_isthmus.hardforks.with_op(OpHardfork::Isthmus, ForkCondition::Never);
    for (e, c, lim, expected_err) in [
        (
            &wrong_chain,
            &chain,
            None,
            ExecutorConfigError::ChainIdMismatch { env: CHAIN_ID + 1, chain: CHAIN_ID },
        ),
        (
            &env,
            &chain.clone().with_fixed_spec(MegaSpecId::REX4),
            None,
            ExecutorConfigError::SpecMismatch { cfg: MegaSpecId::REX6, schedule: MegaSpecId::REX4 },
        ),
        (
            &env,
            &chain,
            Some(block_limits().with_block_gas_limit(1)),
            ExecutorConfigError::BlockGasLimitMismatch { limits: 1, env: env.gas_limit },
        ),
        (&env, &no_isthmus, None, ExecutorConfigError::IsthmusInactive),
    ] {
        let mut s = State::builder().with_database(database()).build();
        assert_eq!(new_block_executor(e, c, &mut s, ext_envs(), lim).unwrap_err(), expected_err);
        let mut s = State::builder().with_database(database()).build();
        assert_eq!(
            new_block_executor_with_inspector(
                e,
                c,
                &mut s,
                ext_envs(),
                lim,
                StepCounter::default()
            )
            .unwrap_err(),
            expected_err
        );
    }
}

#[test]
fn test_derived_block_env_spec_id_matches_chain_config() {
    const fn spec_of(env: &DerivedBlockEnv) -> MegaSpecId {
        env.spec_id()
    }
    const fn apply_stop_at(opts: ReplayOptions, stop_at: usize) -> ReplayOptions {
        opts.with_stop_at(stop_at)
    }
    assert_eq!(spec_of(&env()), MegaSpecId::REX6);
    assert_eq!(apply_stop_at(ReplayOptions::default(), 3).stop_at, Some(3));

    let mut e = env();
    e.active_hardfork = None;
    assert_eq!(e.spec_id(), MegaSpecId::EQUIVALENCE);
    for &fork in MegaHardfork::VARIANTS {
        e.active_hardfork = Some(fork);
        assert_eq!(e.spec_id(), hardfork_to_spec_id(fork), "{fork:?}");
    }

    for chain in [ChainConfig::mainnet(), ChainConfig::testnet()] {
        let mut timestamps = vec![0u64, u64::MAX];
        for &fork in MegaHardfork::VARIANTS {
            if let ForkCondition::Timestamp(ts) = chain.mega_fork_activation(fork) {
                timestamps.extend([ts.saturating_sub(1), ts, ts.saturating_add(1)]);
            }
        }
        for ts in timestamps {
            let derived =
                derive_block_env_from_header(&Header { timestamp: ts, ..header() }, &chain)
                    .unwrap();
            assert_eq!(derived.spec_id(), chain.spec_id(ts));
        }
    }
}

#[test]
fn test_replay_block_captures_sandbox_bucket_ids_and_accessed_block_hashes() {
    use alloy_primitives::hex;
    use alloy_sol_types::SolCall;
    use mega_evm::{
        sandbox::calculate_keyless_deploy_address, IKeylessDeploy, SaltEnv, KEYLESS_DEPLOY_ADDRESS,
    };
    use revm::bytecode::opcode::{BLOCKHASH, INVALID};

    const SANDBOX_SLOT: u64 = 0xdead_beef;
    const BLOCKHASH_READER: Address = address!("1000000000000000000000000000000000000099");
    const QUERIED_BLOCK: u64 = 999;
    let expected_hash = B256::repeat_byte(0xab);

    let init_code = BytecodeBuilder::default()
        .push_number(1u8)
        .push_number(SANDBOX_SLOT)
        .append(SSTORE)
        .append(INVALID)
        .build();
    let word = U256::from_be_bytes(hex!(
        "2222222222222222222222222222222222222222222222222222222222222222"
    ));
    let signed_keyless = Signed::new_unchecked(
        TxLegacy {
            nonce: 0,
            gas_price: 100_000_000_000,
            gas_limit: 1_000_000,
            to: TxKind::Create,
            value: U256::ZERO,
            input: init_code,
            chain_id: None,
        },
        Signature::new(word, word, false),
        B256::ZERO,
    );
    let mut keyless_rlp = Vec::new();
    signed_keyless.rlp_encode(&mut keyless_rlp);
    let deployed = calculate_keyless_deploy_address(signed_keyless.recover_signer().unwrap());
    let contract_bucket =
        <TestExternalEnvs<Infallible> as SaltEnv>::bucket_id_for_account(deployed);
    let slot_bucket = <TestExternalEnvs<Infallible> as SaltEnv>::bucket_id_for_slot(
        deployed,
        U256::from(SANDBOX_SLOT),
    );
    let keyless_calldata = IKeylessDeploy::keylessDeployCall {
        keylessDeploymentTransaction: Bytes::from(keyless_rlp),
        gasLimitOverride: U256::from(10_000_000u64),
    }
    .abi_encode();

    let make_db = || {
        let mut db = database();
        let code = BytecodeBuilder::default()
            .push_number(QUERIED_BLOCK as u16)
            .append(BLOCKHASH)
            .append(POP)
            .stop()
            .build();
        db.set_account_code(BLOCKHASH_READER, code);
        db.cache.block_hashes.insert(U256::from(QUERIED_BLOCK), expected_hash);
        db
    };
    let txs = vec![
        call_tx(0, KEYLESS_DEPLOY_ADDRESS, 5_000_000, Bytes::from(keyless_calldata)),
        call_tx(1, BLOCKHASH_READER, 5_000_000, Bytes::new()),
    ];
    let (env, chain) = (env(), chain());

    // Stepwise executor, uninspected replay, and concrete-`Ext` inspected replay all capture the
    // exact same sorted, deduplicated sandbox buckets and block hashes.
    let mut plain_state = bundle_state(make_db());
    let plain_buckets = finish_executor(
        new_block_executor(&env, &chain, &mut plain_state, ext_envs(), None).unwrap(),
        &txs,
    )
    .2;

    let mut replay_state = bundle_state(make_db());
    let outcome = replay_block_on_state(
        &env,
        &chain,
        &mut replay_state,
        Some(BundleRetention::Reverts),
        ext_envs(),
        &txs,
        &ReplayOptions::default(),
    )
    .unwrap();
    assert!(outcome.receipts[1].status());
    assert!(outcome.accessed_bucket_ids.contains(&contract_bucket));
    assert!(outcome.accessed_bucket_ids.contains(&slot_bucket));
    assert_eq!(outcome.accessed_bucket_ids, plain_buckets);
    assert!(outcome.accessed_bucket_ids.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(outcome.accessed_block_hashes.len(), 1);
    assert_eq!(outcome.accessed_block_hashes.get(&QUERIED_BLOCK), Some(&expected_hash));

    #[derive(Default)]
    struct ConcreteExtInspector(usize);
    impl<'a, DB: alloy_evm::Database>
        Inspector<mega_evm::MegaContext<&'a mut State<DB>, TestExternalEnvs<Infallible>>>
        for ConcreteExtInspector
    {
        fn step(
            &mut self,
            _: &mut Interpreter,
            _: &mut mega_evm::MegaContext<&'a mut State<DB>, TestExternalEnvs<Infallible>>,
        ) {
            self.0 += 1;
        }
    }
    let (inspected, _) = replay_block_with_inspector(
        &env,
        &chain,
        make_db(),
        ext_envs(),
        &txs,
        &ReplayOptions::default(),
        0,
        ConcreteExtInspector::default(),
    )
    .unwrap();
    assert_eq!(
        (&inspected.accessed_bucket_ids, &inspected.accessed_block_hashes),
        (&outcome.accessed_bucket_ids, &outcome.accessed_block_hashes)
    );
    assert!(inspected.inspector.0 > 0);

    // Reusing `&mut State` keeps `state.block_hashes` across blocks until explicitly cleared.
    let replay_next = |state: &mut State<MemoryDatabase>, offset: u64, tx_nonce: u64| {
        let next_env = derive_block_env_from_header(
            &Header { number: env.number + offset, timestamp: env.timestamp + offset, ..header() },
            &chain,
        )
        .unwrap();
        replay_block_on_state(
            &next_env,
            &chain,
            state,
            Some(BundleRetention::Reverts),
            envs().external_envs(next_env.number),
            &[call_tx(tx_nonce, CONTRACT, 5_000_000, Bytes::new())],
            &ReplayOptions::default(),
        )
        .unwrap()
    };
    assert_eq!(
        replay_next(&mut replay_state, 1, 2).accessed_block_hashes.get(&QUERIED_BLOCK),
        Some(&expected_hash)
    );
    replay_state.block_hashes = Default::default();
    assert!(replay_next(&mut replay_state, 2, 3).accessed_block_hashes.is_empty());
}

#[test]
fn test_execute_block_unbounded_vs_finite_encode_and_da_limits_equivalence() {
    use alloy_consensus::Sealed;
    use op_alloy_consensus::TxDeposit;

    const DEPOSITOR: Address = address!("3000000000000000000000000000000000000003");
    let deposit_tx = Recovered::new_unchecked(
        MegaTxEnvelope::Deposit(Sealed::new(TxDeposit {
            source_hash: B256::repeat_byte(0x01),
            from: DEPOSITOR,
            to: TxKind::Call(CONTRACT),
            mint: 10u128.pow(18),
            value: U256::ZERO,
            gas_limit: 500_000,
            is_system_transaction: false,
            input: Bytes::new(),
        })),
        DEPOSITOR,
    );
    let txs = vec![
        deposit_tx,
        call_tx(0, CONTRACT, 1_000_000, Bytes::from_static(&[0xde, 0xad, 0xbe, 0xef])),
        call_tx(1, CONTRACT, 1_000_000, Bytes::from(vec![0x42u8; 256])),
    ];
    let (env, chain) = (env(), chain());
    let base_limits = BlockLimits::from_spec(env.spec_id(), env.gas_limit);
    let run_replay = |slice: &[Recovered<MegaTxEnvelope>], lim: Option<BlockLimits>| {
        let mut opts = ReplayOptions::default();
        if let Some(l) = lim {
            opts = opts.with_block_limits(l);
        }
        replay_block(&env, &chain, database(), ext_envs(), slice, &opts)
    };
    let run_build = |lim: Option<BlockLimits>| {
        let mut opts = BuildOptions::default();
        if let Some(l) = lim {
            opts = opts.with_block_limits(l);
        }
        let mut c =
            FixedCommitment { withdrawals_root: Some(MESSAGE_PASSER_ROOT), ..Default::default() };
        build_block(&env, &chain, database(), ext_envs(), &txs, &opts, &mut c)
    };

    // 1. Unbounded vs finite encode/DA limits match across replay, stepwise, and build.
    let (unbounded, mut unbounded_state) = run_replay(&txs, None).unwrap();
    let unbounded_bundle = unbounded_state.take_bundle();
    let all_finite = base_limits
        .with_tx_encode_size_limit(100_000)
        .with_block_txs_encode_size_limit(1_000_000)
        .with_tx_da_size_limit(100_000)
        .with_block_da_size_limit(1_000_000);
    for lim in [
        all_finite,
        base_limits.with_tx_encode_size_limit(100_000).with_block_txs_encode_size_limit(1_000_000),
        base_limits.with_tx_da_size_limit(100_000).with_block_da_size_limit(1_000_000),
    ] {
        let (finite, mut state) = run_replay(&txs, Some(lim)).unwrap();
        assert_eq!((finite, state.take_bundle()), (unbounded.clone(), unbounded_bundle.clone()));
    }

    let mut sw_state = bundle_state(database());
    let (receipts, gas_used, buckets, hashes, _) = finish_executor(
        new_block_executor(&env, &chain, &mut sw_state, ext_envs(), None).unwrap(),
        &txs,
    );
    sw_state.merge_transitions(BundleRetention::Reverts);
    assert_eq!(
        (receipts, gas_used, buckets, hashes, sw_state.take_bundle()),
        (
            unbounded.receipts,
            unbounded.gas_used,
            unbounded.accessed_bucket_ids,
            unbounded.accessed_block_hashes,
            unbounded_bundle,
        )
    );

    let (built_u, mut bu_state) = run_build(None).unwrap();
    let (built_f, mut bf_state) = run_build(Some(all_finite)).unwrap();
    assert_eq!((built_u, bu_state.take_bundle()), (built_f, bf_state.take_bundle()));

    // 2. Tight individual tx- and block-level DA and encode limits reject oversized txs in both
    //    replay and build, while deposits stay exempt from DA limits.
    for (lim, expected_msg, deposit_ok) in [
        (base_limits.with_tx_da_size_limit(1), "data availability size limit exceeded", true),
        (base_limits.with_block_da_size_limit(1), "data availability size limit exceeded", true),
        (base_limits.with_tx_encode_size_limit(1), "encode size limit exceeded", false),
        (base_limits.with_block_txs_encode_size_limit(1), "encode size limit exceeded", false),
    ] {
        if deposit_ok {
            assert_eq!(run_replay(&txs[..1], Some(lim)).unwrap().0.receipts.len(), 1);
        }
        assert!(run_replay(&txs, Some(lim)).unwrap_err().to_string().contains(expected_msg));
        assert!(run_build(Some(lim)).unwrap_err().to_string().contains(expected_msg));
    }

    // 3. EVM validation failure reports the transaction's hash via `tx.tx_hash`.
    let bad_nonce = call_tx(99, CONTRACT, 100_000, Bytes::new());
    let expected_hash = bad_nonce.inner().tx_hash();
    let err = run_replay(&[bad_nonce], None).unwrap_err();
    assert!(matches!(
        err,
        ReplayBlockError::Execution(alloy_evm::block::BlockExecutionError::Validation(
            alloy_evm::block::BlockValidationError::InvalidTx { hash, .. }
        )) if hash == expected_hash
    ));
}
