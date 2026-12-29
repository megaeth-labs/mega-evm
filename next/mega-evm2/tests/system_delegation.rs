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
};
use mega_evm2::{MegaTypes, SEQUENCER_REGISTRY, tx::ORACLE};
use op_evm2::{OpTxEnvelope, TxDeposit};

const SYSTEM: Address = Address::with_last_byte(0x51);
const OTHER: Address = Address::with_last_byte(0x52);
const DELEGATE: Address = Address::with_last_byte(0xde);
/// The indicator's delegate: `SSTORE(0, 1)` in the account that runs it, returning a word.
const WRITES: &[u8] = &hex!("60015f5560205ff3");
const KINDS: [u8; 4] = [0xf1, 0xf2, 0xf4, 0xfa];

fn indicator() -> Bytecode {
    Bytecode::new_raw([&hex!("ef0100")[..], DELEGATE.as_slice()].concat().into())
}

fn funded() -> AccountInfo {
    AccountInfo::default().with_balance(U256::from(10).pow(U256::from(18)))
}

/// A state whose registry names `live` as the system address, with `code` at [`SYSTEM`] and `top`
/// at [`common::TOP`].
fn db(live: Address, code: Bytecode, top: &[u8]) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    db.insert_account_info(&common::SENDER, funded());
    db.insert_account_info(&SYSTEM, funded().with_code(code));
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

/// Calls [`SYSTEM`] with `kind`, `forward` gas and `value`, 40 bytes of memory in and 64 out, then
/// returns the call's success, the returned data's size and the gas left after it.
fn caller(kind: u8, forward: u32, value: u8) -> Vec<u8> {
    let mut code = hex!("6040602060285f").to_vec();
    if matches!(kind, 0xf1 | 0xf2) {
        code.extend([0x60, value]);
    }
    code.push(0x73);
    code.extend(SYSTEM.as_slice());
    code.push(0x63);
    code.extend(forward.to_be_bytes());
    code.push(kind);
    // PUSH0 MSTORE; MSTORE(0x20, RETURNDATASIZE); MSTORE(0x40, GAS); RETURN(0, 0x60)
    code.extend(hex!("5f523d6020525a60405260605ff3"));
    code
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

/// The engine's call body for the live system address is evm2's: over every kind, value, code and a
/// sweep of gas limits, a call of the address answers and costs what it does when another account
/// is the system address.
#[test]
fn test_a_call_of_the_live_system_address_costs_what_any_call_costs() {
    let run = |live, code: &[u8], top: &[u8], gas_limit| {
        let code = Bytecode::new_legacy(Bytes::copy_from_slice(code));
        let r = common::run(db(live, code, top), common::TOP, Bytes::new(), gas_limit);
        let frames: Vec<_> = r.frames.iter().map(|f| format!("{f:?}")).collect();
        (r.success, r.stop, r.output, frames, r.total_gas_spent, r.state_gas_spent)
    };
    // The body's 310 bytes of history and the intrinsic gas, then up to a call that completes.
    let from = 21_000 + 310 * 88;
    let mut completed = 0;
    for kind in KINDS {
        for value in [0, 1, 101] {
            // No code; WRITES; REVERT(0, 0x20).
            for code in [&[][..], WRITES, &hex!("60205ffd")] {
                let top = caller(kind, 150_000, value);
                for gas_limit in (0..16_000).step_by(97).chain([60_000, 400_000]) {
                    let live = run(SYSTEM, code, &top, from + gas_limit);
                    let other = run(OTHER, code, &top, from + gas_limit);
                    assert_eq!(live, other, "{kind:#x} value {value} gas {gas_limit}");
                    completed += live.0 as u32;
                }
            }
        }
    }
    assert!(completed > 100, "the sweep crosses the call: {completed}");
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
/// its call is that address.
#[test]
fn test_a_delegation_to_the_delegated_live_system_address_runs_no_code() {
    let mut db = db(SYSTEM, indicator(), &[0x00]);
    let to_system = Bytecode::new_raw([&hex!("ef0100")[..], SYSTEM.as_slice()].concat().into());
    db.insert_account_info(&OTHER, funded().with_code(to_system));
    let mut evm = common::evm(common::block(), Db::new(db));
    let (ok, _, _, state) = transact(&mut evm, common::SENDER, legacy(0, OTHER));
    assert!(ok && !loaded(&state, DELEGATE));
}
