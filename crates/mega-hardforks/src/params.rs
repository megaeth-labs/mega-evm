use core::num::NonZeroU64;

use alloy_primitives::Address;

/// Bootstrap configuration for `SequencerRegistry`, seeded when Rex5 activates.
///
/// The initial system address is fixed to `MEGA_SYSTEM_ADDRESS` at genesis and is not
/// configurable: pre-Rex5 components (payload executor, txpool, replay) all assume the system tx
/// sender equals the legacy constant, and a configurable initial value would silently break those
/// invariants. After Rex5 activation, the system address can be
/// rotated via the registry's scheduling/apply flow.
///
/// These values seed the `SequencerRegistry` only when Rex5 activates; pre-Rex5 blocks read the
/// system address from the legacy constant and ignore this struct entirely. Both roles are
/// non-zero by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequencerRegistryConfig {
    initial_sequencer: Address,
    initial_admin: Address,
}

impl SequencerRegistryConfig {
    /// Creates the configuration, rejecting a zero sequencer or admin.
    pub const fn new(
        initial_sequencer: Address,
        initial_admin: Address,
    ) -> Result<Self, ParamsError> {
        if initial_sequencer.0.const_is_zero() {
            return Err(ParamsError::ZeroInitialSequencer);
        }
        if initial_admin.0.const_is_zero() {
            return Err(ParamsError::ZeroInitialAdmin);
        }
        Ok(Self { initial_sequencer, initial_admin })
    }

    /// The initial sequencer (mini-block signing key) seeded at Rex5 activation.
    pub const fn initial_sequencer(&self) -> Address {
        self.initial_sequencer
    }

    /// The initial admin of the registry, seeded at Rex5 activation.
    pub const fn initial_admin(&self) -> Address {
        self.initial_admin
    }
}

/// Rotation-hardening configuration for `SequencerRegistry` v2.0.0, seeded when Rex6 activates.
///
/// The value seeds the registry's `_minRotationDelay` storage slot when Rex6 activates:
/// on a fresh Rex6 bootstrap it is written alongside the other seeded slots, and on the
/// in-place v1.0.0 → v2.0.0 upgrade it is the only slot written. The contract exposes no
/// setter, so this is the effective delay until a future bytecode upgrade.
///
/// Kept separate from the Rex5 [`SequencerRegistryConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequencerRegistryRex6Config {
    min_rotation_delay: NonZeroU64,
}

impl SequencerRegistryRex6Config {
    /// Creates the configuration.
    pub const fn new(min_rotation_delay: NonZeroU64) -> Self {
        Self { min_rotation_delay }
    }

    /// The minimum number of blocks between scheduling a sequencer change and its activation
    /// block, seeded into the registry at Rex6 activation.
    pub const fn min_rotation_delay(&self) -> NonZeroU64 {
        self.min_rotation_delay
    }
}

/// An invalid per-fork parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::Error)]
pub enum ParamsError {
    /// The `SequencerRegistry` initial sequencer is the zero address.
    #[display("SequencerRegistryConfig initial sequencer must not be zero")]
    ZeroInitialSequencer,
    /// The `SequencerRegistry` initial admin is the zero address.
    #[display("SequencerRegistryConfig initial admin must not be zero")]
    ZeroInitialAdmin,
    /// The `SequencerRegistry` minimum rotation delay is zero, which disables the reaction window
    /// the delay exists to guarantee. [`SequencerRegistryRex6Config::new`] takes a
    /// [`NonZeroU64`]; decoders that read a plain integer report a zero with this.
    #[display("SequencerRegistryRex6Config minimum rotation delay must not be zero")]
    ZeroMinRotationDelay,
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::address;

    const TEST_SEQUENCER: Address = address!("0xBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB");
    const TEST_ADMIN: Address = address!("0xCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC");

    #[test]
    fn test_new_keeps_non_zero_roles() {
        let config = SequencerRegistryConfig::new(TEST_SEQUENCER, TEST_ADMIN).unwrap();
        assert_eq!(config.initial_sequencer(), TEST_SEQUENCER);
        assert_eq!(config.initial_admin(), TEST_ADMIN);
    }

    #[test]
    fn test_new_rejects_zero_initial_sequencer() {
        assert_eq!(
            SequencerRegistryConfig::new(Address::ZERO, TEST_ADMIN),
            Err(ParamsError::ZeroInitialSequencer)
        );
        assert_eq!(
            SequencerRegistryConfig::new(Address::ZERO, Address::ZERO),
            Err(ParamsError::ZeroInitialSequencer),
            "the sequencer is checked first"
        );
    }

    #[test]
    fn test_new_rejects_zero_initial_admin() {
        assert_eq!(
            SequencerRegistryConfig::new(TEST_SEQUENCER, Address::ZERO),
            Err(ParamsError::ZeroInitialAdmin)
        );
    }

    #[test]
    fn test_params_error_display_names_the_field() {
        assert_eq!(
            ParamsError::ZeroInitialSequencer.to_string(),
            "SequencerRegistryConfig initial sequencer must not be zero"
        );
        assert_eq!(
            ParamsError::ZeroInitialAdmin.to_string(),
            "SequencerRegistryConfig initial admin must not be zero"
        );
        assert_eq!(
            ParamsError::ZeroMinRotationDelay.to_string(),
            "SequencerRegistryRex6Config minimum rotation delay must not be zero"
        );
    }
}
