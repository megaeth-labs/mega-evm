//! A Mega System Transaction is held to the block's three packing budgets — data size, KV updates
//! and state growth — as any other non-deposit transaction is, and counts toward each; a deposit
//! is not (`SATIN-BLK-003`, `SATIN-BLK-006`, `SATIN-BLK-007`, `SATIN-MST-009`). A block reaches a
//! budget when its counter is at or above it. A block that reached its data size or KV budget holds
//! back every such transaction before it runs; one that reached its state growth budget holds back,
//! at the commit, those that added some.

mod common;

use alloy_consensus::{TxEip7702, TxLegacy, transaction::Recovered};
use alloy_eips::eip7702::{Authorization, SignedAuthorization};
use alloy_primitives::{Address, B256, Bytes, TxKind, U256, hex, keccak256};
use evm2::{
    bytecode::Bytecode,
    ethereum::LazyTxEip7702,
    evm::{AccountInfo, Db, InMemoryDB},
};
use mega_evm2::{
    SEQUENCER_REGISTRY,
    block::{BLOCK_BUDGETS, BlockLimiter, BlockSession},
    error::{Budget, CandidateError, Disposition, Refusal},
    factory::Simulation,
    tx::ORACLE,
};
use op_evm2::{OpTxEnvelope, TxDeposit};

const SYSTEM: Address = Address::with_last_byte(0x51);
const USER: Address = Address::with_last_byte(0x50);
const DEPOSITOR: Address = Address::with_last_byte(0x5d);
/// Writes 1 into the slots from its first word of input down to 1, all fresh.
const FILLER: Address = Address::with_last_byte(0xf1);
/// Writes 1 into the slot its input names; its slot 1, and the Oracle's, hold a value.
const WRITER: Address = Address::with_last_byte(0xf2);
/// Writes 1 into that slot and the next.
const TWICE: Address = Address::with_last_byte(0xf3);
/// Writes 1, then 0, into that slot.
const CLEARS: Address = Address::with_last_byte(0xf4);
/// Writes 1 into that slot and reverts.
const REVERTS: Address = Address::with_last_byte(0xf5);
const STOPS: Address = Address::with_last_byte(0xf6);

const CODES: [(Address, &[u8]); 6] = [
    // n = calldata[0]; do { sstore(n, 1); n -= 1 } while n
    (FILLER, &hex!("5f355b6001815560019003806002575000")),
    (WRITER, &hex!("60015f355500")),
    (TWICE, &hex!("60015f355560015f356001015500")),
    (CLEARS, &hex!("60015f35555f5f355500")),
    (REVERTS, &hex!("60015f35555f5ffd")),
    (STOPS, &hex!("00")),
];

/// The Oracle's `setSlot(slot, 1)`.
fn set_slot(slot: u64) -> Bytes {
    let selector = keccak256("setSlot(uint256,bytes32)");
    [&selector[..4], &word(slot), &word(1)].concat().into()
}

fn word(v: u64) -> Bytes {
    U256::from(v).to_be_bytes_vec().into()
}

/// A block session of the chain, or a simulation's.
fn block_of(simulated: bool) -> BlockSession<'static> {
    let mut db = InMemoryDB::default();
    for a in [SYSTEM, USER, DEPOSITOR] {
        db.insert_account_info(
            &a,
            AccountInfo::default().with_balance(U256::from(10).pow(U256::from(18))),
        );
    }
    for (a, code) in CODES {
        db.insert_account_info(&a, common::contract(code));
    }
    for a in [WRITER, ORACLE] {
        db.insert_account_storage(&a, &U256::from(1), &U256::from(5));
    }
    db.insert_account_info(
        &SEQUENCER_REGISTRY,
        AccountInfo::default().with_code(Bytecode::new_legacy(
            hex::decode(include_str!("fixtures/SequencerRegistry-2.0.0.hex").trim())
                .unwrap()
                .into(),
        )),
    );
    db.insert_account_storage(
        &SEQUENCER_REGISTRY,
        &U256::ZERO,
        &U256::from_be_slice(SYSTEM.as_slice()),
    );
    let input = common::block_input(1, 1_000, 10_000_000_000, Some(B256::ZERO));
    if !simulated {
        return common::start_block(&input, Db::new(db));
    }
    let services = common::services(B256::ZERO);
    common::factory()
        .start_simulated_block(&input, Db::new(db), services, &Simulation::default())
        .expect("the block starts")
}

fn executor() -> BlockSession<'static> {
    block_of(false)
}

fn legacy(from: Address, to: Address, input: Bytes) -> Recovered<OpTxEnvelope> {
    let tx = TxLegacy {
        chain_id: Some(1),
        gas_limit: 1_000_000,
        to: TxKind::Call(to),
        input,
        ..Default::default()
    };
    Recovered::new_unchecked(OpTxEnvelope::new(tx, Some(Bytes::new())), from)
}

fn deposit(to: Address, gas_limit: u64, input: Bytes) -> Recovered<OpTxEnvelope> {
    Recovered::new_unchecked(
        OpTxEnvelope::deposit(TxDeposit {
            source_hash: B256::with_last_byte(0x42),
            from: DEPOSITOR,
            to: TxKind::Call(to),
            mint: 0,
            value: U256::ZERO,
            gas_limit,
            is_system_transaction: false,
            input,
        }),
        DEPOSITOR,
    )
}

/// A call of `to` whose one authorization entry, by an account not in the state, delegates it.
fn authorizing(to: Address) -> Recovered<OpTxEnvelope> {
    let entry = Authorization { chain_id: U256::from(1), address: STOPS, nonce: 0 };
    let one = U256::from(1);
    let tx = TxEip7702 {
        chain_id: 1,
        gas_limit: 1_000_000,
        to,
        authorization_list: vec![SignedAuthorization::new_unchecked(entry, 0, one, one)],
        ..Default::default()
    };
    let authority = Some(Address::with_last_byte(0xaa));
    let tx = LazyTxEip7702::from_cached_recovered_authorizations(tx, vec![authority]);
    Recovered::new_unchecked(OpTxEnvelope::new(tx, Some(Bytes::new())), USER)
}

/// Runs and commits `tx`: the refusal, before it runs or at its commit.
fn include(
    ex: &mut BlockSession<'static>,
    tx: &Recovered<OpTxEnvelope>,
) -> Result<u64, CandidateError> {
    let out = ex.execute_candidate(tx, &[0u8; 110])?;
    ex.commit_candidate(out)
}

/// [`grown_in`] in a block of the chain.
fn grown_to(growth: u64) -> BlockSession<'static> {
    grown_in(false, growth)
}

/// A block, [`block_of`], whose state growth counter a deposit brought to `growth`.
fn grown_in(simulated: bool, growth: u64) -> BlockSession<'static> {
    let mut ex = block_of(simulated);
    let fill = deposit(FILLER, 1_000_000_000, U256::from(growth).to_be_bytes_vec().into());
    let out = ex.execute_candidate(&fill, &[]).expect("the filler");
    assert!(out.result().status, "{:?}", out.result());
    ex.commit_candidate(out).expect("committed");
    assert_eq!(ex.limiter().usage[2], growth);
    ex
}

/// The commit of a candidate that ran before another was committed: it runs again.
fn assert_retry(commit: Result<u64, CandidateError>) {
    let error = commit.expect_err("another candidate was committed since it ran");
    assert!(matches!(error, CandidateError::OtherPrefix { .. }), "{error:?}");
    assert_eq!(error.disposition(), Disposition::Retry);
}

fn growth_refusal(used: u64) -> CandidateError {
    let (budget, limit) = (Budget::StateGrowth, BLOCK_BUDGETS[2]);
    CandidateError::Refused(Refusal::Packing { budget, used, limit })
}

/// With each budget reached in turn, a transaction held to the budgets is refused for it and an
/// exempt one is not: for data size and KV updates before it runs, for state growth once it ran and
/// only when it added some.
#[test]
fn test_each_reached_budget_refuses_a_transaction_held_to_it() {
    for (i, budget) in Budget::ALL.into_iter().enumerate() {
        let mut limiter = BlockLimiter { block_gas_limit: 30_000_000, ..Default::default() };
        let check = |limiter: &BlockLimiter, growth, exempt| {
            limiter
                .pre_execution_check(1_000_000, false, exempt)
                .and_then(|()| limiter.check_state_growth(growth, exempt))
        };
        for past in [0, 1] {
            let used = BLOCK_BUDGETS[i] + past;
            limiter.usage[i] = used;
            let refusal = Refusal::Packing { budget, used, limit: BLOCK_BUDGETS[i] };
            assert_eq!(check(&limiter, 1, false), Err(refusal.clone()));
            assert_eq!(check(&limiter, 1, true), Ok(()));
            let adds_none = if i == 2 { Ok(()) } else { Err(refusal) };
            assert_eq!(check(&limiter, 0, false), adds_none);
            assert_eq!(limiter.pre_execution_check(1_000_000, false, false), adds_none);
        }
        limiter.usage[i] = BLOCK_BUDGETS[i] - 1;
        assert_eq!(check(&limiter, 2, false), Ok(()));
    }
}

/// Once the block reached its state growth budget, a transaction that added none is included,
/// whatever its kind, and one that added some is not; a deposit is never refused.
#[test]
fn test_a_reached_growth_budget_refuses_only_a_transaction_that_adds_growth() {
    let full = BLOCK_BUDGETS[2];
    let included = [
        ("no write", legacy(USER, STOPS, word(0))),
        ("a slot made and cleared", legacy(USER, CLEARS, word(0))),
        ("a slot made, then a revert", legacy(USER, REVERTS, word(0))),
        ("an existing slot", legacy(USER, WRITER, word(1))),
        ("a system transaction on an existing slot", legacy(SYSTEM, ORACLE, set_slot(1))),
    ];
    for (name, tx) in included {
        let mut ex = grown_to(full);
        include(&mut ex, &tx).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(ex.limiter().usage[2], full, "{name}");
    }
    let refused = [
        ("a new slot", legacy(USER, WRITER, word(2)), 1),
        ("a system transaction on a new slot", legacy(SYSTEM, ORACLE, set_slot(2)), 1),
        ("a new authority, then a revert", authorizing(REVERTS), 1),
    ];
    for (name, tx, growth) in refused {
        let mut ex = grown_to(full);
        let before = ex.limiter().clone();
        let out = ex.execute_candidate(&tx, &[0u8; 110]).expect("it runs, to learn its count");
        assert_eq!(out.usage()[2], growth, "{name}");
        let error = ex.commit_candidate(out).expect_err(name);
        assert_eq!(error, growth_refusal(full), "{name}");
        assert_eq!(error.disposition(), Disposition::Refused);
        assert!(error.to_string().starts_with("Block state growth limit"), "{error}");
        // The refusal changes nothing and decides nothing about the block.
        assert_eq!(ex.limiter().usage, before.usage);
        assert_eq!(ex.limiter().block_gas_used, before.block_gas_used);
        assert!(ex.fault().is_none());
        include(&mut ex, &legacy(USER, STOPS, word(0))).expect("its sender's nonce did not move");
        include(&mut ex, &deposit(WRITER, 1_000_000, word(3))).expect("a deposit is never refused");
        assert_eq!(ex.limiter().usage[2], full + 1, "a deposit counts");
    }
}

/// The transaction that brings the counter to the budget or past it is included; the next one that
/// adds growth is not. A candidate that ran while the block had room is a retry once another is
/// committed, not refused, and is refused when it runs again and still adds some.
#[test]
fn test_the_transaction_that_reaches_the_growth_budget_is_included() {
    for reached in [0, 1] {
        let mut ex = grown_to(BLOCK_BUDGETS[2] - 1);
        let early = ex.execute_candidate(&legacy(SYSTEM, ORACLE, set_slot(2)), &[]).expect("runs");
        let (to, used) = (if reached == 0 { WRITER } else { TWICE }, BLOCK_BUDGETS[2] + reached);
        include(&mut ex, &legacy(USER, to, word(2))).expect("it found the counter below");
        assert_eq!(ex.limiter().usage[2], used);
        assert_retry(ex.commit_candidate(early));
        let next = include(&mut ex, &legacy(SYSTEM, ORACLE, set_slot(2))).expect_err("no room");
        assert_eq!(next, growth_refusal(used));
    }
}

/// A candidate's growth is counted on the state it ran on: one that made a slot another transaction
/// made meanwhile, reaching the budget, is a retry, and run again it adds none and is committed.
#[test]
fn test_a_stale_candidate_runs_again_before_its_growth_is_held_to_the_budget() {
    let mut ex = grown_to(BLOCK_BUDGETS[2] - 1);
    let tx = legacy(USER, WRITER, word(2));
    let early = ex.execute_candidate(&tx, &[0u8; 110]).expect("runs");
    assert_eq!(early.usage()[2], 1, "a new slot on the state it ran on");
    include(&mut ex, &deposit(WRITER, 1_000_000, word(2))).expect("makes the same slot");
    assert_eq!(ex.limiter().usage[2], BLOCK_BUDGETS[2]);
    assert_retry(ex.commit_candidate(early));

    let again = ex.execute_candidate(&tx, &[0u8; 110]).expect("runs again");
    assert_eq!(again.usage()[2], 0);
    ex.commit_candidate(again).expect("adds none");
    assert_eq!(ex.limiter().usage[2], BLOCK_BUDGETS[2]);
}

/// A simulated block holds growth to the budget as a block of the chain does: one below it a
/// transaction that adds some is included, at it one is not, and one that adds none, or a deposit,
/// still is.
#[test]
fn test_a_simulated_block_holds_growth_to_the_budget() {
    let full = BLOCK_BUDGETS[2];
    let mut ex = grown_in(true, full - 1);
    include(&mut ex, &legacy(SYSTEM, ORACLE, set_slot(2))).expect("it found the counter below");
    assert_eq!(ex.limiter().usage[2], full);
    let refused = include(&mut ex, &legacy(USER, WRITER, word(2))).expect_err("adds a slot");
    assert_eq!(refused, growth_refusal(full));
    assert_eq!(ex.limiter().usage[2], full, "a refusal changes nothing");
    include(&mut ex, &legacy(USER, WRITER, word(1))).expect("adds none");
    include(&mut ex, &deposit(WRITER, 1_000_000, word(3))).expect("a deposit is never refused");
    assert_eq!(ex.limiter().usage[2], full + 1);
    ex.finish().expect("a valid block");
}

/// Below the budgets a Mega System Transaction runs and counts its body toward the block's data
/// size.
#[test]
fn test_a_mega_system_transaction_counts_toward_the_budgets() {
    let mut ex = executor();
    let tx = legacy(SYSTEM, ORACLE, Bytes::new());
    let out = ex.execute_candidate(&tx, &[0u8; 110]).expect("below the budgets");
    assert!(out.is_system_transaction());
    ex.commit_candidate(out).expect("committed");
    assert_eq!(ex.limiter().usage[0], 310);
}
