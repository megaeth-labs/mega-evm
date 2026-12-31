//! The per-transaction limits and gas detention's caps are Satin's protocol values, not
//! configuration: an engine nobody configured holds every transaction to 13,107,200 bytes of data
//! size, 500,000 write records and 1,000 new accounts and slots, and caps its compute at 20,000,000
//! past a volatile read; a block session runs under those values, and only a simulation, named as
//! one, runs under others. The conformance suite's cases run on the engine the factory makes and
//! hold the stops at those values; these tests hold the values and the block session.

mod common;

use alloy_consensus::{SignableTransaction, TxLegacy, transaction::Recovered};
use alloy_primitives::{Address, B256, Bytes, Signature, TxKind, U256};
use evm2::{
    BaseEvmTypes, Evm, EvmConfigSelector, ExecutionConfig, Precompiles, SpecId,
    bytecode::Bytecode,
    env::BlockEnvExt,
    evm::{AccountInfo, Db, InMemoryDB},
    interpreter::{Host, InstrStop, MessageExt, op},
    registry::TxRegistry,
};
use mega_evm2::{
    MegaSelector, MegaSpec, MegaTypes, TxLimits,
    error::{CandidateError, Refusal},
    factory::Simulation,
    ledger::{EXECUTION_CAP, FRAME_MEMORY_LIMIT},
};
use op_evm2::OpTxEnvelope;

const SENDER: Address = Address::with_last_byte(0x50);
const CONTRACT: Address = Address::with_last_byte(0xc0);

fn db(code: &[u8]) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    db.insert_account_info(
        &SENDER,
        AccountInfo::default().with_balance(U256::from(10).pow(U256::from(24))),
    );
    db.insert_account_info(
        &CONTRACT,
        AccountInfo::default().with_code(Bytecode::new_legacy(Bytes::copy_from_slice(code))),
    );
    db
}

fn call(gas_limit: u64) -> Recovered<OpTxEnvelope> {
    let tx =
        TxLegacy { chain_id: Some(1), gas_limit, to: TxKind::Call(CONTRACT), ..Default::default() };
    let signature = Signature::new(U256::from(1), U256::from(1), false);
    Recovered::new_unchecked(OpTxEnvelope::from_signed(tx.into_signed(signature)), SENDER)
}

#[test]
fn test_satins_limits_are_the_protocol_values() {
    assert_eq!(
        TxLimits::SATIN,
        TxLimits { tx: [13_107_200, 500_000, 1_000], cap: 20_000_000, oracle_cap: 20_000_000 }
    );
    assert_eq!(TxLimits::default(), TxLimits::SATIN);
}

/// A block session runs every transaction under Satin's limits: the factory's consensus entry
/// point takes no limit at all. A simulation that names limits of nothing runs under them, so its
/// 310 body bytes are refused, and it says it is a simulation.
#[test]
fn test_a_block_session_runs_every_transaction_under_satins_limits() {
    let nothing = TxLimits { tx: [0; 3], cap: 0, oracle_cap: 0 };
    let input = common::block_input(1, 1_000, 10_000_000_000, Some(B256::repeat_byte(0x11)));
    let tx = call(100_000);
    let encoded = tx.inner().enveloped_tx().cloned().unwrap();
    let mut block = common::start_block(&input, Db::new(db(&[0x00])));
    assert!(!block.is_simulation());
    let executed = block.execute_candidate(&tx, &encoded).expect("under Satin's limits");
    assert!(executed.result().status, "{:?}", executed.result());
    assert_eq!(block.evm().ext().limits, TxLimits::SATIN);

    let simulation = Simulation { limits: Some(nothing), ..Simulation::default() };
    let mut simulated = common::factory()
        .start_simulated_block(
            &input,
            Db::new(db(&[0x00])),
            common::services(B256::ZERO),
            &simulation,
        )
        .expect("the simulated block starts");
    assert!(simulated.is_simulation());
    let refused = simulated.execute_candidate(&tx, &encoded).expect_err("under no room");
    assert!(matches!(refused, CandidateError::Refused(Refusal::Transaction(_))), "{refused:?}");
    assert!(refused.to_string().contains("data-size limit"), "{refused}");
    assert_eq!(simulated.evm().ext().limits, nothing);
}

/// A call frame may hold 2^32 - 1 bytes of memory, as in the reference (revm's `CfgEnv` default),
/// not evm2's default of 100 MiB. Under the execution cap no transaction can pay for that much
/// memory, so a frame given the gas runs on Satin's version directly: it stores a byte past
/// 100 MiB, and the same frame under a 100 MiB limit halts.
#[test]
fn test_a_frames_memory_limit_is_the_references() {
    const REFERENCE_FRAME_MEMORY_LIMIT: u64 = 4_294_967_295;
    let version = mega_evm2::satin_version();
    assert_eq!(version.memory_limit, REFERENCE_FRAME_MEMORY_LIMIT);
    let engine = <MegaSelector as EvmConfigSelector<MegaTypes>>::execution_config(MegaSpec::Satin);
    assert_eq!(engine.version().memory_limit, REFERENCE_FRAME_MEMORY_LIMIT);

    // MSTORE8(101 MiB, 1), STOP: about 21.4 billion gas of memory expansion.
    let mut code = vec![op::PUSH1, 1, op::PUSH4];
    code.extend_from_slice(&(101u32 << 20).to_be_bytes());
    code.extend([op::MSTORE8, op::STOP]);
    let run = |memory_limit| {
        let mut version = version;
        version.memory_limit = memory_limit;
        let mut evm = Evm::<BaseEvmTypes>::new_with_execution_config(
            ExecutionConfig::for_spec_and_version(SpecId::OSAKA, version),
            SpecId::OSAKA,
            BlockEnvExt::default(),
            TxRegistry::new(),
            InMemoryDB::default(),
            Precompiles::base(SpecId::OSAKA),
        );
        let mut message = MessageExt {
            gas_limit: 30_000_000_000,
            code: Bytecode::new_legacy(Bytes::from(code.clone())),
            ..Default::default()
        };
        Host::execute_message(&mut evm, &mut message).unwrap().stop
    };
    assert_eq!(run(version.memory_limit), InstrStop::Stop);
    assert_eq!(run(100 << 20), InstrStop::MemoryLimitOOG);
}

/// An expansion past the frame memory limit that the frame cannot pay for halts `MemoryOOG`, not
/// `MemoryLimitOOG`: evm2 charges an expansion before it checks the limit (alloy-rs/evm2#1131), and
/// under the execution cap no frame can pay for memory past 2^32 - 1 bytes, so the charge fails
/// first and the frame burns its gas. The reference checks the limit first and reports
/// `MemoryLimitOOG`; the gate accepts the label as the class `memory_limit_label`. The affordable
/// expansion past a limit, above, still halts on the limit.
#[test]
fn test_an_unaffordable_expansion_past_the_frame_memory_limit_runs_out_of_gas() {
    let version = mega_evm2::satin_version();
    assert_eq!(version.memory_limit, FRAME_MEMORY_LIMIT);

    // MSTORE8(2^32, 1), STOP: one byte past the limit, about 2^45 gas of memory expansion.
    let mut code = vec![op::PUSH1, 1, op::PUSH5];
    code.extend_from_slice(&(FRAME_MEMORY_LIMIT + 1).to_be_bytes()[3..]);
    code.extend([op::MSTORE8, op::STOP]);
    let mut evm = Evm::<BaseEvmTypes>::new_with_execution_config(
        ExecutionConfig::for_spec_and_version(SpecId::OSAKA, version),
        SpecId::OSAKA,
        BlockEnvExt::default(),
        TxRegistry::new(),
        InMemoryDB::default(),
        Precompiles::base(SpecId::OSAKA),
    );
    let mut message = MessageExt {
        gas_limit: EXECUTION_CAP,
        code: Bytecode::new_legacy(Bytes::from(code)),
        ..Default::default()
    };
    let result = Host::execute_message(&mut evm, &mut message).unwrap();
    assert_eq!(result.stop, InstrStop::MemoryOOG);
    assert_eq!(result.gas.remaining(), 0);
}
