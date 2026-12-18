//! Block-level entry points over the stepwise [`MegaBlockExecutor`].

use alloc::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    vec::Vec,
};
use core::cell::RefCell;

use alloy_consensus::{Header, TxReceipt};
use alloy_eips::eip2718::Encodable2718;
use alloy_evm::{
    block::{BlockExecutionError, BlockExecutor, ExecutableTxParts},
    Database, Evm, EvmEnv, RecoveredTx,
};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{Address, B256, U256};
use mega_evm::{
    resolve_system_address, BucketId, EvmTxRuntimeLimits, ExternalEnvTypes, ExternalEnvs,
    MegaContext, MegaEvm, MegaEvmFactory, MegaSpecId, MegaTransaction, MegaTransactionError,
    MegaTransactionOutcome, MegaTxEnvelope, SaltEnv, SequencerRegistryError,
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

/// External environment bundle pairing a [`RecordingSaltEnv`] with the underlying oracle
/// environment.
pub type RecordingExternalEnvs<Ext> =
    (RecordingSaltEnv<<Ext as ExternalEnvTypes>::SaltEnv>, <Ext as ExternalEnvTypes>::OracleEnv);

/// A [`SaltEnv`] wrapper that records every [`BucketId`] whose capacity was successfully queried
/// through it.
///
/// Nested sandbox executions (such as `KeylessDeploy` on `REX4+`) share the parent EVM's
/// `SaltEnv` handle while keeping their own local dynamic-gas cache, so their bucket queries are
/// absent from [`MegaEvm::get_accessed_bucket_ids`]. Wrapping a [`SaltEnv`] in
/// `RecordingSaltEnv` captures every bucket capacity lookup across both the parent EVM and nested
/// sandboxes.
///
/// Cloning a `RecordingSaltEnv` clones its shared recording handle
/// (`Rc<RefCell<BTreeSet<BucketId>>>`), so all clones observe and contribute to the same recorded
/// set.
#[derive(Debug, Clone)]
pub struct RecordingSaltEnv<S> {
    inner: S,
    accessed: Rc<RefCell<BTreeSet<BucketId>>>,
}

impl<S> RecordingSaltEnv<S> {
    /// Wraps `inner` with an empty bucket-access recorder.
    pub fn new(inner: S) -> Self {
        Self { inner, accessed: Rc::new(RefCell::new(BTreeSet::new())) }
    }

    /// Returns a reference to the wrapped [`SaltEnv`].
    pub const fn inner(&self) -> &S {
        &self.inner
    }

    /// Consumes the wrapper and returns the wrapped [`SaltEnv`].
    pub fn into_inner(self) -> S {
        self.inner
    }

    /// Returns a shared handle to the recorded bucket-ID set.
    ///
    /// Stepwise callers that move `RecordingSaltEnv` into [`ExternalEnvs`] can keep this handle
    /// to read the recorded buckets after execution completes.
    pub fn accessed_handle(&self) -> Rc<RefCell<BTreeSet<BucketId>>> {
        Rc::clone(&self.accessed)
    }

    /// Returns the recorded bucket IDs in ascending order.
    pub fn accessed_bucket_ids(&self) -> Vec<BucketId> {
        self.accessed.borrow().iter().copied().collect()
    }

    /// Drains and returns the recorded bucket IDs in ascending order.
    pub fn take_accessed_bucket_ids(&self) -> Vec<BucketId> {
        core::mem::take(&mut *self.accessed.borrow_mut()).into_iter().collect()
    }
}

impl<S: SaltEnv> SaltEnv for RecordingSaltEnv<S> {
    type Error = S::Error;

    fn get_bucket_capacity(&self, bucket_id: BucketId) -> Result<u64, Self::Error> {
        let capacity = self.inner.get_bucket_capacity(bucket_id)?;
        self.accessed.borrow_mut().insert(bucket_id);
        Ok(capacity)
    }

    fn bucket_id_for_account(account: Address) -> BucketId {
        S::bucket_id_for_account(account)
    }

    fn bucket_id_for_slot(address: Address, key: U256) -> BucketId {
        S::bucket_id_for_slot(address, key)
    }
}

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

/// Builds a stepwise [`MegaBlockExecutor`] for `env` on `state` without an inspector enabled.
///
/// Validates that `env.chain_id` matches `chain.chain_id` and delegates the schedule and
/// gas-limit checks to [`MegaBlockExecutor::try_new`]. When `limits` is `None`,
/// [`BlockLimits::from_spec`] at [`env.spec_id()`](DerivedBlockEnv::spec_id) and
/// `env.gas_limit` is applied; explicit limits must carry `env.gas_limit`.
///
/// The returned executor has its inspector disabled (`inspect == false`) and has not run
/// pre-execution changes yet; call [`BlockExecutor::apply_pre_execution_changes`] before
/// executing transactions.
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

/// Builds a stepwise [`MegaBlockExecutor`] for `env` on `state` with `inspector` enabled.
///
/// Validates that `env.chain_id` matches `chain.chain_id` and delegates the schedule and
/// gas-limit checks to [`MegaBlockExecutor::try_new`]. When `limits` is `None`,
/// [`BlockLimits::from_spec`] at [`env.spec_id()`](DerivedBlockEnv::spec_id) and
/// `env.gas_limit` is applied; explicit limits must carry `env.gas_limit`.
///
/// The returned executor has its inspector enabled (`inspect == true`), matching
/// [`MegaEvm::with_inspector`] and
/// [`MegaBlockExecutorFactory::try_create_executor_with_inspector`](crate::MegaBlockExecutorFactory::try_create_executor_with_inspector).
/// Call [`BlockExecutor::apply_pre_execution_changes`] before executing transactions.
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
    /// Block hashes read during execution, keyed by block number.
    ///
    /// Populated from `state.block_hashes`, which accumulates across calls on the same
    /// [`State`]. Callers reusing `&mut State` across consecutive blocks should reset
    /// `state.block_hashes` (e.g. `state.block_hashes = Default::default()`) between blocks if
    /// per-block isolation is required (matching
    /// [`MegaBlockExecutor::clear_accessed_block_hashes`]).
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
    /// Block hashes read during execution, keyed by block number.
    ///
    /// Populated from `state.block_hashes`, which accumulates across calls on the same
    /// [`State`]. Callers reusing `&mut State` across consecutive blocks should reset
    /// `state.block_hashes` (e.g. `state.block_hashes = Default::default()`) between blocks if
    /// per-block isolation is required (matching
    /// [`MegaBlockExecutor::clear_accessed_block_hashes`]).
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
    let executed = execute_block(
        env,
        chain,
        state,
        ext_envs,
        txs,
        options.block_limits,
        options.stop_at,
        NoOpInspector,
        None,
        None,
    )?;
    if let Some(retention) = retention {
        state.merge_transitions(retention);
    }

    Ok(BlockReplayOutcome {
        receipts: executed.receipts,
        gas_used: executed.gas_used,
        accessed_bucket_ids: executed.accessed_bucket_ids,
        accessed_block_hashes: executed.accessed_block_hashes,
    })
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
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, RecordingExternalEnvs<Ext>>>,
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
        Some(inspect_from),
        None,
    )?;
    if let Some(retention) = retention {
        state.merge_transitions(retention);
    }

    Ok(InspectedBlockReplayOutcome {
        receipts: executed.receipts,
        gas_used: executed.gas_used,
        accessed_bucket_ids: executed.accessed_bucket_ids,
        accessed_block_hashes: executed.accessed_block_hashes,
        inspector: executed.inspector,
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
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, RecordingExternalEnvs<Ext>>>,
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

struct Executed<I> {
    receipts: Vec<OpReceiptEnvelope>,
    gas_used: u64,
    accessed_bucket_ids: Vec<BucketId>,
    accessed_block_hashes: BTreeMap<u64, B256>,
    inspector: I,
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
    I: for<'a> Inspector<MegaContext<&'a mut State<DB>, RecordingExternalEnvs<Ext>>>,
    Tx: ExecutableTxParts<MegaTransaction, MegaTxEnvelope>,
{
    let recording_salt_env = RecordingSaltEnv::new(ext_envs.salt_env);
    let accessed_buckets = recording_salt_env.accessed_handle();
    let wrapped_ext_envs = ExternalEnvs::<RecordingExternalEnvs<Ext>> {
        salt_env: recording_salt_env,
        oracle_env: ext_envs.oracle_env,
    };
    let mut executor =
        build_block_executor(env, chain, state, wrapped_ext_envs, block_limits, inspector, false)?;

    executor.apply_pre_execution_changes()?;
    let limits = executor.block_limiter().limits;
    let need_encode_size =
        limits.tx_encode_size_limit < u64::MAX || limits.block_txs_encode_size_limit < u64::MAX;
    let need_da_size = limits.tx_da_size_limit < u64::MAX || limits.block_da_size_limit < u64::MAX;

    for (index, tx) in txs.into_iter().take(stop_at.unwrap_or(usize::MAX)).enumerate() {
        if inspect_from == Some(index) {
            executor.evm_mut().set_inspector_enabled(true);
        }
        let (tx_env, recovered) = tx.into_parts();
        let need_tx_da = need_da_size && !recovered.tx().is_deposit();
        let (tx_size, da_size) = if let Some(raw) = raw_transactions.as_deref_mut() {
            let encoded = recovered.tx().encoded_2718();
            let tx_size = if need_encode_size { encoded.len() as u64 } else { 0 };
            let da_size =
                if need_tx_da { op_alloy_flz::tx_estimated_size_fjord_bytes(&encoded) } else { 0 };
            raw.push(encoded);
            (tx_size, da_size)
        } else if need_tx_da {
            let encoded = recovered.tx().encoded_2718();
            let tx_size = if need_encode_size { encoded.len() as u64 } else { 0 };
            let da_size = op_alloy_flz::tx_estimated_size_fjord_bytes(&encoded);
            (tx_size, da_size)
        } else if need_encode_size {
            (recovered.tx().encode_2718_len() as u64, 0)
        } else {
            (0, 0)
        };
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

    let accessed_block_hashes = evm.get_accessed_block_hashes();
    let mut accessed = accessed_buckets.borrow_mut();
    accessed.extend(evm.get_accessed_bucket_ids());
    let accessed_bucket_ids = accessed.iter().copied().collect();
    drop(accessed);
    Ok(Executed {
        receipts,
        gas_used,
        accessed_bucket_ids,
        accessed_block_hashes,
        inspector: evm.into_inner().inspector,
    })
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use alloy_consensus::{transaction::Recovered, Header, Signed, TxLegacy};
    use alloy_primitives::{address, Address, Bytes, Signature, TxKind, B256, U256};
    use mega_evm::{
        test_utils::{BytecodeBuilder, MemoryDatabase},
        ExternalEnvFactory, MegaTxEnvelope, TestExternalEnvs,
    };
    use revm::{
        bytecode::opcode::{ADD, PUSH0, SLOAD, SSTORE},
        context::ContextTr,
        database::State,
        interpreter::{
            CallInputs, CallOutcome, CreateInputs, CreateOutcome, Interpreter, InterpreterTypes,
        },
        primitives::Log,
        Inspector,
    };

    use super::*;
    use crate::derive_block_env_from_header;

    const CALLER: Address = address!("2000000000000000000000000000000000000002");
    const CONTRACT: Address = address!("1000000000000000000000000000000000000001");

    /// Panics if any inspector hook runs, pinning that uninspected execution stays on
    /// `ExecuteEvm::transact` rather than dispatching through `InspectEvm`.
    struct ForbidInspector;

    impl<CTX: ContextTr, INTR: InterpreterTypes> Inspector<CTX, INTR> for ForbidInspector {
        fn initialize_interp(&mut self, _interp: &mut Interpreter<INTR>, _context: &mut CTX) {
            panic!("inspector hook initialize_interp must not run when inspect is disabled");
        }

        fn step(&mut self, _interp: &mut Interpreter<INTR>, _context: &mut CTX) {
            panic!("inspector hook step must not run when inspect is disabled");
        }

        fn step_end(&mut self, _interp: &mut Interpreter<INTR>, _context: &mut CTX) {
            panic!("inspector hook step_end must not run when inspect is disabled");
        }

        fn log(&mut self, _context: &mut CTX, _log: Log) {
            panic!("inspector hook log must not run when inspect is disabled");
        }

        fn call(&mut self, _context: &mut CTX, _inputs: &mut CallInputs) -> Option<CallOutcome> {
            panic!("inspector hook call must not run when inspect is disabled");
        }

        fn call_end(
            &mut self,
            _context: &mut CTX,
            _inputs: &CallInputs,
            _outcome: &mut CallOutcome,
        ) {
            panic!("inspector hook call_end must not run when inspect is disabled");
        }

        fn create(
            &mut self,
            _context: &mut CTX,
            _inputs: &mut CreateInputs,
        ) -> Option<CreateOutcome> {
            panic!("inspector hook create must not run when inspect is disabled");
        }

        fn create_end(
            &mut self,
            _context: &mut CTX,
            _inputs: &CreateInputs,
            _outcome: &mut CreateOutcome,
        ) {
            panic!("inspector hook create_end must not run when inspect is disabled");
        }
    }

    #[test]
    fn test_execute_block_with_no_inspect_from_keeps_inspector_disabled() {
        let chain = ChainConfig::from_chain_id(1337);
        let header = Header {
            parent_hash: B256::repeat_byte(0x11),
            beneficiary: address!("4200000000000000000000000000000000000011"),
            number: 1_000,
            gas_limit: 30_000_000,
            timestamp: 1_800_000_000,
            mix_hash: B256::repeat_byte(0x22),
            base_fee_per_gas: Some(1_000_000),
            extra_data: Bytes::from_static(&[0, 0, 0, 0, 8, 0, 0, 0, 2]),
            parent_beacon_block_root: Some(B256::repeat_byte(0x33)),
            ..Default::default()
        };
        let env = derive_block_env_from_header(&header, &chain).unwrap();

        let code = BytecodeBuilder::default()
            .append(PUSH0)
            .append(SLOAD)
            .push_number(1u8)
            .append(ADD)
            .append(PUSH0)
            .append(SSTORE)
            .stop()
            .build();
        let mut db = MemoryDatabase::default();
        db.set_account_code(CONTRACT, code);
        db.set_account_balance(CALLER, U256::from(10u128.pow(18)));
        let mut state = State::builder().with_database(db).with_bundle_update().build();

        let txs: Vec<_> = (0..2)
            .map(|nonce| {
                let tx = TxLegacy {
                    chain_id: Some(chain.chain_id),
                    nonce,
                    gas_price: 2_000_000,
                    gas_limit: 1_000_000,
                    to: TxKind::Call(CONTRACT),
                    value: U256::ZERO,
                    input: Bytes::new(),
                };
                let signed =
                    Signed::new_unchecked(tx, Signature::test_signature(), Default::default());
                Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), CALLER)
            })
            .collect();

        let ext_envs = TestExternalEnvs::<Infallible>::new().external_envs(env.number);
        let executed = execute_block(
            &env,
            &chain,
            &mut state,
            ext_envs,
            &txs,
            None,
            None,
            ForbidInspector,
            None,
            None,
        )
        .unwrap();

        assert_eq!(executed.receipts.len(), 2);
        assert!(executed.receipts.iter().all(TxReceipt::status));
    }

    #[test]
    fn test_recording_salt_env_records_successful_lookups_only() {
        #[derive(Debug, Clone)]
        struct StubSaltEnv {
            fail_bucket: BucketId,
        }

        impl SaltEnv for StubSaltEnv {
            type Error = &'static str;

            fn get_bucket_capacity(&self, bucket_id: BucketId) -> Result<u64, Self::Error> {
                if bucket_id == self.fail_bucket {
                    Err("bucket missing")
                } else {
                    Ok(mega_evm::MIN_BUCKET_SIZE as u64 * (u64::from(bucket_id) + 1))
                }
            }

            fn bucket_id_for_account(account: Address) -> BucketId {
                u32::from(account.0[19])
            }

            fn bucket_id_for_slot(_address: Address, key: U256) -> BucketId {
                key.to::<u32>()
            }
        }

        let env = RecordingSaltEnv::new(StubSaltEnv { fail_bucket: 99 });
        let handle = env.accessed_handle();
        let cloned = env.clone();

        assert_eq!(env.inner().fail_bucket, 99);
        assert_eq!(RecordingSaltEnv::<StubSaltEnv>::bucket_id_for_account(CALLER), 2);
        assert_eq!(
            RecordingSaltEnv::<StubSaltEnv>::bucket_id_for_slot(CONTRACT, U256::from(17)),
            17
        );

        // Record out of order with duplicates and one failing lookup.
        assert_eq!(env.get_bucket_capacity(20).unwrap(), mega_evm::MIN_BUCKET_SIZE as u64 * 21);
        assert_eq!(cloned.get_bucket_capacity(5).unwrap(), mega_evm::MIN_BUCKET_SIZE as u64 * 6);
        assert_eq!(env.get_bucket_capacity(20).unwrap(), mega_evm::MIN_BUCKET_SIZE as u64 * 21);
        assert_eq!(env.get_bucket_capacity(99), Err("bucket missing"));

        assert_eq!(env.accessed_bucket_ids(), alloc::vec![5, 20]);
        assert_eq!(cloned.accessed_bucket_ids(), alloc::vec![5, 20]);
        assert_eq!(handle.borrow().iter().copied().collect::<Vec<_>>(), alloc::vec![5, 20]);

        assert_eq!(env.take_accessed_bucket_ids(), alloc::vec![5, 20]);
        assert!(env.accessed_bucket_ids().is_empty());
        assert!(handle.borrow().is_empty());

        let inner = env.into_inner();
        assert_eq!(inner.fail_bucket, 99);
    }
}
