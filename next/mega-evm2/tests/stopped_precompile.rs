//! A precompile that ran and whose call's start then crosses a limit is stopped with its price
//! spent (`SATIN-STOP-014`): the caller gets the rest of the call's gas, and the price is compute.
//! A call to an account with no code, stopped the same way, ran nothing and gives its gas back
//! whole.

mod common;

use alloy_primitives::{Address, Bytes, TxKind, U256, keccak256};
use common::*;
use evm2::{evm::InMemoryDB, interpreter::InstrStop};
use mega_evm2::{TxLimits, limit_exceeded_output};

const NO_CODE: Address = Address::repeat_byte(0x77);
const GAS: u32 = 100_000;
const JUMPDEST: u8 = 0x5b;
const JUMP: u8 = 0x56;

/// One precompile of each way to price a call: by input length, by formula, by a count in the
/// input, by pairs. Each with an input it succeeds on and the price.
fn precompiles() -> [(Address, Vec<u8>, u64); 4] {
    let mut blake2f = vec![0; 213];
    blake2f[2] = 4; // 1,024 rounds
    [
        (Address::with_last_byte(4), vec![0; 64], 15 + 2 * 3),
        (Address::with_last_byte(5), vec![0; 96], 500),
        (Address::with_last_byte(9), blake2f, 1_024),
        (Address::with_last_byte(8), vec![], 45_000),
    ]
}

/// Copies the code's last `input.len()` bytes to memory, then `CALL(GAS, to, value, 0, len, 0, 0)`
/// and `tail`.
fn caller(prefix: &[u8], to: Address, input: &[u8], tail: &[u8]) -> Vec<u8> {
    let mut c = prefix.to_vec();
    let at = c.len() + 3;
    c.extend([op::PUSH1, input.len() as u8, op::PUSH2, 0, 0, op::PUSH0, 0x39 /* CODECOPY */]);
    c.extend([op::PUSH0, op::PUSH0, op::PUSH1, input.len() as u8, op::PUSH0, op::PUSH1, 1]);
    c.push(op::PUSH20);
    c.extend_from_slice(to.as_slice());
    let g = GAS.to_be_bytes();
    c.extend([0x62, g[1], g[2], g[3], op::CALL]);
    c.extend_from_slice(tail);
    let start = (c.len() as u16).to_be_bytes();
    c[at..at + 2].copy_from_slice(&start);
    c.extend_from_slice(input);
    c
}

fn db(top: &[u8]) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    let mut info = contract(top);
    info.balance = U256::from(1_000_000);
    db.insert_account_info(&TOP, info);
    let funded = evm2::evm::AccountInfo { balance: U256::from(10), ..Default::default() };
    db.insert_account_info(&SENDER, funded);
    db
}

/// A limit the value call's start crosses: the growth of the account it creates, or the data size
/// of its record, `room` bytes over the transaction's body.
fn limit(growth: bool, room: u64) -> impl Fn(&mut TxLimits) {
    move |limits: &mut TxLimits| {
        if growth {
            limits.tx[2] = 0;
        } else {
            limits.tx[0] = room;
        }
    }
}

/// The data size of a transaction with `input` and its sender's record: its start's further
/// record is over it.
fn data_before_the_start(to: Address, input: &[u8]) -> u64 {
    let mut evm = satin_evm(db(&[op::STOP]));
    let r =
        run_on(&mut evm, TxKind::Call(to), U256::ZERO, Bytes::copy_from_slice(input), 3_000_000);
    evm.ext().usage(r.success)[0]
}

#[test]
fn test_a_stopped_precompile_keeps_its_price_below_the_first_frame() {
    let returns = [op::PUSH0, op::MSTORE, op::PUSH1, 32, op::PUSH0, op::RETURN];
    let room = data_before_the_start(TOP, &[]);
    for (to, input, price) in precompiles().into_iter().chain([(NO_CODE, vec![0; 64], 0)]) {
        for growth in [false, true] {
            let run = |limits: &dyn Fn(&mut TxLimits)| {
                let code = caller(&[], to, &input, &returns);
                run_limited(
                    db(&code),
                    TxKind::Call(TOP),
                    U256::ZERO,
                    Bytes::new(),
                    3_000_000,
                    limits,
                )
            };
            let stopped = run(&limit(growth, room));
            let frame = stopped.frame(1);
            assert_eq!(frame.stop, Some(InstrStop::Revert), "{to} {growth}");
            // The stipend is the call's too.
            assert_eq!(frame.gas_limit, u64::from(GAS) + 2_300);
            assert_eq!(frame.gas_limit - frame.gas_left, price, "{to} {growth}");
            // Within the limits the call succeeds at the same price.
            let ran = run(&|_| {});
            assert_eq!(ran.word(0), 1);
            assert_eq!(ran.frame(1).gas_limit - ran.frame(1).gas_left, price, "{to}");
        }
    }
}

#[test]
fn test_a_stopped_precompile_keeps_its_price_as_the_transactions_own_call() {
    for (to, input, price) in precompiles() {
        for growth in [false, true] {
            let run = |to: Address| {
                let room = data_before_the_start(NO_CODE, &input);
                let r = run_limited(
                    db(&[]),
                    TxKind::Call(to),
                    U256::ONE,
                    Bytes::copy_from_slice(&input),
                    3_000_000,
                    limit(growth, room),
                );
                assert!(!r.success, "{to} {growth}");
                assert_eq!(r.output[..4], limit_exceeded_output(0, 0)[..4], "{to} {growth}");
                r.total_gas_spent
            };
            assert_eq!(run(to) - run(NO_CODE), price, "{to} {growth}");
        }
    }
}

/// The price is compute: `remainingComputeGas()` of a detained transaction falls by it, and a
/// transaction that repeats the call is stopped by its compute limit.
#[test]
fn test_a_stopped_precompiles_price_counts_as_compute() {
    let (pairing, _, price) = precompiles().into_iter().next_back().unwrap();
    let detained = |code: &[u8], cap: u64| {
        let mut evm = satin_evm(db(code));
        evm.ext_mut().limits.tx[2] = 0;
        evm.ext_mut().limits.cap = cap;
        let r = run_on(&mut evm, TxKind::Call(TOP), U256::ZERO, Bytes::new(), 30_000_000);
        (r, evm.ext().top_stop)
    };
    let query = |to: Address| {
        let mut tail = vec![op::POP, op::PUSH32];
        tail.extend_from_slice(&keccak256("remainingComputeGas()")[..4]);
        tail.extend([0; 28]);
        tail.extend([op::PUSH0, op::MSTORE]);
        tail.extend([op::PUSH1, 32, op::PUSH0, op::PUSH1, 4, op::PUSH0, op::PUSH0, op::PUSH20]);
        tail.extend_from_slice(LIMIT_CONTROL.as_slice());
        tail.extend([op::GAS, op::CALL, op::POP, op::PUSH1, 32, op::PUSH0, op::RETURN]);
        // Both targets warm first, so the two calls cost the same.
        let mut warm = vec![op::PUSH20];
        warm.extend_from_slice(to.as_slice());
        warm.extend([0x31 /* BALANCE */, op::POP, op::TIMESTAMP, op::POP]);
        detained(&caller(&warm, to, &[], &tail), 1_000_000).0.word(0)
    };
    assert_eq!(query(NO_CODE) - query(pairing), price);

    // JUMPDEST, the call, and back.
    let looping =
        caller(&[op::TIMESTAMP, op::POP, JUMPDEST], pairing, &[], &[op::POP, op::PUSH1, 2, JUMP]);
    let (r, stop) = detained(&looping, 1_000_000);
    assert!(!r.success);
    assert_eq!(stop.map(|s| s.0), Some(2), "stopped by the compute limit");
    let calls = r.frames.len() as u64;
    assert!((15..=21).contains(&calls), "{calls} calls of {price} each");
}
