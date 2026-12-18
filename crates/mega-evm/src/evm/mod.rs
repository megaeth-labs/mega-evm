//! EVM implementation for the `MegaETH` chain.
//!
//! This module provides the core EVM implementation specifically tailored for the `MegaETH`
//! chain, built on top of the Optimism EVM (`op-revm`) with MegaETH-specific customizations
//! and optimizations.
//!
//! # Architecture
//!
//! The EVM implementation consists of two main components:
//!
//! 1. **`EvmFactory`**: Factory for creating EVM instances with `MegaETH` specifications
//! 2. **`Evm`**: The main EVM instance that wraps the Optimism EVM with `MegaETH` customizations
//!
//! # EVM Specifications
//!
//! `MegaETH` supports multiple EVM specifications:
//!
//! - **`EQUIVALENCE`**: Maintains equivalence with Optimism Isthmus EVM
//! - **`MINI_REX`**: Enhanced version with quadratic LOG costs and disabled SELFDESTRUCT
//! - **`REX`**: Fixes `MiniRex` call opcode inconsistencies and refines storage gas
//! - **`REX1`**: Resets compute gas limits between transactions
//! - **`REX2`**: Re-enables SELFDESTRUCT with EIP-6780 semantics
//! - **`REX3`**: Increases oracle gas limit to 20M, moves oracle detention to SLOAD-based, tracks
//!   keyless deploy compute gas
//! - **`REX4`**: Per-call-frame resource budgets, relative gas detention, storage gas stipend,
//!   `MegaAccessControl` and `MegaLimitControl` system contracts

mod context;
mod execution;
mod factory;
mod host;
mod inspect_instructions;
mod instructions;
mod interfaces;
mod limit;
mod precompiles;
mod result;
mod spec;
mod state;

#[cfg(not(feature = "std"))]
use alloc as std;
use core::cell::RefCell;
use std::{collections::BTreeMap, rc::Rc, vec::Vec};

use alloy_primitives::{Address, B256};
pub use context::*;
pub use execution::*;
pub use factory::*;
pub use host::*;
pub use instructions::*;
#[allow(unused_imports, unreachable_pub)]
pub use interfaces::*;
pub use limit::*;
pub use precompiles::*;
pub use result::*;
pub use spec::*;
pub use state::*;

use alloy_evm::{
    precompiles::{DynPrecompile, PrecompilesMap},
    Database,
};
use revm::{
    context::{BlockEnv, CfgEnv, ContextTr, JournalTr, LocalContextTr},
    handler::{EthFrame, EvmTr},
    inspector::NoOpInspector,
    interpreter::interpreter::EthInterpreter,
    primitives::HashMap,
    ExecuteEvm, InspectEvm, Inspector, Journal,
};

use crate::{
    sandbox::SandboxInspector, BucketId, EmptyExternalEnv, ExternalEnvTypes, LimitUsage,
    MegaTransaction,
};

/// The main EVM implementation for the `MegaETH` chain.
///
/// This struct wraps the underlying Optimism EVM (`OpEvm`) with `MegaETH`-specific customizations
/// and optimizations. It provides access to enhanced security features, increased limits, and
/// block environment access tracking capabilities.
///
/// # Type Parameters
///
/// - `DB`: The database type implementing [`Database`]
/// - `INSP`: The inspector type implementing [`Inspector`]
/// - `Oracle`: The `external_envs` type implementing [`ExternalEnvs`]
///
/// # Implementation Details
///
/// The EVM uses delegation to efficiently wrap the underlying Optimism EVM while providing
/// `MegaETH`-specific customizations through the configured context, instructions, and precompiles.
///
/// # Execution entry points and the journal
///
/// A call that fails with an error leaves none of its writes behind, whichever entry point ran
/// it: the handler reverts them, including a transaction's nonce bump and fee and the writes of
/// frames that completed before the error. Every entry point that finalizes the journal on
/// success ([`execute_transaction`](Self::execute_transaction), `transact`, `replay`, `inspect_tx`,
/// `inspect`, the `_commit` variants and the system calls that return state) finalizes it on an
/// error too, so the next call starts from an empty journal. The `_one` entry points leave the
/// journal to the caller on both outcomes, so earlier calls it holds survive a failed one.
///
/// One write is outside the journal: before `REX5`, a keyless deployment merges its sandbox state
/// straight into the journal's state map, which keeps an outer revert from undoing it on those
/// frozen specs. A failed call cannot revert that merge either. The finalizing entry points drop
/// it with the rest of the journal, but a `_one` caller keeps it until it finalizes.
///
/// This holds for the methods of the traits `MegaEvm` implements. The traits it does not
/// implement, such as `SystemCallCommitEvm` and `InspectSystemCallEvm`, are reachable through
/// [`Deref`](core::ops::Deref) on the inner revm `Evm`, but they run revm's handler rather than
/// `MegaETH`'s and are not entry points of this EVM.
#[allow(missing_debug_implementations)]
#[allow(clippy::type_complexity)]
pub struct MegaEvm<DB: Database, INSP, ExtEnvTypes: ExternalEnvTypes> {
    inner: revm::context::Evm<
        MegaContext<DB, ExtEnvTypes>,
        INSP,
        MegaInstructions<DB, ExtEnvTypes>,
        PrecompilesMap,
        EthFrame<EthInterpreter>,
    >,
    /// Whether to enable the inspector at runtime.
    inspect: bool,
    /// `MegaSpecId`-typed view of the context's configuration.
    ///
    /// The context stores `CfgEnv<OpSpecId>` (revm's shape) plus the `MegaSpecId` separately,
    /// while `alloy_evm::Evm::cfg_env` must hand out a `&CfgEnv<Self::Spec>`. This mirrors how
    /// `alloy-op-evm` keeps its own `cfg` copy on the EVM struct.
    ///
    /// This is a snapshot taken at construction. Mutating the live configuration afterwards —
    /// reachable through the mutable deref to the inner EVM, e.g. `ctx.modify_cfg` — desyncs
    /// this view from what execution actually uses. The supported way to change configuration
    /// is to rebuild the EVM from a reconfigured context.
    mega_cfg: CfgEnv<spec::MegaSpecId>,
}

impl<DB: Database, INSP, ExtEnvs: ExternalEnvTypes> core::fmt::Debug
    for MegaEvm<DB, INSP, ExtEnvs>
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MegaethEvm").field("inspect", &self.inspect).finish_non_exhaustive()
    }
}

impl<DB: Database, INSP, ExtEnvs: ExternalEnvTypes> core::ops::Deref
    for MegaEvm<DB, INSP, ExtEnvs>
{
    type Target = revm::context::Evm<
        MegaContext<DB, ExtEnvs>,
        INSP,
        MegaInstructions<DB, ExtEnvs>,
        PrecompilesMap,
        EthFrame<EthInterpreter>,
    >;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<DB: Database, INSP, ExtEnvs: ExternalEnvTypes> core::ops::DerefMut
    for MegaEvm<DB, INSP, ExtEnvs>
{
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl<DB: Database, ExtEnvs: ExternalEnvTypes> MegaEvm<DB, NoOpInspector, ExtEnvs> {
    /// Creates a new `MegaETH` EVM instance.
    ///
    /// # Parameters
    ///
    /// - `context`: The `MegaETH` context containing database, configuration, and `external_envs`
    /// - `inspect`: The inspector to use for debugging and monitoring
    ///
    /// # Returns
    ///
    /// A new `Evm` instance configured with the provided context and inspector.
    pub fn new(mut context: MegaContext<DB, ExtEnvs>) -> Self {
        // Settle EIP-8037 here as well as before each transaction, so the snapshot taken below and
        // everything read back through it describe the configuration transactions will actually
        // run with. See `context::force_amsterdam_eip8037_off` for why the flag is not a caller's
        // to set.
        self::context::force_amsterdam_eip8037_off(&mut context.inner.cfg);

        let spec = context.mega_spec();
        let mega_cfg = context.cfg().clone().into_megaeth_cfg(spec);
        Self {
            mega_cfg,
            inner: revm::context::Evm::new_with_inspector(
                context,
                NoOpInspector,
                MegaInstructions::new(spec),
                PrecompilesMap::from_static(MegaPrecompiles::new_with_spec(spec).precompiles()),
            ),
            inspect: false,
        }
    }
}

impl<DB: Database, INSP, ExtEnvs: ExternalEnvTypes> MegaEvm<DB, INSP, ExtEnvs> {
    /// Creates a new `MegaETH` EVM instance with the given inspector enabled at runtime.
    ///
    /// # Parameters
    ///
    /// - `inspector`: The new inspector to use for debugging and monitoring
    ///
    /// # Returns
    ///
    /// A new `Evm` instance with the specified inspector enabled.
    pub fn with_inspector<I>(self, inspector: I) -> MegaEvm<DB, I, ExtEnvs> {
        let mega_cfg = self.mega_cfg;
        let inner = revm::context::Evm::new_with_inspector(
            self.inner.ctx,
            inspector,
            self.inner.instruction,
            self.inner.precompiles,
        );
        MegaEvm { inner, inspect: true, mega_cfg }
    }

    /// Creates a new `MegaETH` EVM instance with the inspector disabled at runtime.
    ///
    /// # Returns
    ///
    /// A new `Evm` instance with the inspector disabled.
    pub fn without_inspector(self) -> MegaEvm<DB, NoOpInspector, ExtEnvs> {
        let mega_cfg = self.mega_cfg;
        let inner = revm::context::Evm::new_with_inspector(
            self.inner.ctx,
            NoOpInspector,
            self.inner.instruction,
            self.inner.precompiles,
        );
        MegaEvm { inner, inspect: false, mega_cfg }
    }

    /// Sets the transaction runtime limits for the EVM.
    pub fn with_tx_runtime_limits(self, tx_limits: EvmTxRuntimeLimits) -> Self {
        let inner = revm::context::Evm {
            ctx: self.inner.ctx.with_tx_runtime_limits(tx_limits),
            inspector: self.inner.inspector,
            instruction: self.inner.instruction,
            precompiles: self.inner.precompiles,
            frame_stack: self.inner.frame_stack,
        };
        Self { inner, inspect: self.inspect, mega_cfg: self.mega_cfg }
    }

    /// Adds or overrides dynamic precompiles in the EVM.
    ///
    /// # Parameters
    ///
    /// - `dyn_precompiles`: The dynamic precompiles to add to the EVM, overriding the existing
    ///   precompiles if they already exist.
    ///
    /// # Returns
    ///
    /// A new `Evm` instance with the dynamic precompiles added.
    fn with_dyn_precompiles(self, dyn_precompiles: HashMap<Address, DynPrecompile>) -> Self {
        let mut precompiles = self.inner.precompiles;
        // Apply the dynamic precompiles to the precompiles map. If the precompile already exists,
        // it will be overridden with the dynamic precompile.
        for (address, dyn_precompile) in dyn_precompiles {
            precompiles.apply_precompile(&address, move |_| Some(dyn_precompile));
        }
        let inner = revm::context::Evm {
            ctx: self.inner.ctx,
            inspector: self.inner.inspector,
            instruction: self.inner.instruction,
            precompiles,
            frame_stack: self.inner.frame_stack,
        };
        Self { inner, inspect: self.inspect, mega_cfg: self.mega_cfg }
    }
}

impl<DB: Database, INSP, ExtEnvs: ExternalEnvTypes> MegaEvm<DB, INSP, ExtEnvs> {
    /// Attaches a hook for nested sandbox execution on every spec.
    ///
    /// Forwards to [`MegaContext::set_keyless_sandbox_hook`]. The hook must
    /// implement [`SandboxInspector`] for both this EVM's `ExtEnvs` and
    /// [`EmptyExternalEnv`]. Use [`Self::clear_keyless_sandbox_hook`] to detach.
    pub fn set_keyless_sandbox_hook<I>(&mut self, hook: Rc<RefCell<I>>)
    where
        I: SandboxInspector<ExtEnvs> + SandboxInspector<EmptyExternalEnv> + 'static,
    {
        self.inner.ctx.set_keyless_sandbox_hook(hook);
    }

    /// Detaches any sandbox hook from both env-type slots.
    ///
    /// Forwards to [`MegaContext::clear_keyless_sandbox_hook`].
    pub fn clear_keyless_sandbox_hook(&mut self) {
        self.inner.ctx.clear_keyless_sandbox_hook();
    }

    /// Sets the system address for the current block; forwards to
    /// [`MegaContext::set_system_address`].
    pub fn set_system_address(&mut self, address: Address) {
        self.inner.ctx.set_system_address(address);
    }

    /// Provides a reference to the `MegaSpecId`-typed configuration environment.
    ///
    /// This is the `MegaEvm`-owned copy of the configuration, carrying the `MegaSpecId` the
    /// EVM was built with; the context's own `CfgEnv` is typed by the underlying `OpSpecId`.
    ///
    /// The copy is a construction-time snapshot: do not mutate the context's configuration
    /// after building the EVM (rebuild it instead), or this view diverges from what execution
    /// uses.
    #[inline]
    pub fn cfg_env_ref(&self) -> &CfgEnv<spec::MegaSpecId> {
        &self.mega_cfg
    }

    /// Provides a reference to the block environment.
    ///
    /// The block environment contains information about the current block being processed,
    /// including block number, timestamp, gas limit, and other block-specific data.
    #[inline]
    pub fn block_env_ref(&self) -> &BlockEnv {
        &self.ctx_ref().block
    }

    /// Provides a mutable reference to the block environment.
    ///
    /// This allows modification of block environment data during EVM execution,
    /// which is useful for testing and simulation scenarios.
    #[inline]
    pub fn block_env_mut(&mut self) -> &mut BlockEnv {
        &mut self.ctx().block
    }

    /// Provides a reference to the journaled state.
    ///
    /// The journaled state tracks all state changes during transaction execution,
    /// enabling rollback capabilities and state management.
    #[inline]
    pub fn journaled_state(&self) -> &Journal<DB> {
        &self.ctx_ref().journaled_state
    }

    /// Provides a mutable reference to the journaled state.
    ///
    /// This allows direct manipulation of the journaled state for advanced
    /// use cases and testing scenarios.
    #[inline]
    pub fn journaled_state_mut(&mut self) -> &mut Journal<DB> {
        &mut self.ctx().journaled_state
    }

    /// Consumes self and returns the journaled state.
    ///
    /// This is useful when you need to extract the final state after EVM execution
    /// and no longer need the EVM instance.
    #[inline]
    #[deprecated(note = "Use `into_inner` instead")]
    pub fn into_journaled_state(self) -> Journal<DB> {
        self.inner.ctx.inner.journaled_state
    }

    /// Consumes the `MegaEvm` instance and returns the inner EVM.
    ///
    /// This method is typically used after EVM execution when you need to access
    /// the underlying EVM components and no longer require the `MegaEvm` wrapper.
    #[inline]
    #[allow(clippy::type_complexity)]
    pub fn into_inner(
        self,
    ) -> revm::context::Evm<
        MegaContext<DB, ExtEnvs>,
        INSP,
        MegaInstructions<DB, ExtEnvs>,
        PrecompilesMap,
        EthFrame<EthInterpreter>,
    > {
        self.inner
    }
}

impl<DB, INSP, ExtEnvs> MegaEvm<DB, INSP, ExtEnvs>
where
    DB: Database,
    INSP: Inspector<MegaContext<DB, ExtEnvs>>,
    ExtEnvs: ExternalEnvTypes,
{
    /// Execute a transaction and return the outcome. If the inspector is set, it will be used to
    /// inspect the transaction.
    /// Users can use [`MegaEvm::with_inspector`] to set up a custom inspector.
    /// Users can use [`MegaEvm::without_inspector`] to disable the inspector.
    ///
    /// # Parameters
    ///
    /// - `tx`: The transaction to execute
    ///
    /// # Returns
    ///
    /// The outcome of the transaction.
    pub fn execute_transaction(
        &mut self,
        tx: MegaTransaction,
    ) -> Result<MegaTransactionOutcome, EVMError<DB::Error, MegaTransactionError>> {
        let result_and_state = if self.inspect {
            InspectEvm::inspect_tx(self, tx)?
        } else {
            ExecuteEvm::transact(self, tx)?
        };
        let additional_limit = self.ctx().additional_limit.borrow();
        let LimitUsage { data_size, kv_updates, compute_gas, state_growth } =
            additional_limit.get_usage();
        Ok(MegaTransactionOutcome {
            result_and_state,
            data_size,
            kv_updates,
            compute_gas_used: compute_gas,
            state_growth_used: state_growth,
        })
    }

    /// Clears the entire journal and transaction execution context after a caught panic.
    ///
    /// Use this before reusing the EVM when a panic unwinds out of
    /// [`MegaEvm::execute_transaction`]. A panic skips the normal cleanup and leaves state writes,
    /// loaded accounts, logs, shared memory, cached L1 cost, frames and `MegaETH` resource
    /// trackers behind. The inherited compute gas cap is restored to the value left by the last
    /// completed run, including a run that returned an error.
    ///
    /// This resets the whole journal, as [`ExecuteEvm::finalize`] does. Earlier transactions
    /// accumulated through [`ExecuteEvm::transact_one`] or [`ExecuteEvm::transact_many`] without
    /// finalizing are discarded too. To preserve earlier transactions, execute them through
    /// `execute_transaction` and commit their returned state before starting the next one.
    ///
    /// A call that returns an error needs no discard: it leaves none of its writes behind, and
    /// the entry points that finalize the journal also finalize it on an error (see [`MegaEvm`]).
    /// Calling this after such an error still resets the whole journal, which only matters to a
    /// caller of the `_one` entry points. Calling it twice has the same effect as calling it
    /// once.
    ///
    /// The inspector and the database, including its caches and previously committed state, are
    /// untouched. So is the SALT bucket-multiplier cache: it keeps the panicked transaction's
    /// bucket lookups as it keeps those of a transaction that ran but was not committed, which
    /// changes no result because the multipliers are fixed for the block, and the accessed
    /// bucket ids it reports include them. Oracle hints already delivered to the oracle
    /// environment cannot be recalled. A panic during database commit is outside this method's
    /// recovery contract.
    pub fn discard_tx(&mut self) {
        let ctx = &mut self.inner.ctx;
        // `finalize` is the whole journal reset `transact` ends every transaction with: it takes
        // the state map (dropped here, writes and loaded accounts alike), clears the entries, logs,
        // transient storage and warm sets, and restarts the transaction id. Reverting the entries
        // first, as revm's own `catch_error` does, would only change a map that is dropped anyway.
        let _discarded = ctx.journal_mut().finalize();
        // The L1 cost cached for the panicked transaction would be charged to the next one.
        ctx.chain_mut().clear_tx_l1_cost();
        // The shared memory buffer still holds the panicked transaction's expansion, which the
        // next transaction's first frame would start from.
        ctx.local_mut().clear();
        // A database error stashed by a load and never taken by the handler would fail the next
        // transaction.
        *ctx.error() = Ok(());
        ctx.discard_tx();
        // The stack cursor decides whether a frame init is the transaction's first frame; left on
        // the panicked transaction's frame, it would make the next transaction's first frame a
        // child frame.
        self.inner.frame_stack.clear();
    }

    /// Inspect a transaction and return the outcome. The inspector used is the one set up already
    /// in the EVM. Use [`MegaEvm::with_inspector`] to set up a custom inspector.
    ///
    /// # Parameters
    ///
    /// - `tx`: The transaction to inspect
    ///
    /// # Returns
    ///
    /// The outcome of the transaction.
    #[deprecated(
        since = "1.0.2",
        note = "Use `MegaEvm::execute_transaction` instead, which will automatically use the inspector if it is set up"
    )]
    pub fn inspect_transaction(
        &mut self,
        tx: MegaTransaction,
    ) -> Result<MegaTransactionOutcome, EVMError<DB::Error, MegaTransactionError>> {
        let result_and_state = InspectEvm::inspect_tx(self, tx)?;
        let additional_limit = self.ctx().additional_limit.borrow();
        let LimitUsage { data_size, kv_updates, compute_gas, state_growth } =
            additional_limit.get_usage();
        Ok(MegaTransactionOutcome {
            result_and_state,
            data_size,
            kv_updates,
            compute_gas_used: compute_gas,
            state_growth_used: state_growth,
        })
    }

    /// Get the bucket IDs used during transaction execution, including any buckets queried by
    /// nested `KeylessDeploy` sandboxes that shared this EVM's `SaltEnv` (`REX4+`).
    ///
    /// # Returns
    ///
    /// Returns the deduplicated bucket IDs used during transaction execution.
    pub fn get_accessed_bucket_ids(&self) -> Vec<BucketId> {
        self.ctx_ref().dynamic_storage_gas_cost.borrow().get_bucket_ids()
    }
}

impl<DB: Database + BlockHashes, INSP, ExtEnvs: ExternalEnvTypes> MegaEvm<DB, INSP, ExtEnvs> {
    /// Get the block hashes used during transaction execution.
    ///
    /// # Returns
    ///
    /// Returns the block hashes used during transaction execution.
    pub fn get_accessed_block_hashes(&self) -> BTreeMap<u64, B256> {
        self.db_ref().get_accessed_block_hashes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_utils::MemoryDatabase, EmptyExternalEnv};
    use alloy_primitives::{address, Bytes, U256};
    use revm::{
        context::{
            result::{ExecResultAndState, ExecutionResult},
            ContextSetters, TxEnv,
        },
        database::State,
        inspector::NoOpInspector,
        state::EvmState,
        ExecuteCommitEvm, ExecuteEvm, InspectEvm, SystemCallEvm,
    };

    const CALLER: Address = address!("4000000000000000000000000000000000000001");
    const CALLEE: Address = address!("5000000000000000000000000000000000000001");

    fn configure_context<DB: Database>(db: DB) -> MegaContext<DB, EmptyExternalEnv> {
        let mut context = MegaContext::new(db, MegaSpecId::REX4);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        context
    }

    fn tx_env() -> TxEnv {
        TxEnv {
            caller: CALLER,
            gas_limit: 100_000,
            kind: alloy_primitives::TxKind::Call(CALLEE),
            value: U256::ZERO,
            data: Bytes::new(),
            ..Default::default()
        }
    }

    fn mega_tx() -> MegaTransaction {
        let mut tx = crate::MegaTransaction(op_revm::OpTransaction::new(tx_env()));
        tx.enveloped_tx = Some(Bytes::new());
        tx
    }

    /// Trait-plumbing smoke test for the `EvmTr` / `InspectorEvmTr` accessors.
    ///
    /// These are pure field projections required by revm 40's traits — every tuple element has a
    /// distinct type, so a miswired projection would not compile. There is no logic to get wrong;
    /// this pins only that each projection is wired and callable, so the surface stays exercised.
    #[test]
    fn test_evm_trait_accessors_project_the_context() {
        use revm::{handler::EvmTr, inspector::InspectorEvmTr};

        let mut db = MemoryDatabase::default();
        let mut evm = MegaEvm::new(configure_context(&mut db)).with_inspector(NoOpInspector);
        let chain_id = evm.ctx_ref().cfg.chain_id;

        let (ctx, _instructions, _precompiles, _frames) = evm.all();
        assert_eq!(ctx.cfg.chain_id, chain_id);
        let (ctx, _instructions, _precompiles, _frames) = evm.all_mut();
        assert_eq!(ctx.cfg.chain_id, chain_id);
        let (ctx, _instructions) = evm.ctx_instructions();
        assert_eq!(ctx.cfg.chain_id, chain_id);
        let (ctx, _precompiles) = evm.ctx_precompiles();
        assert_eq!(ctx.cfg.chain_id, chain_id);

        let (ctx, _instructions, _precompiles, _frames, _inspector) = evm.all_inspector();
        assert_eq!(ctx.cfg.chain_id, chain_id);
        let (ctx, _instructions, _precompiles, _frames, _inspector) = evm.all_mut_inspector();
        assert_eq!(ctx.cfg.chain_id, chain_id);

        // The handler's `Default` belongs to the same required-surface family.
        let _handler: crate::MegaHandler<(), (), ()> = Default::default();
    }

    #[test]
    fn test_mega_evm_builder_chain_produces_working_evm() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let context = configure_context(&mut db);
        let evm = MegaEvm::new(context);

        let limits = EvmTxRuntimeLimits::no_limits().with_tx_compute_gas_limit(777);
        let evm = evm.with_tx_runtime_limits(limits);
        assert_eq!(evm.ctx_ref().additional_limit.borrow().limits.tx_compute_gas_limit, 777);

        let evm = evm.with_dyn_precompiles(HashMap::default());
        let evm = evm.with_inspector(NoOpInspector);
        let evm = evm.without_inspector();

        let inner = evm.into_inner();
        assert_eq!(inner.ctx.block.gas_limit, u64::MAX);
    }

    #[test]
    fn test_alloy_evm_interface_methods_execute_transactions() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));

        assert_eq!(alloy_evm::Evm::chain_id(&evm), evm.ctx_ref().cfg.chain_id);
        assert_eq!(alloy_evm::Evm::block(&evm).gas_limit, evm.ctx_ref().block.gas_limit);

        alloy_evm::Evm::set_inspector_enabled(&mut evm, true);
        assert!(evm.inspect);
        let (_db_ref, _inspector, _precompiles) = alloy_evm::Evm::components(&evm);
        let (_db_ref_mut, _inspector_mut, _precompiles_mut) =
            alloy_evm::Evm::components_mut(&mut evm);

        let result = alloy_evm::Evm::transact_raw(&mut evm, mega_tx()).unwrap();
        assert!(result.result.is_success());

        let system_call =
            alloy_evm::Evm::transact_system_call(&mut evm, CALLER, CALLEE, Bytes::new()).unwrap();
        assert!(system_call.result.is_success());

        let (_db_back, evm_env) = alloy_evm::Evm::finish(evm);
        assert_eq!(evm_env.cfg_env.spec, MegaSpecId::REX4);
    }

    #[test]
    fn test_revm_execute_one_finalize_commit_works() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));
        let block = revm::context::BlockEnv { gas_limit: 222_222, ..Default::default() };
        ExecuteEvm::set_block(&mut evm, block);
        assert_eq!(evm.block_env_ref().gas_limit, 222_222);

        let one: ExecutionResult<MegaHaltReason> =
            ExecuteEvm::transact_one(&mut evm, mega_tx()).unwrap();
        assert!(one.is_success());
        let state = ExecuteEvm::finalize(&mut evm);
        ExecuteCommitEvm::commit(&mut evm, state);
    }

    #[test]
    fn test_revm_replay_works() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));
        evm.ctx().set_tx(mega_tx());
        let replay: ExecResultAndState<ExecutionResult<MegaHaltReason>, EvmState> =
            ExecuteEvm::replay(&mut evm).unwrap();
        assert!(replay.result.is_success());
    }

    #[test]
    fn test_revm_inspect_one_tx_works() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));
        InspectEvm::set_inspector(&mut evm, NoOpInspector);
        let inspected: ExecutionResult<MegaHaltReason> =
            InspectEvm::inspect_one_tx(&mut evm, mega_tx()).unwrap();
        assert!(inspected.is_success());
    }

    #[test]
    fn test_revm_system_call_with_caller_works() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));
        let system_call: ExecutionResult<MegaHaltReason> =
            SystemCallEvm::system_call_one_with_caller(&mut evm, CALLER, CALLEE, Bytes::new())
                .unwrap();
        assert!(system_call.is_success());
    }

    /// Regression for T12: pre-block system calls must not enter `post_execution` /
    /// `operator_fee_refund`. A default `L1BlockInfo` (operator fee scalars `None`) is the
    /// factory path used by block executors; under Isthmus, incorrectly calling refund panics
    /// with `Missing operator fee scalar for isthmus L1 Block`. Frozen pre-migration and
    /// revm-handler 20 skip post-execution for system calls entirely — gas outcome is the
    /// execution gas only (no fee reimbursement side-effects).
    #[test]
    fn test_system_call_default_chain_skips_operator_fee_refund() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        // Deliberately use MegaContext::new without setting operator_fee_* — factory default.
        let mut evm = MegaEvm::new(MegaContext::new(&mut db, MegaSpecId::REX5));
        assert!(
            evm.ctx_ref().chain().operator_fee_scalar.is_none(),
            "test setup requires default L1BlockInfo without operator fee scalars"
        );

        let system_call: ExecutionResult<MegaHaltReason> =
            SystemCallEvm::system_call_one_with_caller(&mut evm, CALLER, CALLEE, Bytes::new())
                .expect("system call must not panic on default L1BlockInfo");
        assert!(system_call.is_success());
        // Empty callee: STOP with no intrinsic charge on the system-call path.
        // Frozen gas is 0 spent (full gas_limit remaining conceptually via ResultGas).
        assert_eq!(
            system_call.gas().total_gas_spent(),
            0,
            "empty system call must report zero gas spent (no post_execution fee path)"
        );
    }

    #[test]
    fn test_transact_system_call_with_gas_limit_uses_passed_value() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));

        let result = evm
            .transact_system_call_with_gas_limit(CALLER, CALLEE, Bytes::new(), 123_456_789)
            .unwrap();
        assert!(result.result.is_success());
        // The custom gas limit must be applied to the underlying tx.
        assert_eq!(evm.inner.ctx.tx.base.gas_limit, 123_456_789);
    }

    #[test]
    fn test_default_system_call_keeps_upstream_30m_gas_limit() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut context = MegaContext::new(&mut db, MegaSpecId::REX5);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        context.block.gas_limit = 100_000_000;
        let mut evm = MegaEvm::new(context);

        // The default system-call entry point must NOT be widened by REX5 — only the
        // explicit `transact_system_call_with_gas_limit` path should pick up the live
        // block budget. This preserves byte-level behavior of EIP-2935 / EIP-4788
        // pre-block calls across all specs.
        SystemCallEvm::system_call_one_with_caller(&mut evm, CALLER, CALLEE, Bytes::new()).unwrap();
        // Literal, not `PRE_REX5_SYSTEM_CALL_GAS_LIMIT`: the default entry overrides
        // upstream's drifted constant with MegaETH's frozen 30M, and this assertion
        // pins that value itself. If the constant is ever changed, this test should
        // fail loudly rather than be auto-aligned by comparing against it.
        assert_eq!(evm.inner.ctx.tx.base.gas_limit, 30_000_000);
    }

    #[test]
    fn test_mega_evm_exposes_state_wrapper_block_hashes() {
        let mut db = MemoryDatabase::default();
        let mut state = State::builder().with_database(&mut db).build();
        state.block_hashes.insert(7, B256::from([7_u8; 32]));

        let evm = MegaEvm::new(configure_context(&mut state));
        assert_eq!(evm.get_accessed_block_hashes().get(&7), Some(&B256::from([7_u8; 32])));
    }

    #[test]
    fn test_convenience_execution_methods_work() {
        let mut db = MemoryDatabase::default()
            .account_balance(CALLER, U256::from(1_000_000))
            .account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db)).with_inspector(NoOpInspector);

        let executed = evm.execute_transaction(mega_tx()).unwrap();
        assert!(executed.result.is_success());

        #[allow(deprecated)]
        let inspected = evm.inspect_transaction(mega_tx()).unwrap();
        assert!(inspected.result.is_success());
    }

    #[test]
    fn test_execute_transaction_fails_with_insufficient_balance() {
        let mut db = MemoryDatabase::default().account_code(CALLEE, Bytes::new());
        let mut evm = MegaEvm::new(configure_context(&mut db));

        let mut tx = crate::MegaTransaction(op_revm::OpTransaction::new(TxEnv {
            caller: CALLER,
            gas_limit: 100_000,
            kind: alloy_primitives::TxKind::Call(CALLEE),
            value: U256::from(1_000_000),
            data: Bytes::new(),
            ..Default::default()
        }));
        tx.enveloped_tx = Some(Bytes::new());

        let result = evm.execute_transaction(tx);
        assert!(result.is_err());
    }
}

#[cfg(test)]
mod gate_reuse_tests;
