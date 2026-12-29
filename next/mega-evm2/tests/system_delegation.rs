//! The live system address runs no delegated code (`SATIN-MST-011`): a call of it, when its account
//! holds an EIP-7702 delegation indicator, is a call to an account with no code, at that call's
//! price and without loading the delegate. The indicator stays, and is followed when another
//! account is the system address.

mod common;

use alloy_consensus::{TxEip1559, TxEip2930, TxEip7702, TxLegacy, transaction::Recovered};
use alloy_eips::eip7702::{Authorization, SignedAuthorization};
use alloy_primitives::{Address, B256, Bytes, TxKind, U256, hex};
use evm2::{
    Evm,
    bytecode::Bytecode,
    ethereum::LazyTxEip7702,
    evm::{AccountInfo, Db, InMemoryDB, PendingState},
    interpreter::InstrStop,
};
use mega_evm2::{MegaTypes, SEQUENCER_REGISTRY, tx::ORACLE};
use op_evm2::{OpTxEnvelope, TxDeposit};

const SYSTEM: Address = Address::with_last_byte(0x51);
const OTHER: Address = Address::with_last_byte(0x52);
const MIDDLE: Address = Address::with_last_byte(0x53);
const DELEGATE: Address = Address::with_last_byte(0xde);
/// The delegate of [`SYSTEM`]'s indicator: `SSTORE(0, 1)` in the account that runs it, returning a
/// word.
const WRITES: &[u8] = &hex!("60015f5560205ff3");
const KINDS: [u8; 4] = [0xf1, 0xf2, 0xf4, 0xfa];

/// The access of a delegate: a warm account's read, and a cold one's with its addition.
const DELEGATE_ACCESS: [u64; 2] = [100, 3_000];
/// The gas of a call of [`common::TOP`] before its first instruction: the intrinsic gas and the
/// history of its body's 310 bytes.
const START: u64 = 21_000 + 310 * 88;

fn pointer(to: Address) -> Bytecode {
    Bytecode::new_raw([&hex!("ef0100")[..], to.as_slice()].concat().into())
}

fn indicator() -> Bytecode {
    pointer(DELEGATE)
}

fn funded() -> AccountInfo {
    AccountInfo::default().with_balance(U256::from(10).pow(U256::from(18)))
}

/// A state whose registry names `live` as the system address, with `code` at [`SYSTEM`], or no
/// account there, and `top` at [`common::TOP`].
fn db(live: Address, code: impl Into<Option<Bytecode>>, top: &[u8]) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    db.insert_account_info(&common::SENDER, funded());
    if let Some(code) = code.into() {
        db.insert_account_info(&SYSTEM, funded().with_code(code));
    }
    db.insert_account_info(&DELEGATE, common::contract(WRITES));
    db.insert_account_info(&common::TOP, common::contract(top).with_balance(U256::from(100)));
    db.insert_account_info(&ORACLE, common::contract(&[0x00]));
    let registry = hex::decode(include_str!("fixtures/SequencerRegistry-2.0.0.hex").trim());
    db.insert_account_info(&SEQUENCER_REGISTRY, common::contract(&registry.unwrap()));
    db.insert_account_storage(
        &SEQUENCER_REGISTRY,
        &U256::ZERO,
        &U256::from_be_slice(live.as_slice()),
    );
    db
}

/// [`call_of`] of [`SYSTEM`].
fn caller(kind: u8, forward: u32, value: u8) -> Vec<u8> {
    call_of(SYSTEM, kind, forward, value)
}

/// Calls `target` with `kind`, `forward` gas and `value`, 40 bytes of memory in and 64 out, then
/// returns the call's success, the returned data's size and the gas left after it.
fn call_of(target: Address, kind: u8, forward: u32, value: u8) -> Vec<u8> {
    let mut code = hex!("6040602060285f").to_vec();
    if matches!(kind, 0xf1 | 0xf2) {
        code.extend([0x60, value]);
    }
    code.push(0x73);
    code.extend(target.as_slice());
    code.push(0x63);
    code.extend(forward.to_be_bytes());
    code.push(kind);
    // PUSH0 MSTORE; MSTORE(0x20, RETURNDATASIZE); MSTORE(0x40, GAS); RETURN(0, 0x60)
    code.extend(hex!("5f523d6020525a60405260605ff3"));
    code
}

/// What a call of [`common::TOP`] with `gas_limit` over [`START`] shows: its status, stop, output
/// and frames, and what it spent in all, of state gas and left of the reservoir.
fn outcome(db: InMemoryDB, gas_limit: u64) -> (bool, InstrStop, Bytes, Vec<String>, [u64; 3]) {
    let r = common::run(db, common::TOP, Bytes::new(), START + gas_limit);
    let frames = r.frames.iter().map(|f| format!("{f:?}")).collect();
    let gas = [r.total_gas_spent, r.state_gas_spent, r.reservoir_left];
    (r.success, r.stop, r.output, frames, gas)
}

fn legacy(nonce: u64, to: Address) -> OpTxEnvelope {
    let (gas_limit, to) = (1_000_000, TxKind::Call(to));
    let tx = TxLegacy { chain_id: Some(1), nonce, gas_limit, to, ..Default::default() };
    OpTxEnvelope::new(tx, Some(Bytes::new()))
}

/// A call of [`SYSTEM`] in each envelope: types 0, 1 and 2, and a deposit.
fn envelopes() -> [OpTxEnvelope; 4] {
    let (gas_limit, to) = (1_000_000, TxKind::Call(SYSTEM));
    [
        legacy(0, SYSTEM),
        OpTxEnvelope::new(
            TxEip2930 { chain_id: 1, gas_limit, to, ..Default::default() },
            Some(Bytes::new()),
        ),
        OpTxEnvelope::new(
            TxEip1559 { chain_id: 1, gas_limit, to, ..Default::default() },
            Some(Bytes::new()),
        ),
        OpTxEnvelope::deposit(TxDeposit {
            source_hash: B256::with_last_byte(0x42),
            from: common::SENDER,
            to,
            mint: 0,
            value: U256::ZERO,
            gas_limit,
            is_system_transaction: false,
            input: Bytes::new(),
        }),
    ]
}

/// A type 4 call of [`SYSTEM`] at `sender_nonce`, whose one entry, by [`SYSTEM`] at `nonce`,
/// delegates it to `address`.
fn authorizing(sender_nonce: u64, address: Address, nonce: u64) -> OpTxEnvelope {
    let entry = Authorization { chain_id: U256::from(1), address, nonce };
    let tx = TxEip7702 {
        chain_id: 1,
        nonce: sender_nonce,
        gas_limit: 1_000_000,
        to: SYSTEM,
        authorization_list: vec![SignedAuthorization::new_unchecked(
            entry,
            0,
            U256::from(1),
            U256::from(1),
        )],
        ..Default::default()
    };
    let tx = LazyTxEip7702::from_cached_recovered_authorizations(tx, vec![Some(SYSTEM)]);
    OpTxEnvelope::new(tx, Some(Bytes::new()))
}

/// Runs `tx` from `from` and commits it: its status, gas spent and output, and its state changes.
fn transact(
    evm: &mut Evm<'_, MegaTypes>,
    from: Address,
    tx: OpTxEnvelope,
) -> (bool, u64, Bytes, PendingState) {
    let out = evm.transact(&Recovered::new_unchecked(tx, from)).expect("executed").detach();
    evm.commit_source(&out.pending_state);
    (out.result.status, out.result.total_gas_spent, out.result.output, out.pending_state)
}

fn wrote(state: &PendingState, account: Address) -> bool {
    state
        .account_changes_for(&account)
        .and_then(|a| a.storage.slots.get(&U256::ZERO).map(|s| s.value.current))
        .is_some_and(|v| v == U256::from(1))
}

fn loaded(state: &PendingState, account: Address) -> bool {
    state.account_changes_for(&account).is_some()
}

/// Every call opcode and every envelope answers a delegated live system address as one with no
/// code, at the same price, and loads no delegate; the same address follows its delegation when
/// another account is the system address.
#[test]
fn test_a_call_of_the_delegated_live_system_address_runs_no_code() {
    let run = |live, code, top: &[u8], tx| {
        let mut evm = common::evm(common::block(), Db::new(db(live, code, top)));
        transact(&mut evm, common::SENDER, tx)
    };
    let mut calls: Vec<(Vec<u8>, OpTxEnvelope, Address)> = Vec::new();
    for tx in envelopes() {
        calls.push((vec![0x00], tx, SYSTEM));
    }
    for (kind, writer) in KINDS.into_iter().zip([SYSTEM, common::TOP, common::TOP, SYSTEM]) {
        let top = caller(kind, 200_000, 0);
        calls.push((top, legacy(0, common::TOP), writer));
    }
    for (i, (top, tx, writer)) in calls.into_iter().enumerate() {
        let (ok, gas, output, state) = run(SYSTEM, indicator(), &top, tx.clone());
        let none = run(SYSTEM, Bytecode::default(), &top, tx.clone());
        assert!(ok, "case {i}");
        assert_eq!(
            (gas, &output),
            (none.1, &none.2),
            "case {i}: a call to an account with no code"
        );
        assert!(!wrote(&state, writer), "case {i}");
        assert!(!loaded(&state, DELEGATE), "case {i}: the delegate is not loaded");

        let followed = run(OTHER, indicator(), &top, tx);
        assert!(loaded(&followed.3, DELEGATE), "case {i}: followed at any other address");
        // The static call's delegate stops at its write.
        assert_eq!(wrote(&followed.3, writer), i != 7, "case {i}");
    }
}

/// The engine's call body for the live system address is evm2's: over every kind, value and code, a
/// missing account, which a value makes, and a sweep of gas limits, the last with a reservoir, a
/// call of the address answers and costs what it does when another account is the system address.
#[test]
fn test_a_call_of_the_live_system_address_costs_what_any_call_costs() {
    let (mut completed, mut paid_state, mut had_reservoir) = (0, 0, 0);
    for kind in KINDS {
        for value in [0, 1, 101] {
            let top = caller(kind, 150_000, value);
            // No account; no code; WRITES; REVERT(0, 0x20).
            for code in [None, Some(&[][..]), Some(WRITES), Some(&hex!("60205ffd"))] {
                // A new account's cost and state gas come later than a call of an existing one.
                let step = if code.is_none() { (40_000, 211) } else { (16_000, 97) };
                let code = code.map(|c| Bytecode::new_legacy(Bytes::copy_from_slice(c)));
                let limits = (0..step.0).step_by(step.1);
                for gas_limit in limits.chain([60_000, 400_000, 250_000_000]) {
                    let live = outcome(db(SYSTEM, code.clone(), &top), gas_limit);
                    let other = outcome(db(OTHER, code.clone(), &top), gas_limit);
                    let at = format!("{kind:#x} value {value} code {code:?} gas {gas_limit}");
                    assert_eq!(live, other, "{at}");
                    completed += live.0 as u32;
                    let [_, state, reservoir] = live.4;
                    paid_state += (code.is_none() && state > 0) as u32;
                    had_reservoir += (code.is_none() && reservoir > 0) as u32;
                }
            }
        }
    }
    assert!(completed > 100, "the sweep crosses the call: {completed}");
    assert!(paid_state > 0 && had_reservoir > 0, "{paid_state} {had_reservoir}");
}

/// In a static frame too: a `CALL` of the live system address with value halts, and every other
/// call answers, as when another account is the system address.
#[test]
fn test_a_static_frames_call_of_the_live_system_address_is_any_call() {
    // STATICCALL(gas, MIDDLE, 0, 0, 0, 0); return its success.
    let top = [&hex!("5f5f5f5f73")[..], MIDDLE.as_slice(), &hex!("5afa5f5260205ff3")].concat();
    for kind in KINDS {
        for value in [0, 1] {
            let run = |live| {
                let mut db = db(live, None, &top);
                let middle = common::contract(&caller(kind, 50_000, value));
                db.insert_account_info(&MIDDLE, middle.with_balance(U256::from(100)));
                outcome(db, 900_000)
            };
            let live = run(SYSTEM);
            assert_eq!(live, run(OTHER), "{kind:#x} value {value}");
            let answered = !U256::from_be_slice(&live.2).is_zero();
            assert_eq!(answered, (kind, value) != (0xf1, 1), "{kind:#x} value {value}");
        }
    }
}

/// A delegation the live system address signs is applied, runs nothing in its own transaction or a
/// later one, reads as an indicator, and can be cleared.
#[test]
fn test_an_authorization_of_the_live_system_address_applies_and_runs_nothing() {
    // MSTORE(0, EXTCODESIZE(SYSTEM)); RETURN(0, 0x20)
    let size = [&hex!("73")[..], SYSTEM.as_slice(), &hex!("3b5f5260205ff3")].concat();
    let mut evm = common::evm(common::block(), Db::new(db(SYSTEM, Bytecode::default(), &size)));
    let (ok, _, _, state) = transact(&mut evm, common::SENDER, authorizing(0, DELEGATE, 0));
    assert!(ok && !wrote(&state, SYSTEM) && !loaded(&state, DELEGATE), "in the same transaction");
    let (ok, _, _, state) = transact(&mut evm, common::SENDER, legacy(1, SYSTEM));
    assert!(ok && !wrote(&state, SYSTEM) && !loaded(&state, DELEGATE), "in a later one");
    let (_, _, output, _) = transact(&mut evm, common::SENDER, legacy(2, common::TOP));
    assert_eq!(U256::from_be_slice(&output), U256::from(23), "the indicator stays");
    let (ok, ..) = transact(&mut evm, common::SENDER, authorizing(3, Address::ZERO, 1));
    assert!(ok);
    let (_, _, output, _) = transact(&mut evm, common::SENDER, legacy(4, common::TOP));
    assert_eq!(U256::from_be_slice(&output), U256::ZERO, "the delegation is cleared");
}

/// A Mega System Transaction from a delegated live system address runs, and a live system address
/// that holds a contract runs it: only a delegation is not followed.
#[test]
fn test_a_delegated_system_address_still_sends_and_a_contract_there_still_runs() {
    let mut evm = common::evm(common::block(), Db::new(db(SYSTEM, indicator(), &[0x00])));
    let (ok, ..) = transact(&mut evm, SYSTEM, legacy(0, ORACLE));
    assert!(ok);
    assert!(evm.ext().exempt, "executed as a Mega System Transaction");

    let code = Bytecode::new_legacy(Bytes::from_static(WRITES));
    let mut evm =
        common::evm(common::block(), Db::new(db(SYSTEM, code, &caller(0xf1, 200_000, 0))));
    let (ok, _, _, state) = transact(&mut evm, common::SENDER, legacy(0, common::TOP));
    assert!(ok && wrote(&state, SYSTEM));
}

/// An account that delegates to the live system address runs no code either: the code address of
/// its call is that address. Every call opcode and a transaction pay for that delegate as for any
/// other with no code, its access over a call of an account that delegates nowhere, and load it but
/// not the delegate its own indicator names.
#[test]
fn test_a_delegation_to_the_delegated_live_system_address_runs_no_code() {
    let state = |live, system, middle, top: &[u8]| {
        let mut db = db(live, system, top);
        db.insert_account_info(&MIDDLE, funded().with_code(middle));
        db
    };
    let subject = |top: &[u8]| state(SYSTEM, indicator(), pointer(SYSTEM), top);
    let ordinary = |top: &[u8]| state(OTHER, Bytecode::default(), pointer(SYSTEM), top);
    let plain = |top: &[u8]| state(SYSTEM, indicator(), Bytecode::default(), top);
    let runs_nothing = |db, to, gas, at: &str| {
        let mut evm = common::evm(common::block(), Db::new(db));
        let (ok, spent, _, state) = transact(&mut evm, common::SENDER, legacy(0, to));
        assert!(ok && loaded(&state, SYSTEM) && !loaded(&state, DELEGATE), "{at}");
        assert_eq!(spent, gas, "{at}");
        for account in [MIDDLE, SYSTEM, common::TOP] {
            assert!(!wrote(&state, account), "{at}: {account}");
        }
    };

    let spent = |db| {
        let mut evm = common::evm(common::block(), Db::new(db));
        transact(&mut evm, common::SENDER, legacy(0, MIDDLE)).1
    };
    let gas = spent(plain(&[])) + DELEGATE_ACCESS[1];
    assert_eq!(spent(ordinary(&[])), gas);
    runs_nothing(subject(&[]), MIDDLE, gas, "a transaction");

    // BALANCE(SYSTEM); POP
    let warms = [&hex!("73")[..], SYSTEM.as_slice(), &hex!("3150")].concat();
    for kind in KINDS {
        for value in [0, 1] {
            let call = call_of(MIDDLE, kind, 150_000, value);
            for (top, access) in
                [[&warms[..], &call].concat(), call.clone()].iter().zip(DELEGATE_ACCESS)
            {
                let at = format!("{kind:#x} value {value} access {access}");
                // Up to a call that completes, then one that has all its gas.
                for gas_limit in (0..16_000).step_by(211) {
                    let live = outcome(subject(top), gas_limit);
                    assert_eq!(live, outcome(ordinary(top), gas_limit), "{at} gas {gas_limit}");
                }
                let live = outcome(subject(top), 1_000_000 - START);
                assert_eq!(live, outcome(ordinary(top), 1_000_000 - START), "{at}");
                let plain = outcome(plain(top), 1_000_000 - START);
                assert_eq!(live.4[0], plain.4[0] + access, "{at}");
                let word = |out: &Bytes, i: usize| U256::from_be_slice(&out[32 * i..32 * (i + 1)]);
                assert_eq!([word(&live.2, 0), word(&live.2, 1)], [U256::ONE, U256::ZERO], "{at}");
                let seen = word(&plain.2, 2) - word(&live.2, 2);
                assert_eq!(seen, U256::from(access), "{at}: as its caller's GAS sees it");
                runs_nothing(subject(top), common::TOP, live.4[0], &at);
            }
        }
    }
}
