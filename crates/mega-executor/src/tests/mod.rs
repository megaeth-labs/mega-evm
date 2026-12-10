#[cfg(feature = "genesis")]
mod genesis;
mod golden;
mod mainnet;

use alloy_primitives::B256;
use mega_hardforks::alloy_op_hardforks::OpHardforks;

use crate::ChainConfig;

/// The message passer root a commitment engine reports: from Isthmus on, the recomputed root
/// when the passer's storage changed and the parent's otherwise; nothing before Isthmus.
fn message_passer_root(
    chain: &ChainConfig,
    timestamp: u64,
    parent_root: Option<B256>,
    computed_root: Option<B256>,
) -> Option<B256> {
    chain.is_isthmus_active_at_timestamp(timestamp).then(|| computed_root.or(parent_root)).flatten()
}

#[cfg(feature = "evm")]
#[test]
fn test_unknown_chains_use_ethereum_fees() {
    use alloy_eips::eip1559::BaseFeeParams;

    use crate::{BaseFeeParamsKind, ChainConfig};

    let chain = ChainConfig::from_chain_id(1337);

    assert_eq!(chain.base_fee_params, BaseFeeParamsKind::Constant(BaseFeeParams::ethereum()));
}
