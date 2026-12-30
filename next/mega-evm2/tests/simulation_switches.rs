//! The switches of a [`Simulation`] an `eth_call` and a gas estimate need: the base fee check, fee
//! charging, the balance check and its top-up, the block gas limit, the execution cap and a frame's
//! memory limit. Each is shown on both paths, a single transaction's EVM and a block session, with
//! the consensus rule still holding when the switch is off.

mod common;

use alloy_consensus::{
    SignableTransaction, TxEip1559, TxEip2930, TxEip7702, TxLegacy, transaction::Recovered,
};
use alloy_eips::{
    eip2718::Encodable2718,
    eip7702::{Authorization, SignedAuthorization},
};
use alloy_primitives::{Address, B256, Bytes, Signature, TxKind, U256};
use common::op;
use evm2::{
    EvmTypes, TxResult,
    env::BlockEnv,
    ethereum::LazyTxEip7702,
    evm::{AccountInfo, Db, InMemoryDB, PendingState},
    interpreter::InstrStop,
    tx::TransactionEnvMut,
};
use mega_evm2::{
    MegaTypes,
    block::BlockSession,
    error::{CandidateError, Refusal},
    factory::Simulation,
    ledger::EXECUTION_CAP,
};
use op_evm2::{OpTxEnvelope, TxDeposit, constants::*};

const SENDER: Address = Address::with_last_byte(0x50);
/// Holds a balance, so a transfer to it creates no account.
const RECIPIENT: Address = Address::with_last_byte(0xa0);
const CONTRACT: Address = Address::with_last_byte(0xc0);
const BENEFICIARY: Address = Address::with_last_byte(0xbe);
const AUTHORITY: Address = Address::with_last_byte(0xad);
/// Every account a transaction of these tests can pay, or be paid from.
const PARTIES: [Address; 8] = [
    SENDER,
    RECIPIENT,
    CONTRACT,
    BENEFICIARY,
    AUTHORITY,
    L1_FEE_RECIPIENT,
    BASE_FEE_RECIPIENT,
    OPERATOR_FEE_RECIPIENT,
];

const BASE_FEE: u64 = 7;
const PRICE: u128 = 10;
const RICH: u128 = 1_000_000_000_000_000_000;
const BLOCK_GAS_LIMIT: u64 = 1_000_000_000;

/// Slot 8 of the L1 block contract: an operator fee scalar of 5 and constant of 6, and a footprint
/// scalar of `footprint`.
fn operator_fee_slot(footprint: u16) -> U256 {
    let mut packed = [0; 32];
    packed[31] = 6;
    packed[23] = 5;
    packed[18..20].copy_from_slice(&footprint.to_be_bytes());
    U256::from_be_bytes(packed)
}

/// A chain whose L1 data fee and operator fee are not zero, `SENDER` holding `balance` and
/// `CONTRACT` running `code`.
fn db(balance: u128, code: &[u8]) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    let holding = |wei| AccountInfo::default().with_balance(U256::from(wei));
    if balance > 0 {
        db.insert_account_info(&SENDER, holding(balance));
    }
    db.insert_account_info(&RECIPIENT, holding(1));
    db.insert_account_info(&CONTRACT, common::contract(code));
    db.insert_account_info(&L1_BLOCK_CONTRACT, common::contract(&[op::STOP]));
    for (slot, value) in [
        (L1_BASE_FEE_SLOT, U256::from(1_000_000_000u64)),
        (ECOTONE_L1_BLOB_BASE_FEE_SLOT, U256::from(2)),
        (
            ECOTONE_L1_FEE_SCALARS_SLOT,
            U256::from_limbs([0, (3_000 << (64 - BASE_FEE_SCALAR_OFFSET * 2)) | 4, 0, 0]),
        ),
        (OPERATOR_FEE_SCALARS_SLOT, operator_fee_slot(1)),
    ] {
        db.insert_account_storage(&L1_BLOCK_CONTRACT, &slot, &value);
    }
    db
}

fn signed<T>(tx: T) -> Recovered<OpTxEnvelope>
where
    T: SignableTransaction<Signature> + Into<op_evm2::OpTypedTx>,
    alloy_consensus::Signed<T>: Encodable2718,
{
    let signature = Signature::new(U256::from(1), U256::from(1), false);
    Recovered::new_unchecked(OpTxEnvelope::from_signed(tx.into_signed(signature)), SENDER)
}

fn legacy(to: Address, value: u64, gas_price: u128, gas_limit: u64) -> TxLegacy {
    TxLegacy {
        chain_id: Some(common::CHAIN_ID),
        gas_price,
        gas_limit,
        to: TxKind::Call(to),
        value: U256::from(value),
        ..TxLegacy::default()
    }
}

/// What a run left: its result, and the state it would commit.
#[derive(Debug)]
struct Ran {
    result: TxResult<MegaTypes>,
    state: PendingState,
}

impl Ran {
    /// `address`'s balance after the run over `db`.
    fn balance(&self, db: &InMemoryDB, address: Address) -> U256 {
        match self.state.account_changes_for(&address) {
            Some(account) => account.current.map_or(U256::ZERO, |info| info.balance),
            None => held(db, address),
        }
    }

    /// The first word the run returned.
    fn word(&self) -> u64 {
        U256::from_be_slice(&self.result.output).to()
    }
}

fn held(db: &InMemoryDB, address: Address) -> U256 {
    db.clone().account_info(&address).map_or(U256::ZERO, |info| info.balance)
}

/// A block session of a simulation, or of the chain without one, over `db`.
fn session(
    db: &InMemoryDB,
    gas_limit: u64,
    simulation: Option<&Simulation>,
) -> BlockSession<'static> {
    let mut input = common::block_input(1, 1_000, gas_limit, Some(B256::ZERO));
    input.header.base_fee = BASE_FEE;
    input.header.beneficiary = BENEFICIARY;
    let services = common::services(B256::ZERO);
    let database = Db::new(db.clone());
    match simulation {
        Some(s) => common::factory().start_simulated_block(&input, database, services, s),
        None => common::factory().start_block(&input, database, services),
    }
    .expect("the block starts")
}

fn encoded(tx: &Recovered<OpTxEnvelope>) -> Bytes {
    tx.inner().enveloped_tx().cloned().unwrap_or_default()
}

/// Runs `tx` over `db` in a block of `gas_limit` on both paths, the single transaction's EVM first;
/// a refusal is its text.
fn run_in(
    db: &InMemoryDB,
    gas_limit: u64,
    simulation: &Simulation,
    tx: &Recovered<OpTxEnvelope>,
) -> [Result<Ran, String>; 2] {
    let block = BlockEnv::<MegaTypes> {
        basefee: U256::from(BASE_FEE),
        beneficiary: BENEFICIARY,
        gas_limit: U256::from(gas_limit),
        ..common::block()
    };
    let mut evm = common::simulated_evm(block, Db::new(db.clone()), simulation);
    let single = evm
        .transact(tx)
        .map(|executed| {
            let executed = executed.detach();
            Ran { result: executed.result, state: executed.pending_state }
        })
        .map_err(|error| error.to_string());
    let mut session = session(db, gas_limit, Some(simulation));
    let in_block = session
        .execute_candidate(tx, &encoded(tx))
        .map(|candidate| Ran {
            result: candidate.result().clone(),
            state: candidate.pending().clone(),
        })
        .map_err(|error| error.to_string());
    [single, in_block]
}

fn run(
    db: &InMemoryDB,
    simulation: &Simulation,
    tx: &Recovered<OpTxEnvelope>,
) -> [Result<Ran, String>; 2] {
    run_in(db, BLOCK_GAS_LIMIT, simulation, tx)
}

/// Both paths refuse the transaction, each naming its `why`.
fn assert_refused(ran: [Result<Ran, String>; 2], why: [&str; 2]) {
    for (ran, why) in ran.into_iter().zip(why) {
        let error = ran.expect_err("the check applies");
        assert!(error.contains(why), "{error}");
    }
}

/// `MSTORE8(offset, 1), STOP`.
fn touch_memory(offset: u32) -> Vec<u8> {
    let mut code = vec![op::PUSH1, 1, op::PUSH0 + 4];
    code.extend_from_slice(&offset.to_be_bytes());
    code.extend([0x53, op::STOP]);
    code
}

/// Returns the regular gas left at its start.
const RETURN_GAS: [u8; 8] =
    [op::GAS, op::PUSH0, op::MSTORE, op::PUSH1, 32, op::PUSH0, op::RETURN, op::STOP];

/// The types name what reth asks of an EVM's transaction and spec id.
#[test]
fn test_the_engines_types_meet_the_node_bounds() {
    fn node<T: EvmTypes<SpecId: core::hash::Hash, Tx: TransactionEnvMut>>() {}
    node::<MegaTypes>();
}

#[test]
fn test_base_fee_check() {
    let db = db(RICH, &[op::STOP]);
    let tx = signed(legacy(RECIPIENT, 5, u128::from(BASE_FEE) - 1, 100_000));
    assert_refused(
        run(&db, &Simulation::default(), &tx),
        ["fee cap less than base fee", "FeeCapLessThanBaseFee"],
    );
    let simulation = Simulation { skip_base_fee_check: true, ..Default::default() };
    for ran in run(&db, &simulation, &tx) {
        assert!(ran.expect("it runs").result.status);
    }
}

/// One transaction of each type but a deposit, offering [`PRICE`] and moving 5 wei to `to`.
fn priced(to: Address) -> [Recovered<OpTxEnvelope>; 4] {
    let (chain_id, gas_limit, value) = (common::CHAIN_ID, 1_000_000, U256::from(5));
    let authorization =
        Authorization { chain_id: U256::from(chain_id), address: CONTRACT, nonce: 0 };
    let set_code = TxEip7702 {
        chain_id,
        gas_limit,
        max_fee_per_gas: PRICE,
        max_priority_fee_per_gas: 2,
        to,
        value,
        authorization_list: vec![SignedAuthorization::new_unchecked(
            authorization,
            0,
            U256::from(1),
            U256::from(1),
        )],
        ..TxEip7702::default()
    };
    let bytes = encoded(&signed(set_code.clone()));
    let set_code =
        LazyTxEip7702::from_cached_recovered_authorizations(set_code, vec![Some(AUTHORITY)]);
    [
        signed(legacy(to, 5, PRICE, gas_limit)),
        signed(TxEip2930 {
            chain_id,
            gas_price: PRICE,
            gas_limit,
            to: TxKind::Call(to),
            value,
            ..TxEip2930::default()
        }),
        signed(TxEip1559 {
            chain_id,
            gas_limit,
            max_fee_per_gas: PRICE,
            max_priority_fee_per_gas: 2,
            to: TxKind::Call(to),
            value,
            ..TxEip1559::default()
        }),
        Recovered::new_unchecked(OpTxEnvelope::new(set_code, Some(bytes)), SENDER),
    ]
}

/// With fee charging off only the value moves: the sender pays it, the recipient gets it, and the
/// beneficiary and every vault are left alone, whether the call succeeds, reverts or halts. With it
/// on the sender pays, and every one of them is credited. Either way no ether is made or lost.
#[test]
fn test_fee_charging_off_charges_nobody_and_credits_nobody() {
    let simulation = Simulation { skip_fee_charge: true, ..Default::default() };
    for (code, succeeds) in [
        (&[op::STOP][..], true),
        (&[op::PUSH0, op::PUSH0, op::REVERT][..], false),
        (&[0xfe][..], false),
    ] {
        let db = db(RICH, code);
        let total = |balance: &dyn Fn(Address) -> U256| -> U256 {
            PARTIES.iter().map(|party| balance(*party)).sum()
        };
        let before = total(&|party| held(&db, party));
        for tx in priced(CONTRACT) {
            for ran in run(&db, &simulation, &tx) {
                let ran = ran.expect("it runs");
                assert_eq!(ran.result.status, succeeds);
                let moved = U256::from(if succeeds { 5 } else { 0 });
                for party in PARTIES {
                    let expected = match party {
                        SENDER => held(&db, party) - moved,
                        CONTRACT => held(&db, party) + moved,
                        _ => held(&db, party),
                    };
                    assert_eq!(ran.balance(&db, party), expected, "{party}");
                }
                assert_eq!(total(&|party| ran.balance(&db, party)), before);
                let ext = &ran.result.ext;
                assert_eq!((ext.l1_fee, ext.operator_fee), (U256::ZERO, U256::ZERO));
            }
            for ran in run(&db, &Simulation::default(), &tx) {
                let ran = ran.expect("it runs");
                for vault in
                    [BENEFICIARY, L1_FEE_RECIPIENT, BASE_FEE_RECIPIENT, OPERATOR_FEE_RECIPIENT]
                {
                    assert!(ran.balance(&db, vault) > U256::ZERO, "{vault}");
                }
                assert_eq!(total(&|party| ran.balance(&db, party)), before);
            }
        }
    }
}

/// Fee charging changes balances alone: the gas is the same with it off.
#[test]
fn test_fee_charging_off_changes_no_gas() {
    let db = db(RICH, &RETURN_GAS);
    let simulation = Simulation { skip_fee_charge: true, ..Default::default() };
    for tx in priced(CONTRACT) {
        let off = run(&db, &simulation, &tx).map(|ran| ran.expect("it runs").result);
        let on = run(&db, &Simulation::default(), &tx).map(|ran| ran.expect("it runs").result);
        for (off, on) in off.into_iter().zip(on) {
            assert_eq!(off.output, on.output);
            assert_eq!(off.total_gas_spent, on.total_gas_spent);
            assert_eq!(off.state_gas_spent, on.state_gas_spent);
            assert_eq!(off.tx_gas_used(), on.tx_gas_used());
        }
    }
}

/// A run that charges no fee makes no L1 block read for one; a block session still reads the
/// contract's account and slot 8, the footprint scalar.
#[test]
fn test_fee_charging_off_reads_no_l1_fee_data() {
    let db = db(RICH, &[op::STOP]);
    let tx = signed(legacy(RECIPIENT, 0, PRICE, 100_000));
    for (skip_fee_charge, single_slots, block_slots) in
        [(true, vec![], vec![8u64]), (false, vec![1, 3, 7, 8], vec![1, 3, 7, 8])]
    {
        let simulation = Simulation { skip_fee_charge, ..Default::default() };
        let mut block = common::block();
        block.basefee = U256::from(BASE_FEE);
        let mut evm = common::simulated_evm(block, Db::new(db.clone()), &simulation);
        drop(evm.transact(&tx).expect("it runs").detach());
        let slots = |reads: &mega_evm2::l1_reads::L1Reads| -> Vec<u64> {
            reads.slots().iter().map(|(slot, _)| slot.to()).collect()
        };
        assert_eq!(slots(&evm.ext().l1_reads), single_slots);
        assert_eq!(evm.ext().l1_reads.account().is_some(), !skip_fee_charge);
        let mut session = session(&db, BLOCK_GAS_LIMIT, Some(&simulation));
        let candidate = session.execute_candidate(&tx, &encoded(&tx)).expect("it runs");
        assert_eq!(slots(candidate.l1_reads()), block_slots);
    }
}

#[test]
fn test_balance_check_and_top_up() {
    let poor = db(0, &[op::STOP]);
    let tx = signed(legacy(RECIPIENT, 5, PRICE, 100_000));
    assert_refused(run(&poor, &Simulation::default(), &tx), ["lack of funds", "InsufficientFunds"]);
    // The top-up's switch alone leaves the check in force.
    let no_top_up = Simulation { skip_balance_top_up: true, ..Default::default() };
    assert_refused(run(&poor, &no_top_up, &tx), ["lack of funds", "InsufficientFunds"]);

    // Topped up, the sender funds its value.
    let topped_up =
        Simulation { skip_balance_check: true, skip_fee_charge: true, ..Default::default() };
    for ran in run(&poor, &topped_up, &tx) {
        let ran = ran.expect("it runs");
        assert!(ran.result.status, "{:?}", ran.result);
        assert_eq!(ran.balance(&poor, RECIPIENT), held(&poor, RECIPIENT) + U256::from(5));
    }

    // Not topped up, it keeps its own balance: the value it cannot fund fails, a call without one
    // runs.
    let own_balance = Simulation { skip_balance_top_up: true, ..topped_up };
    for ran in run(&poor, &own_balance, &tx) {
        let ran = ran.expect("it runs");
        assert!(!ran.result.status);
        assert_eq!(ran.result.stop, InstrStop::OutOfFunds);
        assert_eq!(ran.balance(&poor, SENDER), U256::ZERO);
        assert_eq!(ran.balance(&poor, RECIPIENT), held(&poor, RECIPIENT));
    }
    for ran in run(&poor, &own_balance, &signed(legacy(RECIPIENT, 0, PRICE, 100_000))) {
        let ran = ran.expect("it runs");
        assert!(ran.result.status);
        assert_eq!(ran.balance(&poor, SENDER), U256::ZERO);
    }
}

/// A topped-up sender's transfer is charged what a funded one's is, its recipient's write record
/// included, which the engine decides before validation tops the sender up.
#[test]
fn test_a_topped_up_sender_pays_the_gas_of_a_funded_one() {
    let simulation =
        Simulation { skip_balance_check: true, skip_fee_charge: true, ..Default::default() };
    let deposit = Recovered::new_unchecked(
        OpTxEnvelope::deposit(TxDeposit {
            source_hash: B256::with_last_byte(1),
            from: SENDER,
            to: TxKind::Call(RECIPIENT),
            value: U256::from(5),
            gas_limit: 1_000_000,
            ..TxDeposit::default()
        }),
        SENDER,
    );
    // The poor sender exists, so neither run creates it.
    let (poor, rich) = (db(1, &[op::STOP]), db(RICH, &[op::STOP]));
    for tx in priced(RECIPIENT).into_iter().chain([deposit]) {
        let gas = |db| {
            run(db, &simulation, &tx).map(|ran| {
                let result = ran.expect("it runs").result;
                assert!(result.status, "{result:?}");
                (result.total_gas_spent, result.state_gas_spent)
            })
        };
        assert_eq!(gas(&poor), gas(&rich), "type {}", alloy_eips::Typed2718::ty(tx.inner()));
    }
}

#[test]
fn test_block_gas_limit() {
    let db = db(RICH, &[0x45, op::PUSH0, op::MSTORE, op::PUSH1, 32, op::PUSH0, op::RETURN]);
    let tx = signed(legacy(CONTRACT, 0, PRICE, 100_001));
    let simulation = Simulation { skip_block_gas_limit: true, ..Default::default() };
    let refused = run_in(&db, 100_000, &Simulation::default(), &tx);
    assert_refused(refused, ["exceeds block gas limit", "more than blocks available gas"]);
    for ran in run_in(&db, 100_000, &simulation, &tx) {
        let ran = ran.expect("it runs");
        assert!(ran.result.status);
        assert_eq!(ran.word(), 100_000, "GASLIMIT is the block's");
    }
}

/// A block session that skips the block gas limit holds neither the gas its transactions use nor
/// their data-availability footprint to it, when they run and when they commit.
#[test]
fn test_block_gas_limit_of_a_block_session() {
    // Every transaction's footprint is above the block's gas limit.
    let mut heavy = db(RICH, &[op::STOP]);
    heavy.insert_account_storage(
        &L1_BLOCK_CONTRACT,
        &OPERATOR_FEE_SCALARS_SLOT,
        &operator_fee_slot(u16::MAX),
    );
    let tx = |nonce| signed(TxLegacy { nonce, ..legacy(RECIPIENT, 1, PRICE, 60_000) });
    let simulation = Simulation { skip_block_gas_limit: true, ..Default::default() };

    let mut held = session(&heavy, 60_000, Some(&Simulation::default()));
    let refused = held.execute_candidate(&tx(0), &encoded(&tx(0))).expect_err("over the footprint");
    assert!(matches!(refused, CandidateError::Refused(Refusal::DaFootprint { .. })), "{refused}");

    let mut skipped = session(&heavy, 60_000, Some(&simulation));
    for nonce in 0..3 {
        let candidate = skipped.execute_candidate(&tx(nonce), &encoded(&tx(nonce))).expect("runs");
        skipped.commit_candidate(candidate).expect("commits");
    }
    let limiter = skipped.limiter();
    assert!(limiter.block_gas_used > 60_000 && limiter.block_da_footprint_used > 60_000);
    skipped.finish().expect("the block is valid");
}

/// With the execution cap a transaction's regular gas stops at it and the rest is reservoir;
/// without it the whole gas limit is regular gas, up to the largest there is.
#[test]
fn test_execution_cap() {
    let db = db(RICH, &RETURN_GAS);
    let gas_limit = EXECUTION_CAP + 100_000_000;
    let tx = signed(legacy(CONTRACT, 0, PRICE, gas_limit));
    for ran in run(&db, &Simulation::default(), &tx) {
        assert!(ran.expect("it runs").word() < EXECUTION_CAP);
    }
    let simulation = Simulation { skip_execution_cap: true, ..Default::default() };
    for ran in run(&db, &simulation, &tx) {
        let left = ran.expect("it runs").word();
        assert!(left > EXECUTION_CAP && left < gas_limit, "{left}");
    }
    let unlimited = Simulation { skip_block_gas_limit: true, skip_fee_charge: true, ..simulation };
    for tx in [signed(legacy(CONTRACT, 0, 0, u64::MAX)), signed(legacy(RECIPIENT, 1, 0, u64::MAX))]
    {
        let simulation = Simulation { skip_base_fee_check: true, ..unlimited.clone() };
        for ran in run(&db, &simulation, &tx) {
            assert!(ran.expect("it runs").result.status);
        }
    }
}

#[test]
fn test_memory_limit() {
    let db = db(RICH, &touch_memory(100_000));
    let tx = signed(legacy(CONTRACT, 0, PRICE, 1_000_000));
    for ran in run(&db, &Simulation::default(), &tx) {
        assert!(ran.expect("it runs").result.status);
    }
    let simulation = Simulation { memory_limit: Some(65_536), ..Default::default() };
    for ran in run(&db, &simulation, &tx) {
        assert_eq!(ran.expect("it runs").result.stop, InstrStop::MemoryLimitOOG);
    }
}

/// Every simulation, whichever single switch it names, says it is one, and a block of the chain
/// refuses what it ran.
#[test]
fn test_every_switch_makes_a_simulation_a_block_refuses() {
    let off = Simulation::default;
    let db = db(RICH, &[op::STOP]);
    let tx = signed(legacy(RECIPIENT, 1, PRICE, 100_000));
    let mut chain = session(&db, BLOCK_GAS_LIMIT, None);
    assert!(!chain.is_simulation());
    for simulation in [
        off(),
        Simulation { skip_nonce_check: true, ..off() },
        Simulation { skip_eip3607: true, ..off() },
        Simulation { skip_base_fee_check: true, ..off() },
        Simulation { skip_fee_charge: true, ..off() },
        Simulation { skip_balance_check: true, ..off() },
        Simulation { skip_balance_top_up: true, ..off() },
        Simulation { skip_block_gas_limit: true, ..off() },
        Simulation { skip_execution_cap: true, ..off() },
        Simulation { memory_limit: Some(65_536), ..off() },
    ] {
        let mut simulated = session(&db, BLOCK_GAS_LIMIT, Some(&simulation));
        assert!(simulated.is_simulation(), "{simulation:?}");
        let candidate = simulated.execute_candidate(&tx, &encoded(&tx)).expect("it runs");
        assert!(candidate.is_simulated(), "{simulation:?}");
        let error = chain.commit_candidate(candidate).expect_err("a simulation's outcome");
        assert_eq!(error, CandidateError::OtherRules { simulated: true }, "{simulation:?}");
    }
    assert!(chain.receipts().is_empty());
}

/// What `eth_call` asks: a sender that holds nothing and has code, a gas price of zero under a
/// nonzero base fee, no signature's bytes, and a gas limit above the block's.
#[test]
fn test_an_eth_call_runs() {
    let mut db = db(0, &RETURN_GAS);
    db.insert_account_info(&SENDER, common::contract(&[op::STOP]).with_nonce(0));
    let call = legacy(CONTRACT, 0, 0, 2 * BLOCK_GAS_LIMIT);
    let tx = Recovered::new_unchecked(OpTxEnvelope::new(call, Some(Bytes::new())), SENDER);
    for ran in run(&db, &Simulation::default(), &tx) {
        ran.expect_err("no transaction of the chain");
    }
    let simulation = Simulation {
        skip_eip3607: true,
        skip_base_fee_check: true,
        skip_fee_charge: true,
        skip_balance_check: true,
        skip_balance_top_up: true,
        skip_block_gas_limit: true,
        skip_execution_cap: true,
        memory_limit: Some(u64::from(u32::MAX)),
        ..Default::default()
    };
    for ran in run(&db, &simulation, &tx) {
        let ran = ran.expect("it runs");
        assert!(ran.result.status);
        assert!(ran.word() > BLOCK_GAS_LIMIT);
        for party in PARTIES {
            assert_eq!(ran.balance(&db, party), held(&db, party), "{party}");
        }
    }
}
