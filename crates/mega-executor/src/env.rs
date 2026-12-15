//! Block environment derivation from headers and payload attributes.

use alloy_consensus::Header;
use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::{Address, Bytes, B256, B64, U256};
use mega_hardforks::alloy_op_hardforks::{OpHardfork, OpHardforks};
use op_alloy_consensus::{
    decode_holocene_extra_data, encode_holocene_extra_data, EIP1559ParamError,
};

use mega_hardforks::{MegaHardfork, MegaHardforks};

use crate::config::{unsupported_op_fork, ChainConfig};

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
    /// Gas limit for the child.
    pub gas_limit: u64,
    /// Encoded Holocene fee parameters, required from Holocene on. All zero selects the chain's
    /// parameters; a zero in only one of the two is invalid.
    pub eip1559_params: Option<B64>,
    /// Jovian minimum base fee in wei. Must be `None`, because `MegaETH` does not support Jovian.
    pub min_base_fee: Option<u64>,
    /// Header extra data before Holocene. Must be `None` from Holocene on, where the fee
    /// parameters determine it.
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
/// The extra data and the parent beacon block root are copied without checking that they fit the
/// fork. [`assemble_header`](crate::assemble_header) rejects either that does not, and the block
/// executor rejects a missing root.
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
        return Ok(attrs.extra_data.clone().unwrap_or_default());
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
    let fee = parent.next_block_base_fee(params).ok_or(EnvDerivationError::MissingParentBaseFee)?;
    Ok(fee.max(chain.min_base_fee))
}

fn check_op_forks(timestamp: u64, chain: &ChainConfig) -> Result<(), EnvDerivationError> {
    unsupported_op_fork(chain, timestamp)
        .map_or(Ok(()), |fork| Err(EnvDerivationError::UnsupportedOpHardfork { fork }))
}

pub(crate) fn ecotone_blob_gas(chain: &ChainConfig, timestamp: u64) -> Option<u64> {
    chain.is_ecotone_active_at_timestamp(timestamp).then_some(0)
}
