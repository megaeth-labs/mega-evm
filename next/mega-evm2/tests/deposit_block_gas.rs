//! A deposit's declared gas limit is not held to what the block's gas limit has left; its gas used
//! counts, and a block whose gas used is above its gas limit is invalid, deposits included. Every
//! other transaction, a Mega System Transaction among them, must declare no more than is left.

mod common;

use alloy_consensus::{TxLegacy, transaction::Recovered};
use alloy_primitives::{Address, B256, Bytes, TxKind, U256, hex};
use evm2::evm::{AccountInfo, Db, InMemoryDB};
use mega_evm2::{
    SEQUENCER_REGISTRY,
    block::BlockSession,
    error::{BlockError, BlockErrorKind, CandidateError, Disposition, Phase, Refusal},
    factory::Simulation,
    tx::ORACLE,
};
use op_evm2::{OpTxEnvelope, TxDeposit};

const LIMIT: u64 = 30_000_000;
const SYSTEM: Address = Address::with_last_byte(0x51);
const USER: Address = Address::with_last_byte(0x50);
const DEPOSITOR: Address = Address::with_last_byte(0x5d);
const STOPS: Address = Address::with_last_byte(0xf1);
/// Halts, so that a deposit calling it fails and uses its whole gas limit.
const HALTS: Address = Address::with_last_byte(0xf2);

/// A block session of the chain, or a simulation's.
fn block_of(simulated: bool) -> BlockSession<'static> {
    let mut db = InMemoryDB::default();
    for a in [SYSTEM, USER, DEPOSITOR] {
        let balance = U256::from(10).pow(U256::from(18));
        db.insert_account_info(&a, AccountInfo::default().with_balance(balance));
    }
    db.insert_account_info(&STOPS, common::contract(&[0x00]));
    db.insert_account_info(&HALTS, common::contract(&[0xfe]));
    let registry = hex::decode(include_str!("fixtures/SequencerRegistry-2.0.0.hex").trim());
    db.insert_account_info(&SEQUENCER_REGISTRY, common::contract(&registry.unwrap()));
    let system = U256::from_be_slice(SYSTEM.as_slice());
    db.insert_account_storage(&SEQUENCER_REGISTRY, &U256::ZERO, &system);
    let input = common::block_input(1, 1_000, LIMIT, Some(B256::ZERO));
    if !simulated {
        return common::start_block(&input, Db::new(db));
    }
    let services = common::services(B256::ZERO);
    common::factory()
        .start_simulated_block(&input, Db::new(db), services, &Simulation::default())
        .expect("the block starts")
}

fn block() -> BlockSession<'static> {
    block_of(false)
}

fn legacy(from: Address, to: Address, gas_limit: u64) -> Recovered<OpTxEnvelope> {
    let tx = TxLegacy { chain_id: Some(1), gas_limit, to: TxKind::Call(to), ..Default::default() };
    Recovered::new_unchecked(OpTxEnvelope::new(tx, Some(Bytes::new())), from)
}

fn deposit(to: Address, gas_limit: u64) -> Recovered<OpTxEnvelope> {
    let tx = TxDeposit {
        source_hash: B256::with_last_byte(0x42),
        from: DEPOSITOR,
        to: TxKind::Call(to),
        mint: 0,
        value: U256::ZERO,
        gas_limit,
        is_system_transaction: false,
        input: Bytes::new(),
    };
    Recovered::new_unchecked(OpTxEnvelope::deposit(tx), DEPOSITOR)
}

fn include(
    block: &mut BlockSession<'static>,
    tx: &Recovered<OpTxEnvelope>,
) -> Result<u64, CandidateError> {
    let out = block.execute_candidate(tx, &[])?;
    block.commit_candidate(out)
}

fn assert_above_limit(error: &BlockError, gas_used: u64, index: usize) {
    let kind = BlockErrorKind::GasUsedAboveLimit { gas_used, gas_limit: LIMIT };
    assert_eq!((error.kind(), error.phase()), (&kind, Phase::Commit));
    assert_eq!(error.disposition(), Disposition::InvalidBlock);
    let tx = error.context().transaction.expect("the transaction that crossed");
    assert_eq!((tx.index, tx.sender, tx.ty), (index, DEPOSITOR, 0x7e));
}

/// A deposit that declares more than the block has left runs and is included when what it uses
/// fits; a user's transaction and a Mega System Transaction must declare what is left at most.
#[test]
fn test_only_a_deposits_declared_gas_is_not_held_to_the_block() {
    let mut block = block();
    let used = include(&mut block, &deposit(STOPS, LIMIT + 1)).expect("what it uses fits");
    assert!(used < LIMIT);
    assert_eq!(block.limiter().block_gas_used, used, "its declared gas is not reserved");
    let available = LIMIT - used;
    for (from, to) in [(USER, STOPS), (SYSTEM, ORACLE)] {
        let gas_limit = available + 1;
        let refused = block.execute_candidate(&legacy(from, to, gas_limit), &[]).unwrap_err();
        let refusal = Refusal::BlockGasLimit { gas_limit, available };
        assert_eq!(refused, CandidateError::Refused(refusal));
        block.execute_candidate(&legacy(from, to, available), &[]).expect("exactly what is left");
    }
    include(&mut block, &deposit(STOPS, u64::MAX)).expect("any declared gas");
    block.finish().expect("a valid block");
}

/// A candidate is held to the same rule when it is committed: a user's that no longer fits is
/// refused, a deposit is not.
#[test]
fn test_the_commit_holds_a_deposit_to_the_gas_it_used() {
    let mut block = block();
    let user = block.execute_candidate(&legacy(USER, STOPS, LIMIT), &[]).expect("fits alone");
    let used = include(&mut block, &deposit(STOPS, LIMIT)).expect("fits");
    let refusal = Refusal::BlockGasLimit { gas_limit: LIMIT, available: LIMIT - used };
    assert_eq!(block.commit_candidate(user).unwrap_err(), CandidateError::Refused(refusal));
    include(&mut block, &deposit(STOPS, LIMIT)).expect("a deposit is committed all the same");
}

/// Deposits that use exactly the block's gas leave a valid block with none left for any other
/// transaction; one more unit makes it invalid, and the failure is kept.
#[test]
fn test_a_block_whose_deposits_use_more_than_its_gas_limit_is_invalid() {
    let mut full = block();
    assert_eq!(include(&mut full, &deposit(HALTS, LIMIT)), Ok(LIMIT));
    let refused = full.execute_candidate(&legacy(USER, STOPS, 100_000), &[]).unwrap_err();
    let refusal = Refusal::BlockGasLimit { gas_limit: 100_000, available: 0 };
    assert_eq!(refused, CandidateError::Refused(refusal));
    assert_eq!(full.finish().expect("exactly at the limit").receipts.len(), 1);

    for simulated in [false, true] {
        let mut above = block_of(simulated);
        include(&mut above, &deposit(HALTS, LIMIT - 1_000_000)).expect("fits");
        let error = include(&mut above, &deposit(HALTS, 1_000_001)).unwrap_err();
        let CandidateError::Block(error) = error else { panic!("{error:?}") };
        assert_above_limit(&error, LIMIT + 1, 1);
        assert_eq!(
            error.to_string(),
            "block gas used 30000001 is above the block's gas limit 30000000"
        );
        assert_eq!(above.receipts().len(), 1, "the crossing deposit is not committed");
        assert_eq!(above.limiter().block_gas_used, LIMIT - 1_000_000);
        let later = above.execute_candidate(&deposit(STOPS, 100_000), &[]).unwrap_err();
        assert_eq!(later, CandidateError::Block(error.clone()));
        assert_eq!(above.finish().expect_err("the block is invalid"), error);
    }
}
