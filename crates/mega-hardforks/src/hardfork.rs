#[cfg(not(feature = "std"))]
use alloc as std;

use alloy_hardforks::{
    EthereumHardfork, EthereumHardforks, ForkCondition, Hardfork, ParseHardforkError,
};
use alloy_op_hardforks::{OpHardfork, OpHardforks};
use alloy_primitives::{BlockTimestamp, U256};
use auto_impl::auto_impl;
use core::str::FromStr;
use std::collections::BTreeMap;

use crate::{SequencerRegistryConfig, SequencerRegistryRex6Config};

/// Declares [`MegaHardfork`] and [`MegaHardfork::VARIANTS`] from one list, so a fork cannot be
/// declared without being listed.
macro_rules! mega_hardforks {
    ($($(#[$attr:meta])* $fork:ident,)+) => {
        /// The name of `MegaETH` hardforks. It is expected to mix with [`EthereumHardfork`] and
        /// [`OpHardfork`].
        #[derive(
            Debug, Copy, Clone, Eq, PartialEq, PartialOrd, Ord, Hash,
            serde::Serialize, serde::Deserialize,
        )]
        pub enum MegaHardfork {
            $($(#[$attr])* $fork,)+
        }

        impl MegaHardfork {
            /// All hardfork variants, in declaration order.
            pub const VARIANTS: &'static [Self] = &[$(Self::$fork,)+];
        }
    };
}

mega_hardforks! {
    /// The first hardfork.
    MiniRex,
    /// The first alias hardfork: rolls behavior back to Equivalence on its own rung.
    MiniRex1,
    /// The second alias hardfork: restores `MiniRex` behavior on its own rung.
    MiniRex2,
    /// The fourth hardfork.
    Rex,
    /// The fifth hardfork (first patch to Rex).
    Rex1,
    /// The sixth hardfork (second patch to Rex).
    Rex2,
    /// The seventh hardfork (third patch to Rex).
    Rex3,
    /// The eighth hardfork (fourth patch to Rex).
    Rex4,
    /// The ninth hardfork (fifth patch to Rex).
    Rex5,
    /// The tenth hardfork (sixth patch to Rex).
    Rex6,
}

impl MegaHardfork {
    /// Returns variant as `str`.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::MiniRex => "MiniRex",
            Self::MiniRex1 => "MiniRex1",
            Self::MiniRex2 => "MiniRex2",
            Self::Rex => "Rex",
            Self::Rex1 => "Rex1",
            Self::Rex2 => "Rex2",
            Self::Rex3 => "Rex3",
            Self::Rex4 => "Rex4",
            Self::Rex5 => "Rex5",
            Self::Rex6 => "Rex6",
        }
    }

    /// The genesis `config` key carrying this fork's activation timestamp.
    pub const fn genesis_key(self) -> &'static str {
        match self {
            Self::MiniRex => "miniRexTime",
            Self::MiniRex1 => "miniRex1Time",
            Self::MiniRex2 => "miniRex2Time",
            Self::Rex => "rexTime",
            Self::Rex1 => "rex1Time",
            Self::Rex2 => "rex2Time",
            Self::Rex3 => "rex3Time",
            Self::Rex4 => "rex4Time",
            Self::Rex5 => "rex5Time",
            Self::Rex6 => "rex6Time",
        }
    }

    /// Whether this fork is an alias: a rung of its own whose behavior belongs to an earlier
    /// fork (`MiniRex1` rolls behavior back to before `MiniRex`, `MiniRex2` restores `MiniRex`).
    pub const fn is_alias(self) -> bool {
        matches!(self, Self::MiniRex1 | Self::MiniRex2)
    }

    /// Whether this fork introduces new behavior — it is not an alias. Alias forks
    /// (`MiniRex1`, `MiniRex2`) schedule a rung whose behavior belongs to an earlier fork.
    pub(crate) const fn introduces_behavior(self) -> bool {
        !self.is_alias()
    }
}

impl FromStr for MegaHardfork {
    type Err = ParseHardforkError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.to_lowercase();
        Self::VARIANTS
            .iter()
            .find(|fork| fork.name().to_lowercase() == lower)
            .copied()
            .ok_or_else(|| ParseHardforkError::new(format!("Unknown hardfork: {s}")))
    }
}

impl Hardfork for MegaHardfork {
    fn name(&self) -> &'static str {
        Self::name(self)
    }
}

impl core::fmt::Display for MegaHardfork {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Whether `forks[i]` is the `i`-th declared fork for every index.
///
/// The reverse scan in [`MegaHardforks::hardfork`] and every fork-order comparison read a fork's
/// discriminant as its position in [`MegaHardfork::VARIANTS`], so a reordered, duplicated or
/// skipped entry must fail the build.
const fn follows_declaration_order(forks: &[MegaHardfork]) -> bool {
    let mut i = 0;
    while i < forks.len() {
        if forks[i] as usize != i {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    follows_declaration_order(MegaHardfork::VARIANTS),
    "MegaHardfork::VARIANTS must list the forks in declaration order"
);

/// Extends [`OpHardforks`] with `MegaETH` helper methods.
///
/// Declaration order is the ladder: [`hardfork`](Self::hardfork) — the latest activated fork —
/// only ever climbs. Rollbacks are expressed by *alias forks* (`MiniRex1`, `MiniRex2`): rungs of
/// their own whose behavior belongs to an earlier fork. [`has_reached`](Self::has_reached)
/// compares ladder positions, which a rollback does not retract.
///
/// The `is_<fork>_active_at_timestamp` predicates are position projections for
/// behavior-introducing forks (additive on schedules that omit a predecessor) and raw event
/// queries for alias forks, whose occurrence is not recoverable from the ladder. To ask about
/// the raw scheduling event of any fork, use `mega_fork_activation` directly. To check a
/// schedule for well-formedness (rung gaps, ordering, required params), use
/// [`validate_schedule`](Self::validate_schedule).
#[auto_impl(&, Box, Arc)]
pub trait MegaHardforks: OpHardforks {
    /// Retrieves [`ForkCondition`] by a [`MegaHardfork`]. If `fork` is not present, returns
    /// [`ForkCondition::Never`].
    fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition;

    /// The `SequencerRegistry` bootstrap seeded when [`MegaHardfork::Rex5`] activates, if
    /// configured.
    fn sequencer_registry_config(&self) -> Option<&SequencerRegistryConfig>;

    /// The `SequencerRegistry` rotation-hardening parameters seeded when [`MegaHardfork::Rex6`]
    /// activates, if configured.
    fn sequencer_registry_rex6_config(&self) -> Option<&SequencerRegistryRex6Config>;

    /// Returns the current `MegaHardfork` active at the given timestamp.
    ///
    /// Resolution walks the declaration ladder from the top: the latest-declared fork whose
    /// activation event has occurred wins. Declaration order is chronological, so at equal
    /// activation timestamps the later-declared fork prevails. Driven off
    /// [`MegaHardfork::VARIANTS`] so a newly declared fork joins resolution without a second
    /// hand-written ladder here.
    ///
    /// Resolution reads raw activation events
    /// ([`mega_fork_activation`](Self::mega_fork_activation)), so the resolved fork is monotone in
    /// time on any ordered schedule.
    fn hardfork(&self, timestamp: BlockTimestamp) -> Option<MegaHardfork> {
        MegaHardfork::VARIANTS
            .iter()
            .rev()
            .find(|fork| self.mega_fork_activation(**fork).active_at_timestamp(timestamp))
            .copied()
    }

    /// Returns `true` if the fork active at `timestamp` is `fork` or a later-declared one.
    ///
    /// This compares ladder positions: an unscheduled fork counts as reached once a later fork
    /// is active.
    fn has_reached(&self, fork: MegaHardfork, timestamp: BlockTimestamp) -> bool {
        self.hardfork(timestamp).is_some_and(|active| active >= fork)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::MiniRex`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_mini_rex_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::MiniRex, timestamp)
    }

    /// Returns `true` if the [`MegaHardfork::MiniRex1`] activation event has occurred at the
    /// given block timestamp.
    ///
    /// `MiniRex1` is an alias fork, whose occurrence is not
    /// recoverable from the ladder position (later rungs stand above it whether or not it was
    /// ever scheduled), so this predicate stays a raw event query, unlike the
    /// position-projected predicates of behavior-introducing forks.
    fn is_mini_rex_1_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.mega_fork_activation(MegaHardfork::MiniRex1).active_at_timestamp(timestamp)
    }

    /// Returns `true` if the [`MegaHardfork::MiniRex2`] activation event has occurred at the
    /// given block timestamp.
    ///
    /// `MiniRex2` is an alias fork, whose occurrence is not
    /// recoverable from the ladder position, so this predicate stays a raw event query, unlike
    /// the position-projected predicates of behavior-introducing forks.
    fn is_mini_rex_2_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.mega_fork_activation(MegaHardfork::MiniRex2).active_at_timestamp(timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex, timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex1`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_1_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex1, timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex2`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_2_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex2, timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex3`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_3_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex3, timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex4`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_4_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex4, timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex5`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_5_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex5, timestamp)
    }

    /// Returns `true` once the schedule has reached [`MegaHardfork::Rex6`].
    /// Position-projected ([`has_reached`](Self::has_reached)) — see the trait docs; for the raw
    /// activation event use [`mega_fork_activation`](Self::mega_fork_activation).
    fn is_rex_6_active_at_timestamp(&self, timestamp: BlockTimestamp) -> bool {
        self.has_reached(MegaHardfork::Rex6, timestamp)
    }

    /// Checks the schedule for well-formedness, i.e., that it describes a chain climbing the
    /// fork ladder rung by rung.
    ///
    /// This is the fail-fast complement to the fail-safe execution layer: block execution
    /// tolerates a malformed schedule (setup gates compare rung positions, so a skipped rung's
    /// setup still runs), but a real chain's published schedule with a skipped rung is almost
    /// certainly a configuration mistake. Chain-config authors and node startup
    /// paths should call this and refuse a schedule that does not validate.
    ///
    /// Checked, in order:
    ///
    /// - Every registered `MegaHardfork` activates by [`ForkCondition::Timestamp`] (or is
    ///   [`ForkCondition::Never`]). Block-number and TTD conditions never report active to the
    ///   timestamp-scoped resolution here and would silently deactivate the fork.
    /// - Scheduled forks activate in declaration order: a later-declared fork must not activate
    ///   strictly before an earlier-declared one.
    /// - No skipped rungs: a behavior-introducing fork may be unscheduled only if no scheduled fork
    ///   maps to an equal-or-higher rung. Alias forks are exempt as the *missing* side — testnet
    ///   legitimately never schedules `MiniRex1`/`MiniRex2` — but an alias scheduled without its
    ///   base is itself a skipped rung (the alias's rung sits above the base's).
    /// - Per-fork parameters required by a scheduled fork are present (`Rex5` requires
    ///   [`SequencerRegistryConfig`](crate::SequencerRegistryConfig), `Rex6` requires
    ///   [`SequencerRegistryRex6Config`](crate::SequencerRegistryRex6Config)). This surfaces a
    ///   missing config at load time rather than at the first block of the fork. A new params type
    ///   must be registered here.
    fn validate_schedule(&self) -> Result<(), ScheduleError> {
        let scheduled =
            |fork: MegaHardfork| self.mega_fork_activation(fork) != ForkCondition::Never;

        let mut prev: Option<(MegaHardfork, u64)> = None;
        for fork in MegaHardfork::VARIANTS {
            match self.mega_fork_activation(*fork) {
                ForkCondition::Never => {}
                ForkCondition::Timestamp(timestamp) => {
                    if let Some((earlier, earlier_timestamp)) = prev {
                        if timestamp < earlier_timestamp {
                            return Err(ScheduleError::UnorderedForks {
                                earlier,
                                earlier_timestamp,
                                later: *fork,
                                later_timestamp: timestamp,
                            });
                        }
                    }
                    prev = Some((*fork, timestamp));
                }
                _ => return Err(ScheduleError::NonTimestampActivation { fork: *fork }),
            }
        }

        for fork in MegaHardfork::VARIANTS {
            if !fork.introduces_behavior() || scheduled(*fork) {
                continue;
            }
            if let Some(above) =
                MegaHardfork::VARIANTS.iter().find(|g| scheduled(**g) && **g >= *fork)
            {
                return Err(ScheduleError::SkippedRung { missing: *fork, scheduled: *above });
            }
        }

        if scheduled(MegaHardfork::Rex5) && self.sequencer_registry_config().is_none() {
            return Err(ScheduleError::MissingParams {
                fork: MegaHardfork::Rex5,
                params: "SequencerRegistryConfig",
            });
        }
        if scheduled(MegaHardfork::Rex6) && self.sequencer_registry_rex6_config().is_none() {
            return Err(ScheduleError::MissingParams {
                fork: MegaHardfork::Rex6,
                params: "SequencerRegistryRex6Config",
            });
        }

        Ok(())
    }
}

/// A malformed hardfork schedule, as reported by [`MegaHardforks::validate_schedule`].
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::Error)]
pub enum ScheduleError {
    /// A later-declared fork activates strictly before an earlier-declared one.
    #[display(
        "hardfork {later:?} (t={later_timestamp}) activates before {earlier:?} (t={earlier_timestamp})"
    )]
    UnorderedForks {
        /// The earlier-declared fork.
        earlier: MegaHardfork,
        /// Activation timestamp of the earlier-declared fork.
        earlier_timestamp: u64,
        /// The later-declared fork that activates too early.
        later: MegaHardfork,
        /// Activation timestamp of the later-declared fork.
        later_timestamp: u64,
    },
    /// A behavior-introducing fork is unscheduled while a later fork is scheduled — the ladder
    /// skips a rung.
    #[display("hardfork {missing:?} is unscheduled but {scheduled:?} is scheduled above it")]
    SkippedRung {
        /// The unscheduled behavior-introducing fork.
        missing: MegaHardfork,
        /// A scheduled fork declared after the missing one.
        scheduled: MegaHardfork,
    },
    /// A `MegaHardfork` is registered with a block-number or TTD condition, which the
    /// timestamp-scoped resolution never reports as active.
    #[display("hardfork {fork:?} must activate by timestamp, not block number or TTD")]
    NonTimestampActivation {
        /// The fork with a non-timestamp activation condition.
        fork: MegaHardfork,
    },
    /// A scheduled fork requires per-fork parameters that are not attached.
    #[display("hardfork {fork:?} is scheduled but its {params} params are not configured")]
    MissingParams {
        /// The scheduled fork whose params are missing.
        fork: MegaHardfork,
        /// The required params type.
        params: &'static str,
    },
}

/// Configuration of the hardforks for `MegaETH`. It by default includes no `MegaHardfork` but
/// includes all hardforks before and including Optimism Isthmus. Optimism Isthmus is the hardfork
/// where `MegaETH` is established.
///
/// A fork with no entry never activates, and setting a fork to [`ForkCondition::Never`] removes
/// its entry, so two configurations that answer every query alike compare equal.
///
/// Per-fork parameters ([`SequencerRegistryConfig`], [`SequencerRegistryRex6Config`]) are held
/// next to the activations and attached with
/// [`with_sequencer_registry`](Self::with_sequencer_registry) and
/// [`with_sequencer_registry_rex6`](Self::with_sequencer_registry_rex6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MegaHardforkConfig {
    ethereum: BTreeMap<EthereumHardfork, ForkCondition>,
    op: BTreeMap<OpHardfork, ForkCondition>,
    mega: BTreeMap<MegaHardfork, ForkCondition>,
    sequencer_registry: Option<SequencerRegistryConfig>,
    sequencer_registry_rex6: Option<SequencerRegistryRex6Config>,
}

impl Default for MegaHardforkConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl MegaHardforkConfig {
    /// Creates a new hardfork configuration with the default hardforks, i.e., all hardforks before
    /// and including Optimism Isthmus are enabled. Optimism Isthmus is the hardfork where
    /// `MegaETH` is established.
    pub fn new() -> Self {
        let ttd = ForkCondition::TTD {
            activation_block_number: 0,
            fork_block: None,
            total_difficulty: U256::ZERO,
        };
        Self::empty()
            .with_ethereum(EthereumHardfork::Frontier, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Homestead, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Dao, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Tangerine, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::SpuriousDragon, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Byzantium, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Constantinople, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Petersburg, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Istanbul, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Berlin, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::London, ForkCondition::Block(0))
            .with_ethereum(EthereumHardfork::Paris, ttd)
            .with_op(OpHardfork::Bedrock, ForkCondition::Block(0))
            .with_op(OpHardfork::Regolith, ForkCondition::Timestamp(0))
            .with_ethereum(EthereumHardfork::Shanghai, ForkCondition::Timestamp(0))
            .with_op(OpHardfork::Canyon, ForkCondition::Timestamp(0))
            .with_ethereum(EthereumHardfork::Cancun, ForkCondition::Timestamp(0))
            .with_op(OpHardfork::Ecotone, ForkCondition::Timestamp(0))
            .with_op(OpHardfork::Fjord, ForkCondition::Timestamp(0))
            .with_op(OpHardfork::Granite, ForkCondition::Timestamp(0))
            .with_op(OpHardfork::Holocene, ForkCondition::Timestamp(0))
            .with_ethereum(EthereumHardfork::Prague, ForkCondition::Timestamp(0))
            .with_op(OpHardfork::Isthmus, ForkCondition::Timestamp(0))
    }

    /// Creates a configuration in which no fork ever activates and no parameters are set.
    pub const fn empty() -> Self {
        Self {
            ethereum: BTreeMap::new(),
            op: BTreeMap::new(),
            mega: BTreeMap::new(),
            sequencer_registry: None,
            sequencer_registry_rex6: None,
        }
    }

    /// Materializes a [`MegaHardforkConfig`] from any [`MegaHardforks`] implementation.
    ///
    /// Copies every Ethereum, Optimism, and `MegaETH` fork activation (omitting
    /// [`ForkCondition::Never`] entries) together with the configured `SequencerRegistry`
    /// parameters.
    pub fn from_hardforks(hardforks: &(impl MegaHardforks + ?Sized)) -> Self {
        let mut config = Self::empty();
        for &fork in EthereumHardfork::VARIANTS {
            config = config.with_ethereum(fork, hardforks.ethereum_fork_activation(fork));
        }
        for &fork in OpHardfork::VARIANTS {
            config = config.with_op(fork, hardforks.op_fork_activation(fork));
        }
        for &fork in MegaHardfork::VARIANTS {
            config = config.with_mega(fork, hardforks.mega_fork_activation(fork));
        }
        if let Some(params) = hardforks.sequencer_registry_config() {
            config = config.with_sequencer_registry(*params);
        }
        if let Some(params) = hardforks.sequencer_registry_rex6_config() {
            config = config.with_sequencer_registry_rex6(*params);
        }
        config
    }

    /// Sets the activation of an Ethereum hardfork.
    pub fn with_ethereum(mut self, fork: EthereumHardfork, condition: ForkCondition) -> Self {
        set(&mut self.ethereum, fork, condition);
        self
    }

    /// Sets the activation of an Optimism hardfork.
    pub fn with_op(mut self, fork: OpHardfork, condition: ForkCondition) -> Self {
        set(&mut self.op, fork, condition);
        self
    }

    /// Sets the activation of a `MegaETH` hardfork.
    ///
    /// Prefer [`with_all_activated_through`](Self::with_all_activated_through) to express "a chain
    /// running fork N": setting only the fork above N to [`ForkCondition::Never`] leaves the forks
    /// past it in place, so the config resolves above N and climbs again with the next fork.
    pub fn with_mega(mut self, fork: MegaHardfork, condition: ForkCondition) -> Self {
        set(&mut self.mega, fork, condition);
        self
    }

    /// Sets all `MegaHardfork` to be activated at timestamp 0.
    pub fn with_all_activated(self) -> Self {
        self.with_all_activated_through(MegaHardfork::VARIANTS.last().copied())
    }

    /// Activates every `MegaHardfork` up to and including `fork` at timestamp 0, and leaves every
    /// later fork unregistered; `None` registers no `MegaHardfork` at all.
    ///
    /// This is how to express "a chain running fork N": the resulting config resolves to `fork`
    /// at any timestamp. Removing only the next fork up is not equivalent — the ladder runs past
    /// it, so the config would resolve to the newest fork still registered rather than to `fork`,
    /// and it would silently drift again the next time a fork is introduced. On top of the wrong
    /// resolved fork, the leftover later forks also keep the schedule high, so every pre-block
    /// setup gate below them stays open.
    ///
    /// The activations in the result are a function of `fork` alone, not of what the config held
    /// before: a later fork already registered is removed rather than left in place, so the
    /// resolved fork does not depend on builder call order. Per-fork params are chain data, not
    /// activations, and are kept as they are: params of a fork the result leaves unscheduled are
    /// never read, since block execution reads them only once their fork is reached and
    /// [`validate_schedule`](MegaHardforks::validate_schedule) requires them only for scheduled
    /// forks.
    ///
    /// Alias forks sit on their own rungs above their base (`MiniRex1`/`MiniRex2` above
    /// `MiniRex`), so climbing through a rung includes everything below it — aliases and
    /// bases alike — with no special casing.
    pub fn with_all_activated_through(mut self, fork: Option<MegaHardfork>) -> Self {
        for variant in MegaHardfork::VARIANTS {
            let condition = if fork.is_some_and(|target| *variant <= target) {
                ForkCondition::Timestamp(0)
            } else {
                ForkCondition::Never
            };
            self = self.with_mega(*variant, condition);
        }
        self
    }

    /// Sets the `SequencerRegistry` bootstrap seeded when [`MegaHardfork::Rex5`] activates.
    pub const fn with_sequencer_registry(mut self, params: SequencerRegistryConfig) -> Self {
        self.sequencer_registry = Some(params);
        self
    }

    /// Sets the `SequencerRegistry` rotation-hardening parameters seeded when
    /// [`MegaHardfork::Rex6`] activates.
    pub const fn with_sequencer_registry_rex6(
        mut self,
        params: SequencerRegistryRex6Config,
    ) -> Self {
        self.sequencer_registry_rex6 = Some(params);
        self
    }
}

/// Records `condition` for `fork`; [`ForkCondition::Never`] is stored as no entry.
fn set<F: Ord>(forks: &mut BTreeMap<F, ForkCondition>, fork: F, condition: ForkCondition) {
    if condition == ForkCondition::Never {
        forks.remove(&fork);
    } else {
        forks.insert(fork, condition);
    }
}

impl EthereumHardforks for MegaHardforkConfig {
    fn ethereum_fork_activation(&self, fork: EthereumHardfork) -> ForkCondition {
        self.ethereum.get(&fork).copied().unwrap_or(ForkCondition::Never)
    }
}

impl OpHardforks for MegaHardforkConfig {
    fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
        self.op.get(&fork).copied().unwrap_or(ForkCondition::Never)
    }
}

impl MegaHardforks for MegaHardforkConfig {
    fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition {
        self.mega.get(&fork).copied().unwrap_or(ForkCondition::Never)
    }

    fn sequencer_registry_config(&self) -> Option<&SequencerRegistryConfig> {
        self.sequencer_registry.as_ref()
    }

    fn sequencer_registry_rex6_config(&self) -> Option<&SequencerRegistryRex6Config> {
        self.sequencer_registry_rex6.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The genesis keys are the ones the loader has always read, in ladder order.
    #[test]
    fn test_genesis_keys_follow_the_ladder() {
        let keys: Vec<_> = MegaHardfork::VARIANTS.iter().map(|fork| fork.genesis_key()).collect();
        assert_eq!(
            keys,
            [
                "miniRexTime",
                "miniRex1Time",
                "miniRex2Time",
                "rexTime",
                "rex1Time",
                "rex2Time",
                "rex3Time",
                "rex4Time",
                "rex5Time",
                "rex6Time",
            ]
        );
    }

    /// `name`, `Hardfork::name`, `Display` and `FromStr` agree with the variant identifiers, and
    /// parsing ignores case.
    #[test]
    fn test_names_display_and_parse_agree() {
        let names = [
            "MiniRex", "MiniRex1", "MiniRex2", "Rex", "Rex1", "Rex2", "Rex3", "Rex4", "Rex5",
            "Rex6",
        ];
        assert_eq!(MegaHardfork::VARIANTS.len(), names.len());
        for (fork, name) in MegaHardfork::VARIANTS.iter().zip(names) {
            assert_eq!(fork.name(), name);
            assert_eq!(Hardfork::name(fork), name);
            assert_eq!(fork.to_string(), name);
            assert_eq!(name.parse::<MegaHardfork>().unwrap(), *fork);
            assert_eq!(name.to_uppercase().parse::<MegaHardfork>().unwrap(), *fork);
        }
        let err = "Rex7".parse::<MegaHardfork>().unwrap_err();
        assert_eq!(err.message(), "Unknown hardfork: Rex7");
    }

    #[test]
    fn test_is_alias_marks_exactly_the_rollback_forks() {
        let aliases: Vec<_> =
            MegaHardfork::VARIANTS.iter().copied().filter(|fork| fork.is_alias()).collect();
        assert_eq!(aliases, [MegaHardfork::MiniRex1, MegaHardfork::MiniRex2]);
    }

    /// The real `VARIANTS` always satisfies the compile-time check, so the checker's negative path
    /// is exercised here.
    #[test]
    fn test_follows_declaration_order_rejects_malformed_lists() {
        assert!(follows_declaration_order(MegaHardfork::VARIANTS));
        assert!(!follows_declaration_order(&[MegaHardfork::MiniRex1]), "starts past the first");
        assert!(
            !follows_declaration_order(&[MegaHardfork::MiniRex, MegaHardfork::MiniRex]),
            "duplicate"
        );
        assert!(
            !follows_declaration_order(&[MegaHardfork::MiniRex, MegaHardfork::MiniRex2]),
            "skipped"
        );
    }

    #[test]
    fn test_has_reached_follows_fork_order() {
        let config = MegaHardforkConfig::default()
            .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(100));
        assert!(!config.has_reached(MegaHardfork::MiniRex, 99), "no fork active yet");
        assert!(config.has_reached(MegaHardfork::MiniRex, 100), "an earlier fork is reached");
        assert!(config.has_reached(MegaHardfork::Rex, 100), "the active fork is reached");
        assert!(!config.has_reached(MegaHardfork::Rex1, 100), "a later fork is not");
    }

    #[test]
    fn test_default_config_contains_upstream_forks_and_no_mega_forks() {
        let config = MegaHardforkConfig::default();

        assert_eq!(
            config.ethereum_fork_activation(EthereumHardfork::Frontier),
            ForkCondition::Block(0)
        );
        assert_eq!(
            config.ethereum_fork_activation(EthereumHardfork::Prague),
            ForkCondition::Timestamp(0)
        );
        assert_eq!(config.op_fork_activation(OpHardfork::Isthmus), ForkCondition::Timestamp(0));
        assert_eq!(config.mega_fork_activation(MegaHardfork::MiniRex), ForkCondition::Never);
        assert!(config.sequencer_registry_config().is_none());
        assert!(config.sequencer_registry_rex6_config().is_none());
    }

    #[test]
    fn test_config_builder_helpers_override_and_remove_hardforks() {
        let config = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(10))
            .with_mega(MegaHardfork::Rex4, ForkCondition::Timestamp(80));
        assert_eq!(
            config.mega_fork_activation(MegaHardfork::MiniRex),
            ForkCondition::Timestamp(10)
        );
        assert_eq!(config.mega_fork_activation(MegaHardfork::Rex4), ForkCondition::Timestamp(80));

        let config = config.with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(20));
        assert_eq!(
            config.mega_fork_activation(MegaHardfork::MiniRex),
            ForkCondition::Timestamp(20)
        );

        let config = config
            .with_ethereum(EthereumHardfork::Osaka, ForkCondition::Timestamp(7))
            .with_op(OpHardfork::Jovian, ForkCondition::Timestamp(5));
        assert_eq!(
            config.ethereum_fork_activation(EthereumHardfork::Osaka),
            ForkCondition::Timestamp(7)
        );
        assert_eq!(config.op_fork_activation(OpHardfork::Jovian), ForkCondition::Timestamp(5));
    }

    /// Setting a fork to `Never` removes it, so equality follows the answers: a config that never
    /// mentioned a fork equals one that set it and then cleared it.
    #[test]
    fn test_never_is_stored_as_no_entry() {
        let cleared = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(10))
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Never)
            .with_ethereum(EthereumHardfork::Osaka, ForkCondition::Timestamp(7))
            .with_ethereum(EthereumHardfork::Osaka, ForkCondition::Never)
            .with_op(OpHardfork::Isthmus, ForkCondition::Never);
        let untouched = MegaHardforkConfig::new();

        assert_eq!(cleared.mega_fork_activation(MegaHardfork::MiniRex), ForkCondition::Never);
        assert_eq!(cleared.op_fork_activation(OpHardfork::Isthmus), ForkCondition::Never);
        assert_ne!(cleared, untouched, "Isthmus was cleared");
        assert_eq!(cleared, untouched.with_op(OpHardfork::Isthmus, ForkCondition::Never));
        assert_eq!(
            MegaHardforkConfig::empty().with_all_activated().with_all_activated_through(None),
            MegaHardforkConfig::empty()
        );
    }

    #[test]
    fn test_empty_config_activates_nothing() {
        let config = MegaHardforkConfig::empty();

        for fork in EthereumHardfork::VARIANTS {
            assert_eq!(config.ethereum_fork_activation(*fork), ForkCondition::Never, "{fork:?}");
        }
        for fork in OpHardfork::VARIANTS {
            assert_eq!(config.op_fork_activation(*fork), ForkCondition::Never, "{fork:?}");
        }
        for fork in MegaHardfork::VARIANTS {
            assert_eq!(config.mega_fork_activation(*fork), ForkCondition::Never, "{fork:?}");
        }
        assert!(config.sequencer_registry_config().is_none());
        assert!(config.sequencer_registry_rex6_config().is_none());
    }

    #[test]
    fn test_with_all_activated_enables_all_mega_hardforks() {
        let config = MegaHardforkConfig::default().with_all_activated();

        // Driven off `VARIANTS`, which a compile-time check ties to the enum's declaration order.
        // A second hand-written list here would assert only that the forks someone remembered to
        // name are activated — a new fork missing from both the builder and the list would fail
        // neither.
        for hardfork in MegaHardfork::VARIANTS {
            assert_eq!(
                config.mega_fork_activation(*hardfork),
                ForkCondition::Timestamp(0),
                "{hardfork:?}"
            );
        }
    }

    #[test]
    fn test_params_are_returned_as_attached() {
        let rex5 = SequencerRegistryConfig::new(
            alloy_primitives::address!("0x2222222222222222222222222222222222222222"),
            alloy_primitives::address!("0x3333333333333333333333333333333333333333"),
        )
        .unwrap();
        let rex6 = SequencerRegistryRex6Config::new(core::num::NonZeroU64::new(7).unwrap());

        let config = MegaHardforkConfig::default()
            .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(0))
            .with_sequencer_registry(rex5)
            .with_sequencer_registry_rex6(rex6);

        assert_eq!(config.sequencer_registry_config(), Some(&rex5));
        assert_eq!(config.sequencer_registry_rex6_config(), Some(&rex6));
    }

    #[test]
    fn test_params_are_absent_until_attached() {
        let config = MegaHardforkConfig::default()
            .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(0));

        assert!(config.sequencer_registry_config().is_none());
        assert!(config.sequencer_registry_rex6_config().is_none());
    }

    /// Params are chain data, not activations: lowering the ladder below their forks keeps them,
    /// and climbing back up needs no re-attachment.
    #[test]
    fn test_with_all_activated_through_keeps_params() {
        let rex5 = SequencerRegistryConfig::new(
            alloy_primitives::address!("0x2222222222222222222222222222222222222222"),
            alloy_primitives::address!("0x3333333333333333333333333333333333333333"),
        )
        .unwrap();
        let rex6 = SequencerRegistryRex6Config::new(core::num::NonZeroU64::new(7).unwrap());
        let full = MegaHardforkConfig::default()
            .with_all_activated()
            .with_sequencer_registry(rex5)
            .with_sequencer_registry_rex6(rex6);

        let lowered = full.with_all_activated_through(Some(MegaHardfork::Rex4));
        assert_eq!(lowered.mega_fork_activation(MegaHardfork::Rex5), ForkCondition::Never);
        assert_eq!(lowered.sequencer_registry_config(), Some(&rex5));
        assert_eq!(lowered.sequencer_registry_rex6_config(), Some(&rex6));

        let climbed = lowered.with_all_activated();
        assert_eq!(climbed.validate_schedule(), Ok(()));
    }

    /// A partial ladder is executable (position-gated setup stays additive) but not a valid
    /// published schedule: `validate_schedule` is the fail-fast side of that split.
    #[test]
    fn test_validate_schedule_rejects_skipped_rungs() {
        let hf = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(0))
            .with_sequencer_registry_rex6(SequencerRegistryRex6Config::new(
                core::num::NonZeroU64::new(1).unwrap(),
            ));

        assert_eq!(
            hf.validate_schedule(),
            Err(ScheduleError::SkippedRung {
                missing: MegaHardfork::MiniRex,
                scheduled: MegaHardfork::Rex6
            })
        );
    }

    /// A gap in the middle of the ladder is flagged too, naming the first missing rung. Unlike
    /// the lowest rung (whose empty prefix makes it trivially spec-introducing), this exercises
    /// the prefix classification for real: `Rex` counts as a rung only because every
    /// earlier-declared fork maps strictly below it.
    #[test]
    fn test_validate_schedule_rejects_skipped_middle_rung() {
        let hf = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(0))
            .with_mega(MegaHardfork::Rex2, ForkCondition::Timestamp(0));

        assert_eq!(
            hf.validate_schedule(),
            Err(ScheduleError::SkippedRung {
                missing: MegaHardfork::Rex,
                scheduled: MegaHardfork::Rex2
            })
        );
    }

    #[test]
    fn test_validate_schedule_rejects_unordered_forks() {
        let hf = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(100))
            .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(50));

        assert_eq!(
            hf.validate_schedule(),
            Err(ScheduleError::UnorderedForks {
                earlier: MegaHardfork::MiniRex,
                earlier_timestamp: 100,
                later: MegaHardfork::Rex,
                later_timestamp: 50,
            })
        );
    }

    #[test]
    fn test_from_hardforks_roundtrips_canonical_and_custom_configs() {
        let rex5 = SequencerRegistryConfig::new(
            alloy_primitives::address!("0x2222222222222222222222222222222222222222"),
            alloy_primitives::address!("0x3333333333333333333333333333333333333333"),
        )
        .unwrap();
        let rex6 = SequencerRegistryRex6Config::new(core::num::NonZeroU64::new(42).unwrap());

        let custom = MegaHardforkConfig::empty()
            .with_ethereum(EthereumHardfork::Frontier, ForkCondition::Block(0))
            .with_ethereum(
                EthereumHardfork::Paris,
                ForkCondition::TTD {
                    activation_block_number: 5,
                    fork_block: Some(5),
                    total_difficulty: U256::from(100),
                },
            )
            .with_ethereum(EthereumHardfork::Prague, ForkCondition::Timestamp(10))
            .with_op(OpHardfork::Bedrock, ForkCondition::Block(1))
            .with_op(OpHardfork::Regolith, ForkCondition::Timestamp(2))
            .with_op(OpHardfork::Isthmus, ForkCondition::Timestamp(10))
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(20))
            .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(30))
            .with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(40))
            .with_mega(MegaHardfork::MiniRex1, ForkCondition::Never)
            .with_sequencer_registry(rex5)
            .with_sequencer_registry_rex6(rex6);

        for cfg in [
            MegaHardforkConfig::empty(),
            MegaHardforkConfig::new(),
            crate::mainnet_hardforks(),
            crate::testnet_hardforks(),
            custom.clone(),
        ] {
            assert_eq!(MegaHardforkConfig::from_hardforks(&cfg), cfg);
        }

        // Also verify conversion from a foreign `MegaHardforks` implementation and via
        // `&dyn MegaHardforks`.
        struct ForeignHardforks {
            inner: MegaHardforkConfig,
        }

        impl EthereumHardforks for ForeignHardforks {
            fn ethereum_fork_activation(&self, fork: EthereumHardfork) -> ForkCondition {
                self.inner.ethereum_fork_activation(fork)
            }
        }

        impl OpHardforks for ForeignHardforks {
            fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
                self.inner.op_fork_activation(fork)
            }
        }

        impl MegaHardforks for ForeignHardforks {
            fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition {
                self.inner.mega_fork_activation(fork)
            }

            fn sequencer_registry_config(&self) -> Option<&SequencerRegistryConfig> {
                self.inner.sequencer_registry_config()
            }

            fn sequencer_registry_rex6_config(&self) -> Option<&SequencerRegistryRex6Config> {
                self.inner.sequencer_registry_rex6_config()
            }
        }

        let foreign = ForeignHardforks { inner: custom.clone() };
        assert_eq!(MegaHardforkConfig::from_hardforks(&foreign), custom);

        let dyn_ref: &dyn MegaHardforks = &foreign;
        assert_eq!(MegaHardforkConfig::from_hardforks(dyn_ref), custom);
    }
}
