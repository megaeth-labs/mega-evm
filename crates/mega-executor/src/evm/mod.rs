//! Block execution abstraction for the `MegaETH` EVM.
//!
//! This module provides comprehensive block execution functionality specifically tailored for
//! the `MegaETH` chain, built on top of the Optimism EVM (`op-revm`) with MegaETH-specific
//! customizations and optimizations.
//!
//! # Architecture
//!
//! The block execution system consists of five main components:
//!
//! 1. **[`MegaBlockExecutorFactory`]**: Factory for creating block executors with `MegaETH`
//!    specifications
//! 2. **[`MegaBlockExecutor`]**: The actual executor that processes transactions within a block
//! 3. **[`BlockLimits`]**: Configuration for block-level resource limits
//! 4. **[`BlockLimiter`]**: Stateful tracker that enforces limits and accumulates resource usage
//! 5. **[`MegaBlockExecutionCtx`]**: Context for block execution including parent hash and limits
//!
//! # Pre-Block State Changes and Witness Recording
//!
//! [`MegaBlockExecutor::pre_execution_changes`] collects `Option<EvmState>` outcomes from each
//! pre-block helper, and [`MegaBlockExecutor::commit_system_call_outcomes`] walks them calling
//! `db.commit(state)` for every entry.
//!
//! The state hook that feeds the stateless witness generator is installed on the revm `State`
//! database itself (`State::set_state_hook`) and fires from inside `DatabaseCommit::commit`, so
//! the commit is what records the outcome — there is no separate pre-commit notification for the
//! executor to make, and nothing may reach the state without going through `commit`. The hook
//! receives only the state diff, so the `source` label on each
//! [`crate::MegaSystemCallOutcome`] no longer reaches it; it is retained for in-crate use, such
//! as attributing an outcome while debugging.
//!
//! The recorded set is still whatever the helper returns, so the helper-side contract is
//! unchanged: helpers must return all accounts and slots they touched — including pure reads on
//! idempotent no-change paths — or a stateless client cannot verify the block against its
//! pre-state.
//!
//! # Resource Limit Enforcement
//!
//! `MegaETH` implements a comprehensive resource limiting system to prevent `DoS` attacks and
//! ensure fair resource allocation. The system enforces limits at two levels:
//!
//! ## Transaction-level Limits
//!
//! Individual transactions are validated against:
//! - Gas limit per transaction
//! - Transaction body size
//! - Data availability (DA) size
//!
//! ## Block-level Limits
//!
//! Cumulative resource usage across all transactions in a block is validated against:
//! - Total gas consumption
//! - Total transaction size
//! - Total DA size
//! - Total execution data (transaction data, logs, storage writes, account updates, contract code)
//! - Total key-value storage updates
//! - Total compute gas
//! - Total state growth
//!
//! Each transaction is checked before it executes, and again when it is committed:
//! - **Gas limit, transaction size, and DA size**: rejected if the transaction would exceed the
//!   limit. Deposits are exempt from the DA size limit.
//! - **Compute gas, data size, KV updates, and state growth**: rejected if the block has already
//!   reached the limit. The transaction that crosses the limit is still committed.
//!
//! # EVM Specifications
//!
//! [`mega_evm::MegaSpecId`] defines the ladder of EVM specs. [`hardfork_to_spec_id`] maps each
//! `MegaETH` hardfork to its spec, and [`spec_id_at`] resolves the spec a block executes under from
//! the hardfork schedule and the block's timestamp.
//!
//! # Usage Example
//!
//! See the example on [`MegaBlockExecutorFactory`].
//!
//! # Performance Considerations
//!
//! The `MegaETH` block executor is optimized for high-performance blockchain operations:
//!
//! - Efficient delegation to the underlying Optimism EVM implementation
//! - Minimal overhead for MegaETH-specific features
//! - Two-phase limit checking minimizes unnecessary execution
//! - Support for parallel execution through access tracking
//! - Optimized gas calculations for modified opcodes

mod eips;
mod executor;
mod factory;
mod helpers;
mod limit;
mod result;
mod run;
mod spec;

pub use executor::*;
pub use factory::*;
pub use helpers::*;
pub use limit::*;
pub use result::*;
pub use run::*;
pub use spec::*;
