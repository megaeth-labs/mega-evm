#![allow(clippy::doc_markdown)]
//! End-to-end tests for REX5 pre-block system call result handling.
//!
//! Under `MegaSpecId::REX5`, a non-`Success` result from the EIP-2935 or
//! EIP-4788 pre-block system call must reject the block before any state
//! delta is committed or observed by the on-state hook. Pre-REX5 chains
//! keep their existing accept-and-commit-empty behavior.

use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

use alloy_evm::{
    block::{BlockExecutor, BlockValidationError, OnStateHook},
    Evm, EvmEnv,
};
use alloy_hardforks::{EthereumHardfork, ForkCondition};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{Address, Bytes, B256, U256};
use mega_evm::{
    test_utils::{ErrorInjectingDatabase, MemoryDatabase},
    BucketHasher, BucketId, MegaEvmFactory, MegaSpecId, TestExternalEnvs,
};
use mega_executor::{BlockLimits, MegaBlockExecutionCtx, MegaBlockExecutorFactory};
use mega_hardforks::{MegaHardfork, MegaHardforkConfig, SequencerRegistryConfig};
use revm::{
    context::BlockEnv,
    database::{Database as _, State},
    state::{AccountInfo, Bytecode, EvmState},
};

const ACTIVATION_BLOCK: u64 = 1000;

/// Bucket that every SALT lookup is routed to under [`SingleBucketHasher`].
const HEAVY_BUCKET_ID: BucketId = 100_000;
/// Capacity = 100,000 × `MIN_BUCKET_SIZE` (256). Yields a 100,000× multiplier,
/// so each zero→nonzero `SSTORE` charges ≈ 2G of dynamic storage gas. EIP-2935
/// performs at least one such write per pre-block call, which exceeds the
/// REX5 `max(block.gas_limit, SYSTEM_CALL_GAS_LIMIT_FLOOR)` budget for any
/// reasonable block gas limit and forces a Halt.
const HEAVY_BUCKET_CAPACITY: u64 = 25_600_000;
/// Capacity = 5000 × `MIN_BUCKET_SIZE` (256). Yields a 5000× multiplier, so
/// each zero→nonzero `SSTORE` charges ≈ 100M of dynamic storage gas — above
/// revm's upstream-fixed 30M default but inside the REX5 block-aware budget
/// at [`BLOCK_GAS_LIMIT`]. Used to demonstrate that the REX5 gas-limit floor
/// unlocks pre-block writes that would have OOG'd under the 30M default.
const MEDIUM_BUCKET_CAPACITY: u64 = 1_280_000;
const BLOCK_GAS_LIMIT: u64 = 250_000_000;

const BOOTSTRAP_SEQUENCER: Address =
    alloy_primitives::address!("4000000000000000000000000000000000000004");
const BOOTSTRAP_ADMIN: Address =
    alloy_primitives::address!("5000000000000000000000000000000000000005");

/// Routes every account / slot to a single bucket so the heavy capacity bites
/// every `SSTORE` performed by the pre-block helpers, regardless of the slot.
#[derive(Debug, Clone, Copy)]
struct SingleBucketHasher;

impl BucketHasher for SingleBucketHasher {
    fn bucket_id(_key: &[u8]) -> BucketId {
        HEAVY_BUCKET_ID
    }
}

fn sequencer_registry_config() -> SequencerRegistryConfig {
    SequencerRegistryConfig::new(BOOTSTRAP_SEQUENCER, BOOTSTRAP_ADMIN).unwrap()
}

fn create_evm_env(spec: MegaSpecId, gas_limit: u64) -> EvmEnv<MegaSpecId> {
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = spec;
    let block_env = BlockEnv {
        number: U256::from(ACTIVATION_BLOCK),
        timestamp: U256::from(1_800_000_000),
        gas_limit,
        ..Default::default()
    };
    EvmEnv::new(cfg_env, block_env)
}

fn rex5_chain_spec() -> MegaHardforkConfig {
    MegaHardforkConfig::default()
        .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(0))
        .with_sequencer_registry(sequencer_registry_config())
}

fn rex4_chain_spec() -> MegaHardforkConfig {
    // Activate up to Rex4 only — Rex5 stays at `ForkCondition::Never`, so the
    // activated-spec floor stays below REX5 and the Rex5 fail-closed check is
    // skipped. Sequencer registry is not needed because its deploy is gated
    // on the same floor.
    MegaHardforkConfig::default().with_mega(MegaHardfork::Rex4, ForkCondition::Timestamp(0))
}

fn install_eip2935_history_storage(db: &mut MemoryDatabase) {
    let bytecode = Bytecode::new_raw(alloy_eips::eip2935::HISTORY_STORAGE_CODE.clone());
    db.insert_account_info(
        alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS,
        AccountInfo { code_hash: bytecode.hash_slow(), code: Some(bytecode), ..Default::default() },
    );
}

fn install_eip4788_beacon_roots(db: &mut MemoryDatabase) {
    let bytecode = Bytecode::new_raw(alloy_eips::eip4788::BEACON_ROOTS_CODE.clone());
    db.insert_account_info(
        alloy_eips::eip4788::BEACON_ROOTS_ADDRESS,
        AccountInfo { code_hash: bytecode.hash_slow(), code: Some(bytecode), ..Default::default() },
    );
}

fn heavy_external_envs() -> TestExternalEnvs<Infallible, SingleBucketHasher> {
    TestExternalEnvs::<Infallible, SingleBucketHasher>::new()
        .with_bucket_capacity(HEAVY_BUCKET_ID, HEAVY_BUCKET_CAPACITY)
}

fn medium_external_envs() -> TestExternalEnvs<Infallible, SingleBucketHasher> {
    TestExternalEnvs::<Infallible, SingleBucketHasher>::new()
        .with_bucket_capacity(HEAVY_BUCKET_ID, MEDIUM_BUCKET_CAPACITY)
}

fn light_external_envs() -> TestExternalEnvs<Infallible, SingleBucketHasher> {
    // Default capacity for the heavy bucket → 1× multiplier, normal gas cost.
    TestExternalEnvs::<Infallible, SingleBucketHasher>::new()
}

/// Recording state hook that captures every `EvmState` delta the block executor
/// commits, so a test can assert that a failed pre-block call's state delta did
/// NOT enter the witness path.
///
/// The commit hook no longer carries a `StateChangeSource` label, so a pre-block
/// call is identified by the system-contract address its delta touches:
/// `HISTORY_STORAGE_ADDRESS` for EIP-2935 and `BEACON_ROOTS_ADDRESS` for EIP-4788.
#[derive(Debug, Default, Clone)]
struct RecordingStateHook {
    events: Arc<Mutex<Vec<EvmState>>>,
}

impl OnStateHook for RecordingStateHook {
    fn on_state(&mut self, state: &EvmState) {
        self.events.lock().unwrap().push(state.clone());
    }
}

/// Whether any recorded delta changed the state of `address`.
fn touched(recorded: &[EvmState], address: Address) -> bool {
    recorded.iter().any(|state| state.contains_key(&address))
}

/// Every address that appears in a recorded delta, for assertion messages.
fn recorded_addresses(recorded: &[EvmState]) -> Vec<Address> {
    recorded.iter().flat_map(|state| state.keys().copied()).collect()
}

/// Block setup with parent_hash = nonzero (so EIP-2935 actually runs the
/// SSTORE) and parent_beacon_block_root = nonzero. The non-genesis block
/// number means the helpers don't take the genesis-skip early-return.
fn block_ctx() -> MegaBlockExecutionCtx {
    MegaBlockExecutionCtx::new(
        B256::from([0x29; 32]),       // parent_hash
        Some(B256::from([0x47; 32])), // parent_beacon_block_root
        Bytes::new(),
        BlockLimits::no_limits(),
    )
}

/// Heavy SALT makes the EIP-2935 history-storage SSTORE OOG inside the
/// REX5 `max(block.gas_limit, SYSTEM_CALL_GAS_LIMIT_FLOOR)` budget. Under
/// REX5+, the block executor must reject the block, and the failed call's
/// state delta must not reach the on-state hook.
#[test]
fn test_rex5_block_rejected_when_blockhashes_pre_block_call_halts() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(heavy_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    // Recording state hook so we can also pin the witness-path invariant. The hook lives on
    // the `State` database and fires from `DatabaseCommit::commit`, so install it before the
    // executor takes its `&mut` borrow.
    let recorder = RecordingStateHook::default();
    let events = recorder.events.clone();
    state.set_state_hook(Some(Box::new(recorder)));

    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    let err = executor
        .apply_pre_execution_changes()
        .expect_err("REX5 must reject a halted EIP-2935 pre-block system call");

    let validation_err = match &err {
        alloy_evm::block::BlockExecutionError::Validation(v) => v,
        other => panic!("Expected Validation error, got: {other:?}"),
    };
    assert!(
        matches!(validation_err, BlockValidationError::BlockHashContractCall { .. }),
        "Expected BlockHashContractCall, got: {validation_err:?}"
    );

    // The failed pre-block call's state delta must not reach the on-state hook.
    let recorded = events.lock().unwrap();
    let saw_block_hashes = touched(&recorded, alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS);
    assert!(
        !saw_block_hashes,
        "Failed EIP-2935 pre-block call's state delta must NOT enter the on-state \
         witness path; recorded addresses: {:?}",
        recorded_addresses(&recorded)
    );
}

/// Symmetric to `..._blockhashes_...`: heavy SALT makes the EIP-4788
/// beacon-roots SSTORE OOG; REX5+ must reject the block.
#[test]
fn test_rex5_block_rejected_when_beacon_root_pre_block_call_halts() {
    let mut db = MemoryDatabase::default();
    // No EIP-2935 bytecode → its system call returns Ok(Success) trivially.
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(heavy_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    let err = executor
        .apply_pre_execution_changes()
        .expect_err("REX5 must reject a halted EIP-4788 pre-block system call");

    let validation_err = match &err {
        alloy_evm::block::BlockExecutionError::Validation(v) => v,
        other => panic!("Expected Validation error, got: {other:?}"),
    };
    assert!(
        matches!(validation_err, BlockValidationError::BeaconRootContractCall { .. }),
        "Expected BeaconRootContractCall, got: {validation_err:?}"
    );
}

/// Same heavy-SALT scenario under a Rex4 chain spec: pre-REX5 keeps its
/// existing accept-and-commit-empty behavior so historical replay is
/// byte-for-byte deterministic.
#[test]
fn test_pre_rex5_preserves_silent_pre_block_call_failure() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(heavy_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex4_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX4, BLOCK_GAS_LIMIT),
    );

    executor
        .apply_pre_execution_changes()
        .expect("pre-REX5 must accept a halted pre-block system call");

    // The OOG'd SSTORE never wrote the parent hash to the ring-buffer slot the
    // contract targets, `(block.number - 1) % 8191`.
    let storage_after = executor
        .evm_mut()
        .db_mut()
        .storage(
            alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS,
            U256::from((ACTIVATION_BLOCK - 1) % 8191),
        )
        .unwrap();
    let parent_hash_word = U256::from_be_bytes(B256::from([0x29; 32]).0);
    assert_ne!(
        storage_after, parent_hash_word,
        "history-storage slot 0 must not contain the parent hash; the SSTORE OOG'd",
    );
}

/// The counterpart to `test_rex5_block_aware_budget_accepts_pre_block_call_above_30m`: on a
/// pre-REX5 chain the same ≈100M-per-SSTORE costs must still OOG, because pre-REX5 keeps
/// revm's upstream-fixed 30M budget for replay parity. The budget selection must follow the
/// `REX5` spec exactly — a gate at any earlier spec would run these historical blocks with
/// the block-aware budget and commit writes that mainnet history does not contain. The block
/// is still accepted (no fail-closed pre-REX5), but neither contract's slot may be written.
#[test]
fn test_pre_rex5_keeps_upstream_30m_budget_for_pre_block_calls() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(medium_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex4_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX4, BLOCK_GAS_LIMIT),
    );

    executor
        .apply_pre_execution_changes()
        .expect("pre-REX5 must accept the halted pre-block system calls");

    // EIP-2935: the ≈100M SSTORE OOG'd inside the 30M budget, so the ring-buffer slot the
    // contract writes the parent hash to — `(block.number - 1) % 8191` — must stay empty.
    let history_slot = executor
        .evm_mut()
        .db_mut()
        .storage(
            alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS,
            U256::from((ACTIVATION_BLOCK - 1) % 8191),
        )
        .unwrap();
    assert_ne!(
        history_slot,
        U256::from_be_bytes(B256::from([0x29; 32]).0),
        "EIP-2935 must stay on the 30M budget pre-REX5, so the ≈100M write cannot land",
    );

    // EIP-4788: same for the beacon-roots timestamp slot (the contract's ring buffer keys
    // slots by `timestamp % 8191`).
    let timestamp_slot = U256::from(1_800_000_000u64 % 8191);
    let stored_timestamp = executor
        .evm_mut()
        .db_mut()
        .storage(alloy_eips::eip4788::BEACON_ROOTS_ADDRESS, timestamp_slot)
        .unwrap();
    assert_ne!(
        stored_timestamp,
        U256::from(1_800_000_000u64),
        "EIP-4788 must stay on the 30M budget pre-REX5, so the ≈100M writes cannot land",
    );
}

/// Medium SALT makes each EIP-2935 / EIP-4788 SSTORE cost ≈ 100M of
/// dynamic storage gas — above revm's upstream-fixed 30M default but
/// within the REX5 `max(block.gas_limit, SYSTEM_CALL_GAS_LIMIT_FLOOR)`
/// budget at [`BLOCK_GAS_LIMIT`]. Asserts the block-aware budget unlocks
/// pre-block writes that would have OOG'd under the upstream default,
/// so both pre-block calls succeed and reach the on-state hook.
#[test]
fn test_rex5_block_aware_budget_accepts_pre_block_call_above_30m() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(medium_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let recorder = RecordingStateHook::default();
    let events = recorder.events.clone();
    state.set_state_hook(Some(Box::new(recorder)));

    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    executor
        .apply_pre_execution_changes()
        .expect("REX5 block-aware budget must accept pre-block SSTORE costs above the 30M floor");

    let recorded = events.lock().unwrap();
    let saw_block_hashes = touched(&recorded, alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS);
    let saw_beacon_root = touched(&recorded, alloy_eips::eip4788::BEACON_ROOTS_ADDRESS);
    assert!(
        saw_block_hashes,
        "EIP-2935 pre-block call must succeed at ≈100M cost under the block-aware \
         REX5 budget; recorded addresses: {:?}",
        recorded_addresses(&recorded),
    );
    assert!(
        saw_beacon_root,
        "EIP-4788 pre-block call must succeed at ≈100M cost under the block-aware \
         REX5 budget; recorded addresses: {:?}",
        recorded_addresses(&recorded),
    );
}

/// Successful pre-block system calls under REX5 commit normally and
/// reach the on-state hook.
#[test]
fn test_rex5_successful_pre_block_call_commits_normally() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let recorder = RecordingStateHook::default();
    let events = recorder.events.clone();
    state.set_state_hook(Some(Box::new(recorder)));

    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    executor
        .apply_pre_execution_changes()
        .expect("REX5 must accept successful pre-block system calls");

    // Both EIP-2935 and EIP-4788 outcomes appear in the witness path.
    let recorded = events.lock().unwrap();
    let saw_block_hashes = touched(&recorded, alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS);
    let saw_beacon_root = touched(&recorded, alloy_eips::eip4788::BEACON_ROOTS_ADDRESS);
    assert!(
        saw_block_hashes,
        "Successful EIP-2935 pre-block call must reach the on-state hook; recorded addresses: {:?}",
        recorded_addresses(&recorded)
    );
    assert!(
        saw_beacon_root,
        "Successful EIP-4788 pre-block call must reach the on-state hook; recorded addresses: {:?}",
        recorded_addresses(&recorded)
    );
}

/// At block number 0 both pre-block helpers return `None` (no system
/// call attempted); the REX5 check is a no-op on this path.
#[test]
fn test_rex5_genesis_block_pre_block_call_skip_unaffected() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(heavy_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );

    // Block number 0 — genesis-skip in both helpers.
    let genesis_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        Some(B256::ZERO),
        Bytes::new(),
        BlockLimits::no_limits(),
    );
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::REX5;
    let block_env = BlockEnv {
        number: U256::ZERO,
        timestamp: U256::from(1_800_000_000),
        gas_limit: BLOCK_GAS_LIMIT,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    let mut executor =
        block_executor_factory.create_executor_unchecked(&mut state, genesis_ctx, evm_env);

    executor.apply_pre_execution_changes().expect(
        "Genesis block must skip pre-block system calls (helpers return None) and the \
         REX5 check must be a no-op on this path",
    );
}

/// Prague inactive: `transact_blockhashes_contract_call` returns `Ok(None)`
/// without firing the EIP-2935 system call. The on-state hook should record
/// the EIP-4788 beacon-roots delta (Cancun stays active) but never observe
/// a `BlockHashesContract` event.
#[test]
fn test_prague_inactive_skips_blockhashes_pre_block_call() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    // Start from the REX5 spec but override Prague to `Never` so the EIP-2935
    // helper takes its `is_prague_active_at_timestamp == false` early return.
    let chain_spec =
        rex5_chain_spec().with_ethereum(EthereumHardfork::Prague, ForkCondition::Never);

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory =
        MegaBlockExecutorFactory::new(chain_spec, evm_factory, OpAlloyReceiptBuilder::default());
    let recorder = RecordingStateHook::default();
    let events = recorder.events.clone();
    state.set_state_hook(Some(Box::new(recorder)));

    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    executor
        .apply_pre_execution_changes()
        .expect("Prague-inactive helper must skip silently, not error the block");

    let recorded = events.lock().unwrap();
    let saw_block_hashes = touched(&recorded, alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS);
    assert!(
        !saw_block_hashes,
        "Prague-inactive helper must NOT enter the witness path; recorded addresses: {:?}",
        recorded_addresses(&recorded),
    );
}

/// Cancun inactive: `transact_beacon_root_contract_call` returns `Ok(None)`
/// without firing the EIP-4788 system call. Symmetric to the Prague test.
#[test]
fn test_cancun_inactive_skips_beacon_root_pre_block_call() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let chain_spec =
        rex5_chain_spec().with_ethereum(EthereumHardfork::Cancun, ForkCondition::Never);

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory =
        MegaBlockExecutorFactory::new(chain_spec, evm_factory, OpAlloyReceiptBuilder::default());
    let recorder = RecordingStateHook::default();
    let events = recorder.events.clone();
    state.set_state_hook(Some(Box::new(recorder)));

    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    executor
        .apply_pre_execution_changes()
        .expect("Cancun-inactive helper must skip silently, not error the block");

    let recorded = events.lock().unwrap();
    let saw_beacon_root = touched(&recorded, alloy_eips::eip4788::BEACON_ROOTS_ADDRESS);
    assert!(
        !saw_beacon_root,
        "Cancun-inactive helper must NOT enter the witness path; recorded addresses: {:?}",
        recorded_addresses(&recorded),
    );
}

/// Non-genesis block with `parent_beacon_block_root = None`:
/// `transact_beacon_root_contract_call` rejects with
/// `BlockValidationError::MissingParentBeaconBlockRoot`. EIP-2935 fires
/// successfully first (light SALT) so the failure path is the beacon helper.
#[test]
fn test_missing_parent_beacon_block_root_rejects_block() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );

    // Same block as block_ctx() but with parent_beacon_block_root = None.
    let ctx_missing = MegaBlockExecutionCtx::new(
        B256::from([0x29; 32]),
        None,
        Bytes::new(),
        BlockLimits::no_limits(),
    );
    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        ctx_missing,
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    let err = executor
        .apply_pre_execution_changes()
        .expect_err("missing parent_beacon_block_root at a non-genesis block must reject");
    let validation_err = match &err {
        alloy_evm::block::BlockExecutionError::Validation(v) => v,
        other => panic!("Expected Validation error, got: {other:?}"),
    };
    assert!(
        matches!(validation_err, BlockValidationError::MissingParentBeaconBlockRoot),
        "Expected MissingParentBeaconBlockRoot, got: {validation_err:?}",
    );
}

/// Genesis block (`block.number == 0`) with a non-zero `parent_beacon_block_root`:
/// `transact_beacon_root_contract_call` rejects with
/// `BlockValidationError::CancunGenesisParentBeaconBlockRootNotZero`. EIP-2935
/// returns `Ok(None)` early on genesis, so the failure is from the beacon helper.
#[test]
fn test_genesis_non_zero_parent_beacon_block_root_rejects_block() {
    let mut db = MemoryDatabase::default();
    install_eip2935_history_storage(&mut db);
    install_eip4788_beacon_roots(&mut db);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );

    // Genesis context with a non-zero parent_beacon_block_root.
    let genesis_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        Some(B256::from([0x47; 32])),
        Bytes::new(),
        BlockLimits::no_limits(),
    );
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::REX5;
    let block_env = BlockEnv {
        number: U256::ZERO,
        timestamp: U256::from(1_800_000_000),
        gas_limit: BLOCK_GAS_LIMIT,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    let mut executor =
        block_executor_factory.create_executor_unchecked(&mut state, genesis_ctx, evm_env);

    let err = executor
        .apply_pre_execution_changes()
        .expect_err("genesis with non-zero parent_beacon_block_root must reject");
    let validation_err = match &err {
        alloy_evm::block::BlockExecutionError::Validation(v) => v,
        other => panic!("Expected Validation error, got: {other:?}"),
    };
    assert!(
        matches!(
            validation_err,
            BlockValidationError::CancunGenesisParentBeaconBlockRootNotZero { .. }
        ),
        "Expected CancunGenesisParentBeaconBlockRootNotZero, got: {validation_err:?}",
    );
}

/// DB-level error during the EIP-2935 system call: the wrapped database returns
/// an injected error on the first read of the history-storage contract, so
/// `transact_system_call` propagates an `EVMError` and the eips.rs helper must
/// map it to `BlockValidationError::BlockHashContractCall { message: ... }`.
#[test]
fn test_blockhashes_pre_block_call_db_error_returns_validation_error() {
    let mut inner = MemoryDatabase::default();
    install_eip2935_history_storage(&mut inner);
    install_eip4788_beacon_roots(&mut inner);
    let mut db = ErrorInjectingDatabase::new(inner);
    db.fail_on_account = Some(alloy_eips::eip2935::HISTORY_STORAGE_ADDRESS);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    let err = executor
        .apply_pre_execution_changes()
        .expect_err("DB error during EIP-2935 system call must reject the block");
    let validation_err = match &err {
        alloy_evm::block::BlockExecutionError::Validation(v) => v,
        other => panic!("Expected Validation error, got: {other:?}"),
    };
    assert!(
        matches!(validation_err, BlockValidationError::BlockHashContractCall { .. }),
        "Expected BlockHashContractCall, got: {validation_err:?}",
    );
}

/// DB-level error during the EIP-4788 system call: EIP-2935 fires successfully
/// first (light SALT, history-storage contract reads fine), then the wrapped
/// database fails on the beacon-roots contract read, so `transact_system_call`
/// propagates an `EVMError` and the eips.rs helper maps it to
/// `BlockValidationError::BeaconRootContractCall { message: ... }`.
#[test]
fn test_beacon_root_pre_block_call_db_error_returns_validation_error() {
    let mut inner = MemoryDatabase::default();
    install_eip2935_history_storage(&mut inner);
    install_eip4788_beacon_roots(&mut inner);
    let mut db = ErrorInjectingDatabase::new(inner);
    db.fail_on_account = Some(alloy_eips::eip4788::BEACON_ROOTS_ADDRESS);
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory = MegaEvmFactory::new().with_external_env_factory(light_external_envs());
    let block_executor_factory = MegaBlockExecutorFactory::new(
        rex5_chain_spec(),
        evm_factory,
        OpAlloyReceiptBuilder::default(),
    );
    let mut executor = block_executor_factory.create_executor_unchecked(
        &mut state,
        block_ctx(),
        create_evm_env(MegaSpecId::REX5, BLOCK_GAS_LIMIT),
    );

    let err = executor
        .apply_pre_execution_changes()
        .expect_err("DB error during EIP-4788 system call must reject the block");
    let validation_err = match &err {
        alloy_evm::block::BlockExecutionError::Validation(v) => v,
        other => panic!("Expected Validation error, got: {other:?}"),
    };
    assert!(
        matches!(validation_err, BlockValidationError::BeaconRootContractCall { .. }),
        "Expected BeaconRootContractCall, got: {validation_err:?}",
    );
}
