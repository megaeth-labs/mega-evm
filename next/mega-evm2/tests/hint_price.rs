//! An eligible `sendHint` pays [`HINT_BYTE_GAS`] of regular gas for every byte of its input
//! (`SATIN-ORCL-014`), after the data-size check and before it is counted and forwarded: a call
//! that cannot pay halts out of gas and sends nothing, one whose price is gas detention's crossing
//! is stopped on its untouched gas, and a price paid stays spent and counts as compute.
//!
//! The price is read off two runs of one program: the hint's, and the same with the input's first
//! byte changed, which is no hint and costs the same everywhere else.

mod common;

use alloy_consensus::{SignableTransaction, TxLegacy, transaction::Recovered};
use alloy_primitives::{Bytes, Signature, TxKind, U256, keccak256};
use common::*;
use evm2::{Evm, evm::InMemoryDB, interpreter::InstrStop};
use mega_evm2::{
    HINT_BYTE_GAS, MegaTypes, ORACLE, limit_exceeded_output, oracle::RecordingOracle,
    satin_ext::ACCESS_CONTROL,
};
use op_evm2::OpTxEnvelope;
use std::sync::Arc;

const INVALID: u8 = 0xfe;

/// `sendHint(bytes32, bytes)`'s selector and the first `extra` bytes of a canonical input with
/// empty `data` (96 bytes), zeros after it.
fn hint(extra: usize) -> Vec<u8> {
    let mut input = keccak256("sendHint(bytes32,bytes)")[..4].to_vec();
    let mut args = [0u8; 96];
    args[..32].fill(0x11);
    args[63] = 0x40;
    input.extend_from_slice(&args[..extra.min(96)]);
    input.resize(4 + extra, 0);
    input
}

/// `input` with another selector: no hint, the same length.
fn no_hint(mut input: Vec<u8>) -> Vec<u8> {
    input[0] ^= 0xff;
    input
}

fn price(input: &[u8]) -> u64 {
    input.len() as u64 * 88
}

fn push3(v: u32) -> [u8; 4] {
    let b = v.to_be_bytes();
    [0x62, b[1], b[2], b[3]]
}

/// `CALL(gas, to, value, 0, len, 0, 32)`.
fn call(to: alloy_primitives::Address, gas: u32, value: u8, len: u8) -> Vec<u8> {
    let mut c = vec![op::PUSH1, 32, op::PUSH0, op::PUSH1, len, op::PUSH0, op::PUSH1, value];
    c.push(op::PUSH20);
    c.extend_from_slice(to.as_slice());
    c.extend(push3(gas));
    c.push(op::CALL);
    c
}

/// `prefix`, then the call of the Oracle with `input` on `gas` and `value`, then `tail`, which
/// starts with the call's success on the stack. `input` is at most 255 bytes.
fn program(prefix: &[u8], input: &[u8], gas: u32, value: u8, tail: &[u8]) -> Vec<u8> {
    let len = input.len() as u8;
    let mut c = prefix.to_vec();
    let at = c.len() + 3;
    c.extend([op::PUSH1, len, op::PUSH2, 0, 0, op::PUSH0, 0x39 /* CODECOPY */]);
    c.extend(call(ORACLE, gas, value, len));
    c.extend_from_slice(tail);
    let start = (c.len() as u16).to_be_bytes();
    c[at..at + 2].copy_from_slice(&start);
    c.extend_from_slice(input);
    c
}

/// Returns the word on the stack.
const RETURNS_TOP: [u8; 6] = [op::PUSH0, op::MSTORE, op::PUSH1, 32, op::PUSH0, op::RETURN];

/// Calls `remainingComputeGas()` with 50,000 of gas and returns its answer.
fn returns_remaining_compute() -> Vec<u8> {
    let selector = &keccak256("remainingComputeGas()")[..4];
    let mut c = vec![op::PUSH32];
    c.extend_from_slice(selector);
    c.extend([0; 28]);
    c.extend([op::PUSH0, op::MSTORE]);
    c.extend(call(LIMIT_CONTROL, 50_000, 0, 4));
    c.extend([op::POP, op::PUSH1, 32, op::PUSH0, op::RETURN]);
    c
}

fn db(top: &[u8], oracle: &[u8]) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    let mut info = contract(top);
    info.balance = U256::from(10);
    db.insert_account_info(&TOP, info);
    db.insert_account_info(&ORACLE, contract(oracle));
    db
}

/// A transaction's run and what its hints left.
struct Hinted {
    run: Run,
    hints: usize,
    hint_bytes: u64,
    data_size: u64,
}

fn send(
    db: InMemoryDB,
    to: alloy_primitives::Address,
    input: &[u8],
    set: impl FnOnce(&mut Evm<'static, MegaTypes>),
) -> Hinted {
    let (mut evm, service): (_, Arc<RecordingOracle>) = recorded_evm(db);
    set(&mut evm);
    let input = Bytes::copy_from_slice(input);
    let run = run_on(&mut evm, TxKind::Call(to), U256::ZERO, input, 2_000_000);
    Hinted {
        hints: service.hints().len(),
        hint_bytes: evm.ext().mechanisms.hint_bytes,
        data_size: evm.ext().usage(run.success)[0],
        run,
    }
}

/// TOP's `program` on an Oracle whose code is a `STOP`.
fn top(program: &[u8]) -> Hinted {
    send(db(program, &[op::STOP]), TOP, &[], |_| {})
}

#[test]
fn test_a_hint_pays_88_for_every_byte_of_its_input() {
    assert_eq!(HINT_BYTE_GAS, 88);
    // The selector alone, a canonical input with empty data, and one with 7 bytes after it.
    for (extra, expected) in [(0, 352), (96, 8_800), (103, 9_416)] {
        let input = hint(extra);
        assert_eq!(price(&input), expected);
        let paid = top(&program(&[], &input, 50_000, 0, &RETURNS_TOP));
        let free = top(&program(&[], &no_hint(input.clone()), 50_000, 0, &RETURNS_TOP));
        assert_eq!(paid.run.word(0), 1, "{extra}");
        assert_eq!(paid.run.frame(1).gas_limit, 50_000, "{extra}");
        assert_eq!(paid.run.frame(1).gas_left, 50_000 - expected, "{extra}");
        assert_eq!(paid.run.total_gas_spent - free.run.total_gas_spent, expected, "{extra}");
        assert_eq!(paid.run.state_gas_spent, free.run.state_gas_spent, "no history, {extra}");
        assert_eq!((paid.hint_bytes, free.hint_bytes), (input.len() as u64, 0), "{extra}");
        assert_eq!(paid.data_size - free.data_size, input.len() as u64, "{extra}");
        // The input that does not decode reaches no service, counted and paid all the same.
        assert_eq!(paid.hints, (extra >= 96) as usize, "{extra}");
    }
}

#[test]
fn test_a_hint_is_paid_exactly_or_halts_one_gas_short() {
    let input = hint(96);
    let exact = top(&program(&[], &input, 8_800, 0, &RETURNS_TOP));
    assert_eq!(exact.run.word(0), 1);
    assert_eq!(exact.run.frame(1).gas_left, 0);
    assert_eq!((exact.hints, exact.hint_bytes), (1, 100));

    let short = top(&program(&[], &input, 8_799, 0, &RETURNS_TOP));
    assert!(short.run.success, "the caller goes on");
    assert_eq!(short.run.word(0), 0);
    assert_eq!(short.run.frame(1).stop, Some(InstrStop::OutOfGas));
    assert_eq!(short.run.frame(1).gas_left, 0, "the halt takes the call's gas");
    assert_eq!((short.hints, short.hint_bytes), (0, 0), "nothing counted or forwarded");
    assert_eq!(exact.data_size - short.data_size, 100);
    assert_eq!(exact.run.total_gas_spent - short.run.total_gas_spent, 1);
}

/// A child sends a hint, then reverts or halts: the price stays spent and the bytes counted.
#[test]
fn test_a_paid_hint_stays_paid_and_counted_when_its_frame_fails() {
    let input = hint(96);
    for (tail, halts) in [(&[op::PUSH0, op::PUSH0, op::REVERT][..], false), (&[INVALID][..], true)]
    {
        let through = |input: &[u8]| {
            let mut c = call(P, 100_000, 0, 0);
            c.extend(RETURNS_TOP);
            let mut db = db(&c, &[op::STOP]);
            db.insert_account_info(&P, contract(&program(&[], input, 50_000, 0, tail)));
            send(db, TOP, &[], |_| {})
        };
        let (paid, free) = (through(&input), through(&no_hint(input.clone())));
        assert_eq!(paid.run.word(0), 0, "{halts}");
        assert_eq!((paid.hints, paid.hint_bytes), (1, 100), "{halts}");
        assert_eq!(paid.data_size - free.data_size, 100, "{halts}");
        // A halt takes the child's whole gas with or without the hint.
        let expected = if halts { 0 } else { 8_800 };
        assert_eq!(paid.run.total_gas_spent - free.run.total_gas_spent, expected, "{halts}");
    }
}

/// Over the data-size limit and short of the price at once, the call is stopped for the limit, on
/// its untouched gas (`SATIN-ORCL-010`); at the limit exactly, the hint is admitted.
#[test]
fn test_the_data_size_check_comes_before_the_price() {
    let input = hint(96);
    let used = top(&program(&[], &no_hint(input.clone()), 100, 0, &RETURNS_TOP)).data_size;
    let at = |gas, limit| {
        send(db(&program(&[], &input, gas, 0, &RETURNS_TOP), &[op::STOP]), TOP, &[], |evm| {
            evm.ext_mut().limits.tx[0] = limit;
        })
    };
    for gas in [100, 50_000] {
        let over = at(gas, used + 99);
        let frame = over.run.frame(1);
        assert_eq!((frame.stop, frame.gas_left), (Some(InstrStop::Revert), u64::from(gas)));
        assert_eq!((over.hints, over.hint_bytes), (0, 0));
    }
    let exact = at(50_000, used + 100);
    assert_eq!((exact.hints, exact.hint_bytes), (1, 100));
}

/// A detained transaction whose hint's price is over what compute it has left: the call is stopped
/// on its untouched gas and sends nothing; one compute gas more and the hint is paid.
#[test]
fn test_a_price_that_is_detentions_crossing_stops_the_call_on_its_untouched_gas() {
    let input = hint(96);
    let detained = |cap: u64, gas: u32| {
        let tail =
            [0x3d /* RETURNDATASIZE */, op::PUSH0, op::PUSH0, 0x3e /* RETURNDATACOPY */]
                .into_iter()
                .chain([op::POP, 0x3d, op::PUSH0, op::RETURN])
                .collect::<Vec<_>>();
        let code = program(&[op::TIMESTAMP, op::POP], &input, gas, 0, &tail);
        send(db(&code, &[op::STOP]), TOP, &[], |evm| evm.ext_mut().limits.cap = cap)
    };
    // From the read to the call's start: POP, the copy of the input (3 + 3 + 2, 3 + 4 words × 3,
    // memory 4 × 3), the call's operands (3 + 2 + 3 + 2 + 3 + 3 + 3) and its cold access (3,000).
    let to_the_call = 2 + 8 + 15 + 12 + 19 + 3_000;
    let stopped = detained(to_the_call + 8_799, 50_000);
    let frame = stopped.run.frame(1);
    assert_eq!((frame.stop, frame.gas_left), (Some(InstrStop::Revert), 50_000));
    assert_eq!((stopped.hints, stopped.hint_bytes), (0, 0));
    let paid = detained(to_the_call + 8_800, 50_000);
    assert_eq!((paid.hints, paid.hint_bytes), (1, 100));
    // A call whose own gas is below the price is no crossing: it halts.
    let halted = detained(to_the_call + 8_799, 8_799);
    assert_eq!(halted.run.frame(1).stop, Some(InstrStop::OutOfGas));
}

/// The price counts as compute, and what a hint's halt consumes does not (`SATIN-DET-011`), read
/// through `remainingComputeGas()` of a detained transaction once the call returned.
#[test]
fn test_the_price_is_compute_and_a_halts_gas_is_not() {
    let input = hint(96);
    let remaining = |input: &[u8], gas: u32| {
        let mut tail = vec![op::POP];
        tail.extend(returns_remaining_compute());
        let code = program(&[op::TIMESTAMP, op::POP], input, gas, 0, &tail);
        send(db(&code, &[op::STOP]), TOP, &[], |evm| evm.ext_mut().limits.cap = 200_000).run.word(0)
    };
    let free = no_hint(input.clone());
    assert_eq!(remaining(&free, 50_000) - remaining(&input, 50_000), 8_800);
    assert_eq!(remaining(&free, 8_799), remaining(&input, 8_799));
}

/// The transaction's own hint, detained from its start by a sender that is the beneficiary: its
/// price is compute of the first frame, and can be the crossing, which stops the transaction.
#[test]
fn test_the_transactions_own_hint_pays_and_counts_its_price_as_compute() {
    let input = hint(96);
    let own = |input: &[u8], cap: u64| {
        let mut block = block();
        block.beneficiary = SENDER;
        let database = evm2::evm::Db::new(db(&[], &returns_remaining_compute()));
        let mut evm = evm(block, database);
        evm.ext_mut().limits.cap = cap;
        let to = TxKind::Call(ORACLE);
        let input = Bytes::copy_from_slice(input);
        let r = run_on(&mut evm, to, U256::ZERO, input, 2_000_000);
        (r, evm.ext().mechanisms.hint_bytes, evm.ext().top_stop)
    };
    let (paid, bytes, _) = own(&input, 200_000);
    let (free, ..) = own(&no_hint(input.clone()), 200_000);
    assert_eq!(bytes, 100);
    assert_eq!(free.word(0) - paid.word(0), 8_800);
    assert_eq!(paid.total_gas_spent - free.total_gas_spent, 8_800);

    let (stopped, bytes, stop) = own(&input, 8_799);
    assert!(!stopped.success);
    assert_eq!((bytes, stop), (0, Some((2, 8_799))));
    assert_eq!(stopped.output.as_ref(), limit_exceeded_output(2, 8_799).as_slice());
}

/// A value hint whose caller cannot fund the value: the hint stays sent, counted and paid, and the
/// refused start returns the rest of the call's gas.
#[test]
fn test_an_unfunded_value_hint_pays_and_gets_the_rest_back() {
    let input = hint(96);
    let r = top(&program(&[], &input, 50_000, 11, &RETURNS_TOP));
    let frame = r.run.frame(1);
    assert_eq!(frame.stop, Some(InstrStop::OutOfFunds));
    assert_eq!((frame.gas_limit, frame.gas_left), (52_300, 52_300 - 8_800));
    assert_eq!((r.run.word(0), r.hints, r.hint_bytes), (0, 1, 100));
}

/// A value call that requests no gas is eligible on its stipend of 2,300, which pays 26 bytes.
#[test]
fn test_the_stipend_alone_pays_26_bytes() {
    let paid = top(&program(&[], &hint(22), 0, 1, &RETURNS_TOP));
    assert_eq!((paid.run.word(0), paid.hint_bytes), (1, 26));
    assert_eq!(paid.run.frame(1).gas_left, 2_300 - 26 * 88);
    let short = top(&program(&[], &hint(23), 0, 1, &RETURNS_TOP));
    assert_eq!((short.run.word(0), short.hint_bytes), (0, 0));
    assert_eq!(short.run.frame(1).stop, Some(InstrStop::OutOfGas));
}

/// A frame whose volatile-data access is off sends no hint and is charged none: the bytecode runs
/// on the call's whole gas, short of the price.
#[test]
fn test_a_hint_of_a_frame_with_access_off_is_not_charged() {
    let mut disable = vec![op::PUSH32];
    disable.extend_from_slice(&keccak256("disableVolatileDataAccess()")[..4]);
    disable.extend([0; 28]);
    disable.extend([op::PUSH0, op::MSTORE]);
    disable.extend(call(ACCESS_CONTROL, 50_000, 0, 4));
    disable.push(op::POP);
    let r = top(&program(&disable, &hint(96), 100, 0, &RETURNS_TOP));
    let frame = r.run.frames.iter().rfind(|f| f.depth == 1).unwrap();
    assert_eq!((frame.stop, frame.gas_left), (Some(InstrStop::Stop), 100));
    assert_eq!((r.run.word(0), r.hints, r.hint_bytes), (1, 0, 0));
}

/// A Mega System Transaction, held to no limit, pays for its hint too; and the plain run pays what
/// the inspected one does.
#[test]
fn test_a_system_transaction_and_a_plain_run_pay_the_price() {
    let spent = |input: &[u8], system: bool, inspected: bool| {
        let (mut evm, _) = recorded_evm(db(&[], &[op::STOP]));
        evm.ext_mut().system_address = system.then_some(SENDER);
        let input = Bytes::copy_from_slice(input);
        if inspected {
            let r = run_on(&mut evm, TxKind::Call(ORACLE), U256::ZERO, input, 2_000_000);
            return (r.total_gas_spent, evm.ext().is_system);
        }
        let tx = TxLegacy {
            chain_id: Some(1),
            gas_limit: 2_000_000,
            to: TxKind::Call(ORACLE),
            input,
            ..TxLegacy::default()
        };
        let signed = tx.into_signed(Signature::new(U256::from(1), U256::from(1), false));
        let tx = Recovered::new_unchecked(OpTxEnvelope::from_signed(signed), SENDER);
        let r = evm.transact(&tx).expect("a valid transaction").commit();
        (r.total_gas_spent, evm.ext().is_system)
    };
    let (input, free) = (hint(96), no_hint(hint(96)));
    for system in [false, true] {
        for inspected in [false, true] {
            let (paid, is_system) = spent(&input, system, inspected);
            assert_eq!(is_system, system);
            assert_eq!(paid - spent(&free, system, inspected).0, 8_800, "{system} {inspected}");
        }
    }
}
