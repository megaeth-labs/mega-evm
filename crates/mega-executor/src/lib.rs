//! `MegaETH` block execution.
//!
//! The engine-neutral modules compile without an EVM. The `evm` feature adds the fork → spec
//! mapping, the block executor built on `mega-evm`, and the block-level entry points over it.
#![cfg_attr(docsrs, feature(doc_cfg, doc_auto_cfg))]
#![cfg_attr(not(any(feature = "std", test)), no_std)]

extern crate alloc;

/// State commitment.
pub mod commitment;
/// Chain configuration.
pub mod config;
/// Block environment derivation.
pub mod env;
/// Block header assembly.
pub mod header;
/// Block root formulas.
pub mod roots;

#[cfg(feature = "evm")]
mod evm;
#[cfg(feature = "evm")]
pub use evm::*;

#[cfg(feature = "evm")]
pub use op_alloy_flz;

pub use commitment::{CommitmentEngine, CommitmentOutput};
#[cfg(feature = "genesis")]
pub use config::GenesisError;
pub use config::{BaseFeeParamsKind, ChainConfig};
pub use env::{
    derive_block_env, derive_block_env_from_header, derive_extra_data, BlockAttributes,
    DerivedBlockEnv, EnvDerivationError,
};
pub use header::{assemble_header, HeaderAssemblyError, PrecomputedRoots};

#[cfg(test)]
mod tests;
