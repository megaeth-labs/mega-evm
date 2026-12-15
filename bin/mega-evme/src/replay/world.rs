//! The world a replayed block executes in, built from its authenticated header.
//!
//! Both replay drivers turn a fetched block into the same pieces: the block
//! environment its transactions read, and the block-level execution context
//! (parent hash, beacon root, extra data, block limits) the executor is built
//! with. Each driver orders these steps around its own fetches and reports a
//! failure in its own shape — the single-transaction driver fails the run, the
//! batch driver fails the block's remaining targets — so this module hands out
//! the pieces rather than one assembled world.

use alloy_consensus::BlockHeader;
use alloy_primitives::B256;
use alloy_rpc_types_eth::Block;
use mega_evm::{alloy_evm::EvmEnv, revm::primitives::eip4844, MegaSpecId};
use mega_executor::{
    build_evm_env, derive_block_env_from_header, ChainConfig, MegaBlockExecutionCtx,
};
use op_alloy_rpc_types::Transaction;
use tracing::trace;

use super::{ReplayError, ReplayHardforks, Result};

/// Build the EVM environment `block` executes in under `spec`, as a node derives it from the
/// header.
///
/// The blob fee is the one exception: it is priced from the header's `excess_blob_gas` rather
/// than the node's fixed minimum, so blob-fee-sensitive opcodes (e.g. `BLOBBASEFEE`) match
/// on-chain semantics during replay, and a header without the field is rejected.
pub(super) fn retrieve_block_env(
    block: &Block<Transaction>,
    chain: &ChainConfig,
    spec: MegaSpecId,
) -> Result<EvmEnv<MegaSpecId>> {
    let excess_blob_gas = block.header.excess_blob_gas().ok_or_else(|| {
        ReplayError::Other(format!(
            "block header missing excess_blob_gas (block {})",
            block.number()
        ))
    })?;

    let derived = derive_block_env_from_header(&block.header.inner, chain).map_err(|err| {
        ReplayError::Other(format!("cannot derive block {} environment: {err}", block.number()))
    })?;
    let mut evm_env = build_evm_env(&derived);
    evm_env.cfg_env.set_spec_and_mainnet_gas_params(spec);
    evm_env.block_env.set_blob_excess_gas_and_price(
        excess_blob_gas,
        eip4844::BLOB_BASE_FEE_UPDATE_FRACTION_CANCUN,
    );

    // Logged under the replay command's target, where this line has always
    // come from, so existing `RUST_LOG` filters keep matching it.
    trace!(
        target: "mega_evme::replay::cmd",
        block_env = ?evm_env.block_env,
        "Block environment retrieved"
    );
    Ok(evm_env)
}

/// Build the block-level execution context `block` executes under, forked from
/// the parent block `parent_hash`.
///
/// The block limits come from `hardforks` at the block's timestamp, so a spec
/// override moves them together with the EVM semantics. A schedule with no fork
/// active at that timestamp has no limits to execute under; that failure is
/// returned as the schedule's own message, which each driver reports in its own
/// shape.
pub(super) fn block_ctx(
    hardforks: &ReplayHardforks<'_>,
    block: &Block<Transaction>,
    parent_hash: B256,
) -> std::result::Result<MegaBlockExecutionCtx, String> {
    let block_limits =
        hardforks.block_limits(block.header.timestamp(), block.header.gas_limit())?;
    Ok(MegaBlockExecutionCtx::new(
        parent_hash,
        block.header.parent_beacon_block_root(),
        block.header.extra_data().clone(),
        block_limits,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::Header as ConsensusHeader;
    use alloy_rpc_types_eth::Header as RpcHeader;
    use mega_evm::revm::context_interface::block::BlobExcessGasAndPrice;

    fn make_block(excess_blob_gas: Option<u64>) -> Block<Transaction> {
        let inner = ConsensusHeader {
            base_fee_per_gas: Some(1_000_000),
            excess_blob_gas,
            ..Default::default()
        };
        Block::empty(RpcHeader::new(inner))
    }

    #[test]
    fn test_retrieve_block_env_sets_blob_fee_from_header() {
        let excess_blob_gas: u64 = 786_432;
        let block = make_block(Some(excess_blob_gas));

        let env = retrieve_block_env(&block, &ChainConfig::mainnet(), MegaSpecId::REX6)
            .expect("should build block env")
            .block_env;

        let expected = BlobExcessGasAndPrice::new(
            excess_blob_gas,
            eip4844::BLOB_BASE_FEE_UPDATE_FRACTION_CANCUN,
        );
        assert_eq!(env.blob_excess_gas_and_price, Some(expected));
    }

    #[test]
    fn test_retrieve_block_env_zero_excess_blob_gas_yields_min_price() {
        let block = make_block(Some(0));

        let env = retrieve_block_env(&block, &ChainConfig::mainnet(), MegaSpecId::REX6)
            .expect("should build block env")
            .block_env;

        let blob = env.blob_excess_gas_and_price.expect("blob fields populated");
        assert_eq!(blob.excess_blob_gas, 0);
        assert_eq!(blob.blob_gasprice, u128::from(eip4844::MIN_BLOB_GASPRICE));
    }

    #[test]
    fn test_retrieve_block_env_missing_base_fee_errors() {
        let inner = ConsensusHeader { excess_blob_gas: Some(0), ..Default::default() };
        let block = Block::empty(RpcHeader::new(inner));

        let err = retrieve_block_env(&block, &ChainConfig::mainnet(), MegaSpecId::REX6)
            .expect_err("should reject a header without a base fee");
        assert!(
            matches!(&err, ReplayError::Other(msg) if msg.contains("header has no base fee")),
            "{err:?}"
        );
    }

    #[test]
    fn test_retrieve_block_env_missing_excess_blob_gas_errors() {
        let block = make_block(None);

        let err = retrieve_block_env(&block, &ChainConfig::mainnet(), MegaSpecId::REX6)
            .expect_err("should reject pre-Cancun header");
        match err {
            ReplayError::Other(msg) => assert!(
                msg.contains("excess_blob_gas"),
                "error should mention missing field, got: {msg}"
            ),
            other => panic!("unexpected error variant: {other:?}"),
        }
    }
}
