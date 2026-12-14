//! Block-level resource limit enforcement for `MegaETH`.
//!
//! This module provides comprehensive limit tracking and enforcement for block-level resources
//! in the `MegaETH` EVM. It implements a two-phase checking system to optimize block construction
//! while preventing spam attacks and ensuring fair resource allocation.
//!
//! # Overview
//!
//! `MegaEVM` enforces **7 types of limits**, each with both **transaction-level** and
//! **block-level** variants:
//!
//! 1. **Gas Limit** - Traditional EVM gas consumption
//! 2. **Transaction Size Limit** - EIP-2718 encoded transaction size
//! 3. **Data Availability (DA) Size Limit** - Compressed DA size
//! 4. **Compute Gas Limit** - Actual computational cost (separate from standard gas)
//! 5. **Data Size Limit** - Total execution data generated
//! 6. **KV Update Limit** - Number of storage writes and account updates
//! 7. **State Growth Limit** - Net new accounts and storage slots
//!
//! # Two-Phase Checking Strategy
//!
//! ## Phase 1: Pre-execution Checks (Limits 1-3)
//!
//! **When**: Before transaction execution
//! **What**: Validates gas limit, transaction size, and DA size
//! **Purpose**: Fast rejection of oversized transactions without expensive execution
//!
//! ### Transaction-level Violations
//! - **Error**: [`MegaTxLimitExceededError`]
//! - **Action**: Transaction is **rejected permanently** (invalid transaction)
//! - **Reason**: Transaction exceeds individual limit (e.g., gas > `tx_gas_limit`)
//! - **Example**: A transaction declares 50M gas when limit is 30M gas
//!
//! ### Block-level Violations
//! - **Error**: [`MegaBlockLimitExceededError`] or
//!   [`BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas`]
//! - **Action**: Transaction is **skipped**, try next transaction
//! - **Reason**: Including this transaction would exceed block capacity
//! - **Example**: Block has 5M gas remaining, transaction needs 10M gas
//!
//! ## Phase 2: Post-execution Limits (Limits 4-7)
//!
//! **When**: Transaction-level limits during execution, block-level limits before the next
//! transaction
//! **What**: Compute gas, data size, KV updates, and state growth
//! **Purpose**: Enforce limits based on actual execution results
//!
//! ### Transaction-level Enforcement (During Execution)
//! - **Location**: Enforced in [`mega_evm::AdditionalLimit`]
//! - **Halt**: A transaction-level exceed halts the transaction with a
//!   [`mega_evm::MegaHaltReason`], remaining gas preserved
//! - **Revert**: From Rex4, each call frame also has its own budget. A frame that exceeds it
//!   reverts, including the top-level frame
//! - **Result**: If the transaction halts or its top-level frame reverts, it fails (status=0) but
//!   is **still included in block**
//! - **Reason**: Failed transactions consume resources and must be recorded on-chain
//!
//! ### Block-level Enforcement (Before Next Transaction)
//! - The transaction that crosses a block limit is **still committed**
//! - **Pre-execution check**: Before executing the next transaction, check if the committed
//!   transactions have already reached a block limit
//! - **Action**: If a limit is already reached, reject transaction before execution
//! - **Reason**: Maximize block utilization by not wasting valid transaction execution
//! - **Example**: Block has 10MB data limit. TX1 uses 6MB (included), TX2 uses 8MB (included, total
//!   14MB exceeds limit), TX3 is rejected before execution
//!
//! ## Re-check at Commit
//!
//! [`crate::MegaBlockExecutor::commit_transaction_outcome`] runs the pre-execution check again,
//! because other transactions may have been committed since this one executed. A transaction
//! rejected there adds no receipt, no usage, and no state changes.
//!
//! # Architecture
//!
//! The module consists of two main types:
//!
//! - [`BlockLimits`]: Configuration struct defining all limit thresholds
//! - [`BlockLimiter`]: Stateful tracker that enforces limits and accumulates resource usage
//!
//! # Limit Types
//!
//! ## Pre-execution Limits (Checked before execution)
//!
//! 1. **Gas Limit**
//!    - Tx-level: `tx_gas_limit` - Maximum gas per transaction
//!    - Block-level: `block_gas_limit` - Total gas available in block
//!
//! 2. **Transaction Size Limit**
//!    - Tx-level: `tx_encode_size_limit` - Maximum encoded transaction size
//!    - Block-level: `block_txs_encode_size_limit` - Total uncompressed transaction size in block
//!
//! 3. **Data Availability Size Limit**
//!    - Tx-level: `tx_da_size_limit` - Maximum DA size per transaction
//!    - Block-level: `block_da_size_limit` - Total compressed DA size in block
//!    - **Note**: Deposit transactions are exempt from DA size limit checks
//!
//! ## Post-execution Limits (Measured by execution)
//!
//! 4. **Compute Gas Limit**
//!    - Tx-level: `tx_compute_gas_limit` - Maximum compute gas per transaction
//!    - Block-level: `block_compute_gas_limit` - Total compute gas in block
//!
//! 5. **Data Size Limit**
//!    - Tx-level: `tx_data_limit` - Maximum data per transaction
//!    - Block-level: `block_txs_data_limit` - Total execution data in block
//!    - Includes: tx data, logs, storage writes, account updates, contract code
//!
//! 6. **KV Update Limit**
//!    - Tx-level: `tx_kv_update_limit` - Maximum KV updates per transaction
//!    - Block-level: `block_kv_update_limit` - Total KV updates in block
//!    - Tracks: SSTORE operations and account updates
//!
//! 7. **State Growth Limit**
//!    - Tx-level: `tx_state_growth_limit` - Maximum state growth per transaction
//!    - Block-level: `block_state_growth_limit` - Total state growth in block
//!    - Tracks: Net new accounts and storage slots
//!
//! # Deposit Transaction Exemptions
//!
//! Deposit transactions (Optimism Layer 1 to Layer 2 deposits) receive special treatment:
//!
//! - **DA Size Limit Exemption**: Deposit transactions are exempt from both transaction-level and
//!   block-level Data Availability size limit checks during pre-execution validation
//! - **Rationale**: Deposit transactions are trustless L1→L2 messages that cannot be censored. They
//!   must be included in blocks regardless of their DA size to maintain bridge integrity
//! - **Tracking**: Deposit DA sizes are **not** accumulated into the block DA usage counter
//!   (`post_execution_update_raw` skips them), so `block_da_size_used` reflects non-deposit
//!   transactions only
//! - **Other Limits**: Deposit transactions are still subject to all other limits (gas, tx size,
//!   compute gas, data size, KV updates, state growth)
//!
//! # Block Building Workflow
//!
//! For each transaction in the mempool:
//!
//! 1. **Execute transaction** - [`crate::MegaBlockExecutor::run_transaction`]
//!    - Runs [`BlockLimiter::pre_execution_check`] first
//!    - If tx-level violation → Reject permanently
//!    - If block-level violation → Skip, try next transaction
//!    - During execution, tx-level limits (4-7) are enforced in EVM
//!    - If exceeded → Transaction fails but continues to step 2
//!
//! 2. **Commit transaction** - [`crate::MegaBlockExecutor::commit_transaction_outcome`]
//!    - Runs [`BlockLimiter::pre_execution_check`] again
//!    - Updates block usage counters with [`BlockLimiter::post_execution_update_raw`]
//!    - Includes in block (with success or failed receipt)
//!
//! Both methods drive the limiter themselves. Calling
//! [`BlockLimiter::post_execution_update_raw`] as well would count the usage twice.
//!
//! # Configuration
//!
//! [`BlockLimits::from_spec`] gives the limits of a spec:
//!
//! ```rust,ignore
//! use mega_executor::BlockLimits;
//!
//! let limits = BlockLimits::from_spec(spec, block_env.gas_limit);
//! ```
//!
//! Limits can also be set one by one. Those not set stay at `u64::MAX`:
//!
//! ```rust,ignore
//! use mega_evm::constants::mini_rex;
//! use mega_executor::BlockLimits;
//!
//! let limits = BlockLimits::no_limits()
//!     .with_block_gas_limit(block_env.gas_limit)
//!     .with_tx_compute_gas_limit(mini_rex::TX_COMPUTE_GAS_LIMIT)
//!     .with_block_txs_data_limit(mini_rex::BLOCK_DATA_LIMIT)
//!     .with_block_kv_update_limit(mini_rex::BLOCK_KV_UPDATE_LIMIT);
//! ```
//!
//! # Error Handling
//!
//! ## Transaction-level Errors (Permanent Rejection)
//! - [`MegaTxLimitExceededError::TransactionGasLimit`] - Gas limit too high
//! - [`MegaTxLimitExceededError::TransactionEncodeSizeLimit`] - Transaction too large
//! - [`MegaTxLimitExceededError::DataAvailabilitySizeLimit`] - DA size too large
//!
//! ## Block-level Errors (Skip and Try Next)
//! - [`MegaBlockLimitExceededError::ComputeGasLimit`] - Block compute gas limit already reached
//! - [`MegaBlockLimitExceededError::TransactionDataLimit`] - Block data limit already reached
//! - [`MegaBlockLimitExceededError::KVUpdateLimit`] - Block KV update limit already reached
//! - [`MegaBlockLimitExceededError::StateGrowthLimit`] - Block state growth limit already reached
//! - [`MegaBlockLimitExceededError::TransactionEncodeSizeLimit`] - Would exceed block tx size
//! - [`MegaBlockLimitExceededError::DataAvailabilitySizeLimit`] - Would exceed block DA size
//! - [`BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas`] - Insufficient gas
//!
//! # See Also
//!
//! - [`mega_evm::EvmTxRuntimeLimits`] - Transaction-level limits enforced during execution
//! - [`crate::MegaBlockExecutor`] - Block executor that orchestrates limit checks

#[cfg(not(feature = "std"))]
use alloc as std;
use std::boxed::Box;

use alloy_evm::block::{BlockExecutionError, BlockValidationError};
use alloy_primitives::TxHash;

use crate::{evm::spec_id_to_hardfork, MegaBlockLimitExceededError, MegaTxLimitExceededError};

use mega_evm::{EvmTxRuntimeLimits, MegaSpecId};
use mega_hardforks::MegaHardfork;

/// Configuration for block-level resource limits. [`from_spec`](Self::from_spec) gives the limits
/// a block executing a spec runs under; the builder methods adjust them.
///
/// This struct defines the thresholds for various resource limits that govern transaction
/// inclusion and block construction. The limit types fall into two groups:
///
/// 1. **Pre-execution limits** (gas limit, transaction size, DA size): a transaction that would
///    exceed one is rejected.
/// 2. **Post-execution limits** (compute gas, data size, KV updates, state growth): the EVM
///    enforces the transaction-level limit during execution. Once the block reaches its block-level
///    limit, further transactions are rejected.
///
/// # Construction
///
/// - [`from_spec`](Self::from_spec): the limits of a spec, with the given block gas limit
/// - [`no_limits`](Self::no_limits): every limit at `u64::MAX`
///
/// `block_gas_limit` must equal the EVM block environment's gas limit; see
/// [`with_block_gas_limit`](Self::with_block_gas_limit).
///
/// # Builder Pattern
///
/// Use builder methods to configure specific limits:
///
/// ```rust,no_run
/// use mega_executor::BlockLimits;
///
/// # let (spec, block_gas_limit) = (mega_evm::MegaSpecId::REX6, 30_000_000);
/// let limits = BlockLimits::from_spec(spec, block_gas_limit)
///     .with_tx_gas_limit(15_000_000)
///     .with_block_txs_encode_size_limit(1_000_000)
///     .with_block_txs_data_limit(5_000);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockLimits {
    /// Maximum gas limit for a single transaction.
    ///
    /// Transactions with gas limits exceeding this value will be rejected with
    /// [`MegaTxLimitExceededError::TransactionGasLimit`].
    pub tx_gas_limit: u64,

    /// Total gas limit for the block.
    ///
    /// Transactions that would cause the cumulative block gas to exceed this limit are rejected
    /// with [`BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas`].
    pub block_gas_limit: u64,

    /// Maximum encoded size (in bytes) for a single transaction.
    ///
    /// This limit applies to the transaction's EIP-2718 encoded size. Transactions exceeding
    /// this size will be rejected with [`MegaTxLimitExceededError::TransactionEncodeSizeLimit`].
    ///
    /// Default: `u64::MAX` (effectively unlimited)
    pub tx_encode_size_limit: u64,

    /// Maximum cumulative size (in bytes) of all transaction bodies in a block.
    ///
    /// This limit applies to the **uncompressed** transaction size. For compressed data
    /// availability limits, see [`block_da_size_limit`](Self::block_da_size_limit).
    ///
    /// Transactions that would cause the cumulative block transaction size to exceed this
    /// limit are rejected with [`MegaBlockLimitExceededError::TransactionEncodeSizeLimit`].
    ///
    /// Default: `u64::MAX` (effectively unlimited)
    pub block_txs_encode_size_limit: u64,

    /// Maximum data availability size (in bytes) for a single transaction.
    ///
    /// This represents the compressed size for data availability purposes. Transactions
    /// exceeding this size will be rejected with
    /// [`MegaTxLimitExceededError::DataAvailabilitySizeLimit`]. Deposits are exempt.
    ///
    /// Default: `u64::MAX` (effectively unlimited)
    pub tx_da_size_limit: u64,

    /// Maximum cumulative data availability size (in bytes) for all non-deposit transactions in a
    /// block.
    ///
    /// This applies to the **compressed** transaction size for data availability. For
    /// uncompressed transaction body limits, see
    /// [`block_txs_encode_size_limit`](Self::block_txs_encode_size_limit).
    ///
    /// Transactions that would cause the cumulative block DA size to exceed this limit are
    /// rejected with [`MegaBlockLimitExceededError::DataAvailabilitySizeLimit`]. Deposits are
    /// exempt and not counted.
    ///
    /// Default: `u64::MAX` (effectively unlimited)
    pub block_da_size_limit: u64,

    /// Maximum data size of a single transaction's execution outcome, i.e., encoded transaction
    /// object, encoded state changes, logs, etc. The data will need to be saved and transmitted
    /// over network.
    pub tx_data_limit: u64,

    /// Maximum cumulative data size (in bytes) of all transactions' execution outcomes from block
    /// execution.
    ///
    /// Once the committed transactions reach this limit, further transactions are rejected with
    /// [`MegaBlockLimitExceededError::TransactionDataLimit`]. The transaction that crosses the
    /// limit is still committed.
    ///
    /// Note: Transaction-level data limits are enforced separately in the `MegaEVM`.
    /// Transactions exceeding transaction-level limits may still be included but marked
    /// as failed.
    pub block_txs_data_limit: u64,

    /// Maximum key-value updates for a single transaction.
    pub tx_kv_update_limit: u64,

    /// Maximum cumulative key-value updates allowed in a block.
    ///
    /// Once the committed transactions reach this limit, further transactions are rejected with
    /// [`MegaBlockLimitExceededError::KVUpdateLimit`]. The transaction that crosses the limit is
    /// still committed.
    ///
    /// Note: Transaction-level KV update limits are enforced separately in the `MegaEVM`.
    /// Transactions exceeding transaction-level limits may still be included but marked
    /// as failed.
    pub block_kv_update_limit: u64,

    /// Maximum compute gas limit for a single transaction.
    pub tx_compute_gas_limit: u64,

    /// Maximum cumulative compute gas limit for all transactions in a block.
    ///
    /// Once the committed transactions reach this limit, further transactions are rejected with
    /// [`MegaBlockLimitExceededError::ComputeGasLimit`]. The transaction that crosses the limit is
    /// still committed.
    pub block_compute_gas_limit: u64,

    /// Maximum state growth limit for a single transaction.
    pub tx_state_growth_limit: u64,

    /// Maximum cumulative state growth limit for all transactions in a block.
    ///
    /// Once the committed transactions reach this limit, further transactions are rejected with
    /// [`MegaBlockLimitExceededError::StateGrowthLimit`]. The transaction that crosses the limit
    /// is still committed.
    pub block_state_growth_limit: u64,

    /// Compute gas limit when accessing block environment data.
    ///
    /// When a transaction accesses volatile block environment data (e.g., TIMESTAMP, COINBASE),
    /// the compute gas is capped to this limit to prevent `DoS` attacks.
    pub block_env_access_compute_gas_limit: u64,

    /// Compute gas limit when accessing oracle data.
    ///
    /// When a transaction accesses the oracle contract, the compute gas is capped to this
    /// limit to prevent `DoS` attacks.
    pub oracle_access_compute_gas_limit: u64,
}

impl BlockLimits {
    /// Creates a new block limits instance with no limits.
    pub fn no_limits() -> Self {
        Self {
            tx_gas_limit: u64::MAX,
            block_gas_limit: u64::MAX,
            tx_encode_size_limit: u64::MAX,
            block_txs_encode_size_limit: u64::MAX,
            tx_da_size_limit: u64::MAX,
            block_da_size_limit: u64::MAX,
            tx_data_limit: u64::MAX,
            block_txs_data_limit: u64::MAX,
            tx_kv_update_limit: u64::MAX,
            block_kv_update_limit: u64::MAX,
            tx_compute_gas_limit: u64::MAX,
            block_compute_gas_limit: u64::MAX,
            tx_state_growth_limit: u64::MAX,
            block_state_growth_limit: u64::MAX,
            block_env_access_compute_gas_limit: u64::MAX,
            oracle_access_compute_gas_limit: u64::MAX,
        }
    }

    /// The limits a block executing `spec` runs under: the spec's per-transaction limits, the
    /// block gas limit, and the block-level limits the spec's behavior introduces (data size and
    /// KV updates from `MINI_REX`, state growth from `REX`). An alias spec gets the limits of the
    /// spec whose behavior it executes.
    pub fn from_spec(spec: MegaSpecId, block_gas_limit: u64) -> Self {
        let mut limits = Self::no_limits()
            .with_tx_runtime_limits(EvmTxRuntimeLimits::from_spec(spec))
            .with_block_gas_limit(block_gas_limit);
        // Matched on the fork of the behavior rather than on the spec: `MegaSpecId` is
        // `#[non_exhaustive]`, so only the fork enum makes a new rung fail to compile here until
        // its block limits are decided.
        match spec_id_to_hardfork(spec.behavior()) {
            None => {}
            Some(MegaHardfork::MiniRex1 | MegaHardfork::MiniRex2) => {
                unreachable!("`behavior()` never projects to an alias spec")
            }
            Some(MegaHardfork::MiniRex) => {
                limits.block_txs_data_limit = mega_evm::constants::mini_rex::BLOCK_DATA_LIMIT;
                limits.block_kv_update_limit = mega_evm::constants::mini_rex::BLOCK_KV_UPDATE_LIMIT;
            }
            Some(
                MegaHardfork::Rex |
                MegaHardfork::Rex1 |
                MegaHardfork::Rex2 |
                MegaHardfork::Rex3 |
                MegaHardfork::Rex4 |
                MegaHardfork::Rex5 |
                MegaHardfork::Rex6,
            ) => {
                limits.block_txs_data_limit = mega_evm::constants::mini_rex::BLOCK_DATA_LIMIT;
                limits.block_kv_update_limit = mega_evm::constants::mini_rex::BLOCK_KV_UPDATE_LIMIT;
                limits.block_state_growth_limit =
                    mega_evm::constants::rex::BLOCK_STATE_GROWTH_LIMIT;
            }
        }
        limits
    }
}

impl BlockLimits {
    /// Sets the related fields
    pub fn with_tx_runtime_limits(mut self, limits: EvmTxRuntimeLimits) -> Self {
        self.tx_data_limit = limits.tx_data_size_limit;
        self.tx_kv_update_limit = limits.tx_kv_updates_limit;
        self.tx_compute_gas_limit = limits.tx_compute_gas_limit;
        self.tx_state_growth_limit = limits.tx_state_growth_limit;
        self.block_env_access_compute_gas_limit = limits.block_env_access_compute_gas_limit;
        self.oracle_access_compute_gas_limit = limits.oracle_access_compute_gas_limit;
        self
    }

    /// Set a custom transaction gas limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction gas limit. Transactions with gas limits
    /// exceeding this value will be rejected.
    ///
    /// # Parameters
    ///
    /// - `limit`: Maximum gas limit for a single transaction
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use mega_executor::BlockLimits;
    ///
    /// # let (spec, block_gas_limit) = (mega_evm::MegaSpecId::REX6, 30_000_000);
    /// let limits = BlockLimits::from_spec(spec, block_gas_limit).with_tx_gas_limit(15_000_000);
    /// ```
    pub fn with_tx_gas_limit(mut self, limit: u64) -> Self {
        self.tx_gas_limit = limit;
        self
    }

    /// Set a custom block gas limit.
    ///
    /// The block executor requires this limit to equal the EVM block environment's gas limit. On a
    /// mismatch, [`crate::MegaBlockExecutor::try_new`] returns
    /// [`crate::ExecutorConfigError::BlockGasLimitMismatch`] and [`crate::MegaBlockExecutor::new`]
    /// panics.
    ///
    /// # Parameters
    ///
    /// - `limit`: Block gas limit, equal to the block environment's gas limit
    pub fn with_block_gas_limit(mut self, limit: u64) -> Self {
        self.block_gas_limit = limit;
        self
    }

    /// Set a custom transaction encode size limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction encode size limit.
    pub fn with_tx_encode_size_limit(mut self, limit: u64) -> Self {
        self.tx_encode_size_limit = limit;
        self
    }

    /// Set a custom block transactions encode size limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified block transactions encode size limit.
    pub fn with_block_txs_encode_size_limit(mut self, limit: u64) -> Self {
        self.block_txs_encode_size_limit = limit;
        self
    }

    /// Set a custom transaction data availability size limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction data availability size limit.
    pub fn with_tx_da_size_limit(mut self, limit: u64) -> Self {
        self.tx_da_size_limit = limit;
        self
    }

    /// Set a custom block data availability size limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified data availability size limit.
    pub fn with_block_da_size_limit(mut self, limit: u64) -> Self {
        self.block_da_size_limit = limit;
        self
    }

    /// Set a custom transaction data limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction data limit.
    pub fn with_tx_data_limit(mut self, limit: u64) -> Self {
        self.tx_data_limit = limit;
        self
    }

    /// Set a custom block transactions data limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified block transactions data limit.
    pub fn with_block_txs_data_limit(mut self, limit: u64) -> Self {
        self.block_txs_data_limit = limit;
        self
    }

    /// Set a custom transaction KV update limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction KV update limit.
    pub fn with_tx_kv_update_limit(mut self, limit: u64) -> Self {
        self.tx_kv_update_limit = limit;
        self
    }

    /// Set a custom block KV update limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified KV update limit.
    pub fn with_block_kv_update_limit(mut self, limit: u64) -> Self {
        self.block_kv_update_limit = limit;
        self
    }

    /// Set a custom transaction compute gas limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction compute gas limit.
    pub fn with_tx_compute_gas_limit(mut self, limit: u64) -> Self {
        self.tx_compute_gas_limit = limit;
        self
    }

    /// Set a custom block compute gas limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified block compute gas limit.
    pub fn with_block_compute_gas_limit(mut self, limit: u64) -> Self {
        self.block_compute_gas_limit = limit;
        self
    }

    /// Set a custom transaction state growth limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified transaction state growth limit.
    pub fn with_tx_state_growth_limit(mut self, limit: u64) -> Self {
        self.tx_state_growth_limit = limit;
        self
    }

    /// Set a custom block state growth limit.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified block state growth limit.
    pub fn with_block_state_growth_limit(mut self, limit: u64) -> Self {
        self.block_state_growth_limit = limit;
        self
    }

    /// Set a custom compute gas limit when accessing block environment data.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified block environment access compute gas limit.
    pub fn with_block_env_access_compute_gas_limit(mut self, limit: u64) -> Self {
        self.block_env_access_compute_gas_limit = limit;
        self
    }

    /// Set a custom compute gas limit when accessing oracle data.
    ///
    /// This is a builder method that consumes self and returns a new instance
    /// with the specified oracle access compute gas limit.
    pub fn with_oracle_access_compute_gas_limit(mut self, limit: u64) -> Self {
        self.oracle_access_compute_gas_limit = limit;
        self
    }

    /// Create a new block limiter from these limits.
    ///
    /// This converts the limit configuration into a stateful [`BlockLimiter`] that tracks
    /// resource usage and enforces the configured limits throughout block execution.
    ///
    /// # Returns
    ///
    /// A new [`BlockLimiter`] initialized with zero usage for all tracked resources.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use mega_executor::BlockLimits;
    ///
    /// # let (spec, block_gas_limit) = (mega_evm::MegaSpecId::REX6, 30_000_000);
    /// let limiter = BlockLimits::from_spec(spec, block_gas_limit).to_block_limiter();
    /// ```
    pub fn to_block_limiter(self) -> BlockLimiter {
        BlockLimiter {
            limits: self,
            block_gas_used: 0,
            block_data_used: 0,
            block_kv_updates_used: 0,
            block_tx_size_used: 0,
            block_da_size_used: 0,
            block_compute_gas_used: 0,
            block_state_growth_used: 0,
        }
    }

    /// Convert the block limits to the runtime limits for a single transaction.
    pub fn to_evm_tx_runtime_limits(&self) -> EvmTxRuntimeLimits {
        EvmTxRuntimeLimits {
            tx_data_size_limit: self.tx_data_limit,
            tx_kv_updates_limit: self.tx_kv_update_limit,
            tx_compute_gas_limit: self.tx_compute_gas_limit,
            tx_state_growth_limit: self.tx_state_growth_limit,
            block_env_access_compute_gas_limit: self.block_env_access_compute_gas_limit,
            oracle_access_compute_gas_limit: self.oracle_access_compute_gas_limit,
        }
    }
}

/// Stateful block resource limiter that tracks usage and enforces limits.
///
/// This struct maintains cumulative resource usage throughout block execution. It works in two
/// steps:
///
/// 1. [`pre_execution_check`](Self::pre_execution_check) validates a transaction against the limits
///    and the usage so far
/// 2. [`post_execution_update_raw`](Self::post_execution_update_raw) adds a transaction's usage to
///    the counters, without validating it
///
/// # Resource Tracking
///
/// The limiter tracks seven cumulative metrics:
/// - Gas consumed by all transactions
/// - Total transaction body size
/// - Total data availability size of non-deposit transactions
/// - Total execution data generated
/// - Total KV updates (storage writes and account updates)
/// - Total compute gas
/// - Total state growth
///
/// # Usage Pattern
///
/// [`crate::MegaBlockExecutor`] makes both calls itself. To drive the limiter directly:
///
/// ```rust,no_run
/// # use alloy_consensus::Transaction;
/// # use alloy_evm::block::BlockExecutionError;
/// # use mega_evm::{MegaTransactionOutcome, MegaTxEnvelope};
/// # use mega_executor::{BlockLimits, MegaTransactionExt};
/// # fn run(
/// #     limits: BlockLimits,
/// #     transactions: Vec<MegaTxEnvelope>,
/// #     execute_transaction: impl Fn(&MegaTxEnvelope) -> MegaTransactionOutcome,
/// # ) -> Result<(), BlockExecutionError> {
/// let mut limiter = limits.to_block_limiter();
///
/// for tx in &transactions {
///     let (tx_size, da_size) = (tx.tx_size(), tx.estimated_da_size());
///     let is_deposit = tx.is_deposit();
///     limiter.pre_execution_check(tx.tx_hash(), tx.gas_limit(), tx_size, da_size, is_deposit)?;
///
///     let outcome = execute_transaction(tx);
///
///     limiter.post_execution_update_raw(
///         outcome.result.tx_gas_used(),
///         tx_size,
///         da_size,
///         outcome.data_size,
///         outcome.kv_updates,
///         outcome.compute_gas_used,
///         outcome.state_growth_used,
///         is_deposit,
///     );
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct BlockLimiter {
    /// The configured resource limits.
    pub limits: BlockLimits,

    /// Cumulative gas consumed by all committed transactions in the block.
    pub block_gas_used: u64,

    /// Cumulative encoded size of all transaction bodies in the block (uncompressed).
    pub block_tx_size_used: u64,

    /// Cumulative data availability size for all non-deposit transactions in the block
    /// (compressed).
    pub block_da_size_used: u64,

    /// Cumulative execution data generated by all transactions in the block.
    ///
    /// This includes transaction data, logs, storage writes, account updates, and contract code.
    pub block_data_used: u64,

    /// Cumulative KV updates performed by all transactions in the block.
    ///
    /// This counts storage writes and account updates.
    pub block_kv_updates_used: u64,

    /// Cumulative compute gas consumed by all transactions in the block.
    pub block_compute_gas_used: u64,

    /// Cumulative state growth consumed by all transactions in the block.
    pub block_state_growth_used: u64,
}

impl BlockLimiter {
    /// Create a new block limiter with the specified limits.
    ///
    /// Initializes a limiter with all resource usage counters set to zero.
    ///
    /// # Parameters
    ///
    /// - `limits`: The resource limit configuration
    ///
    /// # Returns
    ///
    /// A new limiter ready to track resource usage
    pub fn new(limits: BlockLimits) -> Self {
        Self {
            limits,
            block_gas_used: 0,
            block_data_used: 0,
            block_kv_updates_used: 0,
            block_tx_size_used: 0,
            block_da_size_used: 0,
            block_compute_gas_used: 0,
            block_state_growth_used: 0,
        }
    }

    /// Validate a transaction against the limits and the block's usage so far.
    ///
    /// This method validates that a transaction can be included in the block by checking:
    /// - Single transaction gas limit
    /// - Remaining block gas capacity
    /// - Single transaction size limit
    /// - Remaining block transaction size capacity
    /// - Single transaction DA size limit
    /// - Remaining block DA size capacity
    /// - Whether the block has already reached its compute gas, data size, KV update, or state
    ///   growth limit
    ///
    /// The transaction's own use of those last four is not checked, so the transaction that crosses
    /// one of these block limits passes.
    ///
    /// **Important**: This method does **not** modify any state. It only performs validation.
    /// Call [`post_execution_update_raw`](Self::post_execution_update_raw) after execution to
    /// update usage counters.
    ///
    /// # Parameters
    ///
    /// - `tx_hash`: Transaction hash for error reporting
    /// - `gas_limit`: Transaction's declared gas limit
    /// - `tx_size`: Transaction's encoded size in bytes (EIP-2718 encoding)
    /// - `da_size`: Transaction's compressed data availability size in bytes
    /// - `is_deposit`: Whether the transaction is an L1-to-L2 deposit (exempt from DA size limits)
    ///
    /// # Returns
    ///
    /// - `Ok(())`: Transaction passes all pre-execution checks
    /// - `Err(BlockExecutionError)`: Transaction violates one or more limits
    ///
    /// # Errors
    ///
    /// Returns [`BlockExecutionError::Validation`] containing either:
    /// - [`MegaTxLimitExceededError`]: Transaction exceeds its own limits (invalid transaction)
    /// - [`MegaBlockLimitExceededError`]: Transaction would exceed block capacity, or the block has
    ///   already reached a limit
    /// - [`BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas`][]: Insufficient
    ///   remaining gas in block
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use alloy_consensus::Transaction;
    /// # use alloy_evm::block::BlockExecutionError;
    /// # use mega_evm::MegaTxEnvelope;
    /// # use mega_executor::{BlockLimits, MegaTransactionExt};
    /// # fn run(limits: BlockLimits, tx: MegaTxEnvelope) -> Result<(), BlockExecutionError> {
    /// let limiter = limits.to_block_limiter();
    ///
    /// limiter.pre_execution_check(
    ///     tx.tx_hash(),
    ///     tx.gas_limit(),
    ///     tx.tx_size(),
    ///     tx.estimated_da_size(),
    ///     tx.is_deposit(),
    /// )?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn pre_execution_check(
        &self,
        tx_hash: TxHash,
        gas_limit: u64,
        tx_size: u64,
        da_size: u64,
        is_deposit: bool,
    ) -> Result<(), BlockExecutionError> {
        // Check single transaction gas limit
        if gas_limit > self.limits.tx_gas_limit {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaTxLimitExceededError::TransactionGasLimit {
                    tx_gas_limit: gas_limit,
                    limit: self.limits.tx_gas_limit,
                }),
            }));
        }

        // Check block gas limit
        if self.block_gas_used.saturating_add(gas_limit) > self.limits.block_gas_limit {
            return Err(BlockExecutionError::Validation(
                BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas {
                    transaction_gas_limit: gas_limit,
                    block_available_gas: self
                        .limits
                        .block_gas_limit
                        .saturating_sub(self.block_gas_used),
                },
            ));
        }

        // Check single transaction size limit
        if tx_size > self.limits.tx_encode_size_limit {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaTxLimitExceededError::TransactionEncodeSizeLimit {
                    tx_size,
                    limit: self.limits.tx_encode_size_limit,
                }),
            }));
        }

        // Check block transaction size limit
        if tx_size.saturating_add(self.block_tx_size_used) > self.limits.block_txs_encode_size_limit
        {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaBlockLimitExceededError::TransactionEncodeSizeLimit {
                    block_used: self.block_tx_size_used,
                    tx_used: tx_size,
                    limit: self.limits.block_txs_encode_size_limit,
                }),
            }));
        }

        // Deposit transactions are exempt from data availability size limits
        if !is_deposit {
            // Check single transaction data availability size limit
            if da_size > self.limits.tx_da_size_limit {
                return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                    hash: tx_hash,
                    error: Box::new(MegaTxLimitExceededError::DataAvailabilitySizeLimit {
                        da_size,
                        limit: self.limits.tx_da_size_limit,
                    }),
                }));
            }

            // Check block data availability size limit
            if da_size.saturating_add(self.block_da_size_used) > self.limits.block_da_size_limit {
                return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                    hash: tx_hash,
                    error: Box::new(MegaBlockLimitExceededError::DataAvailabilitySizeLimit {
                        block_used: self.block_da_size_used,
                        tx_used: da_size,
                        limit: self.limits.block_da_size_limit,
                    }),
                }));
            }
        }

        // Check block-level data limit
        if self.block_data_used >= self.limits.block_txs_data_limit {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaBlockLimitExceededError::TransactionDataLimit {
                    block_used: self.block_data_used,
                    limit: self.limits.block_txs_data_limit,
                }),
            }));
        }

        // Check block-level kv update limit
        if self.block_kv_updates_used >= self.limits.block_kv_update_limit {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaBlockLimitExceededError::KVUpdateLimit {
                    block_used: self.block_kv_updates_used,
                    limit: self.limits.block_kv_update_limit,
                }),
            }));
        }

        // Check block-level compute gas limit
        if self.block_compute_gas_used >= self.limits.block_compute_gas_limit {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaBlockLimitExceededError::ComputeGasLimit {
                    block_used: self.block_compute_gas_used,
                    limit: self.limits.block_compute_gas_limit,
                }),
            }));
        }

        // Check block-level state growth limit
        if self.block_state_growth_used >= self.limits.block_state_growth_limit {
            return Err(BlockExecutionError::Validation(BlockValidationError::InvalidTx {
                hash: tx_hash,
                error: Box::new(MegaBlockLimitExceededError::StateGrowthLimit {
                    block_used: self.block_state_growth_used,
                    limit: self.limits.block_state_growth_limit,
                }),
            }));
        }

        Ok(())
    }

    /// Update usage counters after transaction execution.
    ///
    /// Called **after** transaction execution to accumulate the executed transaction's resource
    /// usage into the limiter's block-level counters. It does **not** validate post-execution
    /// limits — over-limit enforcement happens in
    /// [`pre_execution_check`](Self::pre_execution_check) before admitting the next transaction;
    /// the transaction may push the block over a limit, which is intentional to maximize block
    /// utilization. `is_deposit` gates only the DA-size counter: deposits are exempt from DA
    /// accounting.
    #[allow(clippy::too_many_arguments)]
    pub fn post_execution_update_raw(
        &mut self,
        gas_used: u64,
        tx_size: u64,
        da_size: u64,
        tx_data: u64,
        kv_updates: u64,
        compute_gas_used: u64,
        state_growth_used: u64,
        is_deposit: bool,
    ) {
        // Block gas limit. No need to check here since it's checked before transaction execution.
        self.block_gas_used = self.block_gas_used.saturating_add(gas_used);

        // Block tx size limit, no need to check here since it's checked before transaction
        // execution.
        self.block_tx_size_used = self.block_tx_size_used.saturating_add(tx_size);

        // Block da size limit, no need to check here since it's checked before transaction
        // execution. Only appliable for non-deposit transactions.
        if !is_deposit {
            self.block_da_size_used = self.block_da_size_used.saturating_add(da_size);
        }

        // Block data limit, no need to check here since we allow the last transaction to exceed the
        // limit.
        self.block_data_used = self.block_data_used.saturating_add(tx_data);

        // Block kv updates limit, no need to check here since we allow the last transaction to
        // exceed the limit.
        self.block_kv_updates_used = self.block_kv_updates_used.saturating_add(kv_updates);

        // Block compute gas limit, no need to check here since we allow the last transaction to
        // exceed the limit.
        self.block_compute_gas_used = self.block_compute_gas_used.saturating_add(compute_gas_used);

        // Block state growth limit, no need to check here since we allow the last transaction to
        // exceed the limit.
        self.block_state_growth_used =
            self.block_state_growth_used.saturating_add(state_growth_used);
    }

    /// Returns true if any block-level limit has been reached or exceeded.
    pub fn is_block_limit_reached(&self) -> bool {
        self.block_gas_used >= self.limits.block_gas_limit ||
            self.block_tx_size_used >= self.limits.block_txs_encode_size_limit ||
            self.block_da_size_used >= self.limits.block_da_size_limit ||
            self.block_data_used >= self.limits.block_txs_data_limit ||
            self.block_kv_updates_used >= self.limits.block_kv_update_limit ||
            self.block_compute_gas_used >= self.limits.block_compute_gas_limit ||
            self.block_state_growth_used >= self.limits.block_state_growth_limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::B256;
    use mega_hardforks::MegaHardfork;

    /// An alias spec configures exactly its behavior target's block limits, mirroring the
    /// instruction-table/precompile/runtime-limit reconciliation tests. Driven off `ALL` and
    /// `is_alias`, so a future alias spec joins automatically.
    #[test]
    fn test_alias_specs_use_their_behavior_targets_block_limits() {
        const GAS: u64 = 1_000_000;
        let aliases: Vec<_> =
            MegaSpecId::ALL.iter().copied().filter(|spec| spec.is_alias()).collect();

        for spec in &aliases {
            assert_eq!(
                BlockLimits::from_spec(*spec, GAS),
                BlockLimits::from_spec(spec.behavior(), GAS),
                "{spec:?} must mirror its behavior target {:?}",
                spec.behavior()
            );
        }
        assert_eq!(aliases.len(), 2, "MINI_REX_1 and MINI_REX_2 are the alias specs");
    }

    /// The block limits of every rung, against the spec constants: the per-transaction limits
    /// follow the rung's behavior, `MiniRex` adds the block data and KV-update limits, `Rex` adds
    /// the block state-growth limit, and the header's gas limit is the block gas limit. `None` is
    /// a block with no active fork, the `EQUIVALENCE` rung.
    #[test]
    fn test_block_limits_of_every_rung() {
        use mega_evm::constants::{mini_rex, rex};
        use MegaHardfork::*;

        const MAX: u64 = u64::MAX;
        const DATA: u64 = mini_rex::BLOCK_DATA_LIMIT;
        const KV: u64 = mini_rex::BLOCK_KV_UPDATE_LIMIT;
        const GROWTH: u64 = rex::BLOCK_STATE_GROWTH_LIMIT;
        let rows = [
            (None, MegaSpecId::EQUIVALENCE, MAX, MAX, MAX),
            (Some(MiniRex), MegaSpecId::MINI_REX, DATA, KV, MAX),
            (Some(MiniRex1), MegaSpecId::EQUIVALENCE, MAX, MAX, MAX),
            (Some(MiniRex2), MegaSpecId::MINI_REX, DATA, KV, MAX),
            (Some(Rex), MegaSpecId::REX, DATA, KV, GROWTH),
            (Some(Rex1), MegaSpecId::REX1, DATA, KV, GROWTH),
            (Some(Rex2), MegaSpecId::REX2, DATA, KV, GROWTH),
            (Some(Rex3), MegaSpecId::REX3, DATA, KV, GROWTH),
            (Some(Rex4), MegaSpecId::REX4, DATA, KV, GROWTH),
            (Some(Rex5), MegaSpecId::REX5, DATA, KV, GROWTH),
            (Some(Rex6), MegaSpecId::REX6, DATA, KV, GROWTH),
        ];
        assert_eq!(rows.len(), MegaHardfork::VARIANTS.len() + 1, "every rung has a row");

        for gas in [30_000_000, 10_000_000_000] {
            for (fork, behavior, data, kv, growth) in rows {
                let expected = BlockLimits {
                    block_gas_limit: gas,
                    block_txs_data_limit: data,
                    block_kv_update_limit: kv,
                    block_state_growth_limit: growth,
                    ..BlockLimits::no_limits()
                        .with_tx_runtime_limits(EvmTxRuntimeLimits::from_spec(behavior))
                };
                assert_eq!(limits_of_rung(fork, gas), expected, "{fork:?} at gas limit {gas}");
            }
        }
    }

    /// The block limits of the rung `fork` schedules (`None`: no fork active).
    fn limits_of_rung(fork: Option<MegaHardfork>, block_gas_limit: u64) -> BlockLimits {
        let spec = fork.map_or(MegaSpecId::EQUIVALENCE, crate::hardfork_to_spec_id);
        BlockLimits::from_spec(spec, block_gas_limit)
    }

    fn limits_with_block_gas(block_gas_limit: u64) -> BlockLimits {
        let mut limits = BlockLimits::no_limits();
        limits.block_gas_limit = block_gas_limit;
        limits.tx_gas_limit = u64::MAX;
        limits
    }

    fn limits_with_block_tx_size(block_txs_encode_size_limit: u64) -> BlockLimits {
        let mut limits = BlockLimits::no_limits();
        limits.block_txs_encode_size_limit = block_txs_encode_size_limit;
        limits
    }

    fn limits_with_block_da_size(block_da_size_limit: u64) -> BlockLimits {
        let mut limits = BlockLimits::no_limits();
        limits.block_da_size_limit = block_da_size_limit;
        limits
    }

    #[test]
    fn test_pre_execution_check_block_gas_addition_saturates() {
        // Block has very high accumulated usage and a transaction with a near-`u64::MAX`
        // gas limit; unchecked addition would wrap and accidentally pass the limit check.
        let mut limiter = BlockLimiter::new(limits_with_block_gas(1_000_000));
        limiter.block_gas_used = u64::MAX - 10;
        let result = limiter.pre_execution_check(B256::ZERO, u64::MAX, 0, 0, false);
        assert!(result.is_err(), "saturating_add must keep the rejection in place");
    }

    #[test]
    fn test_pre_execution_check_block_tx_size_addition_saturates() {
        let mut limiter = BlockLimiter::new(limits_with_block_tx_size(1_000_000));
        limiter.block_tx_size_used = u64::MAX - 10;
        let result = limiter.pre_execution_check(B256::ZERO, 0, u64::MAX, 0, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_pre_execution_check_block_da_size_addition_saturates() {
        let mut limiter = BlockLimiter::new(limits_with_block_da_size(1_000_000));
        limiter.block_da_size_used = u64::MAX - 10;
        let result = limiter.pre_execution_check(B256::ZERO, 0, 0, u64::MAX, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_post_execution_update_raw_saturates_all_counters() {
        let mut limiter = BlockLimiter::new(BlockLimits::no_limits());
        limiter.block_gas_used = u64::MAX - 1;
        limiter.block_tx_size_used = u64::MAX - 1;
        limiter.block_da_size_used = u64::MAX - 1;
        limiter.block_data_used = u64::MAX - 1;
        limiter.block_kv_updates_used = u64::MAX - 1;
        limiter.block_compute_gas_used = u64::MAX - 1;
        limiter.block_state_growth_used = u64::MAX - 1;

        limiter.post_execution_update_raw(
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            false,
        );

        assert_eq!(limiter.block_gas_used, u64::MAX);
        assert_eq!(limiter.block_tx_size_used, u64::MAX);
        assert_eq!(limiter.block_da_size_used, u64::MAX);
        assert_eq!(limiter.block_data_used, u64::MAX);
        assert_eq!(limiter.block_kv_updates_used, u64::MAX);
        assert_eq!(limiter.block_compute_gas_used, u64::MAX);
        assert_eq!(limiter.block_state_growth_used, u64::MAX);
    }

    #[test]
    fn test_post_execution_update_raw_skips_da_for_deposits() {
        // Deposit transactions should not advance `block_da_size_used`, even when the value
        // would otherwise saturate.
        let mut limiter = BlockLimiter::new(BlockLimits::no_limits());
        limiter.block_da_size_used = 100;

        limiter.post_execution_update_raw(0, 0, u64::MAX, 0, 0, 0, 0, true);

        assert_eq!(limiter.block_da_size_used, 100);
    }
}
