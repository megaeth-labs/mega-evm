//! `MegaETH` hardfork identities, the fork-order schedule trait, per-fork parameters, and the
//! canonical per-chain schedules.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]
#![cfg_attr(docsrs, feature(doc_cfg, doc_auto_cfg))]
#![cfg_attr(not(any(feature = "std", test)), no_std)]

#[cfg_attr(not(any(feature = "std", test)), macro_use)]
#[cfg(not(feature = "std"))]
extern crate alloc;

mod chain;
mod hardfork;
mod params;

pub use chain::*;
pub use hardfork::*;
pub use params::*;

pub use alloy_hardforks;
pub use alloy_op_hardforks;
