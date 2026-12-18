use alloy_consensus::{Transaction, TxReceipt};
use alloy_eips::Encodable2718;
use alloy_evm::{block::StateDB, Database, EvmEnv, EvmFactory, FromRecoveredTx, FromTxWithEncoded};
use alloy_op_evm::block::receipt_builder::OpReceiptBuilder;
use alloy_primitives::{Bytes, B256};
use revm::{database::State, inspector::NoOpInspector, Inspector};

use super::executor::block_number;
use crate::{BlockLimits, ExecutorConfigError, MegaBlockExecutor};

use mega_evm::{MegaEvm, MegaSpecId, MegaTxEnvelope};
use mega_hardforks::MegaHardforks;

/// `MegaETH` block executor factory.
///
/// A factory for creating block executors configured with MegaETH-specific specifications
/// and optimizations. This factory encapsulates the chain specification, EVM factory,
/// and receipt builder needed to create block executors that support `MegaETH` features
/// such as enhanced security measures and increased contract size limits.
///
/// # Generic Parameters
///
/// - `Hardforks`: The hardforks implementing [`MegaHardforks`]
/// - `EvmF`: The EVM factory type implementing [`alloy_evm::EvmFactory`]
/// - `ReceiptBuilder`: The receipt builder implementing [`OpReceiptBuilder`] to build op-stack
///   receipts
///
/// # Implementation Details
///
/// The factory implements [`alloy_evm::block::BlockExecutorFactory`] and constructs each
/// [`MegaBlockExecutor`] from its hardfork schedule and receipt builder. Its own methods build the
/// EVM with the configured EVM factory; the trait's `create_executor` takes the caller's EVM.
///
/// # Usage Example
///
/// ```rust,no_run
/// use alloy_evm::block::BlockExecutor;
/// use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
/// use mega_evm::MegaEvmFactory;
/// use mega_executor::{BlockLimits, MegaBlockExecutionCtx, MegaBlockExecutorFactory};
/// use revm::database::State;
///
/// # fn run(
/// #     hardforks: mega_hardforks::MegaHardforkConfig,
/// #     external_envs: impl mega_evm::ExternalEnvFactory + Clone,
/// #     evm_env: alloy_evm::EvmEnv<mega_evm::MegaSpecId>,
/// #     parent_hash: alloy_primitives::B256,
/// #     parent_beacon_block_root: Option<alloy_primitives::B256>,
/// #     extra_data: alloy_primitives::Bytes,
/// #     db: impl alloy_evm::Database,
/// #     tx: alloy_consensus::transaction::Recovered<mega_evm::MegaTxEnvelope>,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// // Create executor factory
/// let evm_factory = MegaEvmFactory::new().with_external_env_factory(external_envs);
/// let factory =
///     MegaBlockExecutorFactory::new(hardforks, evm_factory, OpAlloyReceiptBuilder::default());
///
/// // Create execution context
/// let limits = BlockLimits::from_spec(evm_env.cfg_env.spec, evm_env.block_env.gas_limit);
/// let ctx = MegaBlockExecutionCtx::new(parent_hash, parent_beacon_block_root, extra_data, limits);
///
/// // Create and use executor
/// let mut state = State::builder().with_database(db).build();
/// let mut executor = factory.create_executor(&mut state, ctx, evm_env);
/// executor.apply_pre_execution_changes()?;
/// executor.execute_transaction(&tx)?;
/// let (evm, result) = executor.finish()?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct MegaBlockExecutorFactory<Hardforks, EvmF, ReceiptBuilder> {
    receipt_builder: ReceiptBuilder,
    hardforks: Hardforks,
    evm_factory: EvmF,
}

impl<Hardforks, EvmF, ReceiptBuilder> MegaBlockExecutorFactory<Hardforks, EvmF, ReceiptBuilder>
where
    ReceiptBuilder: OpReceiptBuilder,
{
    /// Create a new block executor factory.
    ///
    /// # Parameters
    ///
    /// - `hardforks`: The chain's hardfork schedule
    /// - `evm_factory`: The EVM factory for creating EVM instances
    /// - `receipt_builder`: The receipt builder for processing transaction receipts
    ///
    /// # Returns
    ///
    /// A new [`MegaBlockExecutorFactory`] configured with the provided parameters.
    pub fn new(hardforks: Hardforks, evm_factory: EvmF, receipt_builder: ReceiptBuilder) -> Self {
        Self { receipt_builder, hardforks, evm_factory }
    }

    /// Returns a reference to the EVM factory.
    pub fn evm_factory_ref(&self) -> &EvmF {
        &self.evm_factory
    }

    /// Returns a mutable reference to the EVM factory.
    pub fn evm_factory_mut(&mut self) -> &mut EvmF {
        &mut self.evm_factory
    }
}

impl<Hardforks, ExtEnvFactory, ReceiptBuilder>
    MegaBlockExecutorFactory<Hardforks, mega_evm::MegaEvmFactory<ExtEnvFactory>, ReceiptBuilder>
where
    Hardforks: MegaHardforks + Clone,
    ReceiptBuilder: OpReceiptBuilder<Transaction: Transaction + Encodable2718> + Clone,
    mega_evm::MegaTransaction: FromRecoveredTx<ReceiptBuilder::Transaction>,
    ExtEnvFactory: mega_evm::ExternalEnvFactory + Clone,
{
    /// Create a new block executor.
    ///
    /// # Parameters
    ///
    /// - `db`: The database to use for EVM state.
    /// - `evm_env`: The EVM environment, including block and config environments.
    /// - `block_ctx`: The block execution context for tracking access patterns.
    ///
    /// # Returns
    ///
    /// A new `BlockExecutor` instance configured with the provided parameters.
    pub fn create_executor<'a, DB>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
    ) -> MegaBlockExecutor<
        Hardforks,
        MegaEvm<&'a mut State<DB>, NoOpInspector, ExtEnvFactory::EnvTypes>,
        ReceiptBuilder,
    >
    where
        DB: Database + 'a,
    {
        let evm = self.create_block_evm(db, &block_ctx, evm_env);
        MegaBlockExecutor::new(evm, block_ctx, self.hardforks.clone(), self.receipt_builder.clone())
    }

    /// Create a new block executor with an inspector.
    ///
    /// # Parameters
    ///
    /// - `db`: The database to use for EVM state.
    /// - `evm_env`: The EVM environment, including block and config environments.
    /// - `block_ctx`: The block execution context for tracking access patterns.
    /// - `inspector`: The inspector to use for debugging and monitoring.
    ///
    /// # Returns
    ///
    /// A new `BlockExecutor` instance configured with the provided parameters.
    pub fn create_executor_with_inspector<'a, DB, I>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
        inspector: I,
    ) -> MegaBlockExecutor<
        Hardforks,
        MegaEvm<&'a mut State<DB>, I, ExtEnvFactory::EnvTypes>,
        ReceiptBuilder,
    >
    where
        DB: Database + 'a,
        I: Inspector<mega_evm::MegaContext<&'a mut State<DB>, ExtEnvFactory::EnvTypes>> + 'a,
    {
        let evm = self.create_block_evm_with_inspector(db, &block_ctx, evm_env, inspector);
        MegaBlockExecutor::new(evm, block_ctx, self.hardforks.clone(), self.receipt_builder.clone())
    }

    /// [`Self::create_executor`], returning the configuration error of
    /// [`MegaBlockExecutor::try_new`] instead of panicking on it.
    #[allow(clippy::type_complexity)]
    pub fn try_create_executor<'a, DB>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
    ) -> Result<
        MegaBlockExecutor<
            Hardforks,
            MegaEvm<&'a mut State<DB>, NoOpInspector, ExtEnvFactory::EnvTypes>,
            ReceiptBuilder,
        >,
        ExecutorConfigError,
    >
    where
        DB: Database + 'a,
    {
        block_number(evm_env.block_env.number)?;
        let evm = self.create_block_evm(db, &block_ctx, evm_env);
        MegaBlockExecutor::try_new(
            evm,
            block_ctx,
            self.hardforks.clone(),
            self.receipt_builder.clone(),
        )
    }

    /// [`Self::create_executor_with_inspector`], returning the configuration error of
    /// [`MegaBlockExecutor::try_new`] instead of panicking on it.
    #[allow(clippy::type_complexity)]
    pub fn try_create_executor_with_inspector<'a, DB, I>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
        inspector: I,
    ) -> Result<
        MegaBlockExecutor<
            Hardforks,
            MegaEvm<&'a mut State<DB>, I, ExtEnvFactory::EnvTypes>,
            ReceiptBuilder,
        >,
        ExecutorConfigError,
    >
    where
        DB: Database + 'a,
        I: Inspector<mega_evm::MegaContext<&'a mut State<DB>, ExtEnvFactory::EnvTypes>> + 'a,
    {
        block_number(evm_env.block_env.number)?;
        let evm = self.create_block_evm_with_inspector(db, &block_ctx, evm_env, inspector);
        MegaBlockExecutor::try_new(
            evm,
            block_ctx,
            self.hardforks.clone(),
            self.receipt_builder.clone(),
        )
    }

    /// [`Self::create_executor`] without the configuration checks of
    /// [`MegaBlockExecutor::try_new`]; see [`MegaBlockExecutor::new_unchecked`].
    #[cfg(any(test, feature = "test-utils"))]
    pub fn create_executor_unchecked<'a, DB>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
    ) -> MegaBlockExecutor<
        Hardforks,
        MegaEvm<&'a mut State<DB>, NoOpInspector, ExtEnvFactory::EnvTypes>,
        ReceiptBuilder,
    >
    where
        DB: Database + 'a,
    {
        let evm = self.create_block_evm(db, &block_ctx, evm_env);
        MegaBlockExecutor::new_unchecked(
            evm,
            block_ctx,
            self.hardforks.clone(),
            self.receipt_builder.clone(),
        )
    }

    /// [`Self::create_executor_with_inspector`] without the configuration checks of
    /// [`MegaBlockExecutor::try_new`]; see [`MegaBlockExecutor::new_unchecked`].
    #[cfg(any(test, feature = "test-utils"))]
    pub fn create_executor_with_inspector_unchecked<'a, DB, I>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
        inspector: I,
    ) -> MegaBlockExecutor<
        Hardforks,
        MegaEvm<&'a mut State<DB>, I, ExtEnvFactory::EnvTypes>,
        ReceiptBuilder,
    >
    where
        DB: Database + 'a,
        I: Inspector<mega_evm::MegaContext<&'a mut State<DB>, ExtEnvFactory::EnvTypes>> + 'a,
    {
        let evm = self.create_block_evm_with_inspector(db, &block_ctx, evm_env, inspector);
        MegaBlockExecutor::new_unchecked(
            evm,
            block_ctx,
            self.hardforks.clone(),
            self.receipt_builder.clone(),
        )
    }

    fn create_block_evm<'a, DB>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: &MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
    ) -> MegaEvm<&'a mut State<DB>, NoOpInspector, ExtEnvFactory::EnvTypes>
    where
        DB: Database + 'a,
    {
        let runtime_limits = block_ctx.block_limits.to_evm_tx_runtime_limits();
        self.evm_factory.create_evm(db, evm_env).with_tx_runtime_limits(runtime_limits)
    }

    fn create_block_evm_with_inspector<'a, DB, I>(
        &self,
        db: &'a mut State<DB>,
        block_ctx: &MegaBlockExecutionCtx,
        evm_env: EvmEnv<MegaSpecId>,
        inspector: I,
    ) -> MegaEvm<&'a mut State<DB>, I, ExtEnvFactory::EnvTypes>
    where
        DB: Database + 'a,
        I: Inspector<mega_evm::MegaContext<&'a mut State<DB>, ExtEnvFactory::EnvTypes>> + 'a,
    {
        let runtime_limits = block_ctx.block_limits.to_evm_tx_runtime_limits();
        self.evm_factory
            .create_evm_with_inspector(db, evm_env, inspector)
            .with_tx_runtime_limits(runtime_limits)
    }
}

impl<Hardforks, ExtEnvFactory, ReceiptBuilder> alloy_evm::block::BlockExecutorFactory
    for MegaBlockExecutorFactory<Hardforks, mega_evm::MegaEvmFactory<ExtEnvFactory>, ReceiptBuilder>
where
    ReceiptBuilder: OpReceiptBuilder<Transaction = MegaTxEnvelope, Receipt: TxReceipt>,
    MegaTxEnvelope: alloy_consensus::TransactionEnvelope,
    Hardforks: MegaHardforks + Clone,
    ExtEnvFactory: mega_evm::ExternalEnvFactory + Clone,
    mega_evm::MegaTransaction: FromRecoveredTx<ReceiptBuilder::Transaction>
        + FromTxWithEncoded<ReceiptBuilder::Transaction>,
    Self: 'static,
{
    type EvmFactory = mega_evm::MegaEvmFactory<ExtEnvFactory>;
    type TxExecutionResult = crate::BlockTxOutcome<
        crate::TxParts<
            <ReceiptBuilder::Transaction as alloy_consensus::TransactionEnvelope>::TxType,
        >,
    >;
    type ExecutionCtx<'a> = MegaBlockExecutionCtx;
    type Transaction = ReceiptBuilder::Transaction;
    type Receipt = ReceiptBuilder::Receipt;
    type Executor<
        'a,
        DB: StateDB,
        I: Inspector<<Self::EvmFactory as alloy_evm::EvmFactory>::Context<DB>>,
    > = MegaBlockExecutor<
        &'a Hardforks,
        <Self::EvmFactory as alloy_evm::EvmFactory>::Evm<DB, I>,
        &'a ReceiptBuilder,
    >;

    fn evm_factory(&self) -> &Self::EvmFactory {
        self.evm_factory_ref()
    }

    fn create_executor<'a, DB, I>(
        &'a self,
        evm: <Self::EvmFactory as alloy_evm::EvmFactory>::Evm<DB, I>,
        ctx: Self::ExecutionCtx<'a>,
    ) -> Self::Executor<'a, DB, I>
    where
        DB: StateDB,
        I: Inspector<<Self::EvmFactory as alloy_evm::EvmFactory>::Context<DB>>,
    {
        // Synchronize EVM tx runtime limits with the block context's BlockLimits.
        // This mirrors the inherent factory paths above which apply this
        // unconditionally on every spec since introduction. Without this, the
        // trait impl path silently ran against whatever limits the caller did
        // or did not pre-apply via with_tx_runtime_limits, leaving an asymmetry
        // between the inherent and trait construction routes.
        let runtime_limits = ctx.block_limits.to_evm_tx_runtime_limits();
        let evm = evm.with_tx_runtime_limits(runtime_limits);
        MegaBlockExecutor::new(evm, ctx, &self.hardforks, &self.receipt_builder)
    }
}

/// Block execution context for the `MegaETH` chain.
#[derive(Debug, Clone)]
pub struct MegaBlockExecutionCtx {
    /// Parent block hash.
    pub parent_hash: B256,
    /// Parent beacon block root.
    pub parent_beacon_block_root: Option<B256>,
    /// The block's extra data.
    pub extra_data: Bytes,

    /// The block limits.
    pub block_limits: BlockLimits,
}

impl MegaBlockExecutionCtx {
    /// Create a new block execution context with the given limits.
    pub fn new(
        parent_hash: B256,
        parent_beacon_block_root: Option<B256>,
        extra_data: Bytes,
        block_limits: BlockLimits,
    ) -> Self {
        Self { parent_hash, parent_beacon_block_root, extra_data, block_limits }
    }
}
