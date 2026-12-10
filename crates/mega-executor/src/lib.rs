//! `MegaETH` block execution.
//!
//! The engine-neutral modules compile without an EVM. The `evm` feature adds the fork → spec
//! mapping and the block executor built on `mega-evm`.
#![cfg_attr(docsrs, feature(doc_cfg, doc_auto_cfg))]
#![cfg_attr(not(any(feature = "std", test)), no_std)]

#[cfg(all(feature = "evm", not(feature = "std")))]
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
