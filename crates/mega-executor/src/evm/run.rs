//! Block-level entry points over the stepwise [`MegaBlockExecutor`].

use alloc::vec::Vec;

use alloy_consensus::{Header, TxReceipt};
use alloy_eips::eip2718::Encodable2718;
use alloy_evm::{
    block::{BlockExecutionError, BlockExecutor, ExecutableTxParts},
    Database, Evm, EvmEnv, RecoveredTx,
};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::U256;
use mega_evm::{
    resolve_system_address, BucketId, EvmTxRuntimeLimits, ExternalEnvTypes, ExternalEnvs,
    MegaContext, MegaEvmFactory, MegaSpecId, MegaTransaction, MegaTransactionError,
    MegaTransactionOutcome, MegaTxEnvelope, SequencerRegistryError,
};
use op_alloy_consensus::OpReceiptEnvelope;
use revm::{
    context::{result::EVMError, BlockEnv, CfgEnv},
    context_interface::block::BlobExcessGasAndPrice,
    database::{states::bundle_state::BundleRetention, BundleState, State},
    inspector::NoOpInspector,
    Inspector,
};

use super::{
    hardfork_to_spec_id, BlockLimits, ExecutorConfigError, MegaBlockExecutionCtx, MegaBlockExecutor,
};
use crate::{
    assemble_header, roots, BlockCommitments, ChainConfig, CommitmentEngine, DerivedBlockEnv,
    HeaderAssemblyError,
};

/// Builds the EVM environment a block executes in, with the spec of `env.active_hardfork`.
pub fn build_evm_env(env: &DerivedBlockEnv) -> EvmEnv<MegaSpecId> {
    let mut cfg_env = CfgEnv::default();
    cfg_env.chain_id = env.chain_id;
    cfg_env.set_spec_and_mainnet_gas_params(block_spec(env));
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

fn block_spec(env: &DerivedBlockEnv) -> MegaSpecId {
    env.active_hardfork.map_or(MegaSpecId::EQUIVALENCE, hardfork_to_spec_id)
}

/// Limits for [`build_block_on_state`] and [`build_block`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BuildOptions {
    /// Block and transaction limits. `None` applies [`BlockLimits::from_spec`] at the block's
    /// spec and gas limit; explicit limits must carry the block's gas limit.
    pub block_limits: Option<BlockLimits>,
}

impl BuildOptions {
    /// Builds under `block_limits` instead of the spec's.
    pub const fn with_block_limits(mut self, block_limits: BlockLimits) -> Self {
        self.block_limits = Some(block_limits);
        self
    }
}

/// Limits, truncation and inspection scope for [`replay_block_on_state`] and [`replay_block`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReplayOptions {
    /// Block and transaction limits. `None` applies [`BlockLimits::from_spec`] at the block's
    /// spec and gas limit; explicit limits must carry the block's gas limit.
    pub block_limits: Option<BlockLimits>,
    /// Runs only the transactions before this index and skips post-execution changes.
    pub stop_at: Option<usize>,
    /// Index of the first transaction the inspector observes; `0` observes every transaction.
    ///
    /// The inspector sees transactions only, never a pre- or post-block system call. At or past
    /// the number of executed transactions it is left untouched, so tracing transaction `k` as it
    /// ran in its block takes `inspect_from: k` with `stop_at: Some(k + 1)`.
    pub inspect_from: usize,
}

impl ReplayOptions {
    /// Runs under `block_limits` instead of the spec's.
    pub const fn with_block_limits(mut self, block_limits: BlockLimits) -> Self {
        self.block_limits = Some(block_limits);
        self
    }
}

/// A block built by [`build_block_on_state`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockBuildOutcome {
    /// Header over the executed transactions.
    pub header: Header,
    /// Receipts of the executed transactions, with their blooms.
    pub receipts: Vec<OpReceiptEnvelope>,
}

/// A block replayed by [`replay_block_on_state`].
#[derive(Debug)]
pub struct BlockReplayOutcome<I> {
    /// Receipts of the executed transactions, with their blooms.
    pub receipts: Vec<OpReceiptEnvelope>,
    /// Gas used by the executed transactions.
    pub gas_used: u64,
    /// The SALT buckets whose capacity the block's execution read, in ascending order.
    pub accessed_bucket_ids: Vec<BucketId>,
    /// The inspector after execution.
    pub inspector: I,
}

/// A transaction run by [`execute_single_tx`].
#[derive(Debug)]
pub struct SingleTxOutcome<I> {
    /// Result, uncommitted state changes, and resource usage.
    pub outcome: MegaTransactionOutcome,
    /// The inspector after execution.
    pub inspector: I,
}

/// Failure of [`build_block_on_state`] or [`build_block`].
#[derive(Debug, thiserror::Error)]
pub enum BuildBlockError<CommitmentError> {
    /// The block environment does not fit the chain.
    #[error(transparent)]
    Config(#[from] ExecutorConfigError),
    /// Block execution failed.
    #[error(transparent)]
    Execution(#[from] BlockExecutionError),
    /// The commitment engine failed.
    #[error(transparent)]
    Commitment(CommitmentError),
    /// The header could not be assembled.
    #[error(transparent)]
    Header(#[from] HeaderAssemblyError),
    /// The state was built without bundle updates, so it cannot report the block's changes.
    #[error("the state was built without bundle updates")]
    StateWithoutBundleUpdate,
    /// The state already holds changes, which the commitment engine would take for the block's.
    #[error("the state already holds changes; take its bundle before building a block")]
    StateNotEmpty,
}

impl<C> From<ReplayBlockError> for BuildBlockError<C> {
    fn from(err: ReplayBlockError) -> Self {
        match err {
            ReplayBlockError::Config(err) => Self::Config(err),
            ReplayBlockError::Execution(err) => Self::Execution(err),
        }
    }
}

/// Failure of [`replay_block_on_state`] or [`replay_block`].
#[derive(Debug, thiserror::Error)]
pub enum ReplayBlockError {
    /// The block environment does not fit the chain.
    #[error(transparent)]
    Config(#[from] ExecutorConfigError),
    /// Block execution failed.
    #[error(transparent)]
    Execution(#[from] BlockExecutionError),
}

/// Failure of [`execute_single_tx`].
#[derive(Debug, thiserror::Error)]
pub enum SingleTxError<DbError> {
    /// The transaction was invalid or the database failed.
    #[error("transaction execution failed: {0}")]
    Transaction(EVMError<DbError, MegaTransactionError>),
    /// The system address could not be resolved.
    #[error("system address resolution failed: {0}")]
    SystemAddress(SequencerRegistryError<DbError>),
}

/// Executes a block on `state` and assembles its header over the commitment engine's roots.
///
/// `state` must have bundle updates enabled and hold no changes yet: the block's transitions are
/// merged with `retention`, and the resulting bundle is what the commitment engine receives. On
/// success the bundle holds exactly the block's changes. On error the state holds whatever part
/// of the block ran, and should be discarded.
#[allow(clippy::too_many_arguments)]
pub fn build_block_on_state<DB, Ext, C, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    retention: BundleRetention,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &BuildOptions,
    commitment: &mut C,
) -> Result<BlockBuildOutcome, BuildBlockError<C::Error>>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    C: CommitmentEngine<StateDiff = BundleState>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let Some(transitions) = &state.transition_state else {
        return Err(BuildBlockError::StateWithoutBundleUpdate);
    };
    // `BundleState::is_empty` looks at the accounts only.
    let bundle = &state.bundle_state;
    if !transitions.transitions.is_empty() ||
        !bundle.is_empty() ||
        !bundle.contracts.is_empty() ||
        !bundle.reverts.is_empty()
    {
        return Err(BuildBlockError::StateNotEmpty);
    }

    let mut transactions = Vec::new();
    let executed = execute_block(
        env,
        chain,
        state,
        ext_envs,
        txs,
        options.block_limits,
        None,
        NoOpInspector,
        None,
        Some(&mut transactions),
    )?;
    state.merge_transitions(retention);

    let output =
        commitment.compute_roots(env, &state.bundle_state).map_err(BuildBlockError::Commitment)?;
    let commitments = BlockCommitments {
        state_root: output.state_root,
        transactions_root: roots::calculate_raw_transactions_root(&transactions),
        receipts_root: roots::calculate_receipt_root(&executed.receipts, chain, env.timestamp),
        logs_bloom: roots::calculate_logs_bloom(&executed.receipts),
        gas_used: executed.gas_used,
        withdrawals_root: output.withdrawals_root,
    };
    let header = assemble_header(env, &commitments, chain)?;

    Ok(BlockBuildOutcome { header, receipts: executed.receipts })
}

/// [`build_block_on_state`] over a fresh bundle-updating state on `db`, merged with
/// [`BundleRetention::Reverts`]; returns the post-state with the outcome.
pub fn build_block<DB, Ext, C, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    db: DB,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &BuildOptions,
    commitment: &mut C,
) -> Result<(BlockBuildOutcome, State<DB>), BuildBlockError<C::Error>>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    C: CommitmentEngine<StateDiff = BundleState>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let mut state = State::builder().with_database(db).with_bundle_update().build();
    let outcome = build_block_on_state(
        env,
        chain,
        &mut state,
        BundleRetention::Reverts,
        ext_envs,
        txs,
        options,
        commitment,
    )?;
    Ok((outcome, state))
}

/// Executes a block's transactions on `state`, with `inspector` attached from
/// `options.inspect_from`.
///
/// With `retention`, the block's transitions are merged into the state's bundle; without it they
/// are left for the caller, as on a state without bundle updates, where merging does nothing.
#[allow(clippy::too_many_arguments)]
pub fn replay_block_on_state<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    retention: Option<BundleRetention>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
    inspector: I,
) -> Result<BlockReplayOutcome<I>, ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let executed = execute_block(
        env,
        chain,
        state,
        ext_envs,
        txs,
        options.block_limits,
        options.stop_at,
        inspector,
        Some(options.inspect_from),
        None,
    )?;
    if let Some(retention) = retention {
        state.merge_transitions(retention);
    }

    Ok(BlockReplayOutcome {
        receipts: executed.receipts,
        gas_used: executed.gas_used,
        accessed_bucket_ids: executed.accessed_bucket_ids,
        inspector: executed.inspector,
    })
}

/// [`replay_block_on_state`] over a fresh bundle-updating state on `db`, merged with
/// [`BundleRetention::Reverts`]; returns the post-state with the outcome.
pub fn replay_block<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    db: DB,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
    inspector: I,
) -> Result<(BlockReplayOutcome<I>, State<DB>), ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let mut state = State::builder().with_database(db).with_bundle_update().build();
    let outcome = replay_block_on_state(
        env,
        chain,
        &mut state,
        Some(BundleRetention::Reverts),
        ext_envs,
        txs,
        options,
        inspector,
    )?;
    Ok((outcome, state))
}

/// Executes one transaction in the block's environment, in a fresh EVM, without committing it.
///
/// There is no [`ChainConfig`] to check `env` against, so an
/// [`active_hardfork`](DerivedBlockEnv::active_hardfork) that is not the chain's goes undetected
/// and the transaction runs under that fork's spec.
///
/// The system address is read from `db`, so `db` should already hold the block's pre-execution
/// changes, as a [`replay_block`] state stopped before the transaction does. The transaction runs
/// under `limits`; `EvmTxRuntimeLimits::from_spec` gives the spec's defaults. The result can
/// differ from the transaction's run in its block: before REX1 it does not inherit the
/// compute-gas cap that earlier transactions lowered, and the block's admission checks do not
/// run. To observe a transaction as it ran in its block, use [`replay_block`] with
/// `inspect_from`.
pub fn execute_single_tx<'db, DB, Ext, I>(
    env: &DerivedBlockEnv,
    db: &'db mut DB,
    ext_envs: ExternalEnvs<Ext>,
    limits: EvmTxRuntimeLimits,
    tx: MegaTransaction,
    inspector: I,
) -> Result<SingleTxOutcome<I>, SingleTxError<DB::Error>>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: Inspector<MegaContext<&'db mut DB, Ext>>,
{
    let evm_env = build_evm_env(env);
    let (system_address, _) = resolve_system_address(evm_env.cfg_env.spec, &mut *db)
        .map_err(SingleTxError::SystemAddress)?;
    let mut evm = MegaEvmFactory::new()
        .create_evm_with_external_envs(db, evm_env, ext_envs)
        .with_inspector(inspector)
        .with_tx_runtime_limits(limits);
    evm.set_system_address(system_address);
    let outcome = evm.execute_transaction(tx).map_err(SingleTxError::Transaction)?;

    Ok(SingleTxOutcome { outcome, inspector: evm.into_inner().inspector })
}

struct Executed<I> {
    receipts: Vec<OpReceiptEnvelope>,
    gas_used: u64,
    accessed_bucket_ids: Vec<BucketId>,
    inspector: I,
}

#[allow(clippy::too_many_arguments)]
fn execute_block<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    block_limits: Option<BlockLimits>,
    stop_at: Option<usize>,
    inspector: I,
    inspect_from: Option<usize>,
    mut raw_transactions: Option<&mut Vec<Vec<u8>>>,
) -> Result<Executed<I>, ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    if env.chain_id != chain.chain_id {
        return Err(ExecutorConfigError::ChainIdMismatch {
            env: env.chain_id,
            chain: chain.chain_id,
        }
        .into());
    }
    let block_limits =
        block_limits.unwrap_or_else(|| BlockLimits::from_spec(block_spec(env), env.gas_limit));
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        block_limits,
    );
    let evm = MegaEvmFactory::new()
        .create_evm_with_external_envs(state, build_evm_env(env), ext_envs)
        .with_inspector(inspector)
        .with_tx_runtime_limits(block_limits.to_evm_tx_runtime_limits());
    let mut executor =
        MegaBlockExecutor::try_new(evm, ctx, chain, OpAlloyReceiptBuilder::default())?;
    executor.evm_mut().set_inspector_enabled(false);

    executor.apply_pre_execution_changes()?;
    for (index, tx) in txs.into_iter().take(stop_at.unwrap_or(usize::MAX)).enumerate() {
        if inspect_from == Some(index) {
            executor.evm_mut().set_inspector_enabled(true);
        }
        let (tx_env, recovered) = tx.into_parts();
        if let Some(raw) = raw_transactions.as_deref_mut() {
            raw.push(recovered.tx().encoded_2718());
        }
        executor.execute_transaction((tx_env, recovered))?;
    }

    let (evm, receipts, gas_used) = if stop_at.is_some() {
        let gas_used = executor.receipts().last().map_or(0, TxReceipt::cumulative_gas_used);
        let (evm, receipts) = executor.finish_partial();
        (evm, receipts, gas_used)
    } else {
        let (evm, result) = executor.finish()?;
        (evm, result.receipts, result.gas_used)
    };

    let mut accessed_bucket_ids = evm.get_accessed_bucket_ids();
    accessed_bucket_ids.sort_unstable();
    Ok(Executed { receipts, gas_used, accessed_bucket_ids, inspector: evm.into_inner().inspector })
}
