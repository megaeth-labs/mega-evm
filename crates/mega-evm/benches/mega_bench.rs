//! Benchmarks for mega-evm specific features.
//!
//! These benchmarks exercise code paths unique to mega-evm:
//! - **`volatile_data`**: Gas detention from block env opcodes (COINBASE, TIMESTAMP, etc.)
//! - **`gas_detention_computation`**: Impact of gas detention on subsequent heavy computation
//! - **`log_opcodes`**: LOG0-LOG4 with dual gas model (compute + storage gas)
//! - **`sstore_heavy`**: SSTORE-intensive workloads triggering resource limit tracking
//! - **`system_contract_single` / `system_contract_100x`**: System contract call interception
//!   overhead
//! - **`delegatecall_system_contract`**: DELEGATECALL vs CALL to system contracts
//! - **`oracle_sload`**: Oracle forced-cold SLOAD vs regular SLOAD
//! - **`create_deploy`**: CREATE/CREATE2 contract deployment with resource tracking
//! - **`selfdestruct`**: SELFDESTRUCT behavior across specs
//! - **`call_value_empty_account`**: CALL with value to empty accounts (dynamic gas)
//! - **`mixed_workload`**: Realistic combined workload
//! - **`eip7702_authlist`**: REX5 pre-execution authority-list scan scaling with list size
//! - **`staticcall_selfdestruct`**: SELFDESTRUCT inside a STATICCALL frame vs a STOP control
//! - **`halting_call_window`**: CALL-family frames that halt before revm's body loads their target,
//!   where the handlers recreate the journal entries the deployed schedule left

#![allow(missing_docs)]

use alloy_eips::eip7702::{Authorization, RecoveredAuthority, RecoveredAuthorization};
use alloy_primitives::{address, Address, Bytes, Signature, TxKind, B256, U256};
use alloy_sol_types::SolCall;
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use mega_evm::{
    alloy_consensus::{Signed, TxLegacy},
    revm::inspector::NoOpInspector,
    sandbox::{SandboxDb, SandboxInspector},
    test_utils::{BytecodeBuilder, MemoryDatabase},
    EmptyExternalEnv, ExternalEnvTypes, IKeylessDeploy, MegaContext, MegaEvm, MegaSpecId,
    MegaTransaction, KEYLESS_DEPLOY_ADDRESS,
};
use revm::{
    bytecode::opcode::{
        ADD, CALL, CALLCODE, CODECOPY, COINBASE, CREATE, CREATE2, DELEGATECALL, GAS, LOG0, LOG1,
        LOG2, LOG4, NUMBER, POP, PUSH0, RETURN, SELFDESTRUCT, SLOAD, SSTORE, STATICCALL, STOP,
        TIMESTAMP,
    },
    context::tx::TxEnvBuilder,
    interpreter::{
        interpreter::EthInterpreter, CallInputs, CallOutcome, CreateInputs, CreateOutcome,
        Interpreter,
    },
    ExecuteEvm as _,
};
use std::{cell::RefCell, rc::Rc};

mod common;
use common::{
    register_all, register_all_suffixed, register_mega_specs, register_mega_specs_suffixed,
    register_mega_suffixed, Account, TxSpec, Workload,
};

const CALLER: Address = address!("0000000000000000000000000000000000100000");
const CONTRACT: Address = address!("0000000000000000000000000000000000100002");
const SECONDARY: Address = address!("0000000000000000000000000000000000100003");

/// Gas limit shared by every mega-feature workload — high enough that the
/// bench never halts on the EVM gas limit, leaving mega's own resource limits
/// as the only relevant ceiling.
const FEATURE_GAS_LIMIT: u64 = 10_000_000_000;

/// A funded `CALLER` calling a contract at `CONTRACT` holding `code`, under the
/// shared feature gas limit with empty calldata. Covers most mega benches; the
/// few with extra accounts or a different target build their `Workload` inline.
fn mega_contract_workload(code: Bytes) -> Workload {
    Workload::single(
        vec![
            Account::new(CONTRACT).code(code),
            Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
        ],
        TxSpec::call(CALLER, CONTRACT).gas_limit(FEATURE_GAS_LIMIT),
    )
}

//
// ============================================================================
// Volatile Data Access Benchmarks
// ============================================================================
//

const VOLATILE_ITERATIONS: usize = 100;

fn generate_baseline_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder.push_number(1u64).push_number(2u64).append(ADD).append(POP);
    }
    builder.build()
}

fn generate_coinbase_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder.append(COINBASE).append(POP);
    }
    builder.build()
}

fn generate_timestamp_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder.append(TIMESTAMP).append(POP);
    }
    builder.build()
}

fn generate_number_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder.append(NUMBER).append(POP);
    }
    builder.build()
}

fn bench_volatile_data(c: &mut Criterion) {
    let variants: &[(&str, Bytes)] = &[
        ("baseline_add", generate_baseline_bytecode(VOLATILE_ITERATIONS)),
        ("coinbase", generate_coinbase_bytecode(VOLATILE_ITERATIONS)),
        ("timestamp", generate_timestamp_bytecode(VOLATILE_ITERATIONS)),
        ("number", generate_number_bytecode(VOLATILE_ITERATIONS)),
    ];

    let mut group = c.benchmark_group("volatile_data");
    for (variant, bytecode) in variants {
        register_mega_suffixed(&mut group, variant, &mega_contract_workload(bytecode.clone()));
    }
    group.finish();
}

//
// ============================================================================
// Gas Detention + Computation Benchmark
// ============================================================================
//
// Measures the impact of gas detention on subsequent heavy computation.
// After accessing volatile data, every subsequent opcode must check the
// detained compute gas limit. This benchmark isolates that overhead.
//

fn bench_gas_detention_computation(c: &mut Criterion) {
    // Heavy computation only (500 ADD ops) — no volatile access
    let computation_only = {
        let mut builder = BytecodeBuilder::default();
        for _ in 0..500 {
            builder = builder.push_number(1u64).push_number(2u64).append(ADD).append(POP);
        }
        builder.build()
    };

    // Volatile access THEN heavy computation (COINBASE + 500 ADD ops)
    // Every ADD after COINBASE must check the detained gas cap.
    let volatile_then_compute = {
        let mut builder = BytecodeBuilder::default();
        builder = builder.append(COINBASE).append(POP);
        for _ in 0..500 {
            builder = builder.push_number(1u64).push_number(2u64).append(ADD).append(POP);
        }
        builder.build()
    };

    let mut group = c.benchmark_group("gas_detention_computation");
    register_mega_suffixed(
        &mut group,
        "compute_only_500",
        &mega_contract_workload(computation_only),
    );
    register_mega_suffixed(
        &mut group,
        "volatile_then_compute_500",
        &mega_contract_workload(volatile_then_compute),
    );
    group.finish();
}

//
// ============================================================================
// LOG Opcode Benchmarks
// ============================================================================
//

const LOG_ITERATIONS: usize = 50;

fn generate_log0_bytecode(iterations: usize, data_size: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder.push_number(data_size as u64).push_number(0u64).append(LOG0);
    }
    builder.build()
}

fn generate_log2_bytecode(iterations: usize, data_size: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder
            .push_number(0xdead_beef_u64)
            .push_number(0xcafe_babe_u64)
            .push_number(data_size as u64)
            .push_number(0u64)
            .append(LOG2);
    }
    builder.build()
}

fn generate_log4_bytecode(iterations: usize, data_size: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder
            .push_number(0x1111_u64)
            .push_number(0x2222_u64)
            .push_number(0x3333_u64)
            .push_number(0x4444_u64)
            .push_number(data_size as u64)
            .push_number(0u64)
            .append(LOG4);
    }
    builder.build()
}

fn bench_log_opcodes(c: &mut Criterion) {
    let variants: &[(&str, Bytes)] = &[
        ("log0_32b", generate_log0_bytecode(LOG_ITERATIONS, 32)),
        ("log0_256b", generate_log0_bytecode(LOG_ITERATIONS, 256)),
        ("log2_32b", generate_log2_bytecode(LOG_ITERATIONS, 32)),
        ("log4_32b", generate_log4_bytecode(LOG_ITERATIONS, 32)),
        ("log4_256b", generate_log4_bytecode(LOG_ITERATIONS, 256)),
    ];

    let mut group = c.benchmark_group("log_opcodes");
    for (variant, bytecode) in variants {
        register_all_suffixed(&mut group, variant, &mega_contract_workload(bytecode.clone()));
    }
    group.finish();
}

//
// ============================================================================
// SSTORE Heavy Benchmarks
// ============================================================================
//

const SSTORE_ITERATIONS: usize = 100;

fn generate_sstore_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for i in 0..iterations {
        builder = builder.push_number(i as u64 + 1).push_number(i as u64).append(SSTORE);
    }
    builder.build()
}

fn generate_sload_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for i in 0..iterations {
        builder = builder.push_number(i as u64).append(SLOAD).append(POP);
    }
    builder.build()
}

fn generate_sstore_sload_bytecode(iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for i in 0..iterations {
        builder = builder
            .push_number(i as u64 + 1)
            .push_number(i as u64)
            .append(SSTORE)
            .push_number(i as u64)
            .append(SLOAD)
            .append(POP);
    }
    builder.build()
}

fn bench_sstore(c: &mut Criterion) {
    let variants: &[(&str, Bytes)] = &[
        ("sstore_100", generate_sstore_bytecode(SSTORE_ITERATIONS)),
        ("sload_100", generate_sload_bytecode(SSTORE_ITERATIONS)),
        ("sstore_sload_100", generate_sstore_sload_bytecode(SSTORE_ITERATIONS)),
    ];

    let mut group = c.benchmark_group("sstore_heavy");
    for (variant, bytecode) in variants {
        register_all_suffixed(&mut group, variant, &mega_contract_workload(bytecode.clone()));
    }
    group.finish();
}

//
// ============================================================================
// CREATE / CREATE2 Contract Deployment Benchmarks
// ============================================================================
//
// Exercises:
// - forward_gas_ext (98/100 gas forwarding rule)
// - storage_gas_ext (SALT dynamic gas for new account/contract)
// - State growth tracking
// - Data size tracking (deployed code size)
//

/// Build bytecode that deploys a minimal contract via CREATE.
/// The init code stores a small runtime bytecode and returns it.
fn make_create_bytecode(n_deploys: usize) -> Bytes {
    // Init code that deploys an empty contract: PUSH1 0x00 PUSH1 0x00 RETURN.
    let init_code: [u8; 5] = [0x60, 0x00, 0x60, 0x00, 0xf3];

    let mut builder = BytecodeBuilder::default();
    builder = builder.mstore(0, init_code);

    for _ in 0..n_deploys {
        builder = builder
            .push_number(5u64) // size of init code
            .push_number(0u64) // memory offset
            .push_number(0u64) // value
            .append(CREATE)
            .append(POP); // discard deployed address
    }
    builder.build()
}

/// Build bytecode that deploys a minimal contract via CREATE2 with varying salts.
fn make_create2_bytecode(n_deploys: usize) -> Bytes {
    let init_code: [u8; 5] = [0x60, 0x00, 0x60, 0x00, 0xf3];

    let mut builder = BytecodeBuilder::default();
    builder = builder.mstore(0, init_code);

    for i in 0..n_deploys {
        builder = builder
            .push_number(i as u64) // salt (different each time)
            .push_number(5u64) // size
            .push_number(0u64) // offset
            .push_number(0u64) // value
            .append(CREATE2)
            .append(POP);
    }
    builder.build()
}

fn bench_create_deploy(c: &mut Criterion) {
    let variants: &[(&str, Bytes)] =
        &[("create_10", make_create_bytecode(10)), ("create2_10", make_create2_bytecode(10))];

    let mut group = c.benchmark_group("create_deploy");
    group.sample_size(10);

    for (variant, bytecode) in variants {
        register_all_suffixed(&mut group, variant, &mega_contract_workload(bytecode.clone()));
    }
    group.finish();
}

//
// ============================================================================
// SELFDESTRUCT Benchmark
// ============================================================================
//
// SELFDESTRUCT behavior varies by spec:
// - EQUIVALENCE: Standard EIP-6780 behavior
// - MINI_REX ~ REX1: Disabled (halts execution)
// - REX2+: Re-enabled with EIP-6780 semantics
// - REX4+: Also marks beneficiary balance access for gas detention
//

fn bench_selfdestruct(c: &mut Criterion) {
    // SELFDESTRUCT(target) — send remaining balance to target
    let selfdestruct_code: Bytes = vec![PUSH0, SELFDESTRUCT].into();

    // Specs where SELFDESTRUCT is allowed
    let selfdestruct_specs: &[(&str, MegaSpecId)] = &[
        ("equivalence", MegaSpecId::EQUIVALENCE),
        ("rex2", MegaSpecId::REX2),
        ("rex4", MegaSpecId::REX4),
        ("rex5", MegaSpecId::REX5),
    ];

    let mut group = c.benchmark_group("selfdestruct");
    // A subject rebuilds the DB from the workload each iteration (SELFDESTRUCT
    // modifies state), and `allow_halt` covers the specs where it is disabled.
    let workload = mega_contract_workload(selfdestruct_code).allow_halt();
    register_mega_specs(&mut group, selfdestruct_specs, &workload);
    group.finish();
}

//
// ============================================================================
// CALL with Value to Empty Account Benchmark
// ============================================================================
//
// When CALL transfers value to an empty (non-existent) account, mega-evm
// charges dynamic account creation gas via SALT bucket pricing.
// This benchmark compares:
// - CALL with value to existing account (no creation cost)
// - CALL with value to empty account (triggers account creation gas)
//

fn bench_call_value_empty_account(c: &mut Criterion) {
    let existing_target: Address = address!("cccccccccccccccccccccccccccccccccccccccc");
    let empty_target: Address = address!("dddddddddddddddddddddddddddddddddddddddd");

    // Build bytecode: CALL(gas, target, value=1wei, argsOff=0, argsLen=0, retOff=0, retLen=0)
    let make_call_with_value = |target: Address, n: usize| -> Bytes {
        let mut builder = BytecodeBuilder::default();
        for _ in 0..n {
            builder = builder
                .push_number(0u64) // retSize
                .push_number(0u64) // retOffset
                .push_number(0u64) // argsSize
                .push_number(0u64) // argsOffset
                .push_number(1u64) // value = 1 wei
                .push_address(target)
                .append(GAS)
                .append(CALL)
                .append(POP);
        }
        builder.build()
    };

    let call_existing = make_call_with_value(existing_target, 50);
    let call_empty = make_call_with_value(empty_target, 50);

    let mut group = c.benchmark_group("call_value_empty_account");

    // Variant: existing target has a balance; CALL hits an existing account.
    let existing = Workload::single(
        vec![
            Account::new(CONTRACT).code(call_existing),
            Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
            Account::new(existing_target).balance(U256::from(1)),
        ],
        TxSpec::call(CALLER, CONTRACT).gas_limit(FEATURE_GAS_LIMIT),
    );
    register_all_suffixed(&mut group, "existing_account_50", &existing);

    // Variant: empty target — CALL with value triggers account creation gas.
    register_all_suffixed(&mut group, "empty_account_50", &mega_contract_workload(call_empty));

    group.finish();
}

//
// ============================================================================
// System Contract Interception Benchmarks
// ============================================================================
//

/// Oracle contract address.
const ORACLE_ADDRESS: Address = address!("6342000000000000000000000000000000000001");

fn make_staticcall_bytecode(target: Address, selector: [u8; 4]) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    builder = builder.mstore(0, selector);
    builder = builder
        .push_number(32u64)
        .push_number(32u64)
        .push_number(4u64)
        .push_number(0u64)
        .push_address(target)
        .append(GAS)
        .append(STATICCALL)
        .append(POP);
    builder.build()
}

fn make_repeated_staticcall_bytecode(
    target: Address,
    selector: [u8; 4],
    iterations: usize,
) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    builder = builder.mstore(0, selector);
    for _ in 0..iterations {
        builder = builder
            .push_number(32u64)
            .push_number(32u64)
            .push_number(4u64)
            .push_number(0u64)
            .push_address(target)
            .append(GAS)
            .append(STATICCALL)
            .append(POP);
    }
    builder.build()
}

fn bench_system_contract(c: &mut Criterion) {
    let access_control_addr: Address = address!("6342000000000000000000000000000000000004");
    let is_disabled_selector: [u8; 4] = [0x9e, 0x8e, 0x7b, 0xc0];
    let limit_control_addr: Address = address!("6342000000000000000000000000000000000005");
    let remaining_gas_selector: [u8; 4] = [0xde, 0x85, 0xee, 0xf5];
    let empty_contract_code = Bytes::from_static(&[STOP]);

    // A `CONTRACT` that STATICCALLs `SECONDARY` (a regular contract), used as
    // the non-system-contract baseline for the interception comparison.
    let regular_workload = |code: Bytes| {
        Workload::single(
            vec![
                Account::new(CONTRACT).code(code),
                Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
                Account::new(SECONDARY).code(empty_contract_code.clone()),
            ],
            TxSpec::call(CALLER, CONTRACT).gas_limit(FEATURE_GAS_LIMIT),
        )
    };

    // REX5 is included so the `frame_init` hot path additions (CALL_STACK_LIMIT
    // depth guard + zero-copy `peek_selector`) are measured against REX4 as the
    // pre-fix baseline. Both specs go through the same interceptor dispatch on
    // CALL/STATICCALL to a system contract, so the delta isolates the new logic.
    const SYSTEM_CONTRACT_SPECS: &[(&str, MegaSpecId)] =
        &[("rex4", MegaSpecId::REX4), ("rex5", MegaSpecId::REX5)];

    // Single call benchmarks
    {
        let mut group = c.benchmark_group("system_contract_single");
        register_mega_specs_suffixed(
            &mut group,
            SYSTEM_CONTRACT_SPECS,
            "access_control",
            &mega_contract_workload(make_staticcall_bytecode(
                access_control_addr,
                is_disabled_selector,
            )),
        );
        register_mega_specs_suffixed(
            &mut group,
            SYSTEM_CONTRACT_SPECS,
            "limit_control",
            &mega_contract_workload(make_staticcall_bytecode(
                limit_control_addr,
                remaining_gas_selector,
            )),
        );
        register_mega_specs_suffixed(
            &mut group,
            SYSTEM_CONTRACT_SPECS,
            "regular_contract",
            &regular_workload(make_staticcall_bytecode(SECONDARY, [0x00, 0x00, 0x00, 0x00])),
        );
        group.finish();
    }

    // Repeated calls (100 iterations)
    {
        let n = 100;
        let mut group = c.benchmark_group("system_contract_100x");
        register_mega_specs_suffixed(
            &mut group,
            SYSTEM_CONTRACT_SPECS,
            "access_control",
            &mega_contract_workload(make_repeated_staticcall_bytecode(
                access_control_addr,
                is_disabled_selector,
                n,
            )),
        );
        register_mega_specs_suffixed(
            &mut group,
            SYSTEM_CONTRACT_SPECS,
            "limit_control",
            &mega_contract_workload(make_repeated_staticcall_bytecode(
                limit_control_addr,
                remaining_gas_selector,
                n,
            )),
        );
        register_mega_specs_suffixed(
            &mut group,
            SYSTEM_CONTRACT_SPECS,
            "regular_contract",
            &regular_workload(make_repeated_staticcall_bytecode(
                SECONDARY,
                [0x00, 0x00, 0x00, 0x00],
                n,
            )),
        );
        group.finish();
    }
}

//
// ============================================================================
// DELEGATECALL to System Contract Benchmark
// ============================================================================
//
// System contracts are intercepted on CALL but NOT on DELEGATECALL.
// DELEGATECALL falls through to on-chain bytecode (or reverts if no code).
// This is a security-relevant boundary.
//

fn bench_delegatecall_system_contract(c: &mut Criterion) {
    let access_control_addr: Address = address!("6342000000000000000000000000000000000004");
    let is_disabled_selector: [u8; 4] = [0x9e, 0x8e, 0x7b, 0xc0];
    let rex4: &[(&str, MegaSpecId)] = &[("rex4", MegaSpecId::REX4)];

    // STATICCALL to system contract — intercepted, returns result
    let staticcall_code = make_staticcall_bytecode(access_control_addr, is_disabled_selector);

    // DELEGATECALL to system contract — NOT intercepted, falls through
    let delegatecall_code = {
        let mut builder = BytecodeBuilder::default();
        builder = builder.mstore(0, is_disabled_selector);
        // DELEGATECALL(gas, target, argsOffset, argsSize, retOffset, retSize)
        builder = builder
            .push_number(32u64) // retSize
            .push_number(32u64) // retOffset
            .push_number(4u64) // argsSize
            .push_number(0u64) // argsOffset
            .push_address(access_control_addr)
            .append(GAS)
            .append(DELEGATECALL)
            .append(POP);
        builder.build()
    };

    let mut group = c.benchmark_group("delegatecall_system_contract");
    register_mega_specs_suffixed(
        &mut group,
        rex4,
        "staticcall_intercepted",
        &mega_contract_workload(staticcall_code),
    );
    // DELEGATECALL falls through to absent bytecode and may halt, so allow it.
    register_mega_specs_suffixed(
        &mut group,
        rex4,
        "delegatecall_not_intercepted",
        &mega_contract_workload(delegatecall_code).allow_halt(),
    );
    group.finish();
}

//
// ============================================================================
// Oracle SLOAD Benchmark
// ============================================================================
//

fn bench_oracle_sload(c: &mut Criterion) {
    let sload_bytecode = generate_sload_bytecode(50);

    let mut group = c.benchmark_group("oracle_sload");
    // Regular SLOAD against a normal contract.
    register_mega_suffixed(
        &mut group,
        "regular_sload_50",
        &mega_contract_workload(sload_bytecode.clone()),
    );
    // Oracle SLOAD: the same bytecode runs at the oracle address, where reads
    // are forced cold.
    let oracle = Workload::single(
        vec![
            Account::new(ORACLE_ADDRESS).code(sload_bytecode),
            Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
        ],
        TxSpec::call(CALLER, ORACLE_ADDRESS).gas_limit(FEATURE_GAS_LIMIT),
    );
    register_mega_suffixed(&mut group, "oracle_sload_50", &oracle);
    group.finish();
}

//
// ============================================================================
// Mixed Workload Benchmark
// ============================================================================
//

fn generate_mixed_workload_bytecode() -> Bytes {
    let mut builder = BytecodeBuilder::default();
    // Volatile data access
    builder = builder.append(TIMESTAMP).append(POP).append(COINBASE).append(POP);
    // Storage writes
    for i in 0..20u64 {
        builder = builder.push_number(i + 1).push_number(i).append(SSTORE);
    }
    // Log emissions
    for _ in 0..10 {
        builder =
            builder.push_number(0xdead_beef_u64).push_number(32u64).push_number(0u64).append(LOG1);
    }
    // Computation
    for _ in 0..50 {
        builder = builder.push_number(1u64).push_number(2u64).append(ADD).append(POP);
    }
    builder.build()
}

fn bench_mixed_workload(c: &mut Criterion) {
    let mut group = c.benchmark_group("mixed_workload");
    register_all(&mut group, &mega_contract_workload(generate_mixed_workload_bytecode()));
    group.finish();
}

//
// ============================================================================
// EIP-7702 Authorization-List Scaling Benchmark
// ============================================================================
//
// REX5 records state growth for EIP-7702 authority accounts during
// pre-execution (`record_eip7702_authority_state_growth`). For each
// authorization it consults a transaction-local collection of already-seen
// authorities; with a `Vec` that lookup is O(N) per authorization, hence O(N²)
// over the list — a node-CPU amplification an attacker can drive with ~1200
// unique authorities in one 30M-gas type-4 tx. The `BTreeMap`-based
// implementation bounds the pass at O(N log N).
//
// The benchmark sweeps the authority count so a quadratic term shows up as
// super-linear growth (a map-based implementation grows linearly). Authorities
// are pre-recovered (`RecoveredAuthority::Valid`) so no ecrecover cost dilutes
// the measured scan; each is distinct and absent from state, so every one
// passes validation and exercises the full lookup.
//
// This bench builds the mega EVM directly instead of going through the
// `Workload` harness: `TxSpec` is deliberately backend-agnostic and carries no
// authorization list, and only mega rows are meaningful for this REX5-only
// pre-execution path.
//

const AUTH_DELEGATE: Address = address!("0000000000000000000000000000000000900001");

fn make_recovered_auth_list(n: usize) -> Vec<RecoveredAuthorization> {
    (0..n)
        .map(|i| {
            let mut bytes = [0u8; 20];
            bytes[12..20].copy_from_slice(&((i as u64) + 0x0010_0000).to_be_bytes());
            RecoveredAuthorization::new_unchecked(
                // chain_id 0 = chain-agnostic, always valid regardless of cfg
                Authorization { chain_id: U256::ZERO, address: AUTH_DELEGATE, nonce: 0 },
                RecoveredAuthority::Valid(Address::from(bytes)),
            )
        })
        .collect()
}

fn bench_eip7702_authlist(c: &mut Criterion) {
    let mut group = c.benchmark_group("eip7702_authlist");
    for &n in &[150usize, 400, 800, 1200] {
        let auth_list = make_recovered_auth_list(n);
        let db =
            MemoryDatabase::default().account_balance(CALLER, U256::from(10).pow(U256::from(24)));
        group.bench_function(format!("rex5/{n}"), |b| {
            b.iter(|| {
                let mut context = MegaContext::new(db.clone(), MegaSpecId::REX5);
                // Match the harness's Mega subject: the op-revm base panics on
                // unset operator-fee fields, so zero them explicitly.
                context.modify_chain(|chain| {
                    chain.operator_fee_scalar = Some(U256::ZERO);
                    chain.operator_fee_constant = Some(U256::ZERO);
                });
                let mut evm = MegaEvm::<_, NoOpInspector, EmptyExternalEnv>::new(context);
                let tx = TxEnvBuilder::new()
                    .caller(CALLER)
                    .call(CONTRACT)
                    .gas_limit(100_000_000)
                    .authorization_list_recovered(auth_list.clone())
                    .build_fill();
                let mut mega_tx = MegaTransaction(op_revm::OpTransaction::new(tx));
                mega_tx.enveloped_tx = Some(Bytes::new());
                black_box(evm.transact(mega_tx))
            })
        });
    }
    group.finish();
}

//
// ============================================================================
// STATICCALL → SELFDESTRUCT Unmetered-Work Benchmark
// ============================================================================
//
// Without the `is_static` early-exit guard, the REX5 SELFDESTRUCT wrapper
// (`storage_gas_ext::selfdestruct`) inspects the beneficiary and caller
// accounts and runs SALT account-creation pricing BEFORE the inner interpreter
// reaches revm's static-context check and halts. Inside a STATICCALL frame
// that host work is always wasted: the frame reverts. An attacker repeats it
// via STATICCALL → selfdestruct in a loop.
//
// The parent loops fixed-gas STATICCALLs to a SELFDESTRUCT child; a STOP-child
// row is the control the early-exit guard must NOT change, so the wasted host
// work is the difference between the two rows.
//

const SD_CHILD: Address = address!("00000000000000000000000000000000000a0001");

/// Parent that performs `iterations` STATICCALLs to `target`, each forwarding a
/// fixed `gas_each` (not all remaining gas, so one reverting child cannot drain
/// the parent), then STOPs.
fn make_repeated_staticcall_fixedgas(target: Address, gas_each: u64, iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder
            .push_number(0u64) // retSize
            .push_number(0u64) // retOffset
            .push_number(0u64) // argsSize
            .push_number(0u64) // argsOffset
            .push_address(target)
            .push_number(gas_each) // forwarded gas (fixed)
            .append(STATICCALL)
            .append(POP);
    }
    builder.append(STOP).build()
}

fn bench_staticcall_selfdestruct(c: &mut Criterion) {
    const ITERS: usize = 500;
    const GAS_EACH: u64 = 200_000;
    let parent_code = make_repeated_staticcall_fixedgas(SD_CHILD, GAS_EACH, ITERS);
    // SELFDESTRUCT(beneficiary=0): halts on the static-context check inside revm.
    let sd_child: Bytes = vec![PUSH0, SELFDESTRUCT].into();
    // control: pure STOP — same STATICCALL frame cost, no SELFDESTRUCT host work.
    let stop_child: Bytes = vec![STOP].into();

    let workload = |child_code: Bytes| {
        Workload::single(
            vec![
                Account::new(CONTRACT).code(parent_code.clone()),
                // fund the child so the SELFDESTRUCT `has_value` branch (SALT
                // pricing) triggers
                Account::new(SD_CHILD).code(child_code).balance(U256::from(1u64)),
                Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
            ],
            TxSpec::call(CALLER, CONTRACT).gas_limit(FEATURE_GAS_LIMIT),
        )
    };

    const REX5_ONLY: &[(&str, MegaSpecId)] = &[("rex5", MegaSpecId::REX5)];
    let mut group = c.benchmark_group("staticcall_selfdestruct");
    register_mega_specs_suffixed(
        &mut group,
        REX5_ONLY,
        &format!("selfdestruct_child/{ITERS}"),
        &workload(sd_child),
    );
    register_mega_specs_suffixed(
        &mut group,
        REX5_ONLY,
        &format!("stop_child/{ITERS}"),
        &workload(stop_child),
    );
    group.finish();
}

//
// ============================================================================
// SALT Dynamic-Gas Benchmarks
// ============================================================================
//
// Isolates the SALT dynamic-gas path cost. For each storage-write workload,
// three rows run the SAME spec + workload:
//   - `revm_pinned`: the env-agnostic absolute floor (no mega overhead).
//   - `rex5`:        mega over `EmptyExternalEnv`, where the SALT path short-circuits to a constant
//     `MIN_BUCKET_SIZE` (no hash, no map lookup).
//   - `rex5_salt`:   mega over a crowded `TestExternalEnvs` (FNV hash + HashMap lookup + multiply
//     per touched bucket).
// The `rex5_salt` − `rex5` gap is the isolated SALT-path cost.
//
// There is NO multiplier sweep: the bucket-capacity multiplier changes the gas
// AMOUNT charged, not the compute performed, so it does not move wall-clock time
// (verified empirically — x1 ≈ x32). A single crowded capacity
// (32 × MIN_BUCKET_SIZE) keeps the multiply operand non-trivial; what exercises
// the path is the number of distinct buckets touched, which `sstore_100` already
// drives to ~100.
//
// Only SSTORE / new-account / CREATE consult the SALT bucket multiplier; LOG
// storage gas uses a FIXED 10× multiplier (compile-time constants charged in
// `storage_gas_ext::log` without calling `load_bucket_cost_multiplier`), so a
// LOG workload would show ~0 gap — the crowded `TestExternalEnvs` is inert for
// LOG. The workloads below are therefore limited to `sstore_100` and `create_10`,
// both of which genuinely drive `load_bucket_cost_multiplier`.

fn bench_salt_dynamic_gas(c: &mut Criterion) {
    use mega_evm::MIN_BUCKET_SIZE;

    let workloads: &[(&str, Bytes)] = &[
        ("sstore_100", generate_sstore_bytecode(SSTORE_ITERATIONS)),
        ("create_10", make_create_bytecode(10)),
    ];

    let mut group = c.benchmark_group("salt_dynamic_gas");
    for (wl_name, bytecode) in workloads {
        let workload = mega_contract_workload(bytecode.clone());
        let crowded = mega_evm::TestExternalEnvs::<core::convert::Infallible>::new()
            .with_default_bucket_capacity(32 * MIN_BUCKET_SIZE as u64);
        common::register_env_isolation(
            &mut group,
            MegaSpecId::REX5,
            "rex5",
            "rex5_salt",
            crowded,
            wl_name,
            &workload,
        );
    }
    group.finish();
}

//
// ============================================================================
// Oracle Real-Data Benchmark
// ============================================================================
//
// Characterizes the real oracle SLOAD path (`host.rs::sload`), which no prior
// bench drove with populated oracle storage. At the oracle address `sload`
// forks on `get_oracle_storage(key)`: `Some(value)` early-returns and bypasses
// the journal entirely (oracle HIT); `None` falls through to the full journal
// SLOAD (`inner.sload`) for each slot (oracle MISS).
//
// Three rows, same shape as bench_salt_dynamic_gas:
//   - `revm_pinned`:   raw SLOAD floor — no oracle machinery at all.
//   - `<spec>`:        oracle SLOAD MISS — Mega over EmptyExternalEnv, where `get_oracle_storage`
//     returns `None` and each slot falls through to the journal SLOAD.
//   - `<spec>_oracle`: oracle SLOAD HIT — MegaWithEnv over populated TestExternalEnvs, where
//     `get_oracle_storage` serves real data and early-returns past the journal.
//
// The `<spec>_oracle` − `<spec>` gap is the HIT-vs-MISS *structural* cost of the
// oracle SLOAD path (early-return vs journal traversal), NOT an isolated
// `get_oracle_storage` lookup microcost. The path forks structurally on hit vs
// miss, so — unlike the SALT bucket-multiply — the lookup cost cannot be isolated
// further; this bench characterizes the hit / miss / floor costs of the real
// oracle path. Address-based oracle gas detention fires identically on both mega
// rows, so it does not enter the gap.
//

fn bench_oracle_real_data(c: &mut Criterion) {
    let sload_bytecode = generate_sload_bytecode(50);
    let workload = Workload::single(
        vec![
            Account::new(ORACLE_ADDRESS).code(sload_bytecode),
            Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
        ],
        TxSpec::call(CALLER, ORACLE_ADDRESS).gas_limit(FEATURE_GAS_LIMIT),
    );

    // Populate the first 50 oracle slots with non-zero values.
    let mut env = mega_evm::TestExternalEnvs::<core::convert::Infallible>::new();
    for slot in 0u64..50 {
        env = env.with_oracle_storage(U256::from(slot), U256::from(slot + 1));
    }

    let mut group = c.benchmark_group("oracle_real_data");
    // REX4: includes the revm_pinned floor row (registered only once per group).
    common::register_env_isolation(
        &mut group,
        MegaSpecId::REX4,
        "rex4",
        "rex4_oracle",
        env.clone(),
        "oracle_sload_50",
        &workload,
    );
    // REX5: omit revm_pinned (already registered above — duplicate IDs panic).
    common::register_env_isolation_mega_only(
        &mut group,
        MegaSpecId::REX5,
        "rex5",
        "rex5_oracle",
        env,
        "oracle_sload_50",
        &workload,
    );
    group.finish();
}

//
// ============================================================================
// Keyless Sandbox Hook Benchmark
// ============================================================================
//
// A `KeylessDeploy` call whose constructor spends most of its gas on a compute
// loop, run with and without a sandbox hook attached. The `hook` row pays the
// per-opcode `InspectorBridge` → hook forwarding on top of the plain sandbox
// interception, which is what `no_hook` measures.
//

const KEYLESS_SANDBOX_ITERATIONS: usize = 100;

/// The cheapest hook that still exercises every forwarding hop.
#[derive(Default)]
struct CountingHook {
    steps: u64,
    frames: u64,
}

impl<E: ExternalEnvTypes> SandboxInspector<E> for CountingHook {
    fn step(
        &mut self,
        _interp: &mut Interpreter<EthInterpreter>,
        _context: &mut MegaContext<SandboxDb<'_>, E>,
    ) {
        self.steps += 1;
    }

    fn call(
        &mut self,
        _context: &mut MegaContext<SandboxDb<'_>, E>,
        _inputs: &mut CallInputs,
    ) -> Option<CallOutcome> {
        self.frames += 1;
        None
    }

    fn create(
        &mut self,
        _context: &mut MegaContext<SandboxDb<'_>, E>,
        _inputs: &mut CreateInputs,
    ) -> Option<CreateOutcome> {
        self.frames += 1;
        None
    }
}

/// `keylessDeploy` calldata wrapping a pre-EIP-155 deployment of `init_code`, plus the
/// keyless signer it recovers to.
fn keyless_deploy_call_data(init_code: Bytes) -> (Bytes, Address) {
    let tx = TxLegacy {
        nonce: 0,
        gas_price: 100_000_000_000,
        gas_limit: 5_000_000,
        to: TxKind::Create,
        value: U256::ZERO,
        input: init_code,
        chain_id: None,
    };
    let word = U256::from_be_bytes([0x22; 32]);
    let signed = Signed::new_unchecked(tx, Signature::new(word, word, false), B256::ZERO);
    let signer = signed.recover_signer().expect("keyless signer recovers");
    let mut raw = Vec::new();
    signed.rlp_encode(&mut raw);
    let call = IKeylessDeploy::keylessDeployCall {
        keylessDeploymentTransaction: raw.into(),
        gasLimitOverride: U256::from(100_000_000_u64),
    }
    .abi_encode();
    (call.into(), signer)
}

fn bench_keyless_sandbox_hook(c: &mut Criterion) {
    let mut init_code = BytecodeBuilder::default();
    for _ in 0..KEYLESS_SANDBOX_ITERATIONS {
        init_code = init_code.push_number(1u64).push_number(2u64).append(ADD).append(POP);
    }
    let init_code = init_code
        .push_number(1u8)
        .push_number(0u8)
        .push_number(0u8)
        .append(CODECOPY)
        .push_number(1u8)
        .push_number(0u8)
        .append(RETURN)
        .build();
    let (call_data, signer) = keyless_deploy_call_data(init_code);

    let mut group = c.benchmark_group("keyless_sandbox_hook");
    group.sample_size(10);
    for (row, attach_hook) in [("rex5/no_hook", false), ("rex5/hook", true)] {
        group.bench_function(row, |b| {
            b.iter(|| {
                let mut db = MemoryDatabase::default();
                db.set_account_balance(signer, U256::from(10).pow(U256::from(21)));
                db.set_account_balance(CALLER, U256::from(10).pow(U256::from(18)));
                let mut context = MegaContext::new(&mut db, MegaSpecId::REX5);
                context.modify_chain(|chain| {
                    chain.operator_fee_scalar = Some(U256::ZERO);
                    chain.operator_fee_constant = Some(U256::ZERO);
                });
                let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
                if attach_hook {
                    evm.set_keyless_sandbox_hook(Rc::new(RefCell::new(CountingHook::default())));
                }
                let tx = TxEnvBuilder::new()
                    .caller(CALLER)
                    .call(KEYLESS_DEPLOY_ADDRESS)
                    .gas_limit(FEATURE_GAS_LIMIT)
                    .data(call_data.clone())
                    .build_fill();
                let mut tx = MegaTransaction(op_revm::OpTransaction::new(tx));
                tx.enveloped_tx = Some(Bytes::new());
                let result = evm.transact(tx).expect("keyless deploy executes");
                assert!(result.result.is_success(), "keyless deploy should succeed");
                black_box(result)
            })
        });
    }
    group.finish();
}

//
// ============================================================================
// Halting CALL-Family Window Benchmarks
// ============================================================================
//
// revm 40 charges the CALL family's static gas ahead of revm's body and its
// value-transfer cost ahead of the load, where the schedule MegaETH deployed
// charged both after. A frame that halts on either — or on a memory expansion
// it could have paid for before the static charge — therefore has to recreate
// the journal entries the deployed schedule left behind, which costs a stack
// read and a host load on those exits.
//
// The parent loops fixed-gas CALLs to a child holding one CALLCODE, and the
// forwarded budget picks which exit the child takes. `succeeding` is the
// control the recreation must not touch: it pays the same per-opcode
// bookkeeping (the operand capture) without ever reaching the recreation. The
// `call_succeeding` row is the same control for CALL, where the metered address
// *is* the operand and the whole capture folds away at compile time.
//

const WINDOW_CHILD: Address = address!("00000000000000000000000000000000000b0001");

/// The identity precompile: a CALLCODE operand that is not the child's own
/// address, so on `Rex6` its entry is the one the recreation is about.
const WINDOW_CALLCODE_TARGET: Address = address!("0000000000000000000000000000000000000004");

/// Parent that performs `iterations` CALLs to `target`, each forwarding a fixed
/// `gas_each`, then STOPs.
fn make_repeated_call_fixedgas(target: Address, gas_each: u64, iterations: usize) -> Bytes {
    let mut builder = BytecodeBuilder::default();
    for _ in 0..iterations {
        builder = builder
            .push_number(0u64) // retSize
            .push_number(0u64) // retOffset
            .push_number(0u64) // argsSize
            .push_number(0u64) // argsOffset
            .push_number(0u64) // value
            .push_address(target)
            .push_number(gas_each) // forwarded gas (fixed)
            .append(CALL)
            .append(POP);
    }
    builder.append(STOP).build()
}

/// Child holding one `opcode` call to `target` returning into `ret_size` bytes
/// of memory. Seven `PUSH`es at 3 gas each, so the child reaches the opcode with
/// its forwarded budget minus 21.
fn make_single_call_child(opcode: u8, target: Address, ret_size: u64) -> Bytes {
    BytecodeBuilder::default()
        .push_number(ret_size)
        .push_number(0u64) // retOffset
        .push_number(0u64) // argsSize
        .push_number(0u64) // argsOffset
        .push_number(0u64) // value
        .push_address(target)
        .push_number(0u64) // gas
        .append(opcode)
        .append(STOP)
        .build()
}

fn bench_halting_call_window(c: &mut Criterion) {
    const ITERS: usize = 500;
    /// 150 gas at the opcode: pays the 100-gas static charge, then cannot
    /// afford the 98-gas return-range expansion it could have paid for before.
    const MEMORY_WINDOW_GAS: u64 = 171;
    /// 59 gas at the opcode, short of the static charge itself.
    const STATIC_WINDOW_GAS: u64 = 80;
    /// Enough for the call to run to completion.
    const SUCCEEDING_GAS: u64 = 100_000;

    let workload = |gas_each: u64, child_code: Bytes| {
        Workload::single(
            vec![
                Account::new(CONTRACT).code(make_repeated_call_fixedgas(
                    WINDOW_CHILD,
                    gas_each,
                    ITERS,
                )),
                Account::new(WINDOW_CHILD).code(child_code),
                Account::new(CALLER).balance(U256::from(10).pow(U256::from(18))),
            ],
            TxSpec::call(CALLER, CONTRACT).gas_limit(FEATURE_GAS_LIMIT),
        )
    };

    const REX6_ONLY: &[(&str, MegaSpecId)] = &[("rex6", MegaSpecId::REX6)];
    let callcode_child =
        |ret_size| make_single_call_child(CALLCODE, WINDOW_CALLCODE_TARGET, ret_size);

    let mut group = c.benchmark_group("halting_call_window");
    for (variant, gas_each, child) in [
        ("callcode_memory_window", MEMORY_WINDOW_GAS, callcode_child(1024)),
        ("callcode_static_window", STATIC_WINDOW_GAS, callcode_child(0)),
        ("callcode_succeeding", SUCCEEDING_GAS, callcode_child(0)),
        (
            "call_succeeding",
            SUCCEEDING_GAS,
            make_single_call_child(CALL, WINDOW_CALLCODE_TARGET, 0),
        ),
    ] {
        register_mega_specs_suffixed(
            &mut group,
            REX6_ONLY,
            &format!("{variant}/{ITERS}"),
            &workload(gas_each, child),
        );
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_volatile_data,
    bench_gas_detention_computation,
    bench_log_opcodes,
    bench_sstore,
    bench_create_deploy,
    bench_selfdestruct,
    bench_call_value_empty_account,
    bench_system_contract,
    bench_delegatecall_system_contract,
    bench_oracle_sload,
    bench_oracle_real_data,
    bench_mixed_workload,
    bench_eip7702_authlist,
    bench_staticcall_selfdestruct,
    bench_salt_dynamic_gas,
    bench_keyless_sandbox_hook,
    bench_halting_call_window,
);
criterion_main!(benches);
