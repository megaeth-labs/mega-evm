//! Tests for Rex2 hardfork features.

mod inspect_instructions;
mod inspector_selfdestruct;
mod keyless_deploy;
mod keyless_sandbox_extreme;
mod keyless_sandbox_hook;
mod keyless_sandbox_inspector;
mod keyless_sandbox_support;
#[cfg(feature = "inspectors")]
mod keyless_sandbox_trace;
mod oracle_hint;
mod selfdestruct;
