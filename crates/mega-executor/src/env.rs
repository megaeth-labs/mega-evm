//! Block environment derivation from headers and payload attributes.

use alloy_consensus::Header;
use alloy_eips::eip1559::{calc_next_block_base_fee, BaseFeeParams};
use alloy_primitives::{Address, Bytes, B256, B64, U256};
use mega_hardforks::alloy_op_hardforks::OpHardforks;
use op_alloy_consensus::{
    decode_holocene_extra_data, decode_jovian_extra_data, encode_holocene_extra_data,
    encode_jovian_extra_data, EIP1559ParamError,
};

use mega_hardforks::{MegaHardfork, MegaHardforks};

use crate::config::ChainConfig;

/// Payload inputs used to derive a child block's environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockAttributes {
    /// Child timestamp in Unix seconds.
    pub timestamp: u64,
    /// `PrevRandao` value for the child.
    pub prev_randao: B256,
    /// Beneficiary for the child.
    pub suggested_fee_recipient: Address,
    /// Parent beacon block root supplied by the payload.
    pub parent_beacon_block_root: Option<B256>,
    /// Gas limit for the child.
    pub gas_limit: u64,
    /// Encoded Holocene or Jovian fee parameters.
    pub eip1559_params: Option<B64>,
    /// Jovian minimum base fee in wei.
    pub min_base_fee: Option<u64>,
    /// Optional header extra data used before Holocene.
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
    /// Blob gas used when Ecotone is active.
    pub blob_gas_used: Option<u64>,
    /// Blob gas price in wei when Ecotone is active.
    pub blob_gasprice: Option<u128>,
    /// Most recent `MegaETH` fork activation at this block.
    pub active_hardfork: Option<MegaHardfork>,
}

/// A child environment could not be derived from the supplied inputs.
#[derive(Debug, thiserror::Error)]
pub enum EnvDerivationError {
    /// The parent has the largest representable block number.
    #[error("parent block number has no successor")]
    BlockNumberOverflow,
    /// The payload supplies a minimum base fee before Jovian.
    #[error("minBaseFee is not supported before Jovian")]
    UnsupportedMinBaseFee,
    /// The payload has invalid fork-specific fee or extra-data parameters.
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
    let extra_data = derive_extra_data(attrs, chain)?;
    let blob_gas = ecotone_blob_gas(chain, timestamp);

    Ok(DerivedBlockEnv {
        chain_id: chain.chain_id,
        number,
        timestamp,
        beneficiary: attrs.suggested_fee_recipient,
        gas_limit: attrs.gas_limit,
        base_fee_per_gas: next_base_fee(parent, timestamp, chain).unwrap_or_default(),
        difficulty: U256::ZERO,
        prev_randao: attrs.prev_randao,
        parent_hash: parent.hash_slow(),
        parent_beacon_block_root: attrs.parent_beacon_block_root,
        extra_data,
        excess_blob_gas: blob_gas,
        blob_gas_used: blob_gas,
        blob_gasprice: blob_gas.map(|_| 1),
        active_hardfork: chain.hardfork(timestamp),
    })
}

/// Derives execution inputs from an existing block header.
pub fn derive_block_env_from_header(
    header: &Header,
    chain: &ChainConfig,
) -> Result<DerivedBlockEnv, EnvDerivationError> {
    let timestamp = header.timestamp;
    let blob_gas = ecotone_blob_gas(chain, timestamp);

    Ok(DerivedBlockEnv {
        chain_id: chain.chain_id,
        number: header.number,
        timestamp,
        beneficiary: header.beneficiary,
        gas_limit: header.gas_limit,
        base_fee_per_gas: header.base_fee_per_gas.unwrap_or_default(),
        difficulty: U256::ZERO,
        prev_randao: header.mix_hash,
        parent_hash: header.parent_hash,
        parent_beacon_block_root: header.parent_beacon_block_root,
        extra_data: header.extra_data.clone(),
        excess_blob_gas: blob_gas,
        blob_gas_used: blob_gas,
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
    if chain.is_jovian_active_at_timestamp(timestamp) {
        let min_base_fee = attrs.min_base_fee.ok_or(EIP1559ParamError::MinBaseFeeNotSet)?;
        let params = attrs.eip1559_params.ok_or(EIP1559ParamError::NoEIP1559Params)?;
        return Ok(encode_jovian_extra_data(
            params,
            chain.base_fee_params_at_timestamp(timestamp),
            min_base_fee,
        )?);
    }
    if attrs.min_base_fee.is_some() {
        return Err(EnvDerivationError::UnsupportedMinBaseFee);
    }
    if chain.is_holocene_active_at_timestamp(timestamp) {
        let params = attrs.eip1559_params.ok_or(EIP1559ParamError::NoEIP1559Params)?;
        return Ok(encode_holocene_extra_data(
            params,
            chain.base_fee_params_at_timestamp(timestamp),
        )?);
    }
    Ok(attrs.extra_data.clone().unwrap_or_default())
}

fn next_base_fee(parent: &Header, timestamp: u64, chain: &ChainConfig) -> Option<u64> {
    let fee = if chain.is_jovian_active_at_timestamp(parent.timestamp) {
        let (elasticity, denominator, floor) = decode_jovian_extra_data(&parent.extra_data).ok()?;
        let params = BaseFeeParams::new(denominator.into(), elasticity.into());
        let gas_used = parent.gas_used.max(parent.blob_gas_used.unwrap_or_default());
        calc_next_block_base_fee(
            gas_used,
            parent.gas_limit,
            parent.base_fee_per_gas.unwrap_or_default(),
            params,
        )
        .max(floor)
    } else if chain.is_holocene_active_at_timestamp(parent.timestamp) {
        let (elasticity, denominator) = decode_holocene_extra_data(&parent.extra_data).ok()?;
        let params = BaseFeeParams::new(denominator.into(), elasticity.into());
        parent.next_block_base_fee(params).unwrap_or_default()
    } else {
        parent.next_block_base_fee(chain.base_fee_params_at_timestamp(timestamp))?
    };
    Some(fee.max(chain.min_base_fee))
}

pub(crate) fn ecotone_blob_gas(chain: &ChainConfig, timestamp: u64) -> Option<u64> {
    chain.is_ecotone_active_at_timestamp(timestamp).then_some(0)
}
