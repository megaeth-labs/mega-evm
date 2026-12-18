use alloc::string::String;

use alloy_consensus::{transaction::Recovered, Transaction, TransactionEnvelope};
use alloy_evm::{block::TxResult, InvalidTxError, RecoveredTx};
use alloy_primitives::{TxHash, U256};
use revm::{
    context::result::{InvalidTransaction, ResultAndState},
    state::{AccountInfo, EvmState},
};

use mega_evm::{MegaHaltReason, MegaSpecId, MegaTransactionOutcome};
use mega_hardforks::alloy_op_hardforks::OpHardfork;

use crate::{EnrichedMegaTx, MegaTransactionExt};

/// A transaction's execution outcome inside a block, before it is committed.
///
/// `T` is what the executor keeps of the transaction: the transaction itself on the
/// [`run_transaction`](crate::MegaBlockExecutor::run_transaction) path, or its [`TxParts`] on the
/// `alloy_evm` path, whose associated result type cannot name the caller's transaction.
#[derive(Debug, Clone, derive_more::Deref, derive_more::DerefMut)]
pub struct BlockTxOutcome<T> {
    /// The transaction, or the parts of it the commit reads.
    pub tx: T,
    /// The transaction size in bytes.
    pub tx_size: u64,
    /// The transaction data availability size in bytes.
    pub da_size: u64,
    /// The depositor's account as it stood before execution; the deposit receipt records its
    /// nonce.
    ///
    /// Doubles as the deposit signal at commit time: `Some` iff the transaction is a deposit.
    /// The `run_*` producers uphold that (a deposit with an absent depositor account records
    /// `Some(AccountInfo::default())`); a hand-built value must uphold it too.
    pub depositor: Option<AccountInfo>,
    /// The execution result, post-state and resource usage, exactly as execution produced them.
    #[deref]
    #[deref_mut]
    pub inner: MegaTransactionOutcome,
}

impl<T> BlockTxOutcome<T> {
    /// The depositor's nonce before execution, which the deposit receipt records: `Some` iff the
    /// transaction is a deposit.
    pub fn deposit_nonce(&self) -> Option<u64> {
        self.depositor.as_ref().map(|account| account.nonce)
    }
}

impl<T: Send + 'static> TxResult for BlockTxOutcome<T> {
    type HaltReason = MegaHaltReason;

    fn result(&self) -> &ResultAndState<Self::HaltReason> {
        &self.inner.result_and_state
    }

    fn into_result(self) -> ResultAndState<Self::HaltReason> {
        self.inner.result_and_state
    }
}

/// The parts of a transaction that committing its outcome reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxParts<Ty> {
    /// Transaction type, for the receipt builder.
    pub tx_type: Ty,
    /// The transaction hash, which a commit-time admission failure reports.
    pub tx_hash: TxHash,
    /// The declared gas limit, re-checked against the block's remaining gas at commit time.
    pub gas_limit: u64,
}

/// A transaction carrier whose outcome can be committed to a block of `E` transactions.
///
/// Implemented for [`TxParts`] and for the carriers `run_transaction` takes: references to
/// recovered transactions, [`Recovered`] and [`EnrichedMegaTx`].
pub trait TxCommitMeta<E: TransactionEnvelope> {
    /// The parts of the transaction the commit reads.
    fn into_commit_parts(self) -> TxParts<E::TxType>;
}

impl<E: TransactionEnvelope> TxCommitMeta<E> for TxParts<E::TxType> {
    fn into_commit_parts(self) -> Self {
        self
    }
}

impl<E, Tx> TxCommitMeta<E> for &Tx
where
    E: TransactionEnvelope + Transaction + MegaTransactionExt,
    Tx: RecoveredTx<E>,
{
    fn into_commit_parts(self) -> TxParts<E::TxType> {
        parts_of(self.tx())
    }
}

impl<E, T> TxCommitMeta<E> for Recovered<T>
where
    E: TransactionEnvelope + Transaction + MegaTransactionExt,
    Self: RecoveredTx<E>,
{
    fn into_commit_parts(self) -> TxParts<E::TxType> {
        parts_of(self.tx())
    }
}

impl<E, T> TxCommitMeta<E> for EnrichedMegaTx<T>
where
    E: TransactionEnvelope + Transaction + MegaTransactionExt,
    T: RecoveredTx<E>,
{
    fn into_commit_parts(self) -> TxParts<E::TxType> {
        parts_of(self.tx())
    }
}

pub(crate) fn parts_of<E>(tx: &E) -> TxParts<E::TxType>
where
    E: TransactionEnvelope + Transaction + MegaTransactionExt,
{
    TxParts { tx_type: tx.tx_type(), tx_hash: tx.tx_hash(), gas_limit: tx.gas_limit() }
}

/// A block executor was given a block environment that does not fit its configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExecutorConfigError {
    /// Paris is not active at the block, so the block would pay a pre-merge block reward.
    #[error("Paris is not active at the block")]
    ParisInactive,
    /// Regolith is not active at the block; `MegaETH` assumes it always is.
    #[error("Regolith is not active at the block")]
    RegolithInactive,
    /// Canyon is not active at the block; `MegaETH` assumes it always is.
    #[error("Canyon is not active at the block")]
    CanyonInactive,
    /// Isthmus is not active at the block; `MegaETH` assumes it always is.
    #[error("Isthmus is not active at the block")]
    IsthmusInactive,
    /// An OP hardfork that `MegaETH` does not support is active at the block.
    #[error("OP hardfork {fork} is active at the block, which MegaETH does not support")]
    UnsupportedOpHardfork {
        /// The active fork.
        fork: OpHardfork,
    },
    /// The block number does not fit in 64 bits.
    #[error("block number {number} does not fit in 64 bits")]
    BlockNumberOverflow {
        /// Number in the block environment.
        number: U256,
    },
    /// The block timestamp does not fit in 64 bits.
    #[error("block timestamp {timestamp} does not fit in 64 bits")]
    TimestampOverflow {
        /// Timestamp in the block environment.
        timestamp: U256,
    },
    /// The EVM's spec is not the one the hardfork schedule resolves at the block.
    #[error("spec {cfg} in the EVM config is not the scheduled spec {schedule}")]
    SpecMismatch {
        /// Spec in the EVM config.
        cfg: MegaSpecId,
        /// Spec the schedule resolves at the block's timestamp.
        schedule: MegaSpecId,
    },
    /// The block limits' gas limit is not the block environment's.
    #[error("block limits gas limit {limits} is not the block gas limit {env}")]
    BlockGasLimitMismatch {
        /// Gas limit in the block limits.
        limits: u64,
        /// Gas limit in the block environment.
        env: u64,
    },
    /// The block environment's chain id is not the chain's.
    #[error("block environment chain id {env} is not the chain id {chain}")]
    ChainIdMismatch {
        /// Chain id in the block environment.
        env: u64,
        /// Chain id of the chain configuration.
        chain: u64,
    },
}

/// Classification of a [`SequencerRegistryValidationError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SequencerRegistryErrorKind {
    /// A hardfork requiring `SequencerRegistry` bootstrap or upgrade parameters is active, but
    /// those parameters were not configured on the hardfork schedule.
    MissingConfig,
    /// The pre-block `applyPendingChanges()` system call failed before producing an execution
    /// result (for example, an EVM execution error or a storage/SALT lookup error surfaced as
    /// `EVMError::Custom`).
    SystemCallFailed,
    /// The pre-block `applyPendingChanges()` system call executed but reverted or halted.
    SystemCallReverted,
    /// The on-chain `SequencerRegistry` state or bootstrap seed violated a pre-block validation
    /// invariant (such as an unexpected code hash, missing contract account, or zero system
    /// address).
    Validation,
}

/// The `SequencerRegistry` rejected a block's setup.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SequencerRegistryValidationError {
    kind: SequencerRegistryErrorKind,
    message: String,
}

impl SequencerRegistryValidationError {
    /// Creates a new `SequencerRegistry` validation error with the given classification and
    /// message.
    pub fn new(kind: SequencerRegistryErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    /// Returns the structured classification of this failure.
    pub const fn kind(&self) -> SequencerRegistryErrorKind {
        self.kind
    }

    /// Returns the human-readable error detail.
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Error type for additional reasons of an invalid transaction. If one transaction is invalid, it
/// will never be able to be included in a block and should be discarded.
#[derive(Debug, Clone, thiserror::Error)]
pub enum MegaTxLimitExceededError {
    /// Transaction gas limit exceeded.
    #[error("Transaction gas limit exceeded: tx_gas_limit={tx_gas_limit} > limit={limit}")]
    TransactionGasLimit {
        /// Transaction gas limit used by current transaction
        tx_gas_limit: u64,
        /// Transaction gas limit limit
        limit: u64,
    },
    /// Transaction encode size limit exceeded.
    #[error("Transaction encode size limit exceeded: tx_size={tx_size} > limit={limit}")]
    TransactionEncodeSizeLimit {
        /// Transaction encode size used by current transaction
        tx_size: u64,
        /// Transaction encode size limit
        limit: u64,
    },

    /// Transaction data availability size limit exceeded.
    #[error(
        "Transaction data availability size limit exceeded: da_size={da_size} > limit={limit}"
    )]
    DataAvailabilitySizeLimit {
        /// Data availability size used by current transaction
        da_size: u64,
        /// Data availability size limit
        limit: u64,
    },
}

impl MegaTxLimitExceededError {
    /// The amount of the resource used by the current transaction.
    pub fn usage(&self) -> u64 {
        match self {
            Self::TransactionGasLimit { tx_gas_limit, .. } => *tx_gas_limit,
            Self::TransactionEncodeSizeLimit { tx_size, .. } => *tx_size,
            Self::DataAvailabilitySizeLimit { da_size, .. } => *da_size,
        }
    }

    /// The limit of the resource.
    pub fn limit(&self) -> u64 {
        match self {
            Self::TransactionGasLimit { limit, .. } |
            Self::TransactionEncodeSizeLimit { limit, .. } |
            Self::DataAvailabilitySizeLimit { limit, .. } => *limit,
        }
    }
}

impl InvalidTxError for MegaTxLimitExceededError {
    fn is_nonce_too_low(&self) -> bool {
        false
    }

    fn as_invalid_tx_err(&self) -> Option<&InvalidTransaction> {
        // MegaETH's resource-limit errors have no upstream `InvalidTransaction` counterpart.
        None
    }
}

/// Error type for block-level limit exceeded. These errors are thrown when the block has already
/// exceeded its limit (from a previous transaction) and no more transactions can be added.
#[derive(Debug, Clone, thiserror::Error)]
pub enum MegaBlockLimitExceededError {
    /// Block transactions data limit reached.
    #[error("Block transactions data limit reached: block_used={block_used} >= limit={limit}")]
    TransactionDataLimit {
        /// Transaction data used by block so far
        block_used: u64,
        /// Block transactions data limit
        limit: u64,
    },

    /// Block KV update limit reached.
    #[error("Block KV update limit reached: block_used={block_used} >= limit={limit}")]
    KVUpdateLimit {
        /// KV updates used by block so far
        block_used: u64,
        /// Block KV update limit
        limit: u64,
    },

    /// Block compute gas limit reached.
    #[error("Block compute gas limit reached: block_used={block_used} >= limit={limit}")]
    ComputeGasLimit {
        /// Compute gas used by block so far
        block_used: u64,
        /// Block compute gas limit
        limit: u64,
    },

    /// Block transactions encode size limit exceeded.
    #[error("Block transactions encode size limit exceeded: block_used={block_used} + tx_used={tx_used} > limit={limit}")]
    TransactionEncodeSizeLimit {
        /// Transaction encode size used by block so far
        block_used: u64,
        /// Transaction encode size used by current transaction
        tx_used: u64,
        /// Block transactions encode size limit
        limit: u64,
    },

    /// Block data availability size limit exceeded.
    #[error("Block data availability size limit exceeded: block_used={block_used} + tx_used={tx_used} > limit={limit}")]
    DataAvailabilitySizeLimit {
        /// Data availability size used by block so far
        block_used: u64,
        /// Data availability size used by current transaction
        tx_used: u64,
        /// Block data availability size limit
        limit: u64,
    },

    /// Block state growth limit reached.
    #[error("Block state growth limit reached: block_used={block_used} >= limit={limit}")]
    StateGrowthLimit {
        /// State growth used by block so far
        block_used: u64,
        /// Block state growth limit
        limit: u64,
    },
}

impl MegaBlockLimitExceededError {
    /// The total amount of the resource used by the block so far.
    pub fn block_used(&self) -> u64 {
        match self {
            Self::TransactionDataLimit { block_used, .. } |
            Self::KVUpdateLimit { block_used, .. } |
            Self::ComputeGasLimit { block_used, .. } |
            Self::TransactionEncodeSizeLimit { block_used, .. } |
            Self::DataAvailabilitySizeLimit { block_used, .. } |
            Self::StateGrowthLimit { block_used, .. } => *block_used,
        }
    }

    /// The limit of the resource.
    pub fn limit(&self) -> u64 {
        match self {
            Self::TransactionDataLimit { limit, .. } |
            Self::KVUpdateLimit { limit, .. } |
            Self::ComputeGasLimit { limit, .. } |
            Self::TransactionEncodeSizeLimit { limit, .. } |
            Self::DataAvailabilitySizeLimit { limit, .. } |
            Self::StateGrowthLimit { limit, .. } => *limit,
        }
    }
}

impl InvalidTxError for MegaBlockLimitExceededError {
    fn is_nonce_too_low(&self) -> bool {
        false
    }

    fn as_invalid_tx_err(&self) -> Option<&InvalidTransaction> {
        // Block-level limit errors have no upstream `InvalidTransaction` counterpart.
        None
    }
}

/// Identifies which stage of block execution produced a state change.
///
/// The state commit hook no longer carries this label, so it is kept for `MegaETH`'s own
/// pre/post-block bookkeeping and for the ordering guarantees documented on the block executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChangeSource {
    /// Change produced by the transaction at the given index within the block.
    Transaction(usize),
    /// Change produced before any transaction ran.
    PreBlock(StateChangePreBlockSource),
    /// Change produced after every transaction ran.
    PostBlock(StateChangePostBlockSource),
}

/// The pre-block stage that produced a state change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChangePreBlockSource {
    /// EIP-4788 beacon block root contract call.
    BeaconRootContract,
    /// EIP-2935 block hashes contract call.
    BlockHashesContract,
}

/// The post-block stage that produced a state change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChangePostBlockSource {
    /// Block reward and withdrawal balance increments.
    BalanceIncrements,
}

/// The execution outcome of system call in `MegaETH`.
#[derive(Debug, Clone)]
pub struct MegaSystemCallOutcome {
    /// Source of the state change
    pub source: StateChangeSource,
    /// The post-call evm state
    pub state: EvmState,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compile-and-run pin for the deref chain downstream code reads through.
    ///
    /// `BlockTxOutcome` derefs to [`MegaTransactionOutcome`], which derefs to
    /// [`ResultAndState`] — so `outcome.result` / `outcome.state` resolve through two hops and
    /// the resource dimensions through one. mega-reth reads exactly these shapes (borrows,
    /// clones and `Copy` scalars; it never constructs the type and never moves a non-`Copy`
    /// field out). Restructuring the deref chain turns this test red before it turns a
    /// downstream build red.
    #[test]
    fn test_outcome_deref_chain_carries_downstream_access_shapes() {
        use mega_evm::MegaTransactionOutcome;
        use revm::{
            context::result::{ExecutionResult, Output, ResultGas, SuccessReason},
            state::EvmState,
        };

        fn borrows_state(_: &EvmState) {}

        let inner = MegaTransactionOutcome {
            result_and_state: ResultAndState {
                result: ExecutionResult::<MegaHaltReason>::Success {
                    reason: SuccessReason::Stop,
                    gas: ResultGas::default(),
                    logs: Vec::new(),
                    output: Output::Call(alloy_primitives::Bytes::new()),
                },
                state: EvmState::default(),
            },
            data_size: 1,
            kv_updates: 2,
            compute_gas_used: 3,
            state_growth_used: 4,
        };

        // One hop: MegaTransactionOutcome -> ResultAndState.
        assert!(inner.result.is_success());
        borrows_state(&inner.state);
        let _cloned: ExecutionResult<MegaHaltReason> = inner.result.clone();

        let mut outcome = BlockTxOutcome { tx: (), tx_size: 0, da_size: 0, depositor: None, inner };

        // Two hops: BlockTxOutcome -> MegaTransactionOutcome -> ResultAndState.
        assert!(outcome.result.is_success());
        borrows_state(&outcome.state);
        let _cloned: ExecutionResult<MegaHaltReason> = outcome.result.clone();
        let _state: EvmState = outcome.state.clone();
        let _mutable: &mut EvmState = &mut outcome.state;

        // One hop for the resource dimensions (`Copy` scalars may leave through a deref).
        let kv: u64 = outcome.kv_updates;
        assert_eq!((kv, outcome.compute_gas_used, outcome.state_growth_used), (2, 3, 4));
    }

    #[test]
    fn test_transaction_limit_error_reports_usage_and_limit() {
        let cases = [
            (MegaTxLimitExceededError::TransactionGasLimit { tx_gas_limit: 31, limit: 30 }, 31, 30),
            (
                MegaTxLimitExceededError::TransactionEncodeSizeLimit { tx_size: 101, limit: 100 },
                101,
                100,
            ),
            (
                MegaTxLimitExceededError::DataAvailabilitySizeLimit { da_size: 11, limit: 10 },
                11,
                10,
            ),
        ];

        for (error, expected_usage, expected_limit) in cases {
            assert_eq!(error.usage(), expected_usage);
            assert_eq!(error.limit(), expected_limit);
            assert!(!error.is_nonce_too_low());
        }
    }

    #[test]
    fn test_block_limit_error_reports_block_usage_and_limit() {
        let cases = [
            (MegaBlockLimitExceededError::TransactionDataLimit { block_used: 1, limit: 10 }, 1, 10),
            (MegaBlockLimitExceededError::KVUpdateLimit { block_used: 2, limit: 11 }, 2, 11),
            (MegaBlockLimitExceededError::ComputeGasLimit { block_used: 3, limit: 12 }, 3, 12),
            (
                MegaBlockLimitExceededError::TransactionEncodeSizeLimit {
                    block_used: 4,
                    tx_used: 1,
                    limit: 13,
                },
                4,
                13,
            ),
            (
                MegaBlockLimitExceededError::DataAvailabilitySizeLimit {
                    block_used: 5,
                    tx_used: 1,
                    limit: 14,
                },
                5,
                14,
            ),
            (MegaBlockLimitExceededError::StateGrowthLimit { block_used: 6, limit: 15 }, 6, 15),
        ];

        for (error, expected_block_used, expected_limit) in cases {
            assert_eq!(error.block_used(), expected_block_used);
            assert_eq!(error.limit(), expected_limit);
            assert!(!error.is_nonce_too_low());
        }
    }

    /// A `MegaETH` resource-limit rejection has no upstream `InvalidTransaction` counterpart, so
    /// both error types answer `as_invalid_tx_err` with `None` for every variant. reth-side
    /// classification consumes this answer as "drop this transaction", not "abort payload
    /// building" — the mega-reth integration owns pinning that reading; this pins the answer.
    #[test]
    fn test_limit_errors_have_no_invalid_transaction_counterpart() {
        let tx_errors = [
            MegaTxLimitExceededError::TransactionGasLimit { tx_gas_limit: 31, limit: 30 },
            MegaTxLimitExceededError::TransactionEncodeSizeLimit { tx_size: 101, limit: 100 },
            MegaTxLimitExceededError::DataAvailabilitySizeLimit { da_size: 11, limit: 10 },
        ];
        for error in tx_errors {
            assert!(error.as_invalid_tx_err().is_none(), "no counterpart for {error}");
        }

        let block_errors = [
            MegaBlockLimitExceededError::TransactionDataLimit { block_used: 1, limit: 10 },
            MegaBlockLimitExceededError::KVUpdateLimit { block_used: 2, limit: 11 },
            MegaBlockLimitExceededError::ComputeGasLimit { block_used: 3, limit: 12 },
            MegaBlockLimitExceededError::TransactionEncodeSizeLimit {
                block_used: 4,
                tx_used: 1,
                limit: 13,
            },
            MegaBlockLimitExceededError::DataAvailabilitySizeLimit {
                block_used: 5,
                tx_used: 1,
                limit: 14,
            },
            MegaBlockLimitExceededError::StateGrowthLimit { block_used: 6, limit: 15 },
        ];
        for error in block_errors {
            assert!(error.as_invalid_tx_err().is_none(), "no counterpart for {error}");
        }
    }

    #[test]
    fn test_sequencer_registry_validation_error_kinds_and_display() {
        let cases = [
            (
                SequencerRegistryErrorKind::MissingConfig,
                "Rex5 active but SequencerRegistryConfig not configured",
            ),
            (
                SequencerRegistryErrorKind::SystemCallFailed,
                "SequencerRegistry applyPendingChanges() system call failed: custom error",
            ),
            (
                SequencerRegistryErrorKind::SystemCallReverted,
                "SequencerRegistry applyPendingChanges() reverted or halted",
            ),
            (
                SequencerRegistryErrorKind::Validation,
                "SequencerRegistry deployed but _currentSystemAddress is zero",
            ),
        ];

        for (kind, message) in cases {
            let err = SequencerRegistryValidationError::new(kind, message);
            assert_eq!(err.kind(), kind);
            assert_eq!(err.message(), message);
            assert_eq!(alloc::string::ToString::to_string(&err), message);
        }
    }
}
