//! A type-4 transaction runs Satin's own EIP-7702 handler, not evm2's `execute_prepared`.
//!
//! The transaction registry erases its handlers' types, so the routing is observed through a
//! charge that only Satin's handler makes: the history of the write record each applied authority
//! leaves.

mod common;

use alloy_consensus::{TxEip7702, transaction::Recovered};
use alloy_eips::eip7702::{Authorization, SignedAuthorization};
use alloy_primitives::{Address, Bytes, U256};
use common::*;
use evm2::{
    ethereum::LazyTxEip7702,
    evm::{AccountInfo, InMemoryDB},
};
use op_evm2::OpTxEnvelope;

const AUTHORITY: Address = Address::with_last_byte(0x7a);
const DELEGATE: Address = Address::with_last_byte(0xd0);
/// The body's history: its 310 bytes and one authorization's 101, at 88.
const BODY: u64 = (310 + 101) * 88;
/// The delegation indicator's 23 bytes of state, at 1,530.
const INDICATOR: u64 = 23 * 1_530;

/// One authorization of an existing account, in a call of an account with no code: the state and
/// history gas kept is the body's history, the delegation indicator's state and the authority's
/// write record. evm2's handler would charge the first two and not the record.
#[test]
fn test_a_type_4_transaction_pays_the_history_of_its_authority_record() {
    let mut db = InMemoryDB::default();
    db.insert_account_info(&AUTHORITY, AccountInfo::default().with_balance(U256::ONE));
    let mut evm = satin_evm(db);
    let tx = TxEip7702 {
        chain_id: CHAIN_ID,
        gas_limit: 1_000_000,
        to: TOP,
        authorization_list: vec![SignedAuthorization::new_unchecked(
            Authorization { chain_id: U256::from(CHAIN_ID), address: DELEGATE, nonce: 0 },
            0,
            U256::ONE,
            U256::ONE,
        )],
        ..Default::default()
    };
    let tx = LazyTxEip7702::from_cached_recovered_authorizations(tx, vec![Some(AUTHORITY)]);
    let envelope = OpTxEnvelope::new(tx, Some(Bytes::new()));
    let result = evm.transact(&Recovered::new_unchecked(envelope, SENDER)).expect("valid").commit();
    assert!(result.status, "{:?}", result.stop);
    assert_eq!(result.state_gas_spent, BODY + INDICATOR + RECORD);
}
