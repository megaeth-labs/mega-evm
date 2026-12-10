use alloy_primitives::Address;

use crate::{HardforkParams, HardforkParamsError, MegaHardfork};

/// Bootstrap configuration for `SequencerRegistry` (attached to Rex5 via [`HardforkParams`]).
///
/// The initial system address is fixed to [`MEGA_SYSTEM_ADDRESS`](crate::MEGA_SYSTEM_ADDRESS)
/// at genesis and is not configurable: pre-Rex5 components (payload executor, txpool, replay)
/// all assume the system tx sender equals the legacy constant, and a configurable initial value
/// would silently break those invariants. After Rex5 activation, the system address can be
/// rotated via the registry's scheduling/apply flow.
///
/// Field names carry an explicit `rex5_` prefix because these values seed the
/// `SequencerRegistry` only when Rex5 activates; pre-Rex5 blocks read the system address
/// from the legacy constant and ignore this struct entirely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequencerRegistryConfig {
    /// The initial sequencer (mini-block signing key) seeded at Rex5 activation.
    pub rex5_initial_sequencer: Address,
    /// The initial admin for the registry, seeded at Rex5 activation.
    pub rex5_initial_admin: Address,
}

impl HardforkParams for SequencerRegistryConfig {
    const FORK: MegaHardfork = MegaHardfork::Rex5;

    fn validate(&self) -> Result<(), HardforkParamsError> {
        if self.rex5_initial_sequencer.is_zero() {
            return Err(HardforkParamsError {
                message: "SequencerRegistryConfig.rex5_initial_sequencer must not be zero".into(),
            });
        }
        if self.rex5_initial_admin.is_zero() {
            return Err(HardforkParamsError {
                message: "SequencerRegistryConfig.rex5_initial_admin must not be zero".into(),
            });
        }
        Ok(())
    }
}

/// Rotation-hardening configuration for `SequencerRegistry` v2.0.0 (attached to Rex6 via
/// [`HardforkParams`]).
///
/// The value seeds the registry's `_minRotationDelay` storage slot when Rex6 activates:
/// on a fresh Rex6 bootstrap it is written alongside the other seeded slots, and on the
/// in-place v1.0.0 → v2.0.0 upgrade it is the only slot written. The contract exposes no
/// setter, so this is the effective delay until a future bytecode upgrade.
///
/// Kept separate from the Rex5-pinned [`SequencerRegistryConfig`], with the same
/// fork-prefixed field-naming convention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequencerRegistryRex6Config {
    /// The minimum number of blocks between scheduling a sequencer change and its activation
    /// block, seeded into the registry at Rex6 activation.
    pub rex6_min_rotation_delay: u64,
}

impl HardforkParams for SequencerRegistryRex6Config {
    const FORK: MegaHardfork = MegaHardfork::Rex6;

    fn validate(&self) -> Result<(), HardforkParamsError> {
        // A zero delay disables the reaction window the field exists to guarantee, so it is a
        // structural invariant rather than a policy choice.
        if self.rex6_min_rotation_delay == 0 {
            return Err(HardforkParamsError {
                message: "SequencerRegistryRex6Config.rex6_min_rotation_delay must not be zero"
                    .into(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::address;

    const TEST_SEQUENCER: Address = address!("0xBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB");
    const TEST_ADMIN: Address = address!("0xCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC");

    fn test_config() -> SequencerRegistryConfig {
        SequencerRegistryConfig {
            rex5_initial_sequencer: TEST_SEQUENCER,
            rex5_initial_admin: TEST_ADMIN,
        }
    }

    #[test]
    fn test_validate_rejects_zero_rex5_initial_sequencer() {
        let mut config = test_config();
        config.rex5_initial_sequencer = Address::ZERO;
        let err = config.validate().expect_err("zero rex5_initial_sequencer must be rejected");
        assert!(
            err.message.contains("rex5_initial_sequencer must not be zero"),
            "unexpected message: {}",
            err.message,
        );
    }

    #[test]
    fn test_validate_rejects_zero_rex5_initial_admin() {
        let mut config = test_config();
        config.rex5_initial_admin = Address::ZERO;
        let err = config.validate().expect_err("zero rex5_initial_admin must be rejected");
        assert!(
            err.message.contains("rex5_initial_admin must not be zero"),
            "unexpected message: {}",
            err.message,
        );
    }

    #[test]
    fn test_validate_rejects_zero_min_rotation_delay() {
        let config = SequencerRegistryRex6Config { rex6_min_rotation_delay: 0 };
        let err = config.validate().expect_err("zero rex6_min_rotation_delay must be rejected");
        assert!(
            err.message.contains("rex6_min_rotation_delay must not be zero"),
            "unexpected message: {}",
            err.message,
        );
    }
}
