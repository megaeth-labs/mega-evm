//! A block session compresses a transaction's bytes once: the data-availability size and the L1
//! data fee share one estimate when both are of the same bytes, and only then.
//!
//! The session's estimates go through [`estimate_tx_compressed_size`] below, which counts them and
//! can add a mark to them. A fee that carries the mark was priced from the session's estimate; one
//! without it was priced from an estimate the fee computation made itself.

#[path = "../../tests/common/mod.rs"]
mod common;

use super::BlockSession;
use crate::{error::CandidateError, factory::Simulation, tx::ORACLE};
use alloy_consensus::{SignableTransaction, TxLegacy, transaction::Recovered};
use alloy_primitives::{Address, B256, Bytes, Signature, TxKind, U256, keccak256};
use common::{SENDER, op};
use core::cell::Cell;
use evm2::evm::{AccountInfo, Db, InMemoryDB};
use op_evm2::{L1BlockInfo, OpSpecId, OpTxEnvelope, TxDeposit, constants::*};

std::thread_local! {
    static ESTIMATES: Cell<u64> = const { Cell::new(0) };
    static MARK: Cell<u64> = const { Cell::new(0) };
}

/// op-evm2's estimate plus the test's mark, counted.
pub(super) fn estimate_tx_compressed_size(input: &[u8]) -> u64 {
    ESTIMATES.set(ESTIMATES.get() + 1);
    op_evm2::estimate_tx_compressed_size(input) + MARK.get()
}

/// The mark: a thousand bytes, which moves every fee of these tests.
const MARKED: u64 = 1_000_000_000;

const TARGET: Address = Address::with_last_byte(0xc0);
const L1_BASE_FEE: u64 = 1_000_000_000;
const L1_BASE_FEE_SCALAR: u64 = 3_000;
const BLOCK_GAS_LIMIT: u64 = 1_000_000_000;

/// The estimates the session makes in `f`, and what `f` returns.
fn counted<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = ESTIMATES.get();
    let result = f();
    (ESTIMATES.get() - before, result)
}

/// A session whose estimates carry `mark`, whose L1 block contract holds `base_fee_scalar` as its
/// only L1 fee scalar and a footprint scalar of one, under `simulation`'s switches if given.
fn session_with(
    mark: u64,
    base_fee_scalar: u64,
    simulation: Option<&Simulation>,
) -> BlockSession<'static> {
    MARK.set(mark);
    let mut db = InMemoryDB::default();
    db.insert_account_info(
        &SENDER,
        AccountInfo::default().with_balance(U256::from(10).pow(U256::from(18))),
    );
    db.insert_account_info(&TARGET, common::contract(&[op::STOP]));
    db.insert_account_info(&L1_BLOCK_CONTRACT, common::contract(&[op::STOP]));
    let mut scalars = [0; 32];
    scalars[BASE_FEE_SCALAR_OFFSET..BASE_FEE_SCALAR_OFFSET + 4]
        .copy_from_slice(&(base_fee_scalar as u32).to_be_bytes());
    let mut footprint = [0; 32];
    footprint[DA_FOOTPRINT_GAS_SCALAR_OFFSET + 1] = 1;
    for (slot, value) in [
        (L1_BASE_FEE_SLOT, U256::from(L1_BASE_FEE)),
        (ECOTONE_L1_FEE_SCALARS_SLOT, U256::from_be_bytes(scalars)),
        (DA_FOOTPRINT_GAS_SCALAR_SLOT, U256::from_be_bytes(footprint)),
    ] {
        db.insert_account_storage(&L1_BLOCK_CONTRACT, &slot, &value);
    }
    let input = common::block_input(1, 1_000, BLOCK_GAS_LIMIT, Some(B256::ZERO));
    let services = common::services(B256::ZERO);
    match simulation {
        Some(s) => common::factory().start_simulated_block(&input, Db::new(db), services, s),
        None => common::factory().start_block(&input, Db::new(db), services),
    }
    .expect("the block starts")
}

fn session(mark: u64) -> BlockSession<'static> {
    session_with(mark, L1_BASE_FEE_SCALAR, None)
}

/// `len` bytes FastLZ finds no repeat in.
fn noise(len: usize) -> Vec<u8> {
    (0u64..).flat_map(|i| keccak256(i.to_be_bytes()).0).take(len).collect()
}

fn signed(from: Address, tx: TxLegacy) -> Recovered<OpTxEnvelope> {
    let signature = Signature::new(U256::from(1), U256::from(1), false);
    Recovered::new_unchecked(OpTxEnvelope::from_signed(tx.into_signed(signature)), from)
}

/// A call from [`SENDER`] with `len` bytes of input that do not compress.
fn call(nonce: u64, len: usize) -> Recovered<OpTxEnvelope> {
    call_to(TARGET, nonce, noise(len).into())
}

fn call_to(to: Address, nonce: u64, input: Bytes) -> Recovered<OpTxEnvelope> {
    signed(
        SENDER,
        TxLegacy {
            chain_id: Some(common::CHAIN_ID),
            nonce,
            gas_limit: 5_000_000,
            to: TxKind::Call(to),
            input,
            ..TxLegacy::default()
        },
    )
}

fn bytes(tx: &Recovered<OpTxEnvelope>) -> Bytes {
    tx.inner().enveloped_tx().expect("it carries its bytes").clone()
}

fn estimate(input: &[u8]) -> u64 {
    op_evm2::estimate_tx_compressed_size(input)
}

/// The L1 data fee of `scaled` estimated bytes at the session's prices.
fn fee_of(scaled: u64) -> U256 {
    U256::from(scaled) * U256::from(L1_BASE_FEE * 16) * U256::from(L1_BASE_FEE_SCALAR) /
        U256::from(1_000_000_000_000u64)
}

/// Runs and commits `tx` with `encoded`: its L1 data fee and its data-availability size.
fn include(
    block: &mut BlockSession<'_>,
    tx: &Recovered<OpTxEnvelope>,
    encoded: &[u8],
) -> (U256, u64) {
    let candidate = block.execute_candidate(tx, encoded).expect("it runs");
    assert!(candidate.result().status);
    let priced = (candidate.result().ext.l1_fee, candidate.da_size());
    block.commit_candidate(candidate).expect("it commits");
    assert_eq!(block.evm.ext().known_compressed_size(), None);
    priced
}

/// An ordinary transaction is compressed once: the session's estimate is the only one it makes,
/// and the fee is priced from it.
#[test]
fn test_a_transaction_is_compressed_once() {
    let mut block = session(MARKED);
    for (nonce, len) in [(0, 0), (1, 700), (2, 90)] {
        let tx = call(nonce, len);
        let encoded = bytes(&tx);
        let (count, (fee, da_size)) = counted(|| include(&mut block, &tx, &encoded));
        assert_eq!(count, 1);
        assert_eq!(da_size, (estimate(&encoded) + MARKED) / 1_000_000);
        assert_eq!(fee, fee_of(estimate(&encoded) + MARKED), "the fee compressed the bytes again");
    }
}

/// The shared estimate prices each transaction as op-evm2 prices its bytes alone.
#[test]
fn test_consecutive_transactions_pay_for_their_own_bytes() {
    let mut block = session(0);
    let mut fees = Vec::new();
    for (nonce, len) in [(0, 900), (1, 300), (2, 2_000)] {
        let tx = call(nonce, len);
        let encoded = bytes(&tx);
        let (fee, da_size) = include(&mut block, &tx, &encoded);
        let mut info = L1BlockInfo {
            l1_base_fee: U256::from(L1_BASE_FEE),
            l1_base_fee_scalar: U256::from(L1_BASE_FEE_SCALAR),
            ..L1BlockInfo::default()
        };
        assert_eq!(fee, info.calculate_tx_l1_cost(&encoded, OpSpecId::KARST));
        assert_eq!(da_size, super::estimated_da_size(&encoded));
        fees.push(fee);
    }
    assert!(fees[1] < fees[0] && fees[0] < fees[2]);
}

/// The fee is priced from the envelope's bytes and the size from the bytes given, when they differ
/// or none are given; an envelope with empty bytes pays no L1 data fee.
#[test]
fn test_other_bytes_do_not_price_the_fee() {
    let mut block = session(MARKED);
    let tx = call(0, 700);
    let own = bytes(&tx);
    let mut same_length = own.to_vec();
    let last = same_length.len() - 1;
    same_length[last] ^= 1;
    for (nonce, encoded) in [(0, noise(1_500)), (1, Vec::new()), (2, same_length)] {
        let mut tx = call(nonce, 700);
        tx.inner_mut().enveloped_tx = Some(own.clone());
        let (fee, da_size) = include(&mut block, &tx, &encoded);
        assert_eq!(fee, fee_of(estimate(&own)));
        assert_eq!(da_size, (estimate(&encoded) + MARKED) / 1_000_000);
    }
    let mut tx = call(3, 700);
    tx.inner_mut().enveloped_tx = Some(Bytes::new());
    for encoded in [&own[..], &[]] {
        let candidate = block.execute_candidate(&tx, encoded).expect("it runs");
        assert_eq!(candidate.result().ext.l1_fee, U256::ZERO);
    }
}

/// An estimate does not outlive its attempt: not one the block refuses, one the engine refuses,
/// one that is dropped, nor a Mega System Transaction or a deposit, which pay no fee. The
/// transaction after each is given other bytes, so a kept estimate would price its fee.
#[test]
fn test_an_estimate_does_not_outlive_its_attempt() {
    let mut block = session(MARKED);
    let system = block.system_address().expect("the registry names it");
    let set_slot = [&keccak256("setSlot(uint256,bytes32)")[..4], &[1; 64]].concat();
    let system_tx = signed(
        system,
        TxLegacy {
            chain_id: Some(common::CHAIN_ID),
            gas_limit: 1_000_000,
            to: TxKind::Call(ORACLE),
            input: set_slot.into(),
            ..TxLegacy::default()
        },
    );
    let deposit = Recovered::new_unchecked(
        OpTxEnvelope::deposit(TxDeposit {
            from: SENDER,
            to: TxKind::Call(TARGET),
            gas_limit: 100_000,
            ..TxDeposit::default()
        }),
        SENDER,
    );
    let above_block = signed(
        SENDER,
        TxLegacy {
            chain_id: Some(common::CHAIN_ID),
            gas_limit: BLOCK_GAS_LIMIT + 1,
            to: TxKind::Call(TARGET),
            ..TxLegacy::default()
        },
    );
    let mut nonce = 0;
    let mut then_a_fee_payer = |block: &mut BlockSession<'_>| {
        assert_eq!(block.evm.ext().known_compressed_size(), None);
        let tx = call(nonce, 300);
        let (fee, _) = include(block, &tx, &[]);
        assert_eq!(fee, fee_of(estimate(&bytes(&tx))));
        nonce += 1;
    };

    let refused = block.execute_candidate(&above_block, &bytes(&above_block)).unwrap_err();
    assert!(matches!(refused, CandidateError::Refused(_)), "{refused:?}");
    then_a_fee_payer(&mut block);
    let wrong_nonce = call(77, 900);
    let refused = block.execute_candidate(&wrong_nonce, &bytes(&wrong_nonce)).unwrap_err();
    assert!(!matches!(refused, CandidateError::Block(_)), "{refused:?}");
    then_a_fee_payer(&mut block);
    let dropped = call(2, 900);
    drop(block.execute_candidate(&dropped, &bytes(&dropped)).expect("it runs"));
    then_a_fee_payer(&mut block);
    let (count, (fee, _)) = counted(|| include(&mut block, &system_tx, &bytes(&system_tx)));
    assert_eq!((count, fee), (1, U256::ZERO));
    then_a_fee_payer(&mut block);
    let (count, (fee, _)) = counted(|| include(&mut block, &deposit, &noise(900)));
    assert_eq!((count, fee), (1, U256::ZERO));
}

/// A keyless deployment's nested execution neither pays an L1 data fee nor changes its
/// transaction's.
#[test]
fn test_a_keyless_deployment_pays_for_its_transaction_once() {
    let mut block = session(MARKED);
    let (raw, _) = common::keyless_tx(&[op::STOP]);
    let tx = call_to(common::KEYLESS, 0, common::keyless_deploy(&raw, 1_000_000));
    let encoded = bytes(&tx);
    let (count, (fee, _)) = counted(|| include(&mut block, &tx, &encoded));
    assert_eq!((count, fee), (1, fee_of(estimate(&encoded) + MARKED)));
}

/// With every L1 fee scalar zero, or in a simulation that charges no fee, the fee is zero and the
/// session's estimate is the only one.
#[test]
fn test_no_fee_leaves_the_size_alone() {
    let free = Simulation { skip_fee_charge: true, ..Simulation::default() };
    for (scalar, simulation) in [(0, None), (L1_BASE_FEE_SCALAR, Some(&free))] {
        let mut block = session_with(0, scalar, simulation);
        let tx = call(0, 700);
        let encoded = bytes(&tx);
        let (count, (fee, da_size)) = counted(|| include(&mut block, &tx, &encoded));
        assert_eq!((count, fee), (1, U256::ZERO));
        assert_eq!(da_size, super::estimated_da_size(&encoded));
    }
}
