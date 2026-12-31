//! A keyless deployment moves its value only from signer nonce 0 (`SATIN-KEY-005`, step 8), and one
//! whose creation failed, its value returned, sets the nonce back to 0 (`SATIN-KEY-013`), so a
//! signature moves its value at most once and a failed attempt can be made again.

mod common;

use alloy_consensus::{SignableTransaction, TxLegacy, transaction::Recovered};
use alloy_primitives::{Address, Bytes, Signature, TxKind, U256, keccak256};
use common::*;
use evm2::{
    Evm,
    bytecode::Bytecode,
    evm::{AccountInfo, InMemoryDB},
};
use mega_evm2::{MegaTypes, TxLimits};
use op_evm2::OpTxEnvelope;

/// A contract whose code is `ORIGIN; SELFDESTRUCT`.
const LIBRARY: Address = Address::with_last_byte(0xd1);
/// A contract that runs [`LIBRARY`] by `DELEGATECALL`, then reverts.
const REVERTING_LIBRARY: Address = Address::with_last_byte(0xd2);
/// A contract that creates an account with empty init code.
const CREATOR: Address = Address::with_last_byte(0xd3);
const VALUE: u64 = 7;
const CALLCODE: u8 = 0xf2;
const SLOAD: u8 = 0x54;
const JUMPI: u8 = 0x57;
const JUMPDEST: u8 = 0x5b;
const INVALID: u8 = 0xfe;
const DESTROYS: [u8; 2] = [op::ORIGIN, op::SELFDESTRUCT];
/// Returns one zero byte of code.
const RETURNS_CODE: [u8; 4] = [op::PUSH1, 1, op::PUSH0, op::RETURN];
const REVERTS: [u8; 3] = [op::PUSH0, op::PUSH0, op::REVERT];

/// `kind(600_000, to, [0,] 0, 0, 0, 0)`, its success dropped.
fn call(kind: u8, to: Address) -> Vec<u8> {
    let mut c = vec![op::PUSH0; if kind == op::DELEGATECALL { 4 } else { 5 }];
    c.push(op::PUSH20);
    c.extend_from_slice(to.as_slice());
    c.extend([0x62, 0x09, 0x27, 0xc0, kind, op::POP]);
    c
}

fn then(mut code: Vec<u8>, tail: &[u8]) -> Vec<u8> {
    code.extend_from_slice(tail);
    code
}

/// The state holding the libraries and `signer` with `nonce` and `balance`.
fn state(signer: Address, nonce: u64, balance: u64) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    db.insert_account_info(&LIBRARY, contract(&DESTROYS));
    let reverting = then(call(op::DELEGATECALL, LIBRARY), &REVERTS);
    db.insert_account_info(&REVERTING_LIBRARY, contract(&reverting));
    db.insert_account_info(
        &CREATOR,
        contract(&[op::PUSH0, op::PUSH0, op::PUSH0, op::CREATE, op::STOP]),
    );
    let info = AccountInfo { balance: U256::from(balance), nonce, ..AccountInfo::default() };
    db.insert_account_info(&signer, info);
    db
}

fn info(evm: &mut Evm<'static, MegaTypes>, address: Address) -> AccountInfo {
    evm.state_mut().account_info_untracked(&address).unwrap().unwrap_or_default()
}

/// What a deployment answered.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Deployed(Address),
    /// The deployment ran and its `errorData` names this error.
    Failed(&'static str),
    Refused(Vec<u8>),
}

struct Sent {
    answer: Answer,
    state_gas: u64,
    history_bytes: u64,
}

const FAILURES: [&str; 3] =
    ["ExecutionReverted(uint64,bytes)", "ExecutionHalted(uint64)", "EmptyCodeDeployed(uint64)"];

/// Sends `raw` as the sender's transaction `nonce`, plain or inspected, and commits it.
fn deploy(evm: &mut Evm<'static, MegaTypes>, raw: &[u8], nonce: u64, inspected: bool) -> Sent {
    if inspected {
        evm.set_inspector(Frames::default());
    }
    let tx = TxLegacy {
        chain_id: Some(1),
        nonce,
        gas_limit: 5_000_000,
        to: TxKind::Call(KEYLESS),
        input: keyless_deploy(raw, 2_000_000),
        ..TxLegacy::default()
    };
    let signed = tx.into_signed(Signature::new(U256::from(1), U256::from(1), false));
    let tx = Recovered::new_unchecked(OpTxEnvelope::from_signed(signed), SENDER);
    let r = evm.transact(&tx).expect("a valid transaction").commit();
    if inspected {
        evm.clear_inspector_as::<Frames>().expect("the inspector");
    }
    let answer = if !r.status {
        Answer::Refused(r.output.to_vec())
    } else {
        let error = error_data(&r.output);
        if error.is_empty() {
            Answer::Deployed(Address::from_slice(&r.output[44..64]))
        } else {
            let named = |sig: &&&str| keccak256(sig.as_bytes())[..4] == error[..4];
            Answer::Failed(FAILURES.iter().find(named).expect("a known error"))
        }
    };
    let history_bytes = evm.ext().usage(r.status)[0];
    Sent { answer, state_gas: r.state_gas_spent, history_bytes }
}

fn too_high(nonce: u64) -> Answer {
    Answer::Refused(error_u64("SignerNonceTooHigh(uint64)", nonce))
}

/// Sends `init` with `value` once from a signer at `nonce` holding `balance`.
fn once(init: &[u8], value: u64, nonce: u64, balance: u64) -> (Answer, AccountInfo) {
    let (raw, signer) = keyless_value_tx(init, value);
    let mut evm = satin_evm(state(signer, nonce, balance));
    let answer = deploy(&mut evm, &raw, 0, false).answer;
    (answer, info(&mut evm, signer))
}

#[test]
fn test_value_is_refused_from_signer_nonce_1() {
    let signer = keyless_value_tx(&RETURNS_CODE, 1).1;
    let (answer, after) = once(&RETURNS_CODE, 1, 1, VALUE);
    assert_eq!(answer, too_high(1));
    assert_eq!((after.nonce, after.balance), (1, U256::from(VALUE)));
    assert_eq!(once(&RETURNS_CODE, 1, 0, VALUE).0, Answer::Deployed(signer.create(0)));
    // Without value nonce 1 is accepted, and nonce 2 never is.
    let free = keyless_tx(&RETURNS_CODE).1.create(0);
    assert_eq!(once(&RETURNS_CODE, 0, 1, VALUE).0, Answer::Deployed(free));
    assert_eq!(once(&RETURNS_CODE, 0, 2, VALUE).0, too_high(2));
    // The nonce is checked before the balance.
    assert_eq!(once(&RETURNS_CODE, 1, 1, 0).0, too_high(1));
    let short = Answer::Refused(keccak256("InsufficientBalance()")[..4].to_vec());
    assert_eq!(once(&RETURNS_CODE, 1, 0, 0).0, short);
}

/// A constructor that destroys its own account, however it does, moves its value once: the nonce
/// stays 1, and the same signature is refused. The answer is `EmptyCodeDeployed` whatever code it
/// returned.
#[test]
fn test_a_signature_moves_its_value_once_when_its_account_is_destroyed() {
    let destroys = [
        DESTROYS.to_vec(),
        call(op::DELEGATECALL, LIBRARY),
        call(CALLCODE, LIBRARY),
        then(call(op::DELEGATECALL, LIBRARY), &RETURNS_CODE),
    ];
    for (i, init) in destroys.iter().enumerate() {
        for inspected in [false, true] {
            let (raw, signer) = keyless_value_tx(init, VALUE);
            let mut evm = satin_evm(state(signer, 0, 3 * VALUE));
            let first = deploy(&mut evm, &raw, 0, inspected).answer;
            assert_eq!(first, Answer::Failed(FAILURES[2]), "{i}");
            let after = info(&mut evm, signer);
            assert_eq!((after.nonce, after.balance), (1, U256::from(2 * VALUE)), "{i}");
            assert_eq!(deploy(&mut evm, &raw, 1, inspected).answer, too_high(1), "{i}");
            assert_eq!(info(&mut evm, signer).balance, U256::from(2 * VALUE), "{i}");
        }
    }
    // A destruction taken back by a revert is none.
    let init = then(call(op::CALL, REVERTING_LIBRARY), &RETURNS_CODE);
    let init = then(call(op::DELEGATECALL, REVERTING_LIBRARY), &init);
    let deployed = keyless_value_tx(&init, VALUE).1.create(0);
    assert_eq!(once(&init, VALUE, 0, VALUE).0, Answer::Deployed(deployed));
}

/// Every way a creation fails returns the value and sets the nonce back, and neither the created
/// account's record nor the signer's stays charged. The same signature then deploys.
#[test]
fn test_a_failed_deployment_with_value_can_be_made_again() {
    // A constructor that asks `gate`, and fails by `failure` while it answers zero.
    let gate = Address::with_last_byte(0xd4);
    let gated = |failure: &[u8]| {
        // A STATICCALL of the gate returns its slot; non-zero jumps over the failure.
        let mut c = vec![op::PUSH1, 32, op::PUSH0, op::PUSH0, op::PUSH0, op::PUSH20];
        c.extend_from_slice(gate.as_slice());
        c.extend([op::GAS, op::STATICCALL, op::POP, op::PUSH0, 0x51 /* MLOAD */]);
        c.extend([op::PUSH1, (c.len() + 3 + failure.len()) as u8, JUMPI]);
        c.extend_from_slice(failure);
        c.push(JUMPDEST);
        then(c, &RETURNS_CODE)
    };
    let store = [op::PUSH1, 1, op::PUSH1, 9, op::SSTORE];
    let failures: [(&[u8], usize, bool); 4] = [
        (&REVERTS, 0, false),
        (&[INVALID], 1, false),
        (&[op::PUSH0, op::PUSH0, op::RETURN], 2, false),
        // The write's growth crosses the transaction's limit, which the first run lowers.
        (&store, 0, true),
    ];
    for (failure, error, limited) in failures {
        for inspected in [false, true] {
            let (raw, signer) = keyless_value_tx(&gated(failure), VALUE);
            let mut db = state(signer, 0, VALUE);
            let slot = [op::PUSH0, SLOAD, op::PUSH0, op::MSTORE, op::PUSH1, 32, op::PUSH0];
            db.insert_account_info(&gate, contract(&then(slot.to_vec(), &[op::RETURN])));
            let mut evm = satin_evm(db);
            if limited {
                evm.ext_mut().limits.tx[2] = 1;
            }
            let failed = deploy(&mut evm, &raw, 0, inspected);
            assert_eq!(failed.answer, Answer::Failed(FAILURES[error]), "{failure:02x?}");
            let after = info(&mut evm, signer);
            assert_eq!((after.nonce, after.balance), (0, U256::from(VALUE)), "{failure:02x?}");
            assert!(info(&mut evm, signer.create(0)).is_empty(), "{failure:02x?}");
            // Its history is a refused deployment's, the call's own transaction's alone.
            let refused = deploy(&mut satin_evm(state(signer, 0, 0)), &raw, 0, inspected);
            assert!(matches!(refused.answer, Answer::Refused(_)));
            assert_eq!(failed.history_bytes, refused.history_bytes, "{failure:02x?}");
            assert_eq!(failed.state_gas, refused.state_gas, "{failure:02x?}");

            evm.ext_mut().limits = TxLimits::SATIN;
            let open = [op::PUSH1, 1, op::PUSH0, op::MSTORE, op::PUSH1, 32, op::PUSH0, op::RETURN];
            let code = Bytecode::new_legacy(Bytes::copy_from_slice(&open));
            evm.state_mut().account(&gate).unwrap().set_code(keccak256(open), code);
            let again = deploy(&mut evm, &raw, 1, inspected);
            assert_eq!(again.answer, Answer::Deployed(signer.create(0)), "{failure:02x?}");
            assert_eq!(info(&mut evm, signer).nonce, 1);
            assert!(again.state_gas > failed.state_gas);
            assert_eq!(deploy(&mut evm, &raw, 2, inspected).answer, too_high(1));
        }
    }
}

/// A signer whose code creates during the constructor spends a nonce of its own: when that change
/// stands every bump is kept, from nonce 0 and 1; when the creation failed it is gone with the
/// creation, and the bump is taken back.
#[test]
fn test_a_nonce_the_signers_own_code_spent_is_kept() {
    for (value, nonce) in [(VALUE, 0), (0, 0), (0, 1)] {
        for (tail, fails) in [(&RETURNS_CODE[..], false), (&REVERTS[..], true)] {
            // The signer's address depends on the init code, so the constructor calls it through
            // `P`.
            let init = then(call(op::CALL, P), tail);
            let (raw, signer) = keyless_value_tx(&init, value);
            let mut db = state(signer, nonce, VALUE);
            let delegated =
                AccountInfo { balance: U256::from(VALUE), nonce, ..AccountInfo::default() }
                    .with_code(Bytecode::new_eip7702(CREATOR));
            db.insert_account_info(&signer, delegated);
            db.insert_account_info(&P, contract(&then(call(op::CALL, signer), &[op::STOP])));
            let mut evm = satin_evm(db);
            let answer = deploy(&mut evm, &raw, 0, false).answer;
            let after = info(&mut evm, signer).nonce;
            if fails {
                assert_eq!(answer, Answer::Failed(FAILURES[0]));
                let kept = value == 0 && nonce == 0;
                assert_eq!(after, nonce + u64::from(kept), "{value} {nonce}");
            } else {
                assert_eq!(answer, Answer::Deployed(signer.create(0)));
                assert_eq!(after, nonce + 2, "{value} {nonce}");
            }
        }
    }
}
