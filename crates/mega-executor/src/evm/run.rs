//! Block-level entry points over the stepwise [`MegaBlockExecutor`].

use alloc::{rc::Rc, vec::Vec};
use core::{cell::Cell, convert::Infallible};

use alloy_consensus::{Header, TxReceipt};
use alloy_eips::eip2718::Encodable2718;
use alloy_evm::{
    block::{BlockExecutionError, BlockExecutor, ExecutableTxParts},
    Database, Evm, EvmEnv, EvmFactory, RecoveredTx,
};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{BlockNumber, U256};
use mega_evm::{
    resolve_system_address, ExternalEnvFactory, ExternalEnvTypes, ExternalEnvs, MegaContext,
    MegaEvmFactory, MegaSpecId, MegaTransaction, MegaTransactionError, MegaTransactionOutcome,
    MegaTxEnvelope, SequencerRegistryError,
};
use op_alloy_consensus::OpReceipt;
use revm::{
    context::{result::EVMError, BlockEnv, CfgEnv},
    context_interface::block::BlobExcessGasAndPrice,
    database::{states::bundle_state::BundleRetention, BundleState, State},
    inspector::NoOpInspector,
    Inspector,
};

use super::{
    hardfork_to_spec_id, BlockLimits, MegaBlockExecutionCtx, MegaBlockExecutor,
    MegaBlockExecutorFactory,
};
use crate::{
    assemble_header, roots, ChainConfig, CommitmentEngine, DerivedBlockEnv, HeaderAssemblyError,
    PrecomputedRoots,
};

/// Builds the EVM environment a block executes in, with the spec of `env.active_hardfork`.
pub fn build_evm_env(env: &DerivedBlockEnv) -> EvmEnv<MegaSpecId> {
    let mut cfg_env = CfgEnv::default();
    cfg_env.chain_id = env.chain_id;
    cfg_env.set_spec_and_mainnet_gas_params(
        env.active_hardfork.map_or(MegaSpecId::EQUIVALENCE, hardfork_to_spec_id),
    );
    let block_env = BlockEnv {
        number: U256::from(env.number),
        beneficiary: env.beneficiary,
        timestamp: U256::from(env.timestamp),
        gas_limit: env.gas_limit,
        basefee: env.base_fee_per_gas,
        difficulty: env.difficulty,
        prevrandao: Some(env.prev_randao),
        blob_excess_gas_and_price: env.excess_blob_gas.zip(env.blob_gasprice).map(
            |(excess_blob_gas, blob_gasprice)| BlobExcessGasAndPrice {
                excess_blob_gas,
                blob_gasprice,
            },
        ),
        slot_num: 0,
    };
    EvmEnv::new(cfg_env, block_env)
}

/// Limits, truncation and inspection scope for [`build_block`] and [`replay_block`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExecutionOptions {
    /// Block and transaction limits; `block_gas_limit` must equal the block's gas limit.
    pub block_limits: BlockLimits,
    /// Runs only the transactions before this index and skips post-execution changes.
    pub stop_at: Option<usize>,
    /// Index of the first transaction [`replay_block`]'s inspector observes; `0` observes every
    /// transaction.
    ///
    /// The inspector sees transactions only, never a pre- or post-block system call. At or past
    /// the number of executed transactions it is left untouched, so tracing transaction `k` as it
    /// ran in its block takes `inspect_from: k` with `stop_at: Some(k + 1)`.
    pub inspect_from: usize,
}

impl ExecutionOptions {
    /// Runs and inspects every transaction under `block_limits`.
    pub const fn new(block_limits: BlockLimits) -> Self {
        Self { block_limits, stop_at: None, inspect_from: 0 }
    }
}

/// A block built by [`build_block`].
#[derive(Debug)]
pub struct BlockBuildOutcome<DB> {
    /// Header over the executed transactions.
    pub header: Header,
    /// Receipts of the executed transactions.
    pub receipts: Vec<OpReceipt>,
    /// Post-state, with the block's changes merged into its bundle.
    pub state: State<DB>,
}

/// A block replayed by [`replay_block`].
#[derive(Debug)]
pub struct BlockReplayOutcome<DB, I> {
    /// Receipts of the executed transactions.
    pub receipts: Vec<OpReceipt>,
    /// Gas used by the executed transactions.
    pub gas_used: u64,
    /// Post-state, with the block's changes merged into its bundle.
    pub state: State<DB>,
    /// The inspector after execution.
    pub inspector: I,
}

/// A transaction run by [`execute_single_tx`].
#[derive(Debug)]
pub struct SingleTxOutcome<DB, I> {
    /// Result, uncommitted state changes, and resource usage.
    pub outcome: MegaTransactionOutcome,
    /// The database, without the transaction's changes.
    pub db: DB,
    /// The inspector after execution.
    pub inspector: I,
}

/// Failure of a block-level entry point.
#[derive(Debug, thiserror::Error)]
pub enum ExecutorError<DbError, CommitmentError> {
    /// Block execution failed.
    #[error(transparent)]
    Execution(#[from] BlockExecutionError),
    /// The transaction was invalid or the database failed.
    #[error("transaction execution failed: {0}")]
    Transaction(EVMError<DbError, MegaTransactionError>),
    /// The system address could not be resolved.
    #[error("system address resolution failed: {0}")]
    SystemAddress(SequencerRegistryError<DbError>),
    /// The commitment engine failed.
    #[error(transparent)]
    Commitment(CommitmentError),
    /// The header could not be assembled.
    #[error(transparent)]
    Header(#[from] HeaderAssemblyError),
}

/// Executes a block and assembles its header over the commitment engine's roots.
///
/// # Panics
///
/// If Regolith, Canyon or Isthmus is not active at the block, or, without the `test-utils`
/// feature, if `options.block_limits.block_gas_limit` differs from `env.gas_limit`.
pub fn build_block<DB, Ext, C, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    db: DB,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ExecutionOptions,
    commitment: &mut C,
) -> Result<BlockBuildOutcome<DB>, ExecutorError<DB::Error, C::Error>>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    C: CommitmentEngine<StateDiff = BundleState>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let mut state = State::builder().with_database(db).with_bundle_update().build();
    let executed =
        execute_block(env, chain, &mut state, ext_envs, txs, options, NoOpInspector, None)?;
    state.merge_transitions(BundleRetention::Reverts);

    let output =
        commitment.compute_roots(env, &state.bundle_state).map_err(ExecutorError::Commitment)?;
    let precomputed = PrecomputedRoots {
        state_root: output.state_root,
        transactions_root: roots::calculate_raw_transactions_root(&executed.transactions),
        receipts_root: roots::calculate_receipt_root(&executed.receipts, chain, env.timestamp),
        logs_bloom: roots::calculate_logs_bloom(
            executed.receipts.iter().flat_map(|receipt| receipt.logs()),
        ),
        gas_used: executed.gas_used,
        withdrawals_root: output.withdrawals_root,
        requests_hash: roots::calculate_requests_hash(chain, env.timestamp),
    };
    let header = assemble_header(env, &precomputed, chain)?;

    Ok(BlockBuildOutcome { header, receipts: executed.receipts, state })
}

/// Executes a block's transactions with `inspector` attached from `options.inspect_from`.
///
/// # Panics
///
/// If Regolith, Canyon or Isthmus is not active at the block, or, without the `test-utils`
/// feature, if `options.block_limits.block_gas_limit` differs from `env.gas_limit`.
pub fn replay_block<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    db: DB,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ExecutionOptions,
    inspector: I,
) -> Result<BlockReplayOutcome<DB, I>, ExecutorError<DB::Error, Infallible>>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let mut state = State::builder().with_database(db).with_bundle_update().build();
    let executed = execute_block(
        env,
        chain,
        &mut state,
        ext_envs,
        txs,
        options,
        inspector,
        Some(options.inspect_from),
    )?;
    state.merge_transitions(BundleRetention::Reverts);

    Ok(BlockReplayOutcome {
        receipts: executed.receipts,
        gas_used: executed.gas_used,
        state,
        inspector: executed.inspector,
    })
}

/// Executes one transaction in the block's environment, in a fresh EVM, without committing it.
///
/// The system address is read from `db`, so `db` should already hold the block's pre-execution
/// changes, as a [`replay_block`] state stopped before the transaction does. The result can
/// differ from the transaction's run in its block: before REX1 it does not inherit the
/// compute-gas cap that earlier transactions lowered, the per-transaction limits are the spec's
/// defaults rather than the block's, and the block's admission checks do not run. To observe a
/// transaction as it ran in its block, use [`replay_block`] with `inspect_from`.
pub fn execute_single_tx<DB, Ext, I>(
    env: &DerivedBlockEnv,
    mut db: DB,
    ext_envs: ExternalEnvs<Ext>,
    tx: MegaTransaction,
    inspector: I,
) -> Result<SingleTxOutcome<DB, I>, ExecutorError<DB::Error, Infallible>>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: Inspector<MegaContext<DB, Ext>>,
{
    let evm_env = build_evm_env(env);
    let (system_address, _) = resolve_system_address(evm_env.cfg_env.spec, &mut db)
        .map_err(ExecutorError::SystemAddress)?;
    let mut evm = evm_factory(ext_envs).create_evm_with_inspector(db, evm_env, inspector);
    evm.set_system_address(system_address);
    let outcome = evm.execute_transaction(tx).map_err(ExecutorError::Transaction)?;

    let evm = evm.into_inner();
    Ok(SingleTxOutcome {
        outcome,
        db: evm.ctx.into_inner().journaled_state.database,
        inspector: evm.inspector,
    })
}

struct Executed<I> {
    receipts: Vec<OpReceipt>,
    gas_used: u64,
    transactions: Vec<Vec<u8>>,
    inspector: I,
}

#[allow(clippy::too_many_arguments)]
fn execute_block<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ExecutionOptions,
    inspector: I,
    inspect_from: Option<usize>,
) -> Result<Executed<I>, BlockExecutionError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let factory = MegaBlockExecutorFactory::new(
        chain,
        evm_factory(ext_envs),
        OpAlloyReceiptBuilder::default(),
    );
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        options.block_limits,
    );
    let mut executor =
        factory.create_executor_with_inspector(state, ctx, build_evm_env(env), inspector);
    executor.evm.set_inspector_enabled(false);

    executor.apply_pre_execution_changes()?;
    let mut transactions = Vec::new();
    for (index, tx) in txs.into_iter().take(options.stop_at.unwrap_or(usize::MAX)).enumerate() {
        if inspect_from == Some(index) {
            executor.evm.set_inspector_enabled(true);
        }
        let (tx_env, recovered) = tx.into_parts();
        transactions.push(recovered.tx().encoded_2718());
        executor.execute_transaction((tx_env, recovered))?;
    }

    let (evm, receipts, gas_used) = if options.stop_at.is_some() {
        let gas_used = executor.receipts.last().map_or(0, TxReceipt::cumulative_gas_used);
        let MegaBlockExecutor { evm, receipts, .. } = executor;
        (evm, receipts, gas_used)
    } else {
        let (evm, result) = executor.finish()?;
        (evm, result.receipts, result.gas_used)
    };

    Ok(Executed {
        receipts: receipts.into_iter().map(OpReceipt::from).collect(),
        gas_used,
        transactions,
        inspector: evm.into_inner().inspector,
    })
}

fn evm_factory<Ext: ExternalEnvTypes>(
    ext_envs: ExternalEnvs<Ext>,
) -> MegaEvmFactory<ProvidedEnvs<Ext>> {
    MegaEvmFactory::new()
        .with_external_env_factory(ProvidedEnvs(Rc::new(Cell::new(Some(ext_envs)))))
}

/// Hands the caller's environments to the one EVM built from it; clones share the handle.
struct ProvidedEnvs<T: ExternalEnvTypes>(Rc<Cell<Option<ExternalEnvs<T>>>>);

impl<T: ExternalEnvTypes> Clone for ProvidedEnvs<T> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<T: ExternalEnvTypes> ExternalEnvFactory for ProvidedEnvs<T> {
    type EnvTypes = T;

    fn external_envs(&self, _block: BlockNumber) -> ExternalEnvs<T> {
        self.0.take().expect("the EVM factory takes the external environments once")
    }
}
