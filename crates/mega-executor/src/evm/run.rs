//! Block-level entry points over the stepwise [`MegaBlockExecutor`].

use alloc::{collections::BTreeMap, vec::Vec};

use alloy_consensus::{Header, TxReceipt};
use alloy_eips::eip2718::Encodable2718;
use alloy_evm::{
    block::{BlockExecutionError, BlockExecutor, ExecutableTxParts},
    Database, Evm, EvmEnv, RecoveredTx,
};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{B256, U256};
use mega_evm::{
    resolve_system_address, BucketId, EvmTxRuntimeLimits, ExternalEnvTypes, ExternalEnvs,
    MegaContext, MegaEvm, MegaEvmFactory, MegaSpecId, MegaTransaction, MegaTransactionError,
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

use super::{BlockLimits, ExecutorConfigError, MegaBlockExecutionCtx, MegaBlockExecutor};
use crate::{
    assemble_header, roots, BlockCommitments, ChainConfig, CommitmentEngine, DerivedBlockEnv,
    HeaderAssemblyError,
};

/// The stepwise [`MegaBlockExecutor`] built by [`new_block_executor`] and
/// [`new_block_executor_with_inspector`].
pub type BlockExecutorFor<'a, 'c, DB, Ext, I = NoOpInspector> =
    MegaBlockExecutor<&'c ChainConfig, MegaEvm<&'a mut State<DB>, I, Ext>, OpAlloyReceiptBuilder>;

/// Builds the EVM environment a block executes in, with the spec of
/// [`DerivedBlockEnv::spec_id`].
pub fn build_evm_env(env: &DerivedBlockEnv) -> EvmEnv<MegaSpecId> {
    let mut cfg_env = CfgEnv::default();
    cfg_env.chain_id = env.chain_id;
    cfg_env.set_spec_and_mainnet_gas_params(env.spec_id());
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

/// Builds a stepwise [`MegaBlockExecutor`] for `env` on `state` with its inspector disabled
/// (`inspect == false`).
///
/// Validates `env.chain_id == chain.chain_id` and delegates schedule/gas-limit checks to
/// [`MegaBlockExecutor::try_new`]. `limits == None` uses [`BlockLimits::from_spec`] at
/// [`env.spec_id()`](DerivedBlockEnv::spec_id) and `env.gas_limit`. Call
/// [`BlockExecutor::apply_pre_execution_changes`] before executing transactions.
pub fn new_block_executor<'a, 'c, DB, Ext>(
    env: &DerivedBlockEnv,
    chain: &'c ChainConfig,
    state: &'a mut State<DB>,
    ext_envs: ExternalEnvs<Ext>,
    limits: Option<BlockLimits>,
) -> Result<BlockExecutorFor<'a, 'c, DB, Ext>, ExecutorConfigError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
{
    build_block_executor(env, chain, state, ext_envs, limits, NoOpInspector, false)
}

/// Same as [`new_block_executor`], with `inspector` enabled (`inspect == true`).
pub fn new_block_executor_with_inspector<'a, 'c, DB, Ext, I>(
    env: &DerivedBlockEnv,
    chain: &'c ChainConfig,
    state: &'a mut State<DB>,
    ext_envs: ExternalEnvs<Ext>,
    limits: Option<BlockLimits>,
    inspector: I,
) -> Result<BlockExecutorFor<'a, 'c, DB, Ext, I>, ExecutorConfigError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: Inspector<MegaContext<&'a mut State<DB>, Ext>>,
{
    build_block_executor(env, chain, state, ext_envs, limits, inspector, true)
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

/// Limits and truncation scope for [`replay_block_on_state`], [`replay_block`],
/// [`replay_block_on_state_with_inspector`] and [`replay_block_with_inspector`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReplayOptions {
    /// Block and transaction limits. `None` applies [`BlockLimits::from_spec`] at the block's
    /// spec and gas limit; explicit limits must carry the block's gas limit.
    pub block_limits: Option<BlockLimits>,
    /// Runs only the transactions before this index and skips post-execution changes.
    pub stop_at: Option<usize>,
}

impl ReplayOptions {
    /// Runs under `block_limits` instead of the spec's.
    pub const fn with_block_limits(mut self, block_limits: BlockLimits) -> Self {
        self.block_limits = Some(block_limits);
        self
    }

    /// Runs only the transactions before `stop_at` and skips post-execution changes.
    pub const fn with_stop_at(mut self, stop_at: usize) -> Self {
        self.stop_at = Some(stop_at);
        self
    }
}

/// A block built by [`build_block_on_state`] or [`build_block`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockBuildOutcome {
    /// Header over the executed transactions.
    pub header: Header,
    /// Receipts of the executed transactions, with their blooms.
    pub receipts: Vec<OpReceiptEnvelope>,
}

/// A block replayed without an inspector by [`replay_block_on_state`] or [`replay_block`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockReplayOutcome {
    /// Receipts of the executed transactions, with their blooms.
    pub receipts: Vec<OpReceiptEnvelope>,
    /// Gas used by the executed transactions.
    pub gas_used: u64,
    /// The SALT buckets whose capacity the block's execution read (including nested sandbox
    /// executions), in ascending order.
    pub accessed_bucket_ids: Vec<BucketId>,
    /// Snapshot of `State::block_hashes` after execution, keyed by block number.
    ///
    /// Includes block hashes read during execution as well as any pre-populated entries (such as
    /// pre-loaded witness block hashes) or entries accumulated across reused `&mut State` calls
    /// unless `state.block_hashes` is cleared between blocks.
    pub accessed_block_hashes: BTreeMap<u64, B256>,
}

/// A block replayed with an inspector by [`replay_block_on_state_with_inspector`] or
/// [`replay_block_with_inspector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedBlockReplayOutcome<I> {
    /// Receipts of the executed transactions, with their blooms.
    pub receipts: Vec<OpReceiptEnvelope>,
    /// Gas used by the executed transactions.
    pub gas_used: u64,
    /// The SALT buckets whose capacity the block's execution read (including nested sandbox
    /// executions), in ascending order.
    pub accessed_bucket_ids: Vec<BucketId>,
    /// Snapshot of `State::block_hashes` after execution, keyed by block number.
    ///
    /// Includes block hashes read during execution as well as any pre-populated entries (such as
    /// pre-loaded witness block hashes) or entries accumulated across reused `&mut State` calls
    /// unless `state.block_hashes` is cleared between blocks.
    pub accessed_block_hashes: BTreeMap<u64, B256>,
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

/// Failure of [`replay_block_on_state`], [`replay_block`],
/// [`replay_block_on_state_with_inspector`] or [`replay_block_with_inspector`].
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
    let (evm, receipts, gas_used) = execute_block(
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
    drop(evm);
    state.merge_transitions(retention);

    let output =
        commitment.compute_roots(env, &state.bundle_state).map_err(BuildBlockError::Commitment)?;
    let commitments = BlockCommitments {
        state_root: output.state_root,
        transactions_root: roots::calculate_raw_transactions_root(&transactions),
        receipts_root: roots::calculate_receipt_root(&receipts, chain, env.timestamp),
        logs_bloom: roots::calculate_logs_bloom(&receipts),
        gas_used,
        withdrawals_root: output.withdrawals_root,
    };
    let header = assemble_header(env, &commitments, chain)?;

    Ok(BlockBuildOutcome { header, receipts })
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

/// Executes a block's transactions on `state` without an inspector enabled.
///
/// With `retention`, the block's transitions are merged into the state's bundle; without it they
/// are left for the caller, as on a state without bundle updates, where merging does nothing.
pub fn replay_block_on_state<DB, Ext, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    retention: Option<BundleRetention>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
) -> Result<BlockReplayOutcome, ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    Ok(replay_on_state(env, chain, state, retention, ext_envs, txs, options, None, NoOpInspector)?
        .0)
}

/// [`replay_block_on_state`] over a fresh bundle-updating state on `db`, merged with
/// [`BundleRetention::Reverts`]; returns the post-state with the outcome.
pub fn replay_block<DB, Ext, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    db: DB,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
) -> Result<(BlockReplayOutcome, State<DB>), ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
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
    )?;
    Ok((outcome, state))
}

/// Executes a block's transactions on `state`, with `inspector` attached from transaction index
/// `inspect_from`.
///
/// The inspector sees transactions only, never a pre- or post-block system call. At or past the
/// number of executed transactions it is left untouched, so tracing transaction `k` as it ran in
/// its block takes `inspect_from = k` with [`ReplayOptions::with_stop_at`]`(k + 1)`.
///
/// With `retention`, the block's transitions are merged into the state's bundle; without it they
/// are left for the caller, as on a state without bundle updates, where merging does nothing.
#[allow(clippy::too_many_arguments)]
pub fn replay_block_on_state_with_inspector<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    retention: Option<BundleRetention>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
    inspect_from: usize,
    inspector: I,
) -> Result<InspectedBlockReplayOutcome<I>, ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let (outcome, inspector) = replay_on_state(
        env,
        chain,
        state,
        retention,
        ext_envs,
        txs,
        options,
        Some(inspect_from),
        inspector,
    )?;
    Ok(InspectedBlockReplayOutcome {
        receipts: outcome.receipts,
        gas_used: outcome.gas_used,
        accessed_bucket_ids: outcome.accessed_bucket_ids,
        accessed_block_hashes: outcome.accessed_block_hashes,
        inspector,
    })
}

/// [`replay_block_on_state_with_inspector`] over a fresh bundle-updating state on `db`, merged
/// with [`BundleRetention::Reverts`]; returns the post-state with the outcome.
#[allow(clippy::too_many_arguments)]
pub fn replay_block_with_inspector<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    db: DB,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
    inspect_from: usize,
    inspector: I,
) -> Result<(InspectedBlockReplayOutcome<I>, State<DB>), ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let mut state = State::builder().with_database(db).with_bundle_update().build();
    let outcome = replay_block_on_state_with_inspector(
        env,
        chain,
        &mut state,
        Some(BundleRetention::Reverts),
        ext_envs,
        txs,
        options,
        inspect_from,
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
/// run. To observe a transaction as it ran in its block, use [`replay_block_with_inspector`] with
/// [`ReplayOptions::with_stop_at`].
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

#[allow(clippy::too_many_arguments)]
fn replay_on_state<DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &mut State<DB>,
    retention: Option<BundleRetention>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    options: &ReplayOptions,
    inspect_from: Option<usize>,
    inspector: I,
) -> Result<(BlockReplayOutcome, I), ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let (evm, receipts, gas_used) = execute_block(
        env,
        chain,
        state,
        ext_envs,
        txs,
        options.block_limits,
        options.stop_at,
        inspector,
        inspect_from,
        None,
    )?;
    let mut accessed_bucket_ids = evm.get_accessed_bucket_ids();
    accessed_bucket_ids.sort_unstable();
    let accessed_block_hashes = evm.get_accessed_block_hashes();
    let inspector = evm.into_inner().inspector;
    if let Some(retention) = retention {
        state.merge_transitions(retention);
    }
    Ok((
        BlockReplayOutcome { receipts, gas_used, accessed_bucket_ids, accessed_block_hashes },
        inspector,
    ))
}

fn tx_sizes(
    tx: &MegaTxEnvelope,
    need_encode_size: bool,
    need_da_size: bool,
    raw_transactions: Option<&mut Vec<Vec<u8>>>,
) -> (u64, u64) {
    let need_tx_da = need_da_size && !tx.is_deposit();
    if raw_transactions.is_none() && !need_tx_da {
        return (if need_encode_size { tx.encode_2718_len() as u64 } else { 0 }, 0);
    }
    let encoded = tx.encoded_2718();
    let tx_size = if need_encode_size { encoded.len() as u64 } else { 0 };
    let da_size =
        if need_tx_da { op_alloy_flz::tx_estimated_size_fjord_bytes(&encoded) } else { 0 };
    if let Some(raw) = raw_transactions {
        raw.push(encoded);
    }
    (tx_size, da_size)
}

fn build_block_executor<'a, 'c, DB, Ext, I>(
    env: &DerivedBlockEnv,
    chain: &'c ChainConfig,
    state: &'a mut State<DB>,
    ext_envs: ExternalEnvs<Ext>,
    limits: Option<BlockLimits>,
    inspector: I,
    inspect: bool,
) -> Result<BlockExecutorFor<'a, 'c, DB, Ext, I>, ExecutorConfigError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: Inspector<MegaContext<&'a mut State<DB>, Ext>>,
{
    if env.chain_id != chain.chain_id {
        return Err(ExecutorConfigError::ChainIdMismatch {
            env: env.chain_id,
            chain: chain.chain_id,
        });
    }
    let block_limits =
        limits.unwrap_or_else(|| BlockLimits::from_spec(env.spec_id(), env.gas_limit));
    let ctx = MegaBlockExecutionCtx::new(
        env.parent_hash,
        env.parent_beacon_block_root,
        env.extra_data.clone(),
        block_limits,
    );
    let mut evm = MegaEvmFactory::new()
        .create_evm_with_external_envs(state, build_evm_env(env), ext_envs)
        .with_inspector(inspector)
        .with_tx_runtime_limits(block_limits.to_evm_tx_runtime_limits());
    evm.set_inspector_enabled(inspect);
    MegaBlockExecutor::try_new(evm, ctx, chain, OpAlloyReceiptBuilder::default())
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn execute_block<'a, DB, Ext, I, Tx>(
    env: &DerivedBlockEnv,
    chain: &ChainConfig,
    state: &'a mut State<DB>,
    ext_envs: ExternalEnvs<Ext>,
    txs: impl IntoIterator<Item = Tx>,
    block_limits: Option<BlockLimits>,
    stop_at: Option<usize>,
    inspector: I,
    inspect_from: Option<usize>,
    mut raw_transactions: Option<&mut Vec<Vec<u8>>>,
) -> Result<(MegaEvm<&'a mut State<DB>, I, Ext>, Vec<OpReceiptEnvelope>, u64), ReplayBlockError>
where
    DB: Database,
    Ext: ExternalEnvTypes,
    I: Inspector<MegaContext<&'a mut State<DB>, Ext>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let mut executor =
        build_block_executor(env, chain, state, ext_envs, block_limits, inspector, false)?;

    executor.apply_pre_execution_changes()?;
    let limits = executor.block_limiter().limits;
    let need_encode_size =
        limits.tx_encode_size_limit != u64::MAX || limits.block_txs_encode_size_limit != u64::MAX;
    let need_da_size =
        limits.tx_da_size_limit != u64::MAX || limits.block_da_size_limit != u64::MAX;

    for (index, tx) in txs.into_iter().take(stop_at.unwrap_or(usize::MAX)).enumerate() {
        if inspect_from == Some(index) {
            executor.evm_mut().set_inspector_enabled(true);
        }
        let (tx_env, recovered) = tx.into_parts();
        let (tx_size, da_size) = tx_sizes(
            recovered.tx(),
            need_encode_size,
            need_da_size,
            raw_transactions.as_deref_mut(),
        );
        let outcome = executor.run_tx_env_with_sizes(tx_env, recovered, tx_size, da_size)?;
        executor.commit_transaction_outcome(outcome)?;
    }

    let (evm, receipts, gas_used) = if stop_at.is_some() {
        let gas_used = executor.receipts().last().map_or(0, TxReceipt::cumulative_gas_used);
        let (evm, receipts) = executor.finish_partial();
        (evm, receipts, gas_used)
    } else {
        let (evm, result) = executor.finish()?;
        (evm, result.receipts, result.gas_used)
    };

    Ok((evm, receipts, gas_used))
}

#[cfg(test)]
mod tests {
    use alloy_consensus::{transaction::Recovered, Header, Sealed, Signed, TxLegacy};
    use alloy_primitives::{address, Address, Bytes, Signature, TxKind, B256, U256};
    use mega_evm::{test_utils::MemoryDatabase, EmptyExternalEnv, MegaTxEnvelope};
    use op_alloy_consensus::TxDeposit;
    use revm::{
        bytecode::opcode::{POP, PUSH0, STOP},
        context::ContextTr,
        database::State,
        interpreter::{Interpreter, InterpreterTypes},
        Inspector,
    };

    use super::*;
    use crate::derive_block_env_from_header;

    const CALLER: Address = address!("2000000000000000000000000000000000000002");
    const CONTRACT: Address = address!("1000000000000000000000000000000000000001");

    #[derive(Default)]
    struct HitInspector(usize);
    impl<CTX: ContextTr, INTR: InterpreterTypes> Inspector<CTX, INTR> for HitInspector {
        fn step(&mut self, _: &mut Interpreter<INTR>, _: &mut CTX) {
            self.0 += 1;
        }
    }

    fn legacy_tx() -> MegaTxEnvelope {
        let tx = TxLegacy {
            chain_id: Some(1337),
            nonce: 0,
            gas_price: 2_000_000,
            gas_limit: 1_000_000,
            to: TxKind::Call(CONTRACT),
            value: U256::ZERO,
            input: Bytes::from_static(&[0xde, 0xad, 0xbe, 0xef]),
        };
        MegaTxEnvelope::Legacy(Signed::new_unchecked(
            tx,
            Signature::test_signature(),
            Default::default(),
        ))
    }

    #[test]
    fn test_execute_block_with_no_inspect_from_keeps_inspector_disabled() {
        let chain = ChainConfig::from_chain_id(1337);
        let env = derive_block_env_from_header(
            &Header {
                number: 1_000,
                gas_limit: 30_000_000,
                timestamp: 1_800_000_000,
                base_fee_per_gas: Some(1_000_000),
                extra_data: Bytes::from_static(&[0, 0, 0, 0, 8, 0, 0, 0, 2]),
                parent_beacon_block_root: Some(B256::ZERO),
                ..Default::default()
            },
            &chain,
        )
        .unwrap();
        let txs = [Recovered::new_unchecked(legacy_tx(), CALLER)];
        let run = |inspect_from| {
            let mut db = MemoryDatabase::default();
            db.set_account_code(CONTRACT, Bytes::from_static(&[PUSH0, POP, STOP]));
            db.set_account_balance(CALLER, U256::from(10u128.pow(18)));
            let mut state = State::builder().with_database(db).build();
            let (evm, receipts, _) = execute_block(
                &env,
                &chain,
                &mut state,
                ExternalEnvs::<EmptyExternalEnv>::default(),
                &txs,
                None,
                None,
                HitInspector::default(),
                inspect_from,
                None,
            )
            .unwrap();
            assert!(receipts.len() == 1 && receipts[0].status());
            evm.into_inner().inspector.0
        };
        assert_eq!(run(None), 0);
        assert!(run(Some(0)) > 0);
    }

    #[test]
    fn test_tx_sizes_skips_unneeded_work_and_exempts_deposits() {
        let regular = legacy_tx();
        let deposit = MegaTxEnvelope::Deposit(Sealed::new(TxDeposit {
            source_hash: B256::repeat_byte(0x01),
            from: CALLER,
            to: TxKind::Call(CONTRACT),
            mint: 0,
            value: U256::ZERO,
            gas_limit: 500_000,
            is_system_transaction: false,
            input: Bytes::new(),
        }));
        let (reg_enc, dep_enc) = (regular.encoded_2718(), deposit.encoded_2718());
        let (reg_len, dep_len) = (reg_enc.len() as u64, dep_enc.len() as u64);
        let reg_da = op_alloy_flz::tx_estimated_size_fjord_bytes(&reg_enc);

        assert_eq!(tx_sizes(&regular, false, false, None), (0, 0));
        assert_eq!(tx_sizes(&regular, true, false, None), (reg_len, 0));
        assert_eq!(tx_sizes(&regular, false, true, None), (0, reg_da));
        assert_eq!(tx_sizes(&regular, true, true, None), (reg_len, reg_da));
        assert_eq!(tx_sizes(&deposit, false, true, None), (0, 0));
        assert_eq!(tx_sizes(&deposit, true, true, None), (dep_len, 0));

        let mut raw = Vec::new();
        assert_eq!(tx_sizes(&regular, false, false, Some(&mut raw)), (0, 0));
        assert_eq!(tx_sizes(&regular, true, true, Some(&mut raw)), (reg_len, reg_da));
        assert_eq!(tx_sizes(&deposit, false, true, Some(&mut raw)), (0, 0));
        assert_eq!(raw, alloc::vec![reg_enc.clone(), reg_enc, dep_enc]);
    }
}
