//! The precompile backends agree: a build on the C libraries (features `secp256k1` and `blst`,
//! the default) and one on evm2's Rust backends (without them) answer every case of
//! `fixtures/crypto_backends.txt` with the same result, output, gas and halt. A proof program on
//! the Rust backends that answered another one would reject a block the nodes accept.
//!
//! BLAKE2F has no C backend, but evm2 runs it on AVX2 where the CPU has it and evm2 is built with
//! `std`, and on portable code otherwise. The fixture's answers for it come from an independent
//! implementation of EIP-152.
//!
//! One build has one backend for each function, so the fixture is what ties the two together: CI
//! runs this test with the default features and with none. A line is a case: the function
//! (`keyless` for the signer of a keyless deployment's transaction, else the precompile's address
//! byte), its class, the gas it is given, its input and its answer. Every class has a case: valid
//! inputs, and the malformed, non-canonical, off-curve, wrong-subgroup and infinity ones.

mod common;

use alloy_consensus::{TxLegacy, transaction::RlpEcdsaDecodableTx};
use alloy_primitives::{Address, Bytes, hex};
use evm2::{
    PrecompileError,
    evm::InMemoryDB,
    interpreter::{GasTracker, Message},
};
use mega_evm2::{MegaTypes, keyless, precompile_map};
use std::collections::BTreeMap;

const CASES: &str = include_str!("fixtures/crypto_backends.txt");

/// What `function` answers to `input` with `gas`, as the fixture writes it: for a precompile
/// `ok:<gas spent>:<output>` or `halt:<gas spent>:<reason>`.
pub fn answer(function: &str, gas: u64, input: &[u8]) -> String {
    if function == "keyless" {
        let mut rest = input;
        return match <TxLegacy as RlpEcdsaDecodableTx>::rlp_decode_signed(&mut rest) {
            Err(_) => "malformed".to_owned(),
            Ok(signed) => match keyless::recover(&signed) {
                Some(signer) => format!("{signer:?}"),
                None => "none".to_owned(),
            },
        };
    }
    let address =
        Address::with_last_byte(u8::from_str_radix(function, 16).expect("an address byte"));
    let precompile = precompile_map().get(&address).expect("a precompile of the engine");
    let mut evm = common::satin_evm(InMemoryDB::default());
    let message = Message::<MegaTypes> {
        call_target: address,
        code_address: address,
        gas_limit: gas,
        input: Bytes::copy_from_slice(input).into(),
        ..Default::default()
    };
    let mut tracker = GasTracker::new(gas);
    let result = precompile.run()(&mut evm, &message, &mut tracker);
    // A charge the gas does not cover leaves more than was given (the failed debit): all is spent.
    let spent = gas.checked_sub(tracker.remaining()).unwrap_or(gas);
    match result {
        Ok(output) => format!("ok:{spent}:{}", hex::encode_prefixed(output.bytes())),
        Err(PrecompileError::Halt(reason)) => {
            format!("halt:{spent}:{}", format!("{reason:?}").replace(' ', "_"))
        }
        Err(error) => panic!("{function} answers a result or a halt: {error:?}"),
    }
}

#[test]
fn test_backends_answer_the_recorded_cases() {
    let mut cases = BTreeMap::<&str, usize>::new();
    let mut differ = Vec::new();
    for line in CASES.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let [function, class, gas, input, expected] = fields[..] else {
            panic!("five fields: {line}")
        };
        let input = hex::decode(input).expect("hex input");
        let answered = answer(function, gas.parse().expect("a gas amount"), &input);
        if answered != expected {
            differ.push(format!("{function} {class}: {answered}, recorded {expected}"));
        }
        *cases.entry(function).or_default() += 1;
    }
    assert!(differ.is_empty(), "{} cases differ:\n{}", differ.len(), differ.join("\n"));
    let functions: Vec<&str> = cases.keys().copied().collect();
    assert_eq!(functions, ["01", "09", "0a", "0b", "0c", "0d", "0e", "0f", "10", "11", "keyless"]);
}
