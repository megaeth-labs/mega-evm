//! Canonical per-chain `MegaETH` hardfork schedules.
//!
//! This is the single source of truth for when each [`MegaHardfork`] activates on
//! the known `MegaETH` chains. Tools that need a real chain schedule (the
//! `mega-evme` replay command, Foundry-based tooling, integration tests) should
//! use [`known_hardfork_schedule`] rather than re-declaring timestamps locally.
//!
//! Per-fork parameters that are chain-specific data — the
//! [`SequencerRegistryConfig`] seeded at Rex5 activation and the
//! [`SequencerRegistryRex6Config`] seeded at Rex6 activation — are attached here too.

use core::num::NonZeroU64;

use alloy_hardforks::ForkCondition;
use alloy_primitives::{address, Address};

use crate::{
    MegaHardfork, MegaHardforkConfig, SequencerRegistryConfig, SequencerRegistryRex6Config,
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
