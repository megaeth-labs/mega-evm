//! The fork → spec mapping, the unknown-chain fallback schedule, and the compile-time checks that
//! tie the hardfork ladder to the spec ladder.

use core::num::NonZeroU64;

use alloy_primitives::BlockTimestamp;
use mega_evm::{MegaSpecId, MEGA_SYSTEM_ADDRESS};
use mega_hardforks::{
    known_hardfork_schedule, MegaHardfork, MegaHardforkConfig, MegaHardforks,
    SequencerRegistryConfig, SequencerRegistryRex6Config,
};

/// Gets the `MegaSpecId` associated with a hardfork.
#[allow(clippy::match_same_arms)]
pub const fn hardfork_to_spec_id(fork: MegaHardfork) -> MegaSpecId {
    // Note: MiniRex1 and MiniRex2 map to alias specs: rungs of their own whose
    // behavior projects to previously released specs.
    match fork {
        MegaHardfork::MiniRex => MegaSpecId::MINI_REX,
        MegaHardfork::MiniRex1 => MegaSpecId::MINI_REX_1,
        MegaHardfork::MiniRex2 => MegaSpecId::MINI_REX_2,
        MegaHardfork::Rex => MegaSpecId::REX,
        MegaHardfork::Rex1 => MegaSpecId::REX1,
        MegaHardfork::Rex2 => MegaSpecId::REX2,
        MegaHardfork::Rex3 => MegaSpecId::REX3,
        MegaHardfork::Rex4 => MegaSpecId::REX4,
        MegaHardfork::Rex5 => MegaSpecId::REX5,
        MegaHardfork::Rex6 => MegaSpecId::REX6,
    }
}

/// Returns the hardfork that schedules `spec`, or `None` for a spec no hardfork schedules
/// ([`MegaSpecId::EQUIVALENCE`]).
pub const fn spec_id_to_hardfork(spec: MegaSpecId) -> Option<MegaHardfork> {
    let forks = MegaHardfork::VARIANTS;
    let mut i = 0;
    while i < forks.len() {
        if hardfork_to_spec_id(forks[i]) as u8 == spec as u8 {
            return Some(forks[i]);
        }
        i += 1;
    }
    None
}

/// Returns the spec active at `timestamp`: the latest activated fork's spec, or
/// [`MegaSpecId::EQUIVALENCE`] before any `MegaHardfork` activates.
pub fn spec_id_at(hardforks: &impl MegaHardforks, timestamp: BlockTimestamp) -> MegaSpecId {
    hardforks.hardfork(timestamp).map_or(MegaSpecId::EQUIVALENCE, hardfork_to_spec_id)
}

/// Whether each fork in `forks` maps to a strictly higher spec rung than the fork before it.
///
/// This is the invariant the fork→spec map rests on: fork-order queries
/// ([`MegaHardforks::has_reached`], the skipped-rung rule in
/// [`MegaHardforks::validate_schedule`]) agree with spec-rung comparisons only if declaration
/// order climbs the ladder, and strictness pins injectivity — no two forks share a rung, so the
/// map stays 1:1 and the resolved spec is monotone on any ordered schedule.
///
/// Shared by the compile-time assertion below and by the test that feeds it malformed lists,
/// so the checker itself is exercised — the real `VARIANTS` always satisfies the property it
/// checks.
const fn climbs_the_spec_ladder(forks: &[MegaHardfork]) -> bool {
    let mut i = 1;
    while i < forks.len() {
        if hardfork_to_spec_id(forks[i - 1]) as u8 >= hardfork_to_spec_id(forks[i]) as u8 {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    climbs_the_spec_ladder(MegaHardfork::VARIANTS),
    "every hardfork must map to a strictly higher spec rung than the fork declared before it — \
     express a rollback as a new alias rung, not by reusing an earlier spec"
);

/// Whether every fork in `forks` is an alias exactly when the spec it schedules is one.
///
/// [`MegaHardfork::is_alias`] exempts a fork from the skipped-rung rule of schedule validation,
/// while [`MegaSpecId::is_alias`] decides execution behavior; the two are declared separately and
/// must not drift.
const fn alias_set_matches_specs(forks: &[MegaHardfork]) -> bool {
    let mut i = 0;
    while i < forks.len() {
        if forks[i].is_alias() != hardfork_to_spec_id(forks[i]).is_alias() {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    alias_set_matches_specs(MegaHardfork::VARIANTS),
    "MegaHardfork::is_alias must agree with MegaSpecId::is_alias for every hardfork"
);

/// All `MegaETH` hardforks activated at genesis.
///
/// Used for unknown chains and local/standalone execution where the chain has no
/// published schedule. Rex5 requires a [`SequencerRegistryConfig`] (block
/// execution fails pre-block without one), and an unknown chain has no published
/// roles, so both roles are seeded with [`MEGA_SYSTEM_ADDRESS`] as a
/// placeholder. The placeholder only matters when bootstrapping a fresh
/// registry: on a chain whose registry is already deployed, the live roles are
/// read from the registry's storage.
///
/// Rex6 (active at genesis here too) likewise requires a
/// [`SequencerRegistryRex6Config`] for the v2.0.0 registry deploy. The fallback
/// seeds the smallest valid rotation delay (1 block) so local and dev chains can
/// exercise rotations without friction; a real network must attach a
/// governance-approved value in its published schedule when it schedules Rex6.
///
/// The rung is named explicitly rather than inherited from [`MegaSpecId::default`].
/// These chains run at genesis, so the rung *is* their semantics from block zero,
/// with no fork boundary to separate an old rule from a new one. Introducing a spec
/// must therefore not move them: a devnet that produced history under this fallback
/// would otherwise replay differently — through [`hardfork_schedule`], which is what
/// `mega-evme replay` resolves an unknown chain ID with — against the same binary
/// that produced it. Advancing this rung is a deliberate edit; it currently names
/// `Rex6`, whose spec `REX6` is the latest.
pub fn all_activated_hardforks() -> MegaHardforkConfig {
    MegaHardforkConfig::new()
        .with_all_activated_through(Some(MegaHardfork::Rex6))
        .with_sequencer_registry(
            const {
                match SequencerRegistryConfig::new(MEGA_SYSTEM_ADDRESS, MEGA_SYSTEM_ADDRESS) {
                    Ok(params) => params,
                    Err(_) => panic!("MEGA_SYSTEM_ADDRESS is non-zero"),
                }
            },
        )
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
    use alloy_hardforks::ForkCondition;
    use mega_hardforks::{
        mainnet_hardforks, testnet_hardforks, ScheduleError, MAINNET_CHAIN_ID, TESTNET_CHAIN_ID,
    };

    /// `spec_id_to_hardfork` inverts `hardfork_to_spec_id`; `EQUIVALENCE`, the one spec no fork
    /// schedules, maps to `None`.
    #[test]
    fn test_spec_id_to_hardfork_inverts_hardfork_to_spec_id() {
        for fork in MegaHardfork::VARIANTS {
            assert_eq!(spec_id_to_hardfork(hardfork_to_spec_id(*fork)), Some(*fork), "{fork:?}");
        }
        assert_eq!(spec_id_to_hardfork(MegaSpecId::EQUIVALENCE), None);
    }

    #[test]
    fn test_climbs_the_spec_ladder_rejects_malformed_lists() {
        // The real `VARIANTS` is checked at compile time by the const assertion; only
        // rejection cases can detect a weakened guard inside the checker.
        assert!(climbs_the_spec_ladder(MegaHardfork::VARIANTS));
        assert!(climbs_the_spec_ladder(&[]), "the empty list climbs trivially");
        assert!(climbs_the_spec_ladder(&[MegaHardfork::Rex]), "a single fork climbs trivially");
        assert!(
            climbs_the_spec_ladder(&[MegaHardfork::MiniRex, MegaHardfork::Rex5]),
            "gaps are fine — strictly ascending is the property, contiguity is not"
        );

        assert!(
            !climbs_the_spec_ladder(&[MegaHardfork::Rex, MegaHardfork::MiniRex]),
            "a fork mapping below its predecessor must be rejected"
        );
        assert!(
            !climbs_the_spec_ladder(&[MegaHardfork::Rex, MegaHardfork::Rex]),
            "two forks sharing a rung must be rejected — the map must stay 1:1"
        );
    }

    #[test]
    fn test_mega_hardfork_spec_ids_match_expected_specs() {
        // Note: MiniRex1 and MiniRex2 map to alias rungs whose behavior reverts to earlier specs.
        let cases = [
            (MegaHardfork::MiniRex, MegaSpecId::MINI_REX),
            (MegaHardfork::MiniRex1, MegaSpecId::MINI_REX_1),
            (MegaHardfork::MiniRex2, MegaSpecId::MINI_REX_2),
            (MegaHardfork::Rex, MegaSpecId::REX),
            (MegaHardfork::Rex1, MegaSpecId::REX1),
            (MegaHardfork::Rex2, MegaSpecId::REX2),
            (MegaHardfork::Rex3, MegaSpecId::REX3),
            (MegaHardfork::Rex4, MegaSpecId::REX4),
            (MegaHardfork::Rex5, MegaSpecId::REX5),
            (MegaHardfork::Rex6, MegaSpecId::REX6),
        ];

        for (hardfork, expected_spec) in cases {
            assert_eq!(hardfork_to_spec_id(hardfork), expected_spec);
        }
    }

    /// Mainnet runs a real behavior rollback: inside the `MiniRex1` window the scheduled spec
    /// is the alias rung `MINI_REX_1` — behavior projects to `EQUIVALENCE` while position keeps
    /// one-way setup (the Oracle predeploys) enabled.
    #[test]
    fn test_mainnet_rollback_window_behavior_rolls_back_setup_stays() {
        let hf = mainnet_hardforks();
        let ForkCondition::Timestamp(rollback_start) =
            hf.mega_fork_activation(MegaHardfork::MiniRex1)
        else {
            panic!("mainnet must schedule MiniRex1 by timestamp");
        };
        let ForkCondition::Timestamp(rollback_end) =
            hf.mega_fork_activation(MegaHardfork::MiniRex2)
        else {
            panic!("mainnet must schedule MiniRex2 by timestamp");
        };
        assert!(rollback_start < rollback_end, "the rollback window must be non-empty");

        for ts in [rollback_start, rollback_start + 1, rollback_end - 1] {
            let spec = spec_id_at(&hf, ts);
            assert_eq!(spec, MegaSpecId::MINI_REX_1, "the scheduled spec is monotone");
            assert_eq!(spec.behavior(), MegaSpecId::EQUIVALENCE, "behavior rolls back");
            // Behavior gates turn MiniRex features off; position gates keep its setup.
            assert!(!spec.is_enabled(MegaSpecId::MINI_REX));
            assert!(spec.reaches(MegaSpecId::MINI_REX));
            assert!(hf.is_mini_rex_active_at_timestamp(ts));
        }
    }

    /// The scheduled spec's position reproduces every per-fork activation event exactly, for
    /// every behavior-introducing fork, on every canonical schedule. This is what makes the
    /// position-projected predicates a no-op switch on well-formed ladders.
    ///
    /// Forks that introduce no new behavior — `MiniRex1` (rollback to `EQUIVALENCE`) and
    /// `MiniRex2` (restoration to `MINI_REX`) — may be omitted from a schedule whose ladder
    /// climbs past their rungs, so their activation events are not recoverable from position and
    /// nothing may gate on them this way. The predicate is derived rather than hardcoded so a
    /// future rollback fork is classified automatically.
    #[test]
    fn test_position_matches_per_fork_activation_for_behavior_introducing_forks() {
        for hf in [mainnet_hardforks(), testnet_hardforks(), all_activated_hardforks()] {
            let mut stamps = std::vec![0u64, u64::MAX];
            for fork in MegaHardfork::VARIANTS {
                if let ForkCondition::Timestamp(t) = hf.mega_fork_activation(*fork) {
                    stamps.extend([t.saturating_sub(1), t, t.saturating_add(1)]);
                }
            }

            for ts in stamps {
                let resolved = spec_id_at(&hf, ts);
                for fork in MegaHardfork::VARIANTS {
                    if fork.is_alias() {
                        continue;
                    }
                    assert_eq!(
                        resolved.reaches(hardfork_to_spec_id(*fork)),
                        hf.mega_fork_activation(*fork).active_at_timestamp(ts),
                        "position disagrees with per-fork activation for {fork:?} at ts={ts}"
                    );
                }
            }
        }
    }

    /// On a partial ladder — a config that schedules a later fork without its predecessors — the
    /// resolved spec still enables every lower spec, and the spec-introducing predicates, being
    /// position projections, report active for forks that were never scheduled. Gating on either
    /// can therefore not silently skip a predecessor's behavior; only the raw activation events
    /// distinguish the missing rungs.
    #[test]
    fn test_partial_ladder_resolved_spec_enables_unscheduled_predecessors() {
        let hf = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::Rex5, ForkCondition::Never)
            .with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(0));

        assert_eq!(hf.mega_fork_activation(MegaHardfork::Rex5), ForkCondition::Never);
        assert_eq!(hf.mega_fork_activation(MegaHardfork::MiniRex), ForkCondition::Never);

        let resolved = spec_id_at(&hf, 0);
        assert_eq!(resolved, MegaSpecId::REX6);
        for spec in [MegaSpecId::MINI_REX, MegaSpecId::REX2, MegaSpecId::REX4, MegaSpecId::REX5] {
            assert!(resolved.is_enabled(spec), "{spec:?} must be enabled on a partial ladder");
        }
        // The predicates project the position: unscheduled predecessors still report active.
        assert!(hf.is_rex_5_active_at_timestamp(0), "Rex5 predicate projects the position");
        assert!(hf.is_mini_rex_active_at_timestamp(0), "MiniRex predicate projects the position");
    }

    /// `with_all_activated_through` is the well-formed way to express "a chain running spec N":
    /// the resolved spec is exactly `N` at any timestamp. The specs under test come from
    /// [`MegaSpecId::ALL`], so a newly introduced spec is covered here automatically instead of
    /// depending on a hand-written list.
    #[test]
    fn test_with_all_activated_through_resolves_to_that_spec() {
        for spec in MegaSpecId::ALL.iter().copied() {
            let config =
                MegaHardforkConfig::default().with_all_activated_through(spec_id_to_hardfork(spec));
            assert_eq!(spec_id_at(&config, 0), spec, "{spec:?} at genesis");
            assert_eq!(spec_id_at(&config, u64::MAX), spec, "{spec:?} must be terminal");

            // The same contract must hold when the config already carries later forks: the
            // builder states the whole ladder, so it removes what it does not activate. Without
            // that, the resolved spec would depend on which builder ran last.
            let downgraded = MegaHardforkConfig::default()
                .with_all_activated()
                .with_all_activated_through(spec_id_to_hardfork(spec));
            assert_eq!(
                spec_id_at(&downgraded, u64::MAX),
                spec,
                "{spec:?} from an activated config"
            );
        }
    }

    /// Removing a middle rung does NOT express "a chain running spec N". It is the partial-ladder
    /// shape: the resolved spec follows the newest fork still registered, and — with the
    /// predicate projected from its position — keeps every lower gate open.
    #[test]
    fn test_removing_a_middle_rung_does_not_lower_the_spec() {
        let partial = MegaHardforkConfig::default()
            .with_all_activated()
            .with_mega(MegaHardfork::Rex4, ForkCondition::Never);

        assert_eq!(
            partial.mega_fork_activation(MegaHardfork::Rex4),
            ForkCondition::Never,
            "Rex4 itself is unregistered"
        );
        assert_ne!(spec_id_at(&partial, 0), MegaSpecId::REX4, "the resolved spec is not lowered");
        assert!(
            spec_id_at(&partial, 0).is_enabled(MegaSpecId::REX4),
            "the resolved spec still enables the removed fork's spec"
        );
        assert!(partial.is_rex_4_active_at_timestamp(0), "the projected predicate stays open");
    }

    /// Documented domain limit: resolution is timestamp-scoped, so a `MegaHardfork` registered
    /// by block number never contributes its own spec to it. `spec_id_at`/`hardfork` share this
    /// limitation; every canonical schedule uses `Timestamp` or `Never`, and
    /// `validate_schedule` rejects anything else.
    #[test]
    fn test_resolution_ignores_block_numbered_forks() {
        let hf = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Block(0))
            .with_mega(MegaHardfork::Rex, ForkCondition::Timestamp(0));

        assert!(
            !hf.mega_fork_activation(MegaHardfork::MiniRex).active_at_timestamp(0),
            "block-numbered forks are not timestamped"
        );
        // The resolved spec comes from Rex alone; it still covers MINI_REX by ordinal
        // inclusion, so the projected predicate reports active even though the MiniRex event
        // itself never fires.
        assert_eq!(spec_id_at(&hf, 0), MegaSpecId::REX);
        assert!(spec_id_at(&hf, 0).is_enabled(MegaSpecId::MINI_REX));
        assert!(hf.is_mini_rex_active_at_timestamp(0));
        assert_eq!(
            hf.validate_schedule(),
            Err(ScheduleError::NonTimestampActivation { fork: MegaHardfork::MiniRex })
        );
    }

    /// The resolved spec must equal the naive maximum over all activated forks, on every
    /// schedule shape: canonical ladders, rollback windows, partial ladders, block-numbered
    /// conditions, and the empty config. Under the 1:1 ascending fork→spec map the latest
    /// activated fork IS the maximum; the const assertion on `climbs_the_spec_ladder` pins that
    /// statically for declaration order, and this pins it dynamically across schedule shapes.
    #[test]
    fn test_resolved_spec_is_the_maximum_over_activated_forks() {
        let configs = [
            mainnet_hardforks(),
            testnet_hardforks(),
            all_activated_hardforks(),
            MegaHardforkConfig::new(),
            // Partial ladders: a lone top rung, and a lone alias fork.
            MegaHardforkConfig::new().with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(7)),
            MegaHardforkConfig::new()
                .with_mega(MegaHardfork::MiniRex2, ForkCondition::Timestamp(7)),
            // Non-timestamp conditions never contribute.
            MegaHardforkConfig::new()
                .with_mega(MegaHardfork::MiniRex, ForkCondition::Block(0))
                .with_mega(MegaHardfork::Rex2, ForkCondition::Timestamp(7)),
        ];
        let rungs: Vec<MegaHardforkConfig> = MegaSpecId::ALL
            .iter()
            .map(|spec| {
                MegaHardforkConfig::default().with_all_activated_through(spec_id_to_hardfork(*spec))
            })
            .collect();

        for hf in configs.iter().chain(rungs.iter()) {
            let mut stamps = std::vec![0u64, u64::MAX];
            for fork in MegaHardfork::VARIANTS {
                if let ForkCondition::Timestamp(t) = hf.mega_fork_activation(*fork) {
                    stamps.extend([t.saturating_sub(1), t, t.saturating_add(1)]);
                }
            }
            for ts in stamps {
                let naive = MegaHardfork::VARIANTS
                    .iter()
                    .filter(|fork| hf.mega_fork_activation(**fork).active_at_timestamp(ts))
                    .map(|fork| hardfork_to_spec_id(*fork))
                    .max()
                    .unwrap_or(MegaSpecId::EQUIVALENCE);
                assert_eq!(spec_id_at(&hf, ts), naive, "resolved spec diverges at ts={ts}");
            }
        }
    }

    /// Alias-fork predicates stay raw event queries: they are not recoverable from a spec
    /// ordinal, so they must not be projected from the resolved spec. Testnet is the live case
    /// — its resolved spec climbs the whole ladder while `MiniRex1`/`MiniRex2` are never
    /// scheduled.
    #[test]
    fn test_alias_fork_predicates_stay_event_scoped() {
        let hf = testnet_hardforks();
        let ts = u64::MAX;
        assert!(spec_id_at(&hf, ts).is_enabled(MegaSpecId::REX5), "the resolved spec is high");
        assert!(!hf.is_mini_rex_1_active_at_timestamp(ts), "MiniRex1 never happened on testnet");
        assert!(!hf.is_mini_rex_2_active_at_timestamp(ts), "MiniRex2 never happened on testnet");

        // On mainnet both events did happen, and the predicates report them.
        let hf = mainnet_hardforks();
        assert!(hf.is_mini_rex_1_active_at_timestamp(ts));
        assert!(hf.is_mini_rex_2_active_at_timestamp(ts));
    }

    /// Every canonical schedule and every `with_all_activated_through` rung is well-formed.
    /// `with_all_activated_through(None)`, the `EQUIVALENCE` rung, is the edge worth pinning: it
    /// registers no fork at all (a patch without its base would be an orphan) and resolves to
    /// `EQUIVALENCE` by default.
    #[test]
    fn test_validate_schedule_accepts_well_formed_ladders() {
        assert_eq!(mainnet_hardforks().validate_schedule(), Ok(()));
        assert_eq!(testnet_hardforks().validate_schedule(), Ok(()));
        assert_eq!(all_activated_hardforks().validate_schedule(), Ok(()));
        assert_eq!(MegaHardforkConfig::new().validate_schedule(), Ok(()), "no mega forks is fine");

        for spec in MegaSpecId::ALL.iter().copied() {
            let mut config =
                MegaHardforkConfig::default().with_all_activated_through(spec_id_to_hardfork(spec));
            if spec.is_enabled(MegaSpecId::REX5) {
                config = config.with_sequencer_registry(
                    SequencerRegistryConfig::new(MEGA_SYSTEM_ADDRESS, MEGA_SYSTEM_ADDRESS).unwrap(),
                );
            }
            if spec.is_enabled(MegaSpecId::REX6) {
                config = config.with_sequencer_registry_rex6(SequencerRegistryRex6Config::new(
                    NonZeroU64::MIN,
                ));
            }
            assert_eq!(config.validate_schedule(), Ok(()), "{spec:?} rung must validate");
        }
    }

    /// Scheduling an alias fork without its base is the rollback of a fork that never
    /// happened. Under the ascending 1:1 map this is just a skipped rung — the alias's spec
    /// sits above its base's — so the general rung check catches it without a dedicated rule.
    #[test]
    fn test_validate_schedule_rejects_alias_without_base() {
        let hf = MegaHardforkConfig::new()
            .with_mega(MegaHardfork::MiniRex1, ForkCondition::Timestamp(0));

        assert_eq!(spec_id_at(&hf, 0), MegaSpecId::MINI_REX_1);
        assert_eq!(spec_id_at(&hf, 0).behavior(), MegaSpecId::EQUIVALENCE, "execution unaffected");
        assert_eq!(
            hf.validate_schedule(),
            Err(ScheduleError::SkippedRung {
                missing: MegaHardfork::MiniRex,
                scheduled: MegaHardfork::MiniRex1
            })
        );
    }

    /// A scheduled fork whose required params are missing fails at validation time instead of at
    /// the first block of the fork.
    #[test]
    fn test_validate_schedule_requires_scheduled_fork_params() {
        let rex5_no_params =
            MegaHardforkConfig::default().with_all_activated_through(Some(MegaHardfork::Rex5));
        assert_eq!(
            rex5_no_params.validate_schedule(),
            Err(ScheduleError::MissingParams {
                fork: MegaHardfork::Rex5,
                params: "SequencerRegistryConfig"
            })
        );

        let rex6_no_params = MegaHardforkConfig::default()
            .with_all_activated_through(Some(MegaHardfork::Rex6))
            .with_sequencer_registry(
                SequencerRegistryConfig::new(MEGA_SYSTEM_ADDRESS, MEGA_SYSTEM_ADDRESS).unwrap(),
            );
        assert_eq!(
            rex6_no_params.validate_schedule(),
            Err(ScheduleError::MissingParams {
                fork: MegaHardfork::Rex6,
                params: "SequencerRegistryRex6Config"
            })
        );
    }

    #[test]
    fn test_hardfork_and_spec_id_follow_latest_active_timestamp() {
        let config = MegaHardforkConfig::default()
            .with_mega(MegaHardfork::MiniRex, ForkCondition::Timestamp(100))
            .with_mega(MegaHardfork::Rex4, ForkCondition::Timestamp(200))
            .with_mega(MegaHardfork::Rex5, ForkCondition::Timestamp(300))
            .with_mega(MegaHardfork::Rex6, ForkCondition::Timestamp(400));

        assert_eq!(config.hardfork(99), None);
        assert_eq!(config.hardfork(100), Some(MegaHardfork::MiniRex));
        assert_eq!(config.hardfork(200), Some(MegaHardfork::Rex4));
        assert_eq!(config.hardfork(300), Some(MegaHardfork::Rex5));
        assert_eq!(config.hardfork(400), Some(MegaHardfork::Rex6));
        assert_eq!(spec_id_at(&config, 99), MegaSpecId::EQUIVALENCE);
        assert_eq!(spec_id_at(&config, 100), MegaSpecId::MINI_REX);
        assert_eq!(spec_id_at(&config, 200), MegaSpecId::REX4);
        assert_eq!(spec_id_at(&config, 300), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&config, 400), MegaSpecId::REX6);
    }

    #[test]
    fn test_mainnet_schedule_resolves_specs_by_timestamp() {
        let hf = mainnet_hardforks();
        assert_eq!(spec_id_at(&hf, 1764851940), MegaSpecId::REX);
        assert_eq!(spec_id_at(&hf, 1776659200), MegaSpecId::REX4);
        // Just before Rex5, still Rex4; at/after Rex5, Rex5.
        assert_eq!(spec_id_at(&hf, 1780631999), MegaSpecId::REX4);
        assert_eq!(spec_id_at(&hf, 1780632000), MegaSpecId::REX5);
        // Just before Rex6, still Rex5; at/after Rex6, Rex6.
        assert_eq!(spec_id_at(&hf, 1787626799), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&hf, 1787626800), MegaSpecId::REX6);
        // Rex5 carries the SequencerRegistryConfig, Rex6 the SequencerRegistryRex6Config.
        assert!(hf.sequencer_registry_config().is_some());
        assert!(hf.sequencer_registry_rex6_config().is_some());
    }

    #[test]
    fn test_testnet_schedule_resolves_specs_by_timestamp() {
        let hf = testnet_hardforks();
        assert_eq!(spec_id_at(&hf, 1776400000), MegaSpecId::REX4);
        // Just before Rex5, still Rex4; at/after Rex5, Rex5.
        assert_eq!(spec_id_at(&hf, 1780459199), MegaSpecId::REX4);
        assert_eq!(spec_id_at(&hf, 1780459200), MegaSpecId::REX5);
        // Just before Rex6, still Rex5; at/after Rex6, Rex6.
        assert_eq!(spec_id_at(&hf, 1786330799), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&hf, 1786330800), MegaSpecId::REX6);
        // Rex5 carries the SequencerRegistryConfig, Rex6 the SequencerRegistryRex6Config.
        assert!(hf.sequencer_registry_config().is_some());
        assert!(hf.sequencer_registry_rex6_config().is_some());
    }

    #[test]
    fn test_schedule_dispatch_by_chain_id() {
        assert_eq!(spec_id_at(&hardfork_schedule(MAINNET_CHAIN_ID), 1780632000), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&hardfork_schedule(TESTNET_CHAIN_ID), 1780459200), MegaSpecId::REX5);
        assert_eq!(spec_id_at(&hardfork_schedule(MAINNET_CHAIN_ID), 1787626800), MegaSpecId::REX6);
        assert_eq!(spec_id_at(&hardfork_schedule(TESTNET_CHAIN_ID), 1786330800), MegaSpecId::REX6);
        // Unknown chain: every fork up to the pinned rung, active at genesis.
        assert_eq!(spec_id_at(&hardfork_schedule(1), 0), MegaSpecId::REX6);
    }

    #[test]
    fn test_canonical_schedules_activate_rex6_as_the_terminal_spec() {
        // Rex6 is scheduled on both networks at the published timestamps (testnet
        // 2026-08-10, mainnet 2026-08-25) and carries the governance-seeded rotation
        // delay.
        for (hf, rex6_activation) in
            [(mainnet_hardforks(), 1787626800), (testnet_hardforks(), 1786330800)]
        {
            assert_eq!(
                hf.mega_fork_activation(MegaHardfork::Rex6),
                ForkCondition::Timestamp(rex6_activation)
            );
            // Rex6 is the terminal spec on both chains, at any later timestamp.
            assert_eq!(spec_id_at(&hf, u64::MAX), MegaSpecId::REX6);
            let params = hf
                .sequencer_registry_rex6_config()
                .expect("canonical schedules must carry a SequencerRegistryRex6Config");
            assert_eq!(params.min_rotation_delay().get(), 21600);
        }
    }

    #[test]
    fn test_unknown_chain_fallback_carries_sequencer_registry_config() {
        // Rex5 block execution fails pre-block without a SequencerRegistryConfig,
        // so the all-activated fallback must attach placeholder roles.
        let hf = hardfork_schedule(999_999);
        assert_eq!(spec_id_at(&hf, 0), MegaSpecId::REX6);
        let params = hf
            .sequencer_registry_config()
            .expect("fallback schedule must carry a SequencerRegistryConfig");
        assert_eq!(params.initial_sequencer(), MEGA_SYSTEM_ADDRESS);
        assert_eq!(params.initial_admin(), MEGA_SYSTEM_ADDRESS);
        // Rex6 is also active at genesis in the fallback, and the v2.0.0 registry
        // deploy fails pre-block without a SequencerRegistryRex6Config — without
        // this, every unknown-chain block aborts before the registry can deploy.
        let rex6_params = hf
            .sequencer_registry_rex6_config()
            .expect("fallback schedule must carry a SequencerRegistryRex6Config");
        assert_eq!(rex6_params.min_rotation_delay(), NonZeroU64::MIN);
    }

    /// The fallback rung is pinned, not inherited from [`MegaSpecId::default`].
    ///
    /// Unknown chains run their rung from genesis, so it is their semantics from block zero with
    /// no fork boundary. Introducing a spec must therefore leave them alone: registering a fork
    /// above the pinned rung would rewrite what history they have already produced means, and
    /// `mega-evme replay` resolves an unknown chain ID through this same schedule.
    ///
    /// A newly introduced spec leaves this test green — the pin holding still is the safe
    /// direction, so nothing fails to force a decision. What the test pins is drift: the
    /// fallback silently following `MegaSpecId::default` again (it fails here once the default
    /// advances past the rung), and the rung advancing without this `RUNG` constant being edited
    /// in the same change.
    #[test]
    fn test_unknown_chain_fallback_pins_its_rung() {
        let hf = all_activated_hardforks();
        const RUNG: MegaSpecId = MegaSpecId::REX6;

        assert_eq!(spec_id_at(&hf, 0), RUNG, "the rung applies from genesis");
        assert_eq!(
            spec_id_at(&hf, u64::MAX),
            RUNG,
            "and is terminal — no later fork is registered"
        );

        for fork in MegaHardfork::VARIANTS {
            let registered = hf.mega_fork_activation(*fork) != ForkCondition::Never;
            assert_eq!(
                registered,
                RUNG.is_enabled(hardfork_to_spec_id(*fork)),
                "{fork:?} registration must follow the pinned rung, not MegaSpecId::default()"
            );
        }
    }
}
