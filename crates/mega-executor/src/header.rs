//! Canonical header assembly from execution and commitment outputs.

use alloy_consensus::{constants::EMPTY_WITHDRAWALS, Header, EMPTY_OMMER_ROOT_HASH};
use alloy_eips::{eip7685::EMPTY_REQUESTS_HASH, merge::BEACON_NONCE};
use alloy_primitives::{Bloom, B256};
use mega_hardforks::alloy_op_hardforks::OpHardforks;

use crate::{
    config::ChainConfig,
    env::{ecotone_blob_gas, DerivedBlockEnv},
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

/// The commitments do not fit the fork active at the block.
#[derive(Debug, thiserror::Error)]
pub enum HeaderAssemblyError {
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
