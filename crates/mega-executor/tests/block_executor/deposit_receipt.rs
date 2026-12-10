//! A deposit's receipt records its depositor's nonce from before execution, and the outcome
//! carries the depositor's account between execution and commit.

use std::convert::Infallible;

use alloy_consensus::{transaction::Recovered, Sealed, Signed, TxLegacy};
use alloy_evm::{block::BlockExecutor, EvmEnv, EvmFactory};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{address, Address, Bytes, Signature, TxKind, B256, U256};
use mega_evm::{
    test_utils::MemoryDatabase, MegaEvmFactory, MegaSpecId, MegaTxEnvelope, TestExternalEnvs,
};
use mega_executor::{BlockLimits, MegaBlockExecutionCtx, MegaBlockExecutor};
use mega_hardforks::{MegaHardfork, MegaHardforkConfig};
use op_alloy_consensus::{OpReceiptEnvelope, TxDeposit};
use revm::{context::BlockEnv, database::State, state::AccountInfo};

const DEPOSITOR: Address = address!("2000000000000000000000000000000000000002");
const NEW_DEPOSITOR: Address = address!("3000000000000000000000000000000000000003");
const TARGET: Address = address!("1000000000000000000000000000000000000001");
const DEPOSITOR_NONCE: u64 = 5;
const DEPOSITOR_BALANCE: u64 = 7_000;
const GAS_LIMIT: u64 = 30_000_000;

fn deposit(from: Address) -> Recovered<MegaTxEnvelope> {
    let tx = TxDeposit {
        source_hash: B256::ZERO,
        from,
        to: TxKind::Call(TARGET),
        mint: 0,
        value: U256::ZERO,
        gas_limit: 100_000,
        is_system_transaction: false,
        input: Bytes::new(),
    };
    Recovered::new_unchecked(MegaTxEnvelope::Deposit(Sealed::new_unchecked(tx, B256::ZERO)), from)
}

fn regular(from: Address, nonce: u64) -> Recovered<MegaTxEnvelope> {
    let tx = TxLegacy {
        chain_id: Some(8453),
        nonce,
        gas_price: 0,
        gas_limit: 100_000,
        to: TxKind::Call(TARGET),
        value: U256::ZERO,
        input: Bytes::new(),
    };
    let signed = Signed::new_unchecked(tx, Signature::test_signature(), Default::default());
    Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), from)
}

#[test]
fn test_deposit_receipts_record_the_depositor_nonce_before_execution() {
    let mut db = MemoryDatabase::default();
    db.set_account_code(TARGET, Bytes::new());
    db.set_account_nonce(DEPOSITOR, DEPOSITOR_NONCE);
    db.set_account_balance(DEPOSITOR, U256::from(DEPOSITOR_BALANCE));
    let mut state = State::builder().with_database(&mut db).build();

    let mut cfg_env = revm::context::CfgEnv::default();
    cfg_env.spec = MegaSpecId::MINI_REX;
    let block_env = BlockEnv {
        number: U256::from(1_000),
        timestamp: U256::from(1_800_000_000),
        gas_limit: GAS_LIMIT,
        ..Default::default()
    };
    let evm = MegaEvmFactory::new()
        .with_external_env_factory(TestExternalEnvs::<Infallible>::new())
        .create_evm(&mut state, EvmEnv::new(cfg_env, block_env));
    let block_ctx = MegaBlockExecutionCtx::new(
        B256::ZERO,
        None,
        Bytes::new(),
        BlockLimits::no_limits().with_block_gas_limit(GAS_LIMIT),
    );
    let hardforks =
        MegaHardforkConfig::default().with_all_activated_through(Some(MegaHardfork::MiniRex));
    let mut executor =
        MegaBlockExecutor::new(evm, block_ctx, hardforks, OpAlloyReceiptBuilder::default());

    let txs = [deposit(DEPOSITOR), deposit(NEW_DEPOSITOR), regular(DEPOSITOR, DEPOSITOR_NONCE + 1)];
    let mut recorded = Vec::new();
    for tx in &txs {
        let outcome = executor.run_transaction(tx).expect("the transaction executes");
        recorded.push((outcome.deposit_nonce(), outcome.depositor.clone()));
        executor.commit_transaction_outcome(outcome).expect("the transaction commits");
    }
    let (_, result) = executor.finish().expect("the block finishes");

    let depositor = AccountInfo {
        balance: U256::from(DEPOSITOR_BALANCE),
        nonce: DEPOSITOR_NONCE,
        ..Default::default()
    };
    assert_eq!(
        recorded,
        [
            (Some(DEPOSITOR_NONCE), Some(depositor)),
            (Some(0), Some(AccountInfo::default())),
            (None, None)
        ]
    );
    let receipt_nonces: Vec<_> = result
        .receipts
        .iter()
        .map(|receipt| match receipt {
            OpReceiptEnvelope::Deposit(deposit) => {
                (deposit.receipt.deposit_nonce, deposit.receipt.deposit_receipt_version)
            }
            _ => (None, None),
        })
        .collect();
    assert_eq!(
        receipt_nonces,
        [(Some(DEPOSITOR_NONCE), Some(1)), (Some(0), Some(1)), (None, None)]
    );
}
