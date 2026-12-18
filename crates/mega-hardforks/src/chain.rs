//! Canonical per-chain `MegaETH` hardfork schedules.
//!
//! This is the single source of truth for when each [`MegaHardfork`] activates on
//! the known `MegaETH` chains, and for the schedule every other chain falls back to.
//! Tools that need a real chain schedule (the `mega-evme` replay command,
//! Foundry-based tooling, integration tests) should use [`hardfork_schedule`] or
//! [`known_hardfork_schedule`] rather than re-declaring timestamps locally.
//!
//! Per-fork parameters that are chain-specific data — the
//! [`SequencerRegistryConfig`] seeded at Rex5 activation and the
//! [`SequencerRegistryRex6Config`] seeded at Rex6 activation — are attached here too.

use core::num::NonZeroU64;

use alloy_hardforks::ForkCondition;
use alloy_primitives::{address, Address};

use crate::{
    MegaHardfork, MegaHardforkConfig, MegaHardforks, SequencerRegistryConfig,
    SequencerRegistryRex6Config,
};

/// `MegaETH` mainnet chain ID.
pub const MAINNET_CHAIN_ID: u64 = 4326;

/// `MegaETH` testnet v2 chain ID.
pub const TESTNET_CHAIN_ID: u64 = 6343;

/// Governance parameter seeded into the v2.0.0 `SequencerRegistry` at Rex6 init on both
/// live networks: the minimum scheduling-to-activation delay (`_minRotationDelay`), in
/// blocks. Must equal the `rex6MinRotationDelay` the operator genesis attaches; the live
/// value is readable via `minRotationDelay()` on `0x6342…0006`. One constant for both
/// schedules, so a network diverging from the other is a deliberate edit rather than a
/// silent difference.
const REX6_MIN_ROTATION_DELAY: SequencerRegistryRex6Config =
    SequencerRegistryRex6Config::new(NonZeroU64::new(21_600).unwrap());

/// A canonical registry bootstrap, checked for non-zero roles at compile time.
const fn registry(initial_sequencer: Address, initial_admin: Address) -> SequencerRegistryConfig {
    match SequencerRegistryConfig::new(initial_sequencer, initial_admin) {
        Ok(config) => config,
        Err(_) => panic!("canonical SequencerRegistry roles must be non-zero"),
    }
}

/// Canonical hardfork schedule for `MegaETH` mainnet (chain `4326`).
pub fn mainnet_hardforks() -> MegaHardforkConfig {
    MegaHardforkConfig::new()
        .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0))
        .with_mega(MegaHardfork::MiniRex1, ForkCondition::Timestamp(1764845637))
        .with_mega(MegaHardfork::MiniRex2, ForkCondition::Timestamp(1764849932))
        .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(1764851940))
        .with_mega(MegaHardfork::Rex1, ForkCondition::Timestamp(1766282400))
        .with_mega(MegaHardfork::Rex2, ForkCondition::Timestamp(1770246000))
        .with_mega(MegaHardfork::Rex3, ForkCondition::Timestamp(1771639200))
        .with_mega(MegaHardfork::Rex4, ForkCondition::Timestamp(1776659200))
        .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(1780632000))
        .with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(1787626800))
        // Seeded values read from the on-chain SequencerRegistry (0x6342…0006) at
        // Rex5 init: INITIAL_SEQUENCER (slot 5) and the admin (slot 2). At replay
        // time these only satisfy the activation guard — the live system address
        // is read from forked registry storage.
        .with_sequencer_registry(
            const {
                registry(
                    address!("0x7a49197dd1ebb8d38c67e4eb7626af6ade432445"),
                    address!("0x92e0e0b15e3e99b32c9ed9ad284f939553c7b7d6"),
                )
            },
        )
        .with_sequencer_registry_rex6(REX6_MIN_ROTATION_DELAY)
}

/// Canonical hardfork schedule for `MegaETH` testnet v2 (chain `6343`).
pub fn testnet_hardforks() -> MegaHardforkConfig {
    MegaHardforkConfig::new()
        .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0))
        .with_mega(MegaHardfork::MiniRex1, ForkCondition::Never)
        .with_mega(MegaHardfork::MiniRex2, ForkCondition::Never)
        .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(1764694618))
        .with_mega(MegaHardfork::Rex1, ForkCondition::Timestamp(1766147599))
        .with_mega(MegaHardfork::Rex2, ForkCondition::Timestamp(1770116400))
        .with_mega(MegaHardfork::Rex3, ForkCondition::Timestamp(1771380000))
        .with_mega(MegaHardfork::Rex4, ForkCondition::Timestamp(1776400000))
        .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(1780459200))
        .with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(1786330800))
        // Seeded values read from the on-chain SequencerRegistry (0x6342…0006) at
        // Rex5 init on testnet: INITIAL_SEQUENCER (slot 5) and the admin (slot 2).
        // At replay time these only satisfy the activation guard — the live system
        // address is read from forked registry storage.
        .with_sequencer_registry(
            const {
                registry(
                    address!("0xB8DB54eBA7Ae650d14F362de461516a4FF1551FC"),
                    address!("0x1d9BD232C44B39341e670B735c7F423c40426b34"),
                )
            },
        )
        .with_sequencer_registry_rex6(REX6_MIN_ROTATION_DELAY)
}

/// Returns the published hardfork schedule for a known `MegaETH` chain, or `None` for any other
/// chain ID.
pub fn known_hardfork_schedule(chain_id: u64) -> Option<MegaHardforkConfig> {
    match chain_id {
        MAINNET_CHAIN_ID => Some(mainnet_hardforks()),
        TESTNET_CHAIN_ID => Some(testnet_hardforks()),
        _ => None,
    }
}

/// The placeholder registry roles of [`all_activated_hardforks`]: the `MegaETH` system address,
/// `MEGA_SYSTEM_ADDRESS` in `mega-evm`. This crate does not depend on the EVM, so the value is
/// repeated here; `mega-executor` pins the two equal.
const FALLBACK_REGISTRY_ROLE: Address = address!("0xA887dCB9D5f39Ef79272801d05Abdf707CFBbD1d");

/// All `MegaETH` hardforks activated at genesis.
///
/// Used for unknown chains and local/standalone execution where the chain has no
/// published schedule. Rex5 requires a [`SequencerRegistryConfig`] (block
/// execution fails pre-block without one), and an unknown chain has no published
/// roles, so both roles are seeded with the `MegaETH` system address
/// (`MEGA_SYSTEM_ADDRESS`) as a placeholder. The placeholder only matters when
/// bootstrapping a fresh registry: on a chain whose registry is already deployed,
/// the live roles are read from the registry's storage.
///
/// Rex6 (active at genesis here too) likewise requires a
/// [`SequencerRegistryRex6Config`] for the v2.0.0 registry deploy. The fallback
/// seeds the smallest valid rotation delay (1 block) so local and dev chains can
/// exercise rotations without friction; a real network must attach a
/// governance-approved value in its published schedule when it schedules Rex6.
///
/// The rung is named explicitly rather than following the latest fork. These
/// chains run at genesis, so the rung *is* their semantics from block zero, with
/// no fork boundary to separate an old rule from a new one. Introducing a fork
/// must therefore not move them: a devnet that produced history under this
/// fallback would otherwise replay differently — through [`hardfork_schedule`],
/// which is what `mega-evme replay` resolves an unknown chain ID with — against
/// the same binary that produced it. Advancing this rung is a deliberate edit; it
/// currently names `Rex6`, the latest fork.
pub fn all_activated_hardforks() -> MegaHardforkConfig {
    MegaHardforkConfig::new()
        .with_all_activated_through(Some(MegaHardfork::Rex6))
        .with_sequencer_registry(const { registry(FALLBACK_REGISTRY_ROLE, FALLBACK_REGISTRY_ROLE) })
        .with_sequencer_registry_rex6(SequencerRegistryRex6Config::new(NonZeroU64::MIN))
}

/// Returns the canonical hardfork schedule for a chain ID.
///
/// Mainnet (`4326`) and testnet v2 (`6343`) use their published schedules; any
/// other chain gets [`all_activated_hardforks`].
pub fn hardfork_schedule(chain_id: u64) -> MegaHardforkConfig {
    let schedule = known_hardfork_schedule(chain_id).unwrap_or_else(all_activated_hardforks);
    // The canonical schedules are edited by hand; a malformed edit must fail at the first
    // resolution, not at the first block that happens to expose it.
    debug_assert_eq!(schedule.validate_schedule(), Ok(()));
    schedule
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fallback runs every fork through its pinned rung from genesis, carries both registry
    /// parameter sets, and is a valid schedule.
    #[test]
    fn test_all_activated_hardforks_runs_the_pinned_rung_from_genesis() {
        let hf = all_activated_hardforks();

        for fork in MegaHardfork::VARIANTS {
            let expected = if *fork <= MegaHardfork::Rex6 {
                ForkCondition::Timestamp(0)
            } else {
                ForkCondition::Never
            };
            assert_eq!(hf.mega_fork_activation(*fork), expected, "{fork:?}");
        }
        assert_eq!(hf.hardfork(0), Some(MegaHardfork::Rex6));
        assert_eq!(hf.hardfork(u64::MAX), Some(MegaHardfork::Rex6));
        assert_eq!(
            hf.sequencer_registry_config(),
            Some(&registry(FALLBACK_REGISTRY_ROLE, FALLBACK_REGISTRY_ROLE))
        );
        assert_eq!(
            hf.sequencer_registry_rex6_config()
                .map(SequencerRegistryRex6Config::min_rotation_delay),
            Some(NonZeroU64::MIN)
        );
        assert_eq!(hf.validate_schedule(), Ok(()));
    }

    #[test]
    fn test_hardfork_schedule_dispatches_by_chain_id() {
        assert_eq!(hardfork_schedule(MAINNET_CHAIN_ID), mainnet_hardforks());
        assert_eq!(hardfork_schedule(TESTNET_CHAIN_ID), testnet_hardforks());
        assert_eq!(hardfork_schedule(1), all_activated_hardforks());
        assert_eq!(hardfork_schedule(0xdead_beef), all_activated_hardforks());
    }
}
