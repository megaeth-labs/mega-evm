//! Tests for block-level limit enforcement in `MegaBlockExecutor`.
//!
//! These tests verify that the block executor properly enforces block-level data
//! and KV-update limits across multiple transactions within a block.

use std::convert::Infallible;

use alloy_consensus::{Signed, Transaction, TxLegacy};
use alloy_eips::eip2718::Encodable2718;
use alloy_evm::{
    block::{BlockExecutionError, BlockExecutor, BlockValidationError, CommitChanges, TxResult},
    Evm, EvmEnv, EvmFactory,
};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{address, Bytes, Signature, TxKind, B256, U256};
use mega_evm::{
    test_utils::{BytecodeBuilder, MemoryDatabase},
    ExternalEnvFactory, MegaEvm, MegaEvmFactory, MegaSpecId, MegaTxEnvelope, TestExternalEnvs,
};
use mega_executor::{
    BlockLimits, EnrichedMegaTx, MegaBlockExecutionCtx, MegaBlockExecutor, MegaTransactionExt,
    MegaTxLimitExceededError,
};
use mega_hardforks::MegaHardforkConfig;
use revm::{
    bytecode::opcode::{ADD, DUP1, LOG0, PUSH0, SLOAD, SSTORE},
    context::BlockEnv,
    database::{Database, State},
    inspector::NoOpInspector,
};

const CALLER: alloy_primitives::Address = address!("2000000000000000000000000000000000000002");
const CONTRACT: alloy_primitives::Address = address!("1000000000000000000000000000000000000001");

/// Helper function to create a recovered transaction.
fn create_transaction(
    nonce: u64,
    gas_limit: u64,
) -> alloy_consensus::transaction::Recovered<MegaTxEnvelope> {
    let tx_legacy = TxLegacy {
        chain_id: Some(8453), // Base mainnet
        nonce,
        gas_price: 1_000_000,
        gas_limit,
        to: TxKind::Call(CONTRACT),
        value: U256::ZERO,
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx_legacy, Signature::test_signature(), Default::default());
    let tx = MegaTxEnvelope::Legacy(signed);
    alloy_consensus::transaction::Recovered::new_unchecked(tx, CALLER)
}

/// Like [`create_transaction`], but returns the bare envelope so callers can build a
/// `Recovered<&MegaTxEnvelope>` (needed for `EnrichedMegaTx<T>: Copy`, which requires `T: Copy`).
fn create_envelope(nonce: u64, gas_limit: u64) -> MegaTxEnvelope {
    let tx_legacy = TxLegacy {
        chain_id: Some(8453), // Base mainnet
        nonce,
        gas_price: 1_000_000,
        gas_limit,
        to: TxKind::Call(CONTRACT),
        value: U256::ZERO,
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx_legacy, Signature::test_signature(), Default::default());
    MegaTxEnvelope::Legacy(signed)
}

/// Creates a contract that generates a log with specified data size.
///
/// The contract will emit LOG0 with the specified number of zero bytes.
fn create_log_generating_contract(data_size: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();

    // Push data size
    if data_size <= 0xFF {
        builder = builder.push_number(data_size as u8);
    } else if data_size <= 0xFFFF {
        builder = builder.push_number(data_size as u16);
    } else {
        builder = builder.push_number(data_size as u32);
    }

    // Push memory offset (0)
    builder = builder.append(PUSH0);

    // LOG0(offset, size)
    builder = builder.append(LOG0);

    // Stop
    builder.stop().build()
}

/// Creates a contract that performs N SSTORE operations.
///
/// Each SSTORE loads from storage slot i, increments it, and stores it back.
fn create_sstore_contract(num_writes: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();

    for i in 1..=num_writes {
        // Push key (slot number) for SLOAD
        if i <= 0xFF {
            builder = builder.push_number(i as u8);
        } else if i <= 0xFFFF {
            builder = builder.push_number(i as u16);
        } else {
            builder = builder.push_number(i as u32);
        }

        // Duplicate key on stack for SSTORE later
        // DUP1 duplicates the top stack item
        builder = builder.append(DUP1);

        // SLOAD - load current value from slot
        // Stack: [key, value]
        builder = builder.append(SLOAD);

        // Push 1 to increment
        // Stack: [key, value, 1]
        builder = builder.push_number(1u8);

        // ADD - increment the loaded value
        // Stack: [key, incremented_value]
        builder = builder.append(ADD);

        // SSTORE - store incremented value back to slot
        // Stack: []
        builder = builder.append(SSTORE);
    }

    builder.stop().build()
}

#[test]
fn test_block_custom_data_limit() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(2000); // 2 KB log
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with VERY LOW custom data limit
    // New behavior: The first transaction that exceeds the limit is allowed,
    // but subsequent transactions are rejected in pre-execution
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_txs_data_limit(2_500),
    ); // 2.5 KB data limit

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute first transaction (should succeed and likely exceed the limit)
    let tx1 = create_transaction(0, 1_000_000);
    let result1 = executor.execute_transaction(&tx1);
    assert!(result1.is_ok(), "First transaction should succeed");
    assert!(
        result1.unwrap().tx_gas_used() < tx1.gas_limit(),
        "Gas used should be less than gas limit"
    );

    // Execute second transaction (should succeed, causing block to exceed limit)
    let tx2 = create_transaction(1, 1_000_000);
    let result2 = executor.execute_transaction(&tx2);
    assert!(result2.is_ok(), "Second transaction should succeed (last tx can exceed limit)");
    assert!(
        result2.unwrap().tx_gas_used() < tx2.gas_limit(),
        "Gas used should be less than gas limit"
    );

    // Execute third transaction (should fail due to block data limit already exceeded)
    let tx3 = create_transaction(2, 1_000_000);
    let result3 = executor.execute_transaction(&tx3);
    assert!(result3.is_err(), "Third transaction should fail due to block data limit");
    let err_msg = format!("{:?}", result3.unwrap_err());
    assert!(
        err_msg.contains("TransactionDataLimit"),
        "Error should mention TransactionDataLimit, got: {}",
        err_msg
    );
}

/// `MegaBlockExecutor::run_transaction` resolves `tx_size`/`da_size` through `MegaTransactionExt`,
/// so an `EnrichedMegaTx` feeds its cached values into the pre-execution limit check instead of a
/// fresh recompute (see the method's "Correctness" doc section). Its `debug_assert` cross-checks
/// the resolved values against a fresh recompute, so a caller bug — here a deliberately understated
/// stored `da_size` — is caught immediately in debug/test builds instead of silently letting a
/// transaction bypass a limit it should have been rejected by.
///
/// A freshly recomputed DA size for any legacy tx is always >= 100 bytes (the `op_alloy_flz`
/// minimum-size floor), so a `tx_da_size_limit` of 80 rejects a bare `Recovered<&MegaTxEnvelope>`
/// (which uses the recomputing default). An `EnrichedMegaTx` carrying a deliberately understated
/// stored `da_size` of 50 would pass that same limit using the cached value, but the `debug_assert`
/// trips on the mismatch first.
///
/// `#[cfg(debug_assertions)]`: this test exercises the `debug_assert` itself, which is compiled
/// out in release builds — under `cargo test --release` the same call would not panic and would
/// instead silently succeed using the understated cached value. That is the documented,
/// deliberate trade-off on `run_transaction` (see its "Correctness" doc section): the cache
/// contract is enforced in debug/test builds only, at zero cost in release.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "does not match a fresh recompute")]
fn test_run_transaction_rejects_understated_cached_da_size() {
    let mut db = MemoryDatabase::default();
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    let mut state = State::builder().with_database(&mut db).build();
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);
    let evm = evm_factory.create_evm(&mut state, evm_env);

    const TX_DA_SIZE_LIMIT: u64 = 80;
    const STORED_DA_SIZE: u64 = 50;

    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_tx_da_size_limit(TX_DA_SIZE_LIMIT),
    );

    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    let envelope = create_envelope(0, 100_000);
    let real_da_size = MegaTransactionExt::estimated_da_size(&envelope);
    assert!(
        real_da_size > TX_DA_SIZE_LIMIT,
        "test setup requires the freshly recomputed da_size ({real_da_size}) to exceed the limit"
    );
    const { assert!(STORED_DA_SIZE < TX_DA_SIZE_LIMIT, "stored da_size must pass the limit") };

    let recovered = alloy_consensus::transaction::Recovered::new_unchecked(&envelope, CALLER);

    // A bare (non-enriched) transaction uses the recomputing default and is rejected.
    let plain_result = executor.run_transaction(&recovered);
    assert!(
        plain_result.is_err(),
        "bare transaction should be rejected: real da_size exceeds the limit"
    );

    // An `EnrichedMegaTx` with an understated stored `da_size` would pass the limit using the
    // cached value, but `run_transaction`'s debug_assert catches the mismatch and panics instead
    // of silently letting it through. `tx_size` is stored accurately here so the assert trips on
    // `da_size` alone.
    let real_tx_size = MegaTransactionExt::tx_size(&envelope);
    let enriched =
        EnrichedMegaTx::new(recovered, envelope.trie_hash(), STORED_DA_SIZE, real_tx_size);
    let _ = executor.run_transaction(enriched);
}

/// [`MegaBlockExecutor::run_transaction`] must succeed and produce an outcome carrying the cached
/// fields when they accurately reflect the wrapped transaction — the intended, common-case usage,
/// as opposed to the deliberately mismatched cache exercised above.
#[test]
fn test_run_transaction_succeeds_with_accurate_cache() {
    let mut db = MemoryDatabase::default();
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    let mut state = State::builder().with_database(&mut db).build();
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);
    let evm = evm_factory.create_evm(&mut state, evm_env);

    let block_ctx =
        MegaBlockExecutionCtx::new(B256::ZERO, None, Bytes::new(), BlockLimits::no_limits());

    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    let envelope = create_envelope(0, 1_000_000);
    let expected_da_size = MegaTransactionExt::estimated_da_size(&envelope);
    let expected_tx_size = MegaTransactionExt::tx_size(&envelope);
    let recovered = alloy_consensus::transaction::Recovered::new_unchecked(&envelope, CALLER);
    let enriched = EnrichedMegaTx::new_slow(recovered);

    let outcome = executor
        .run_transaction(enriched)
        .expect("accurate cached values must satisfy the debug_assert and succeed normally");
    assert_eq!(outcome.da_size, expected_da_size, "outcome da_size must match the accurate cache");
    assert_eq!(outcome.tx_size, expected_tx_size, "outcome tx_size must match the accurate cache");
}

#[test]
fn test_block_custom_kv_update_limit() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_sstore_contract(50); // 50 storage writes
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with custom KV update limit
    // Set limit to 1 to test the new behavior where the first transaction that
    // exceeds the limit is allowed, but subsequent transactions are rejected
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_kv_update_limit(1),
    ); // Very low limit - first tx will exceed it

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute first transaction (should succeed even though it will exceed the limit)
    let result1 = executor.execute_transaction(&create_transaction(0, 10_000_000));
    assert!(result1.is_ok(), "First transaction should succeed (last tx can exceed limit)");

    // Execute second transaction (should fail due to KV limit already exceeded)
    let result2 = executor.execute_transaction(&create_transaction(1, 10_000_000));
    assert!(result2.is_err(), "Second transaction should fail due to block KV update limit");
    let err_msg = format!("{:?}", result2.unwrap_err());
    assert!(
        err_msg.contains("KVUpdateLimit"),
        "Error should mention KVUpdateLimit, got: {}",
        err_msg
    );
}

#[test]
fn test_block_multiple_transactions_within_limits() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100); // 100 bytes per tx
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with reasonable limits
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits()
            .with_block_txs_data_limit(10_000)
            .with_block_kv_update_limit(1_000),
    ); // 10 KB data limit and 1000 KV update limit

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute 5 transactions, all should succeed
    for nonce in 0..5 {
        let tx = create_transaction(nonce, 1_000_000);
        let result = executor.execute_transaction(&tx);
        assert!(result.is_ok(), "Transaction {} should succeed", nonce);
        assert!(
            result.unwrap().tx_gas_used() < tx.gas_limit(),
            "Gas used should be less than gas limit"
        );
    }

    // Finish the block and get receipts
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 5, "Should have 5 receipts");
}

#[test]
fn test_block_data_limit_exceeded_mid_block() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(2000);
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with ~6 KB limit
    // The transaction that causes the block to exceed the limit is allowed,
    // but the next transaction is rejected
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_txs_data_limit(6_000),
    ); // 6 KB data limit

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute first transaction (should succeed)
    let result1 = executor.execute_transaction(&create_transaction(0, 1_000_000));
    assert!(result1.is_ok(), "First transaction should succeed");

    // Execute second transaction (should succeed)
    let result2 = executor.execute_transaction(&create_transaction(1, 1_000_000));
    assert!(result2.is_ok(), "Second transaction should succeed");

    // Execute third transaction (should succeed, likely causing block to exceed limit)
    let result3 = executor.execute_transaction(&create_transaction(2, 1_000_000));
    assert!(result3.is_ok(), "Third transaction should succeed (last tx can exceed limit)");

    // Execute fourth transaction (should fail due to block data limit already exceeded)
    let result4 = executor.execute_transaction(&create_transaction(3, 1_000_000));
    assert!(result4.is_err(), "Fourth transaction should fail due to block data limit");

    // Finish the block - should have 3 receipts
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 3, "Should have 3 receipts (4th tx failed)");
}

#[test]
fn test_block_kv_limit_exceeded_mid_block() {
    // Create database and deploy contract with minimal SSTORE operations
    let mut db = MemoryDatabase::default();
    let bytecode = create_sstore_contract(1); // Just 1 SSTORE
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with limit of 1 KV update
    // New behavior: The transaction that causes the block to exceed the limit is allowed,
    // but the next transaction is rejected
    // Each transaction induces 2 KV updates (sender account info and storage slot)
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_kv_update_limit(1),
    ); // 1 KV update limit - first tx will exceed it

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute first transaction (should succeed with 2 KV updates, exceeding the limit)
    let tx1 = create_transaction(0, 10_000_000);
    let result1 = executor.execute_transaction(&tx1);
    assert!(result1.is_ok(), "First transaction should succeed (last tx can exceed limit)");
    assert!(
        result1.unwrap().tx_gas_used() < tx1.gas_limit(),
        "Gas used should be less than gas limit"
    );

    // Execute second transaction (should fail due to KV limit already exceeded)
    let tx2 = create_transaction(1, 10_000_000);
    let result2 = executor.execute_transaction(&tx2);
    assert!(result2.is_err(), "Second transaction should fail due to block KV update limit");

    // Finish the block - should have 1 receipt
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 1, "Should have 1 receipt (2nd tx failed)");
}

#[test]
fn test_block_no_state_commit_on_limit_exceeded() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = BytecodeBuilder::default()
        .push_number(42u8) // value
        .append(PUSH0) // key (slot 0)
        .append(SSTORE) // SSTORE
        .stop()
        .build();
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with VERY low KV update limit
    // With new behavior, we need to set limit to 0 to ensure no transactions can be added
    // Setting to 0 means block_kv_updates_used (0) >= limit (0) is true from the start
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_kv_update_limit(0),
    ); // Zero limit

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute transaction (should fail due to KV limit of 0)
    let result = executor.execute_transaction(&create_transaction(0, 10_000_000));
    assert!(result.is_err(), "Transaction should fail due to block KV update limit of 0");

    // Verify storage slot 0 is NOT set in the database
    let db_state = executor.evm_mut().db_mut();
    let _ = db_state.load_cache_account(CONTRACT);
    let value = db_state.storage(CONTRACT, U256::ZERO).expect("Storage access should not fail");

    // The storage should be zero (not 42) since the transaction was not committed
    assert_eq!(value, U256::ZERO, "Storage should not be committed");

    // Finish the block - should have 0 receipts
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 0, "Should have 0 receipts (tx rejected in pre-execution)");
}

#[test]
fn test_block_tx_size_limit_default_unlimited() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100);
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with default limits (tx size should be u64::MAX)
    let block_ctx =
        MegaBlockExecutionCtx::new(B256::ZERO, None, Bytes::new(), BlockLimits::no_limits());
    assert_eq!(
        block_ctx.block_limits.block_txs_encode_size_limit,
        u64::MAX,
        "Default tx size limit should be u64::MAX"
    );

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute multiple transactions - should all succeed with unlimited size
    for nonce in 0..10 {
        let tx = create_transaction(nonce, 1_000_000);
        let result = executor.execute_transaction(&tx);
        assert!(
            result.is_ok(),
            "Transaction {} should succeed with unlimited tx size limit",
            nonce
        );
    }

    // Finish the block
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 10, "Should have 10 receipts");
}

#[test]
fn test_block_tx_size_limit_allows_multiple_transactions() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100);
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create a transaction to measure its size
    let sample_tx = create_transaction(0, 1_000_000);
    let tx_size = sample_tx.encode_2718_len() as u64;

    // Set limit to allow exactly 5 transactions
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_txs_encode_size_limit(tx_size * 5),
    );

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute 5 transactions - should all succeed
    for nonce in 0..5 {
        let tx = create_transaction(nonce, 1_000_000);
        let result = executor.execute_transaction(&tx);
        assert!(result.is_ok(), "Transaction {} should succeed", nonce);
    }

    // Finish the block
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 5, "Should have 5 receipts");
}

#[test]
fn test_block_tx_size_limit_exceeded_first_transaction() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100);
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Set a very small tx size limit that won't fit even one transaction
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_txs_encode_size_limit(10),
    ); // Very small limit

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute transaction (should fail immediately due to tx size limit)
    let result = executor.execute_transaction(&create_transaction(0, 1_000_000));
    assert!(result.is_err(), "Transaction should fail due to tx size limit");

    let err_msg = format!("{:?}", result.unwrap_err());
    assert!(
        err_msg.contains("TransactionEncodeSizeLimit"),
        "Error should mention TransactionEncodeSizeLimit, got: {}",
        err_msg
    );

    // Finish the block - should have 0 receipts
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 0, "Should have 0 receipts (tx failed)");
}

#[test]
fn test_block_tx_size_limit_exceeded_mid_block() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100);
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create a transaction to measure its size
    let sample_tx = create_transaction(0, 1_000_000);
    let tx_size = sample_tx.encode_2718_len() as u64;

    // Set limit to allow exactly 3 transactions
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_txs_encode_size_limit(tx_size * 3),
    );

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute first 3 transactions (should all succeed)
    for nonce in 0..3 {
        let tx = create_transaction(nonce, 1_000_000);
        let result = executor.execute_transaction(&tx);
        assert!(result.is_ok(), "Transaction {} should succeed", nonce);
    }

    // Execute 4th transaction (should fail due to tx size limit)
    let result = executor.execute_transaction(&create_transaction(3, 1_000_000));
    assert!(result.is_err(), "Fourth transaction should fail due to tx size limit");

    let err_msg = format!("{:?}", result.unwrap_err());
    assert!(
        err_msg.contains("TransactionEncodeSizeLimit"),
        "Error should mention TransactionEncodeSizeLimit, got: {}",
        err_msg
    );

    // Finish the block - should have 3 receipts
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 3, "Should have 3 receipts (4th tx failed)");
}

const CALLER2: alloy_primitives::Address = address!("3000000000000000000000000000000000000003");
const CALLER3: alloy_primitives::Address = address!("4000000000000000000000000000000000000004");

/// Helper function to create a recovered transaction with a specific caller.
fn create_transaction_with_caller(
    caller: alloy_primitives::Address,
    nonce: u64,
    gas_limit: u64,
) -> alloy_consensus::transaction::Recovered<MegaTxEnvelope> {
    let tx_legacy = TxLegacy {
        chain_id: Some(8453), // Base mainnet
        nonce,
        gas_price: 1_000_000,
        gas_limit,
        to: TxKind::Call(CONTRACT),
        value: U256::ZERO,
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx_legacy, Signature::test_signature(), Default::default());
    let tx = MegaTxEnvelope::Legacy(signed);
    alloy_consensus::transaction::Recovered::new_unchecked(tx, caller)
}

/// Tests that the commit-time `pre_execution_check` catches parallel execution race conditions.
///
/// This test simulates the following scenario:
/// 1. TX A: `run_transaction()` → passes (block has capacity for one more tx)
/// 2. TX B: `run_transaction()` → passes (block still has capacity - checked before A committed)
/// 3. TX B: `commit_transaction_outcome()` → succeeds, updates block counters (now at limit)
/// 4. TX A: `commit_transaction_outcome()` → should FAIL due to commit-time `pre_execution_check`
#[test]
fn test_commit_time_pre_execution_check_parallel_simulation() {
    // Create database and deploy a simple contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100);
    db.set_account_code(CONTRACT, bytecode);
    // Fund multiple caller accounts (simulating parallel execution from different senders)
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));
    db.set_account_balance(CALLER2, U256::from(1_000_000_000_000_000u64));
    db.set_account_balance(CALLER3, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Determine gas needed per transaction
    // We'll use gas_limit of 100_000 per transaction
    let tx_gas_limit = 100_000u64;

    // Create EVM environment with block gas limit that allows exactly 2 transactions
    // The pre_execution_check uses: block_gas_used + gas_limit > block_gas_limit
    // Actual gas used per tx is ~30_000 (simple contract call)
    // After 2 txs commit: block_gas_used ≈ 60_000
    // For 3rd tx to fail: 60_000 + 100_000 = 160_000 > block_gas_limit
    // So we set block_gas_limit = 150_000 (allows 2 txs, rejects 3rd)
    let block_gas_limit = 150_000u64;
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: block_gas_limit,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Create block context with block_gas_limit set (this is what pre_execution_check uses)
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_gas_limit(block_gas_limit),
    );

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor = MegaBlockExecutor::new(evm, block_ctx, chain_spec, receipt_builder);

    // Create 3 transactions from different callers (nonce 0 for each)
    // This simulates parallel execution where each transaction is independent
    let tx1 = create_transaction_with_caller(CALLER, 0, tx_gas_limit);
    let tx2 = create_transaction_with_caller(CALLER2, 0, tx_gas_limit);
    let tx3 = create_transaction_with_caller(CALLER3, 0, tx_gas_limit);

    // Step 1: Run tx1 (should pass - block has capacity)
    let outcome1 = executor.run_transaction(&tx1);
    assert!(outcome1.is_ok(), "run_transaction(tx1) should succeed");
    let outcome1 = outcome1.unwrap();

    // Step 2: Run tx2 (should pass - block still has capacity, tx1 not committed yet)
    let outcome2 = executor.run_transaction(&tx2);
    assert!(outcome2.is_ok(), "run_transaction(tx2) should succeed (tx1 not committed yet)");
    let outcome2 = outcome2.unwrap();

    // Step 3: Run tx3 (should pass - block still has capacity, neither tx1 nor tx2 committed)
    let outcome3 = executor.run_transaction(&tx3);
    assert!(outcome3.is_ok(), "run_transaction(tx3) should succeed (no tx committed yet)");
    let outcome3 = outcome3.unwrap();

    // Step 4: Commit tx2 first (out of order - simulating parallel execution)
    let commit2 = executor.commit_transaction_outcome(outcome2);
    assert!(commit2.is_ok(), "commit_transaction_outcome(tx2) should succeed");

    // Step 5: Commit tx3 (should succeed, filling up the block)
    let commit3 = executor.commit_transaction_outcome(outcome3);
    assert!(commit3.is_ok(), "commit_transaction_outcome(tx3) should succeed");

    // Step 6: Commit tx1 (should FAIL - block is now at capacity)
    // This tests the commit-time pre_execution_check that catches the race condition.
    // Even though tx1 passed run_transaction() initially (before tx2/tx3 committed),
    // the commit-time check re-validates and catches that block_gas_used + gas_limit
    // now exceeds block_gas_limit.
    let commit1 = executor.commit_transaction_outcome(outcome1);
    assert!(commit1.is_err(), "commit_transaction_outcome(tx1) should fail - block at capacity");

    let err_msg = format!("{:?}", commit1.unwrap_err());
    assert!(
        err_msg.contains("TransactionGasLimitMoreThanAvailableBlockGas"),
        "Error should mention TransactionGasLimitMoreThanAvailableBlockGas, got: {}",
        err_msg
    );

    // Finish the block - should have 2 receipts (tx2 and tx3, tx1 was rejected at commit time)
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(
        receipts.receipts.len(),
        2,
        "Should have 2 receipts (tx1 failed at commit time due to race condition)"
    );
}

#[test]
fn test_block_tx_size_limit_with_varying_sizes() {
    // Create database and deploy contract
    let mut db = MemoryDatabase::default();
    let bytecode = create_log_generating_contract(100);
    db.set_account_code(CONTRACT, bytecode);
    // Fund the caller account
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));

    // Create state
    let mut state = State::builder().with_database(&mut db).build();

    // Create EVM factory
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);

    // Create EVM environment
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: 30_000_000,
        ..Default::default()
    };
    let evm_env = EvmEnv::new(cfg_env, block_env);

    // Create EVM
    let evm = evm_factory.create_evm(&mut state, evm_env);

    // Measure transaction sizes with different gas limits
    let small_tx = create_transaction(0, 100_000);
    let large_tx = create_transaction(0, 10_000_000);
    let small_size = small_tx.encode_2718_len() as u64;
    let large_size = large_tx.encode_2718_len() as u64;

    // Set limit to allow 2 small + 1 large transaction
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_txs_encode_size_limit(small_size * 2 + large_size),
    );

    // Create block executor with MiniRex hardfork activated
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor =
        MegaBlockExecutor::new_unchecked(evm, block_ctx, chain_spec, receipt_builder);

    // Execute 2 small transactions
    let result1 = executor.execute_transaction(&create_transaction(0, 100_000));
    assert!(result1.is_ok(), "First small transaction should succeed");

    let result2 = executor.execute_transaction(&create_transaction(1, 100_000));
    assert!(result2.is_ok(), "Second small transaction should succeed");

    // Execute 1 large transaction
    let result3 = executor.execute_transaction(&create_transaction(2, 10_000_000));
    assert!(result3.is_ok(), "Large transaction should succeed");

    // Try to execute one more small transaction (should fail)
    let result4 = executor.execute_transaction(&create_transaction(3, 100_000));
    assert!(result4.is_err(), "Fourth transaction should fail due to tx size limit");

    // Finish the block - should have 3 receipts
    let block_result = executor.finish();
    assert!(block_result.is_ok(), "Block should finish successfully");

    let (_, receipts) = block_result.unwrap();
    assert_eq!(receipts.receipts.len(), 3, "Should have 3 receipts (4th tx failed)");
}

/// Block gas limit that admits exactly two of the transactions produced by
/// [`RACE_TX_GAS_LIMIT`]: each uses about `30_000` gas, so after two commits the block sits at
/// about `60_000` and a third transaction is rejected by `60_000 + 100_000 > 150_000`.
const RACE_BLOCK_GAS_LIMIT: u64 = 150_000;

/// Gas limit declared by each transaction in the commit-time race tests.
const RACE_TX_GAS_LIMIT: u64 = 100_000;

/// Builds the database used by the commit-time race tests: a contract that emits a small log,
/// and three funded senders so three independent transactions can be executed before any commits.
fn create_race_database() -> MemoryDatabase {
    let mut db = MemoryDatabase::default();
    db.set_account_code(CONTRACT, create_log_generating_contract(100));
    db.set_account_balance(CALLER, U256::from(1_000_000_000_000_000u64));
    db.set_account_balance(CALLER2, U256::from(1_000_000_000_000_000u64));
    db.set_account_balance(CALLER3, U256::from(1_000_000_000_000_000u64));
    db
}

/// Builds the block execution context and hardfork config used by the commit-time race tests.
fn create_race_block_ctx() -> (MegaBlockExecutionCtx, MegaHardforkConfig) {
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::MegaHardfork;

    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_gas_limit(RACE_BLOCK_GAS_LIMIT),
    );
    let chain_spec =
        MegaHardforkConfig::default().with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0));
    (block_ctx, chain_spec)
}

/// Builds the EVM environment used by the commit-time race tests.
fn create_race_evm_env() -> EvmEnv<MegaSpecId> {
    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: RACE_BLOCK_GAS_LIMIT,
        ..Default::default()
    };
    EvmEnv::new(cfg_env, block_env)
}

type RaceExecutor<'a> = MegaBlockExecutor<
    MegaHardforkConfig,
    MegaEvm<
        &'a mut State<MemoryDatabase>,
        NoOpInspector,
        <TestExternalEnvs<Infallible> as ExternalEnvFactory>::EnvTypes,
    >,
    OpAlloyReceiptBuilder,
>;

fn race_state() -> State<MemoryDatabase> {
    State::builder().with_database(create_race_database()).build()
}

fn race_executor(state: &mut State<MemoryDatabase>) -> RaceExecutor<'_> {
    let evm = MegaEvmFactory::new()
        .with_external_env_factory(TestExternalEnvs::<Infallible>::new())
        .create_evm(state, create_race_evm_env());
    let (block_ctx, chain_spec) = create_race_block_ctx();
    MegaBlockExecutor::new(evm, block_ctx, chain_spec, OpAlloyReceiptBuilder::default())
}

/// Asserts that `err` rejects the transaction `hash` for a gas limit above `limit`.
fn assert_tx_gas_limit_rejection(
    err: BlockExecutionError,
    hash: B256,
    tx_gas_limit: u64,
    limit: u64,
) {
    let BlockExecutionError::Validation(BlockValidationError::InvalidTx { hash: rejected, error }) =
        err
    else {
        panic!("expected an invalid-transaction rejection: {err}")
    };
    assert_eq!(rejected, hash);
    assert_eq!(
        error.to_string(),
        MegaTxLimitExceededError::TransactionGasLimit { tx_gas_limit, limit }.to_string()
    );
}

/// Tests the fallible commit path of the split execute/commit API: a transaction admitted at
/// execution time but no longer admissible once the block filled up is rejected with an error,
/// never a panic, and nothing about it is committed.
///
/// This is the API an embedder driving parallel execution uses:
/// 1. TX 1/2/3: `execute_transaction_without_commit()` → all pass (nothing committed yet)
/// 2. TX 2, TX 3: `commit_transaction_outcome()` → succeed, filling the block
/// 3. TX 1: `commit_transaction_outcome()` → returns `Err`; no receipt, no latched error, block
///    still valid
#[test]
fn test_commit_transaction_outcome_rejects_tx_that_no_longer_fits() {
    let mut db = create_race_database();
    let mut state = State::builder().with_database(&mut db).build();
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);
    let evm = evm_factory.create_evm(&mut state, create_race_evm_env());
    let (block_ctx, chain_spec) = create_race_block_ctx();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor = MegaBlockExecutor::new(evm, block_ctx, chain_spec, receipt_builder);

    let tx1 = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);
    let tx2 = create_transaction_with_caller(CALLER2, 0, RACE_TX_GAS_LIMIT);
    let tx3 = create_transaction_with_caller(CALLER3, 0, RACE_TX_GAS_LIMIT);

    // Execute all three before committing any: this is the window the commit-time re-check exists
    // for.
    let result1 = executor.execute_transaction_without_commit(&tx1).expect("execute tx1");
    let result2 = executor.execute_transaction_without_commit(&tx2).expect("execute tx2");
    let result3 = executor.execute_transaction_without_commit(&tx3).expect("execute tx3");

    // Commit out of order, filling the block.
    assert!(
        executor.commit_transaction_outcome(result2).is_ok(),
        "commit_transaction_outcome(tx2) should succeed"
    );
    assert!(
        executor.commit_transaction_outcome(result3).is_ok(),
        "commit_transaction_outcome(tx3) should succeed"
    );

    // tx1 was admitted when the block was empty, but no longer fits.
    let commit1 = executor.commit_transaction_outcome(result1);
    assert!(commit1.is_err(), "commit_transaction_outcome(tx1) should fail - block at capacity");
    let err_msg = format!("{:?}", commit1.unwrap_err());
    assert!(
        err_msg.contains("TransactionGasLimitMoreThanAvailableBlockGas"),
        "Error should mention TransactionGasLimitMoreThanAvailableBlockGas, got: {}",
        err_msg
    );

    // The rejection is reported to the caller, not latched: the block is still valid without tx1.
    assert!(
        executor.pending_commit_error().is_none(),
        "The fallible commit path must not latch the error"
    );
    assert_eq!(executor.receipts().len(), 2, "Rejected tx must not produce a receipt");

    let (_, block_result) = executor.finish().expect("Block should finish successfully");
    assert_eq!(block_result.receipts.len(), 2, "Should have 2 receipts (tx1 was rejected)");
}

/// Tests the infallible trait commit path: `BlockExecutor::commit_transaction` cannot return an
/// error, so a transaction that no longer fits is not committed, the failure is latched, and
/// `finish` fails the block with it. It must never panic.
#[test]
fn test_commit_transaction_latches_rejection_and_fails_block() {
    let mut db = create_race_database();
    let mut state = State::builder().with_database(&mut db).build();
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);
    let evm = evm_factory.create_evm(&mut state, create_race_evm_env());
    let (block_ctx, chain_spec) = create_race_block_ctx();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor = MegaBlockExecutor::new(evm, block_ctx, chain_spec, receipt_builder);

    let tx1 = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);
    let tx2 = create_transaction_with_caller(CALLER2, 0, RACE_TX_GAS_LIMIT);
    let tx3 = create_transaction_with_caller(CALLER3, 0, RACE_TX_GAS_LIMIT);

    let result1 = executor.execute_transaction_without_commit(&tx1).expect("execute tx1");
    let result2 = executor.execute_transaction_without_commit(&tx2).expect("execute tx2");
    let result3 = executor.execute_transaction_without_commit(&tx3).expect("execute tx3");

    assert!(
        executor.commit_transaction(result2).tx_gas_used() > 0,
        "commit_transaction(tx2) should report the gas it committed"
    );
    assert!(
        executor.commit_transaction(result3).tx_gas_used() > 0,
        "commit_transaction(tx3) should report the gas it committed"
    );

    // Must not panic: this is a legitimate race, not a broken invariant.
    let gas_output = executor.commit_transaction(result1);
    assert_eq!(
        gas_output.tx_gas_used(),
        0,
        "A rejected transaction contributes no gas to the block"
    );
    assert_eq!(executor.receipts().len(), 2, "Rejected tx must not produce a receipt");

    let latched = format!("{:?}", executor.pending_commit_error().expect("rejection is latched"));
    assert!(
        latched.contains("TransactionGasLimitMoreThanAvailableBlockGas"),
        "Latched error should mention TransactionGasLimitMoreThanAvailableBlockGas, got: {}",
        latched
    );

    // The rejection could not be reported at commit time, so the block fails instead.
    let block_result = executor.finish();
    assert!(block_result.is_err(), "finish() should fail the block with the latched rejection");
    let err_msg = format!("{:?}", block_result.unwrap_err());
    assert!(
        err_msg.contains("TransactionGasLimitMoreThanAvailableBlockGas"),
        "finish() error should be the latched rejection, got: {}",
        err_msg
    );
}

/// Tests that taking the latched rejection lets the block finish: the rejected transaction was
/// never committed, so the block is valid without it once the caller has acknowledged the error.
#[test]
fn test_take_pending_commit_error_lets_block_finish() {
    let mut db = create_race_database();
    let mut state = State::builder().with_database(&mut db).build();
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);
    let evm = evm_factory.create_evm(&mut state, create_race_evm_env());
    let (block_ctx, chain_spec) = create_race_block_ctx();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor = MegaBlockExecutor::new(evm, block_ctx, chain_spec, receipt_builder);

    let tx1 = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);
    let tx2 = create_transaction_with_caller(CALLER2, 0, RACE_TX_GAS_LIMIT);
    let tx3 = create_transaction_with_caller(CALLER3, 0, RACE_TX_GAS_LIMIT);

    let result1 = executor.execute_transaction_without_commit(&tx1).expect("execute tx1");
    let result2 = executor.execute_transaction_without_commit(&tx2).expect("execute tx2");
    let result3 = executor.execute_transaction_without_commit(&tx3).expect("execute tx3");

    executor.commit_transaction(result2);
    executor.commit_transaction(result3);
    executor.commit_transaction(result1);

    let taken = executor.take_pending_commit_error().expect("rejection is latched");
    assert!(
        format!("{:?}", taken).contains("TransactionGasLimitMoreThanAvailableBlockGas"),
        "Taken error should be the commit-time rejection"
    );
    assert!(executor.pending_commit_error().is_none(), "Taking the error should clear it");

    let (_, block_result) = executor.finish().expect("Block should finish once acknowledged");
    assert_eq!(block_result.receipts.len(), 2, "Should have 2 receipts (tx1 was rejected)");
}

/// Tests that the atomic trait path never latches: `execute_transaction` executes and commits
/// without releasing the executor in between, so a transaction that does not fit is rejected by
/// the admission check up front and the commit-time re-check has nothing left to catch.
#[test]
fn test_execute_transaction_rejects_up_front_without_latching() {
    let mut db = create_race_database();
    let mut state = State::builder().with_database(&mut db).build();
    let external_envs = TestExternalEnvs::<Infallible>::new();
    let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);
    let evm = evm_factory.create_evm(&mut state, create_race_evm_env());
    let (block_ctx, chain_spec) = create_race_block_ctx();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let mut executor = MegaBlockExecutor::new(evm, block_ctx, chain_spec, receipt_builder);

    let tx1 = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);
    let tx2 = create_transaction_with_caller(CALLER2, 0, RACE_TX_GAS_LIMIT);
    let tx3 = create_transaction_with_caller(CALLER3, 0, RACE_TX_GAS_LIMIT);

    assert!(executor.execute_transaction(&tx1).is_ok(), "First transaction should be admitted");
    assert!(executor.execute_transaction(&tx2).is_ok(), "Second transaction should be admitted");

    let result3 = executor.execute_transaction(&tx3);
    assert!(result3.is_err(), "Third transaction should be rejected - block at capacity");
    let err_msg = format!("{:?}", result3.unwrap_err());
    assert!(
        err_msg.contains("TransactionGasLimitMoreThanAvailableBlockGas"),
        "Error should mention TransactionGasLimitMoreThanAvailableBlockGas, got: {}",
        err_msg
    );

    // The rejection happened before execution, so there is nothing to latch and the block stands.
    assert!(
        executor.pending_commit_error().is_none(),
        "An up-front rejection must not latch a commit error"
    );
    let (_, block_result) = executor.finish().expect("Block should finish successfully");
    assert_eq!(block_result.receipts.len(), 2, "Should have 2 receipts (tx3 was rejected)");
}

#[test]
fn test_block_limiter_reports_usage_and_enforces_a_limit_changed_mid_block() {
    let mut state = race_state();
    let mut executor = race_executor(&mut state);
    let tx1 = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);
    let tx2 = create_transaction_with_caller(CALLER2, 0, RACE_TX_GAS_LIMIT);

    let gas = executor.execute_transaction(&tx1).unwrap().tx_gas_used();

    let limiter = executor.block_limiter();
    assert_eq!(limiter.block_gas_used, gas);
    assert_eq!(limiter.block_tx_size_used, tx1.encode_2718_len() as u64);
    assert_eq!(limiter.block_da_size_used, tx1.estimated_da_size());

    executor.block_limiter_mut().limits.tx_gas_limit = RACE_TX_GAS_LIMIT - 1;
    let err = executor.execute_transaction(&tx2).unwrap_err();

    assert_tx_gas_limit_rejection(err, tx2.tx_hash(), RACE_TX_GAS_LIMIT, RACE_TX_GAS_LIMIT - 1);
    assert_eq!(executor.receipts().len(), 1);
}

#[test]
fn test_commit_transaction_outcome_rechecks_by_value_carriers_by_their_own_parts() {
    let mut state = race_state();
    let mut executor = race_executor(&mut state);
    let tx1 = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);
    let tx2 = create_transaction_with_caller(CALLER2, 0, RACE_TX_GAS_LIMIT - 1);
    let recovered = executor.run_transaction(tx1.as_recovered_ref()).unwrap();
    let enriched =
        executor.run_transaction(EnrichedMegaTx::new_slow(tx2.as_recovered_ref())).unwrap();

    let limit = RACE_TX_GAS_LIMIT - 2;
    executor.block_limiter_mut().limits.tx_gas_limit = limit;
    let recovered_err = executor.commit_transaction_outcome(recovered.clone()).unwrap_err();
    let enriched_err = executor.commit_transaction_outcome(enriched.clone()).unwrap_err();

    assert_tx_gas_limit_rejection(recovered_err, tx1.tx_hash(), RACE_TX_GAS_LIMIT, limit);
    assert_tx_gas_limit_rejection(enriched_err, tx2.tx_hash(), RACE_TX_GAS_LIMIT - 1, limit);
    assert!(executor.receipts().is_empty());

    executor.block_limiter_mut().limits.tx_gas_limit = RACE_TX_GAS_LIMIT;
    executor.commit_transaction_outcome(recovered).unwrap();
    executor.commit_transaction_outcome(enriched).unwrap();
    assert_eq!(executor.receipts().len(), 2);
}

#[test]
fn test_block_tx_outcome_returns_the_result_and_state_execution_produced() {
    let mut state = race_state();
    let mut executor = race_executor(&mut state);
    let tx = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);

    let outcome = executor.execute_transaction_without_commit(&tx).unwrap();
    let produced = outcome.inner.result_and_state.clone();

    assert!(produced.result.is_success());
    assert_eq!(produced.result.logs().len(), 1);
    assert_eq!(produced.state[&CALLER].info.nonce, 1);
    assert_eq!(outcome.result(), &produced);
    assert_eq!(outcome.into_result(), produced);
}

#[test]
fn test_commit_condition_no_executes_the_transaction_without_committing_it() {
    let mut state = race_state();
    let mut executor = race_executor(&mut state);
    let tx = create_transaction_with_caller(CALLER, 0, RACE_TX_GAS_LIMIT);

    let mut seen = None;
    let skipped = executor
        .execute_transaction_with_commit_condition(&tx, |outcome| {
            seen = Some(outcome.result().result.tx_gas_used());
            CommitChanges::No
        })
        .unwrap();

    assert!(skipped.is_none());
    assert!(seen.is_some_and(|gas| gas > 0));
    assert!(executor.receipts().is_empty());
    assert_eq!(executor.block_limiter().block_gas_used, 0);

    let committed =
        executor.execute_transaction_with_commit_condition(&tx, |_| CommitChanges::Yes).unwrap();

    assert_eq!(committed.map(|gas| gas.tx_gas_used()), seen);
    assert_eq!(executor.receipts().len(), 1);
}
