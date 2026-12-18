//! Block environment derivation from headers and payload attributes.

use core::cmp::Ordering;

use alloy_consensus::Header;
use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::{Address, Bytes, B256, B64, U256};
use mega_hardforks::alloy_op_hardforks::{OpHardfork, OpHardforks};
use op_alloy_consensus::{
    decode_holocene_extra_data, encode_holocene_extra_data, EIP1559ParamError,
};

use mega_hardforks::{MegaHardfork, MegaHardforks};

use crate::config::{unsupported_op_fork, ChainConfig};

/// Highest block gas limit that the node's header validation accepts.
pub(crate) const MAX_BLOCK_GAS_LIMIT: u64 = (1 << 63) - 1;

/// Longest extra data, in bytes, that the node's header validation accepts.
pub(crate) const MAX_EXTRA_DATA_SIZE: usize = 32;

/// Payload inputs used to derive a child block's environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockAttributes {
    /// Child timestamp in Unix seconds, later than the parent's.
    pub timestamp: u64,
    /// `PrevRandao` value for the child.
    pub prev_randao: B256,
    /// Beneficiary for the child.
    pub suggested_fee_recipient: Address,
    /// Parent beacon block root supplied by the payload: required from Ecotone on, absent before.
    pub parent_beacon_block_root: Option<B256>,
    /// Gas limit for the child, at most 2^63 - 1.
    pub gas_limit: u64,
    /// Encoded Holocene fee parameters, required from Holocene on. All zero selects the chain's
    /// parameters; a zero in only one of the two is invalid.
    pub eip1559_params: Option<B64>,
    /// Jovian minimum base fee in wei. Must be `None`, because `MegaETH` does not support Jovian.
    pub min_base_fee: Option<u64>,
    /// Header extra data before Holocene, at most 32 bytes. Must be `None` from Holocene on, where
    /// the fee parameters determine it.
    pub extra_data: Option<Bytes>,
}

/// Execution inputs independent of an EVM engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedBlockEnv {
    /// EIP-155 chain identifier.
    pub chain_id: u64,
    /// Block height.
    pub number: u64,
    /// Block timestamp in Unix seconds.
    pub timestamp: u64,
    /// Block fee recipient.
    pub beneficiary: Address,
    /// Maximum transaction gas for the block.
    pub gas_limit: u64,
    /// Base fee in wei.
    pub base_fee_per_gas: u64,
    /// Block difficulty, zero on OP chains.
    pub difficulty: U256,
    /// `PrevRandao` value exposed to execution.
    pub prev_randao: B256,
    /// Parent execution header hash.
    pub parent_hash: B256,
    /// Parent beacon block root carried in the execution header.
    pub parent_beacon_block_root: Option<B256>,
    /// Bytes carried in the execution header's extra-data field.
    pub extra_data: Bytes,
    /// Excess blob gas when Ecotone is active.
    pub excess_blob_gas: Option<u64>,
    /// Blob gas price in wei when Ecotone is active.
    pub blob_gasprice: Option<u128>,
    /// Most recent `MegaETH` fork activation at this block.
    pub active_hardfork: Option<MegaHardfork>,
}

#[cfg(feature = "evm")]
impl DerivedBlockEnv {
    /// Returns the execution spec active for this block: the spec of [`Self::active_hardfork`],
    /// or [`mega_evm::MegaSpecId::EQUIVALENCE`] when no `MegaETH` hardfork is active.
    pub const fn spec_id(&self) -> mega_evm::MegaSpecId {
        match self.active_hardfork {
            Some(fork) => crate::evm::hardfork_to_spec_id(fork),
            None => mega_evm::MegaSpecId::EQUIVALENCE,
        }
    }
}

/// A block environment could not be derived from the supplied inputs.
#[derive(Debug, thiserror::Error)]
pub enum EnvDerivationError {
    /// The parent has the largest representable block number.
    #[error("parent block number has no successor")]
    BlockNumberOverflow,
    /// The child is not later than its parent.
    #[error("timestamp {timestamp} is not after the parent's timestamp {parent}")]
    TimestampNotAfterParent {
        /// Timestamp of the parent.
        parent: u64,
        /// Timestamp of the child.
        timestamp: u64,
    },
    /// The child's gas limit is higher than a header may carry.
    #[error("gas limit {gas_limit} is above the maximum of 2^63 - 1")]
    GasLimitTooHigh {
        /// Gas limit of the child.
        gas_limit: u64,
    },
    /// An OP hardfork that `MegaETH` does not support is active at the block.
    #[error("OP hardfork {fork} is active at the block, which MegaETH does not support")]
    UnsupportedOpHardfork {
        /// The active fork.
        fork: OpHardfork,
    },
    /// The payload supplies a minimum base fee, which only Jovian defines.
    #[error("minBaseFee is not supported: MegaETH does not support Jovian")]
    UnsupportedMinBaseFee,
    /// The payload supplies extra data although Holocene is active.
    #[error("extra data supplied from Holocene on, where the fee parameters determine it")]
    UnexpectedExtraData,
    /// The payload supplies extra data longer than a header may carry.
    #[error("extra data of {len} bytes is longer than 32 bytes")]
    ExtraDataTooLong {
        /// Length of the extra data in bytes.
        len: usize,
    },
    /// Ecotone is active and no parent beacon block root was supplied.
    #[error("missing Ecotone parent beacon block root")]
    MissingParentBeaconBlockRoot,
    /// A parent beacon block root was supplied before Ecotone.
    #[error("parent beacon block root {supplied} supplied before Ecotone")]
    UnexpectedParentBeaconBlockRoot {
        /// Root supplied by the caller.
        supplied: B256,
    },
    /// The parent header has no base fee.
    #[error("parent header has no base fee")]
    MissingParentBaseFee,
    /// The parent used more gas than its limit.
    #[error("parent gas used {gas_used} exceeds its gas limit {gas_limit}")]
    ParentGasUsedExceedsLimit {
        /// Gas used by the parent.
        gas_used: u64,
        /// Gas limit of the parent.
        gas_limit: u64,
    },
    /// The computation of the next base fee overflows.
    #[error("next base fee overflows from the parent's base fee {parent}")]
    BaseFeeOverflow {
        /// Base fee of the parent.
        parent: u64,
    },
    /// The block's own header has no base fee.
    #[error("header has no base fee")]
    MissingBaseFee,
    /// The payload, the parent's extra data or the chain carries missing or invalid EIP-1559
    /// parameters.
    #[error(transparent)]
    FeeParams(#[from] EIP1559ParamError),
}

/// Derives a child environment from the parent and payload attributes.
pub fn derive_block_env(
    parent: &Header,
    attrs: &BlockAttributes,
    chain: &ChainConfig,
) -> Result<DerivedBlockEnv, EnvDerivationError> {
    let number = parent.number.checked_add(1).ok_or(EnvDerivationError::BlockNumberOverflow)?;
    let timestamp = attrs.timestamp;
    if timestamp <= parent.timestamp {
        return Err(EnvDerivationError::TimestampNotAfterParent {
            parent: parent.timestamp,
            timestamp,
        });
    }
    if attrs.gas_limit > MAX_BLOCK_GAS_LIMIT {
        return Err(EnvDerivationError::GasLimitTooHigh { gas_limit: attrs.gas_limit });
    }
    let extra_data = derive_extra_data(attrs, chain)?;
    match (chain.is_ecotone_active_at_timestamp(timestamp), attrs.parent_beacon_block_root) {
        (true, None) => return Err(EnvDerivationError::MissingParentBeaconBlockRoot),
        (false, Some(supplied)) => {
            return Err(EnvDerivationError::UnexpectedParentBeaconBlockRoot { supplied })
        }
        _ => {}
    }
    let base_fee_per_gas = next_base_fee(parent, timestamp, chain)?;
    let blob_gas = ecotone_blob_gas(chain, timestamp);

    Ok(DerivedBlockEnv {
        chain_id: chain.chain_id,
        number,
        timestamp,
        beneficiary: attrs.suggested_fee_recipient,
        gas_limit: attrs.gas_limit,
        base_fee_per_gas,
        difficulty: U256::ZERO,
        prev_randao: attrs.prev_randao,
        parent_hash: parent.hash_slow(),
        parent_beacon_block_root: attrs.parent_beacon_block_root,
        extra_data,
        excess_blob_gas: blob_gas,
        blob_gasprice: blob_gas.map(|_| 1),
        active_hardfork: chain.hardfork(timestamp),
    })
}

/// Derives execution inputs from an existing block header.
///
/// The header's difficulty and blob fields are not carried over: the difficulty is 0, and blobs are
/// priced at the minimum from Ecotone on.
///
/// The gas limit, the extra data and the parent beacon block root are copied without checking that
/// the chain accepts them. [`assemble_header`](crate::assemble_header) rejects any that it does
/// not, and the block executor rejects a missing root.
pub fn derive_block_env_from_header(
    header: &Header,
    chain: &ChainConfig,
) -> Result<DerivedBlockEnv, EnvDerivationError> {
    let timestamp = header.timestamp;
    check_op_forks(timestamp, chain)?;
    let base_fee_per_gas = header.base_fee_per_gas.ok_or(EnvDerivationError::MissingBaseFee)?;
    let blob_gas = ecotone_blob_gas(chain, timestamp);

    Ok(DerivedBlockEnv {
        chain_id: chain.chain_id,
        number: header.number,
        timestamp,
        beneficiary: header.beneficiary,
        gas_limit: header.gas_limit,
        base_fee_per_gas,
        difficulty: U256::ZERO,
        prev_randao: header.mix_hash,
        parent_hash: header.parent_hash,
        parent_beacon_block_root: header.parent_beacon_block_root,
        extra_data: header.extra_data.clone(),
        excess_blob_gas: blob_gas,
        blob_gasprice: blob_gas.map(|_| 1),
        active_hardfork: chain.hardfork(timestamp),
    })
}

/// Derives fork-specific extra data from payload attributes.
pub fn derive_extra_data(
    attrs: &BlockAttributes,
    chain: &ChainConfig,
) -> Result<Bytes, EnvDerivationError> {
    let timestamp = attrs.timestamp;
    check_op_forks(timestamp, chain)?;
    if attrs.min_base_fee.is_some() {
        return Err(EnvDerivationError::UnsupportedMinBaseFee);
    }
    if !chain.is_holocene_active_at_timestamp(timestamp) {
        let extra_data = attrs.extra_data.clone().unwrap_or_default();
        if extra_data.len() > MAX_EXTRA_DATA_SIZE {
            return Err(EnvDerivationError::ExtraDataTooLong { len: extra_data.len() });
        }
        return Ok(extra_data);
    }
    if attrs.extra_data.is_some() {
        return Err(EnvDerivationError::UnexpectedExtraData);
    }
    let params = attrs.eip1559_params.ok_or(EIP1559ParamError::NoEIP1559Params)?;
    let extra_data =
        encode_holocene_extra_data(params, chain.base_fee_params_at_timestamp(timestamp))?;
    // The encoder accepts a zero denominator or elasticity, which no header may carry.
    decode_holocene_extra_data(&extra_data)?;
    Ok(extra_data)
}

fn next_base_fee(
    parent: &Header,
    timestamp: u64,
    chain: &ChainConfig,
) -> Result<u64, EnvDerivationError> {
    if parent.gas_used > parent.gas_limit {
        return Err(EnvDerivationError::ParentGasUsedExceedsLimit {
            gas_used: parent.gas_used,
            gas_limit: parent.gas_limit,
        });
    }
    let params = if chain.is_holocene_active_at_timestamp(parent.timestamp) {
        let (elasticity, denominator) = decode_holocene_extra_data(&parent.extra_data)?;
        BaseFeeParams::new(denominator.into(), elasticity.into())
    } else {
        // `next_block_base_fee` returns the parent's fee unchanged for a zero in either parameter.
        let params = chain.base_fee_params_at_timestamp(timestamp);
        if params.max_change_denominator == 0 {
            return Err(EIP1559ParamError::ZeroDenominator.into());
        }
        if params.elasticity_multiplier == 0 {
            return Err(EIP1559ParamError::ZeroElasticity.into());
        }
        params
    };
    let parent_fee = parent.base_fee_per_gas.ok_or(EnvDerivationError::MissingParentBaseFee)?;
    if next_base_fee_overflows(parent, parent_fee, params) {
        return Err(EnvDerivationError::BaseFeeOverflow { parent: parent_fee });
    }
    let fee = params.next_block_base_fee(parent.gas_used, parent.gas_limit, parent_fee);
    Ok(fee.max(chain.min_base_fee))
}

/// Whether [`BaseFeeParams::next_block_base_fee`], whose arithmetic is unchecked, overflows.
///
/// Neither of `params` may be zero.
fn next_base_fee_overflows(parent: &Header, parent_fee: u64, params: BaseFeeParams) -> bool {
    let target = u128::from(parent.gas_limit) / params.elasticity_multiplier;
    let used = u128::from(parent.gas_used);
    if target == 0 {
        return false;
    }
    match (used.cmp(&target), target.checked_mul(params.max_change_denominator)) {
        (Ordering::Equal, _) | (Ordering::Less, Some(_)) => false,
        (_, None) => true,
        (Ordering::Greater, Some(divisor)) => {
            let increase = (u128::from(parent_fee) * (used - target) / divisor).max(1);
            increase > u128::from(u64::MAX - parent_fee)
        }
    }
}

fn check_op_forks(timestamp: u64, chain: &ChainConfig) -> Result<(), EnvDerivationError> {
    unsupported_op_fork(chain, timestamp)
        .map_or(Ok(()), |fork| Err(EnvDerivationError::UnsupportedOpHardfork { fork }))
}

pub(crate) fn ecotone_blob_gas(chain: &ChainConfig, timestamp: u64) -> Option<u64> {
    chain.is_ecotone_active_at_timestamp(timestamp).then_some(0)
}
