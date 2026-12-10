//! Canonical header assembly from execution and commitment outputs.

use alloy_consensus::{Header, EMPTY_OMMER_ROOT_HASH};
use alloy_eips::merge::BEACON_NONCE;
use alloy_primitives::{Bloom, B256};

use crate::{
    config::ChainConfig,
    env::{ecotone_blob_gas, DerivedBlockEnv},
    roots::{calculate_requests_hash, resolve_withdrawals_root},
};

/// Resolved commitments and execution totals for a block header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecomputedRoots {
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
    /// Fork-resolved withdrawals root.
    pub withdrawals_root: Option<B256>,
    /// Fork-resolved EIP-7685 requests hash.
    pub requests_hash: Option<B256>,
}

/// Fork-specific commitments prevented header assembly.
#[derive(Debug, thiserror::Error)]
pub enum HeaderAssemblyError {
    /// Neither the parent nor the current state supplies an Isthmus withdrawals root.
    #[error("missing Isthmus withdrawals root")]
    MissingWithdrawalsRoot,
    /// The supplied withdrawals root conflicts with the active fork.
    #[error("withdrawals root {actual:?} does not match the expected root {expected:?}")]
    InvalidWithdrawalsRoot {
        /// Root allowed by the fork.
        expected: Option<B256>,
        /// Root supplied by the caller.
        actual: Option<B256>,
    },
    /// The supplied requests hash conflicts with the active fork.
    #[error("requests hash {actual:?} does not match the expected hash {expected:?}")]
    InvalidRequestsHash {
        /// Hash allowed by the fork.
        expected: Option<B256>,
        /// Hash supplied by the caller.
        actual: Option<B256>,
    },
}

/// Assembles a `MegaETH` block header from the environment and precomputed commitments.
pub fn assemble_header(
    env: &DerivedBlockEnv,
    roots: &PrecomputedRoots,
    chain: &ChainConfig,
) -> Result<Header, HeaderAssemblyError> {
    let withdrawals_root =
        resolve_withdrawals_root(chain, env.timestamp, None, roots.withdrawals_root)?;
    if withdrawals_root != roots.withdrawals_root {
        return Err(HeaderAssemblyError::InvalidWithdrawalsRoot {
            expected: withdrawals_root,
            actual: roots.withdrawals_root,
        });
    }

    let requests_hash = calculate_requests_hash(chain, env.timestamp);
    if requests_hash != roots.requests_hash {
        return Err(HeaderAssemblyError::InvalidRequestsHash {
            expected: requests_hash,
            actual: roots.requests_hash,
        });
    }

    let blob_gas = ecotone_blob_gas(chain, env.timestamp);
    Ok(Header {
        parent_hash: env.parent_hash,
        ommers_hash: EMPTY_OMMER_ROOT_HASH,
        beneficiary: env.beneficiary,
        state_root: roots.state_root,
        transactions_root: roots.transactions_root,
        receipts_root: roots.receipts_root,
        withdrawals_root,
        logs_bloom: roots.logs_bloom,
        difficulty: env.difficulty,
        number: env.number,
        gas_limit: env.gas_limit,
        gas_used: roots.gas_used,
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
