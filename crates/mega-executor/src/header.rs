//! Canonical header assembly from execution and commitment outputs.

use alloy_consensus::{constants::EMPTY_WITHDRAWALS, Header, EMPTY_OMMER_ROOT_HASH};
use alloy_eips::{eip7685::EMPTY_REQUESTS_HASH, merge::BEACON_NONCE};
use alloy_primitives::{Bloom, B256};
use mega_hardforks::alloy_op_hardforks::{OpHardfork, OpHardforks};
use op_alloy_consensus::{decode_holocene_extra_data, EIP1559ParamError};

use crate::{
    config::{unsupported_op_fork, ChainConfig},
    env::{ecotone_blob_gas, DerivedBlockEnv, MAX_BLOCK_GAS_LIMIT, MAX_EXTRA_DATA_SIZE},
};

/// A block's commitments and execution totals, as computed by its execution and commitment
/// engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockCommitments {
    /// Post-state root from the commitment engine.
    pub state_root: B256,
    /// Ordered transaction trie root.
    pub transactions_root: B256,
    /// Ordered receipt trie root.
    pub receipts_root: B256,
    /// Bloom of transaction logs.
    pub logs_bloom: Bloom,
    /// Total gas used by included transactions.
    pub gas_used: u64,
    /// `L2ToL1MessagePasser` storage root after the block, as
    /// [`CommitmentOutput::withdrawals_root`](crate::CommitmentOutput::withdrawals_root) reports
    /// it: required from Isthmus on, absent before.
    pub withdrawals_root: Option<B256>,
}

/// The environment or the commitments do not fit the chain at the block.
#[derive(Debug, thiserror::Error)]
pub enum HeaderAssemblyError {
    /// The block environment's chain id is not the chain's.
    #[error("block environment chain id {env} is not the chain id {chain}")]
    ChainIdMismatch {
        /// Chain id in the block environment.
        env: u64,
        /// Chain id of the chain configuration.
        chain: u64,
    },
    /// An OP hardfork that `MegaETH` does not support is active at the block.
    #[error("OP hardfork {fork} is active at the block, which MegaETH does not support")]
    UnsupportedOpHardfork {
        /// The active fork.
        fork: OpHardfork,
    },
    /// Holocene is active and the extra data does not encode valid fee parameters.
    #[error("invalid Holocene extra data: {0}")]
    ExtraData(#[from] EIP1559ParamError),
    /// The extra data is longer than a header may carry.
    #[error("extra data of {len} bytes is longer than 32 bytes")]
    ExtraDataTooLong {
        /// Length of the extra data in bytes.
        len: usize,
    },
    /// The gas limit is higher than a header may carry.
    #[error("gas limit {gas_limit} is above the maximum of 2^63 - 1")]
    GasLimitTooHigh {
        /// Gas limit in the block environment.
        gas_limit: u64,
    },
    /// The block used more gas than its limit.
    #[error("gas used {gas_used} exceeds the block gas limit {gas_limit}")]
    GasUsedExceedsLimit {
        /// Gas used in the commitments.
        gas_used: u64,
        /// Gas limit in the block environment.
        gas_limit: u64,
    },
    /// Ecotone is active and the environment has no parent beacon block root.
    #[error("missing Ecotone parent beacon block root")]
    MissingParentBeaconBlockRoot,
    /// The environment has a parent beacon block root before Ecotone.
    #[error("parent beacon block root {supplied} supplied before Ecotone")]
    UnexpectedParentBeaconBlockRoot {
        /// Root supplied by the caller.
        supplied: B256,
    },
    /// Isthmus is active and no message passer root was supplied.
    #[error("missing Isthmus withdrawals root")]
    MissingWithdrawalsRoot,
    /// A message passer root was supplied before Isthmus.
    #[error("withdrawals root {supplied} supplied before Isthmus")]
    UnexpectedWithdrawalsRoot {
        /// Root supplied by the caller.
        supplied: B256,
    },
}

/// Assembles a `MegaETH` block header from the environment and the block's commitments.
///
/// The requests hash, and the withdrawals root before Isthmus, follow from the fork schedule.
pub fn assemble_header(
    env: &DerivedBlockEnv,
    commitments: &BlockCommitments,
    chain: &ChainConfig,
) -> Result<Header, HeaderAssemblyError> {
    if env.chain_id != chain.chain_id {
        return Err(HeaderAssemblyError::ChainIdMismatch {
            env: env.chain_id,
            chain: chain.chain_id,
        });
    }
    if let Some(fork) = unsupported_op_fork(chain, env.timestamp) {
        return Err(HeaderAssemblyError::UnsupportedOpHardfork { fork });
    }
    if chain.is_holocene_active_at_timestamp(env.timestamp) {
        decode_holocene_extra_data(&env.extra_data)?;
    } else if env.extra_data.len() > MAX_EXTRA_DATA_SIZE {
        return Err(HeaderAssemblyError::ExtraDataTooLong { len: env.extra_data.len() });
    }
    if env.gas_limit > MAX_BLOCK_GAS_LIMIT {
        return Err(HeaderAssemblyError::GasLimitTooHigh { gas_limit: env.gas_limit });
    }
    if commitments.gas_used > env.gas_limit {
        return Err(HeaderAssemblyError::GasUsedExceedsLimit {
            gas_used: commitments.gas_used,
            gas_limit: env.gas_limit,
        });
    }
    let ecotone = chain.is_ecotone_active_at_timestamp(env.timestamp);
    match (ecotone, env.parent_beacon_block_root) {
        (true, None) => return Err(HeaderAssemblyError::MissingParentBeaconBlockRoot),
        (false, Some(supplied)) => {
            return Err(HeaderAssemblyError::UnexpectedParentBeaconBlockRoot { supplied })
        }
        _ => {}
    }

    let isthmus = chain.is_isthmus_active_at_timestamp(env.timestamp);
    let withdrawals_root = match (isthmus, commitments.withdrawals_root) {
        (true, Some(root)) => Some(root),
        (true, None) => return Err(HeaderAssemblyError::MissingWithdrawalsRoot),
        (false, Some(supplied)) => {
            return Err(HeaderAssemblyError::UnexpectedWithdrawalsRoot { supplied })
        }
        (false, None) => {
            chain.is_canyon_active_at_timestamp(env.timestamp).then_some(EMPTY_WITHDRAWALS)
        }
    };
    let requests_hash = isthmus.then_some(EMPTY_REQUESTS_HASH);

    let blob_gas = ecotone_blob_gas(chain, env.timestamp);
    Ok(Header {
        parent_hash: env.parent_hash,
        ommers_hash: EMPTY_OMMER_ROOT_HASH,
        beneficiary: env.beneficiary,
        state_root: commitments.state_root,
        transactions_root: commitments.transactions_root,
        receipts_root: commitments.receipts_root,
        withdrawals_root,
        logs_bloom: commitments.logs_bloom,
        difficulty: env.difficulty,
        number: env.number,
        gas_limit: env.gas_limit,
        gas_used: commitments.gas_used,
        timestamp: env.timestamp,
        extra_data: env.extra_data.clone(),
        mix_hash: env.prev_randao,
        nonce: BEACON_NONCE.into(),
        base_fee_per_gas: Some(env.base_fee_per_gas),
        blob_gas_used: blob_gas,
        excess_blob_gas: blob_gas,
        parent_beacon_block_root: env.parent_beacon_block_root,
        requests_hash,
        block_access_list_hash: None,
        slot_number: None,
    })
}
