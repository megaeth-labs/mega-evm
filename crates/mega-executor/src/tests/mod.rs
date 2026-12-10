#[cfg(feature = "genesis")]
mod genesis;
mod golden;
mod mainnet;
#[cfg(all(feature = "genesis", feature = "evm"))]
mod schedule;

#[cfg(feature = "evm")]
#[test]
fn test_unknown_chains_use_ethereum_fees() {
    use alloy_eips::eip1559::BaseFeeParams;

    use crate::{BaseFeeParamsKind, ChainConfig};

    let chain = ChainConfig::from_chain_id(1337);

    assert_eq!(chain.base_fee_params, BaseFeeParamsKind::Constant(BaseFeeParams::ethereum()));
}
