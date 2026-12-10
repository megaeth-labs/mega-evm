#[cfg(not(feature = "std"))]
use alloc as std;

use alloy_hardforks::{
    EthereumHardfork, EthereumHardforks, ForkCondition, Hardfork, ParseHardforkError,
};
use alloy_op_hardforks::{OpHardfork, OpHardforks};
use alloy_primitives::{BlockTimestamp, U256};
use auto_impl::auto_impl;
use core::{any::Any, str::FromStr};
use std::{boxed::Box, sync::Arc, vec::Vec};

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

/// Validation error returned by [`HardforkParams::validate`].
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::Error)]
#[display("{message}")]
pub struct HardforkParamsError {
    /// Human-readable description of the invalid field or invariant.
    pub message: std::string::String,
}

/// Marker trait for per-fork parameters.
///
/// Each params type is pinned to exactly one [`MegaHardfork`] variant via `FORK`.
/// This lets [`MegaHardforks::fork_params`] return a typed reference without
/// requiring the caller to specify the fork separately.
pub trait HardforkParams: Any + core::fmt::Debug + Send + Sync {
    /// The hardfork this params type belongs to.
    const FORK: MegaHardfork;

    /// Validates construction-time invariants (no cross-fork context required).
    ///
    /// Called by [`MegaHardforkConfig::with_params`] so misconfiguration is caught
    /// at chain-config load time rather than at the first block where the fork activates.
    /// The default implementation accepts any value.
    fn validate(&self) -> Result<(), HardforkParamsError> {
        Ok(())
    }
}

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

    /// Returns a type-erased reference to per-fork parameters, if configured.
    ///
    /// Most forks carry no parameters and the default implementation returns `None`.
    fn fork_params_any(&self, _fork: MegaHardfork) -> Option<&(dyn Any + Send + Sync)> {
        None
    }

    /// Returns a typed reference to per-fork parameters.
    ///
    /// `P::FORK` identifies the fork. Returns `None` if the fork has no params configured.
    fn fork_params<P: HardforkParams>(&self) -> Option<&P> {
        self.fork_params_any(P::FORK)?.downcast_ref::<P>()
    }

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
    ///   missing config at load time rather than at the first block of the fork. A new
    ///   [`HardforkParams`] type must be registered here.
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

        if scheduled(MegaHardfork::Rex5) && self.fork_params::<SequencerRegistryConfig>().is_none()
        {
            return Err(ScheduleError::MissingParams {
                fork: MegaHardfork::Rex5,
                params: "SequencerRegistryConfig",
            });
        }
        if scheduled(MegaHardfork::Rex6) &&
            self.fork_params::<SequencerRegistryRex6Config>().is_none()
        {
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

/// A single fork entry: identity, activation condition, and optional per-fork parameters.
#[derive(Debug)]
struct ForkEntry {
    fork: Box<dyn Hardfork>,
    condition: ForkCondition,
    params: Option<Arc<dyn Any + Send + Sync>>,
}

impl Clone for ForkEntry {
    fn clone(&self) -> Self {
        Self { fork: self.fork.clone(), condition: self.condition, params: self.params.clone() }
    }
}

/// Configuration of the hardforks for `MegaETH`. It by default includes no `MegaHardfork` but
/// includes all hardforks before and including Optimism Isthmus. Optimism Isthmus is the hardfork
/// where `MegaETH` is established.
///
/// Per-fork parameters (e.g., [`SequencerRegistryConfig`](crate::SequencerRegistryConfig)) are
/// embedded in the corresponding fork entry via [`with_params`](Self::with_params).
#[derive(Debug, Clone)]
pub struct MegaHardforkConfig {
    entries: Vec<ForkEntry>,
}

impl Default for MegaHardforkConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl<I, H> From<I> for MegaHardforkConfig
where
    I: Iterator<Item = (H, ForkCondition)>,
    H: Hardfork + 'static,
{
    fn from(iter: I) -> Self {
        Self {
            entries: iter
                .map(|(h, c)| ForkEntry {
                    fork: Box::new(h) as Box<dyn Hardfork>,
                    condition: c,
                    params: None,
                })
                .collect(),
        }
    }
}

impl MegaHardforkConfig {
    /// Creates a new hardfork configuration with the default hardforks, i.e., all hardforks before
    /// and including Optimism Isthmus are enabled. Optimism Isthmus is the hardfork where
    /// `MegaETH` is established.
    pub fn new() -> Self {
        let forks: Vec<(Box<dyn Hardfork>, ForkCondition)> = vec![
            (EthereumHardfork::Frontier.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Homestead.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Dao.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Tangerine.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::SpuriousDragon.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Byzantium.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Constantinople.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Petersburg.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Istanbul.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::Berlin.boxed(), ForkCondition::Block(0)),
            (EthereumHardfork::London.boxed(), ForkCondition::Block(0)),
            (
                EthereumHardfork::Paris.boxed(),
                ForkCondition::TTD {
                    activation_block_number: 0,
                    fork_block: None,
                    total_difficulty: U256::ZERO,
                },
            ),
            (OpHardfork::Bedrock.boxed(), ForkCondition::Block(0)),
            (OpHardfork::Regolith.boxed(), ForkCondition::Timestamp(0)),
            (EthereumHardfork::Shanghai.boxed(), ForkCondition::Timestamp(0)),
            (OpHardfork::Canyon.boxed(), ForkCondition::Timestamp(0)),
            (EthereumHardfork::Cancun.boxed(), ForkCondition::Timestamp(0)),
            (OpHardfork::Ecotone.boxed(), ForkCondition::Timestamp(0)),
            (OpHardfork::Fjord.boxed(), ForkCondition::Timestamp(0)),
            (OpHardfork::Granite.boxed(), ForkCondition::Timestamp(0)),
            (OpHardfork::Holocene.boxed(), ForkCondition::Timestamp(0)),
            (EthereumHardfork::Prague.boxed(), ForkCondition::Timestamp(0)),
            (OpHardfork::Isthmus.boxed(), ForkCondition::Timestamp(0)),
        ];
        Self {
            entries: forks
                .into_iter()
                .map(|(fork, condition)| ForkEntry { fork, condition, params: None })
                .collect(),
        }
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
    /// The *activations* in the result are a function of `fork` alone, not of what the config
    /// held before: a later fork already registered is removed rather than left in place, so the
    /// resolved fork does not depend on builder call order. Per-fork params are the exception:
    /// params on a kept fork are preserved, while params on a removed fork are dropped with its
    /// entry and are not restored by a later climb back up — re-attach them with
    /// [`with_params`](Self::with_params).
    ///
    /// Alias forks sit on their own rungs above their base (`MiniRex1`/`MiniRex2` above
    /// `MiniRex`), so climbing through a rung includes everything below it — aliases and
    /// bases alike — with no special casing.
    pub fn with_all_activated_through(mut self, fork: Option<MegaHardfork>) -> Self {
        for variant in MegaHardfork::VARIANTS {
            if fork.is_some_and(|target| *variant <= target) {
                self.insert(*variant, ForkCondition::Timestamp(0));
            } else {
                self = self.without(*variant);
            }
        }
        self
    }

    /// Attaches per-fork parameters to the entry identified by `P::FORK`.
    ///
    /// The fork must already exist in the config (via [`with`](Self::with) or default).
    /// Panics if the fork is not found or if `params.validate()` returns an error.
    pub fn with_params<P: HardforkParams>(mut self, params: P) -> Self {
        if let Err(e) = params.validate() {
            panic!("Invalid params for fork {:?}: {}", P::FORK, e.message,);
        }
        let entry =
            self.entries.iter_mut().find(|e| e.fork.name() == P::FORK.name()).unwrap_or_else(
                || {
                    panic!(
                        "Cannot attach params to fork {:?}: fork not registered in config. \
                     Call .with({:?}, condition) first.",
                        P::FORK,
                        P::FORK,
                    )
                },
            );
        entry.params = Some(Arc::new(params));
        self
    }

    /// Removes a `MegaHardfork` from the configuration, i.e., equivalent to setting the fork
    /// condition to [`ForkCondition::Never`].
    ///
    /// Deliberately private: `with_all_activated().without(fork)` reads as "a chain running the
    /// fork below `fork`" but does not express it — the forks above `fork` stay registered, so
    /// the config resolves above the intended rung and silently climbs again with the next fork.
    /// Say it with [`with_all_activated_through`](Self::with_all_activated_through) instead.
    ///
    /// This narrows an idiom, not a capability: [`with`](Self::with) with
    /// [`ForkCondition::Never`] produces the same unregistered fork, and must stay public because
    /// the canonical schedules use it for exactly that (testnet's `MiniRex1` / `MiniRex2` never
    /// activate). Writing a gap that way is at least visibly deliberate, and it keeps the entry
    /// so [`with_params`](Self::with_params) can still attach to it.
    fn without(mut self, hardfork: MegaHardfork) -> Self {
        self.entries.retain(|e| e.fork.name() != hardfork.name());
        self
    }

    /// Creates a new hardfork configuration with the given hardfork and condition.
    pub fn with(mut self, hardfork: impl Hardfork, condition: ForkCondition) -> Self {
        self.insert(hardfork, condition);
        self
    }

    /// Inserts a new hardfork into the configuration. If the hardfork is already present, it will
    /// be overwritten (condition updated, params preserved).
    pub fn insert(&mut self, hardfork: impl Hardfork, condition: ForkCondition) {
        let index = self.entries.iter().position(|e| e.fork.name() == hardfork.name());
        if let Some(index) = index {
            self.entries[index].condition = condition;
        } else {
            self.entries.push(ForkEntry { fork: Box::new(hardfork), condition, params: None });
        }
    }

    /// Gets `ForkCondition` by a [`Hardfork`]. If the hardfork is not present, returns `None`.
    pub fn get(&self, hardfork: impl Hardfork) -> Option<&ForkCondition> {
        self.entries.iter().find(|e| e.fork.name() == hardfork.name()).map(|e| &e.condition)
    }
}

impl EthereumHardforks for MegaHardforkConfig {
    fn ethereum_fork_activation(&self, fork: EthereumHardfork) -> ForkCondition {
        match self.get(fork) {
            Some(condition) => *condition,
            None => ForkCondition::Never,
        }
    }
}

impl OpHardforks for MegaHardforkConfig {
    fn op_fork_activation(&self, fork: OpHardfork) -> ForkCondition {
        match self.get(fork) {
            Some(condition) => *condition,
            None => ForkCondition::Never,
        }
    }
}

impl MegaHardforks for MegaHardforkConfig {
    fn mega_fork_activation(&self, fork: MegaHardfork) -> ForkCondition {
        match self.get(fork) {
            Some(condition) => *condition,
            None => ForkCondition::Never,
        }
    }

    fn fork_params_any(&self, fork: MegaHardfork) -> Option<&(dyn Any + Send + Sync)> {
        self.entries.iter().find(|e| e.fork.name() == fork.name()).and_then(|e| e.params.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SequencerRegistryConfig;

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
        let config =
            MegaHardforkConfig::default().with(MegaHardfork::Rex, ForkCondition::Timestamp(100));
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
        assert!(config.fork_params::<SequencerRegistryConfig>().is_none());
    }

    #[test]
    fn test_config_builder_helpers_override_and_remove_hardforks() {
        let mut config = MegaHardforkConfig::new()
            .with(MegaHardfork::MiniRex, ForkCondition::Timestamp(10))
            .with(MegaHardfork::Rex4, ForkCondition::Timestamp(80));

        assert_eq!(config.get(MegaHardfork::MiniRex), Some(&ForkCondition::Timestamp(10)));
        assert_eq!(config.get(MegaHardfork::Rex4), Some(&ForkCondition::Timestamp(80)));

        config.insert(MegaHardfork::MiniRex, ForkCondition::Timestamp(20));
        assert_eq!(config.get(MegaHardfork::MiniRex), Some(&ForkCondition::Timestamp(20)));

        let config = config.without(MegaHardfork::MiniRex);
        assert_eq!(config.get(MegaHardfork::MiniRex), None);

        let from_iter = MegaHardforkConfig::from(
            [
                (MegaHardfork::MiniRex, ForkCondition::Timestamp(1)),
                (MegaHardfork::Rex2, ForkCondition::Timestamp(2)),
            ]
            .into_iter(),
        );
        assert_eq!(from_iter.get(MegaHardfork::MiniRex), Some(&ForkCondition::Timestamp(1)));
        assert_eq!(from_iter.get(MegaHardfork::Rex2), Some(&ForkCondition::Timestamp(2)));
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
    fn test_fork_params_typed_access() {
        let params = SequencerRegistryConfig {
            rex5_initial_sequencer: alloy_primitives::address!(
                "0x2222222222222222222222222222222222222222"
            ),
            rex5_initial_admin: alloy_primitives::address!(
                "0x3333333333333333333333333333333333333333"
            ),
        };

        let config = MegaHardforkConfig::default()
            .with(MegaHardfork::Rex5, ForkCondition::Timestamp(0))
            .with_params(params.clone());

        let retrieved = config
            .fork_params::<SequencerRegistryConfig>()
            .expect("should have SequencerRegistryConfig");
        assert_eq!(retrieved, &params);
    }

    #[test]
    fn test_fork_params_none_when_not_configured() {
        let config =
            MegaHardforkConfig::default().with(MegaHardfork::Rex5, ForkCondition::Timestamp(0));

        assert!(config.fork_params::<SequencerRegistryConfig>().is_none());
    }

    #[test]
    fn test_default_validate_accepts_any_value() {
        #[derive(Debug)]
        struct NullParams;

        impl HardforkParams for NullParams {
            const FORK: MegaHardfork = MegaHardfork::Rex4;
        }

        assert!(NullParams.validate().is_ok());
    }

    #[test]
    fn test_hardfork_params_error_display() {
        let e = HardforkParamsError { message: "something went wrong".into() };
        assert_eq!(e.to_string(), "something went wrong");
    }

    #[test]
    #[should_panic(expected = "Invalid params for fork")]
    fn test_with_params_panics_on_validation_error() {
        #[derive(Debug)]
        struct AlwaysErrParams;

        impl HardforkParams for AlwaysErrParams {
            const FORK: MegaHardfork = MegaHardfork::Rex4;

            fn validate(&self) -> Result<(), HardforkParamsError> {
                Err(HardforkParamsError { message: "intentional test error".into() })
            }
        }

        MegaHardforkConfig::default().with_all_activated().with_params(AlwaysErrParams);
    }

    /// A partial ladder is executable (position-gated setup stays additive) but not a valid
    /// published schedule: `validate_schedule` is the fail-fast side of that split.
    #[test]
    fn test_validate_schedule_rejects_skipped_rungs() {
        let hf = MegaHardforkConfig::new()
            .with(MegaHardfork::Rex6, ForkCondition::Timestamp(0))
            .with_params(SequencerRegistryRex6Config { rex6_min_rotation_delay: 1 });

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
            .with(MegaHardfork::MiniRex, ForkCondition::Timestamp(0))
            .with(MegaHardfork::Rex2, ForkCondition::Timestamp(0));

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
            .with(MegaHardfork::MiniRex, ForkCondition::Timestamp(100))
            .with(MegaHardfork::Rex, ForkCondition::Timestamp(50));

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
}
