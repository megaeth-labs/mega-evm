use core::num::NonZeroU64;
use std::format;

use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::Address;
use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, EthereumHardforks, ForkCondition},
    alloy_op_hardforks::{OpHardfork, OpHardforks},
};
use serde_json::Value;

use mega_hardforks::{
    MegaHardfork, MegaHardforks, ParamsError, ScheduleError, SequencerRegistryConfig,
    SequencerRegistryRex6Config,
};

use crate::config::{BaseFeeParamsKind, ChainConfig, GenesisError};

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!("../../tests/fixtures/genesis/", $name, ".json"))
    };
}

#[test]
fn test_genesis_retains_explicit_forks_and_bootstrap_parameters() {
    for (name, json) in [
        ("empty-schedule", fixture!("empty-schedule").as_slice()),
        ("unrelated-config-key", fixture!("unrelated-config-key")),
        ("complete-mega-schedule", fixture!("complete-mega-schedule")),
        ("equal-timestamps", fixture!("equal-timestamps")),
        ("rex5-rex6-equal-timestamps", fixture!("rex5-rex6-equal-timestamps")),
        ("alias-only-gap", fixture!("alias-only-gap")),
        ("mainnet-schedule-before-rex6", fixture!("mainnet-schedule-before-rex6")),
        ("testnet-v2-schedule-before-rex6", fixture!("testnet-v2-schedule-before-rex6")),
        ("rex5-time-null", fixture!("rex5-time-null")),
        ("rex6-bootstrap-valid", fixture!("rex6-bootstrap-valid")),
        ("rex6-unscheduled-bootstrap-ignored", fixture!("rex6-unscheduled-bootstrap-ignored")),
        ("unscheduled-bootstrap-ignored", fixture!("unscheduled-bootstrap-ignored")),
    ] {
        let expected: Value = serde_json::from_slice(json).unwrap();
        let result =
            ChainConfig::from_genesis_json(json).unwrap_or_else(|err| panic!("{name}: {err}"));

        assert_mega_config(&result, &expected["config"], name);
    }
}

fn assert_mega_config(chain: &ChainConfig, expected: &Value, case: &str) {
    assert_eq!(chain.chain_id, expected["chainId"].as_u64().unwrap(), "{case}");
    for &fork in MegaHardfork::VARIANTS {
        let fork_name = fork.name();
        let key = format!("{}{}Time", &fork_name[..1].to_ascii_lowercase(), &fork_name[1..]);
        let activation =
            expected[&key].as_u64().map_or(ForkCondition::Never, ForkCondition::Timestamp);
        assert_eq!(chain.mega_fork_activation(fork), activation, "{case}/{key}");
    }

    let rex5 = expected["rex5Time"].as_u64().map(|_| {
        SequencerRegistryConfig::new(
            parse_address(&expected["rex5InitialSequencer"]),
            parse_address(&expected["rex5InitialAdmin"]),
        )
        .unwrap()
    });
    let rex6 = expected["rex6Time"].as_u64().map(|_| {
        SequencerRegistryRex6Config::new(
            NonZeroU64::new(expected["rex6MinRotationDelay"].as_u64().unwrap()).unwrap(),
        )
    });
    assert_eq!(chain.sequencer_registry_config(), rex5.as_ref(), "{case}");
    assert_eq!(chain.sequencer_registry_rex6_config(), rex6.as_ref(), "{case}");
}

fn parse_address(value: &Value) -> Address {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn test_supported_op_forks_coexist_with_mega_forks() {
    let json = fixture!("mixed-op-and-mega-forks");
    let expected: Value = serde_json::from_slice(json).unwrap();
    let expected = &expected["config"];

    let chain = ChainConfig::from_genesis_json(json).unwrap();

    assert_mega_config(&chain, expected, "mixed-op-and-mega-forks");
    for (fork, key) in [
        (OpHardfork::Ecotone, "ecotoneTime"),
        (OpHardfork::Granite, "graniteTime"),
        (OpHardfork::Holocene, "holoceneTime"),
        (OpHardfork::Isthmus, "isthmusTime"),
    ] {
        assert_eq!(
            chain.op_fork_activation(fork),
            ForkCondition::Timestamp(expected[key].as_u64().unwrap()),
            "{fork}"
        );
    }
    assert_eq!(
        chain.ethereum_fork_activation(EthereumHardfork::Cancun),
        ForkCondition::Timestamp(expected["ecotoneTime"].as_u64().unwrap())
    );
    assert_eq!(
        chain.ethereum_fork_activation(EthereumHardfork::Prague),
        ForkCondition::Timestamp(expected["isthmusTime"].as_u64().unwrap())
    );
    assert_eq!(
        chain.base_fee_params,
        BaseFeeParamsKind::Constant(fee_params(&expected["optimism"], "eip1559Denominator"))
    );
}

#[test]
fn test_canyon_switches_only_the_fee_denominator() {
    let json = fixture!("optimism-canyon-fee-params");
    let expected: Value = serde_json::from_slice(json).unwrap();
    let expected = &expected["config"];
    let boundary = expected["canyonTime"].as_u64().unwrap();

    let chain = ChainConfig::from_genesis_json(json).unwrap();

    assert_eq!(
        chain.base_fee_params_at_timestamp(boundary - 1),
        fee_params(&expected["optimism"], "eip1559Denominator")
    );
    assert_eq!(
        chain.base_fee_params_at_timestamp(boundary),
        fee_params(&expected["optimism"], "eip1559DenominatorCanyon")
    );
    let floor: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/environment.json")).unwrap();
    assert_eq!(
        chain.min_base_fee,
        floor["base_fee_floor"]["expected_base_fee_per_gas"].as_u64().unwrap()
    );
}

fn fee_params(optimism: &Value, denominator: &str) -> BaseFeeParams {
    BaseFeeParams::new(
        optimism[denominator].as_u64().unwrap().into(),
        optimism["eip1559Elasticity"].as_u64().unwrap().into(),
    )
}

#[test]
fn test_genesis_uses_ethereum_fees_without_complete_optimism_params() {
    for (name, json) in [
        ("omitted", fixture!("empty-schedule").as_slice()),
        ("empty", br#"{"config":{"chainId":1337,"optimism":{}}}"#),
        ("only elasticity", br#"{"config":{"chainId":1337,"optimism":{"eip1559Elasticity":6}}}"#),
        (
            "only denominator",
            br#"{"config":{"chainId":1337,"optimism":{"eip1559Denominator":50}}}"#,
        ),
    ] {
        let chain = ChainConfig::from_genesis_json(json).unwrap();

        assert_eq!(
            chain.base_fee_params,
            BaseFeeParamsKind::Constant(BaseFeeParams::ethereum()),
            "{name}"
        );
    }
}

#[test]
fn test_canyon_activation_schedules_shanghai() {
    let json = fixture!("optimism-canyon-fee-params");
    let input: Value = serde_json::from_slice(json).unwrap();
    let canyon_time = input["config"]["canyonTime"].as_u64().unwrap();

    let chain = ChainConfig::from_genesis_json(json).unwrap();

    assert_eq!(
        chain.ethereum_fork_activation(EthereumHardfork::Shanghai),
        ForkCondition::Timestamp(canyon_time)
    );
}

#[test]
fn test_explicit_ethereum_timestamps_do_not_activate_op_derived_forks() {
    for json in [
        br#"{"config":{"chainId":1,"shanghaiTime":0,"cancunTime":0,"pragueTime":0}}"#.as_slice(),
        br#"{"config":{"chainId":1,"shanghaiTime":"0x0","cancunTime":[],"pragueTime":{}}}"#,
    ] {
        let chain = ChainConfig::from_genesis_json(json).unwrap();

        for fork in [EthereumHardfork::Shanghai, EthereumHardfork::Cancun, EthereumHardfork::Prague]
        {
            assert_eq!(chain.ethereum_fork_activation(fork), ForkCondition::Never, "{fork}");
        }
    }
}

#[test]
fn test_op_genesis_uses_eip155_for_spurious_dragon_and_zero_ttd_for_paris() {
    use alloy_primitives::U256;

    for (json, merge_block) in [
        (
            br#"{"config":{"chainId":1,"terminalTotalDifficulty":7,"eip155Block":0,"eip158Block":5,"daoForkBlock":9}}"#.as_slice(),
            None,
        ),
        (
            br#"{"config":{"chainId":1,"terminalTotalDifficulty":58750000000000000000000,"mergeNetsplitBlock":12,"eip155Block":0,"eip158Block":[],"daoForkBlock":{}}}"#,
            Some(12),
        ),
    ] {
        let chain = ChainConfig::from_genesis_json(json).unwrap();

        assert_eq!(
            chain.ethereum_fork_activation(EthereumHardfork::Paris),
            ForkCondition::TTD {
                activation_block_number: 0,
                total_difficulty: U256::ZERO,
                fork_block: merge_block,
            }
        );
        assert_eq!(
            chain.ethereum_fork_activation(EthereumHardfork::SpuriousDragon),
            ForkCondition::Block(0)
        );
        assert_eq!(chain.ethereum_fork_activation(EthereumHardfork::Dao), ForkCondition::Never);
    }
}

#[test]
fn test_malformed_op_fork_settings_reject_the_genesis() {
    for (name, json) in [
        (
            "bedrockBlock",
            br#"{"config":{"chainId":1,"bedrockBlock":"0x0","canyonTime":0}}"#.as_slice(),
        ),
        ("regolithTime", br#"{"config":{"chainId":1,"regolithTime":"abc"}}"#),
    ] {
        let result = ChainConfig::from_genesis_json(json);

        assert!(matches!(result, Err(GenesisError::Json(_))), "{name}: {result:?}");
    }
}

#[test]
fn test_mainnet_genesis_matches_the_canonical_megaeth_schedule() {
    assert_canonical_genesis(fixture!("mainnet"), &ChainConfig::mainnet());
}

#[test]
fn test_testnet_genesis_matches_the_canonical_megaeth_schedule() {
    assert_canonical_genesis(fixture!("testnet"), &ChainConfig::testnet());
}

fn assert_canonical_genesis(json: &[u8], canonical: &ChainConfig) {
    let expected: Value = serde_json::from_slice(json).unwrap();
    let expected = &expected["config"];

    let parsed = ChainConfig::from_genesis_json(json).unwrap();

    assert_mega_config(&parsed, expected, "parsed genesis");
    assert_mega_config(canonical, expected, "canonical configuration");
    for &fork in OpHardfork::VARIANTS {
        assert_eq!(parsed.op_fork_activation(fork), canonical.op_fork_activation(fork), "{fork}");
    }
    assert_eq!(parsed.base_fee_params, canonical.base_fee_params);
    assert_eq!(parsed.min_base_fee, canonical.min_base_fee);

    #[cfg(feature = "evm")]
    {
        let by_id = ChainConfig::from_chain_id(parsed.chain_id);
        assert_mega_config(&by_id, expected, "configuration selected by chain ID");
        assert_eq!(by_id.base_fee_params, parsed.base_fee_params);
    }
}

#[test]
fn test_genesis_rejects_unknown_or_miscased_megaeth_fork_times() {
    for (name, json) in [
        ("unknown-rex-time", fixture!("unknown-rex-time").as_slice()),
        ("unknown-mini-rex-time", fixture!("unknown-mini-rex-time")),
        ("miscased-rex6-suffix", fixture!("miscased-rex6-suffix")),
        ("miscased-rex6-prefix", fixture!("miscased-rex6-prefix")),
        ("miscased-mini-rex-time", fixture!("miscased-mini-rex-time")),
    ] {
        let expected: Value = serde_json::from_slice(json).unwrap();
        let key =
            expected["config"].as_object().unwrap().keys().find(|key| *key != "chainId").unwrap();

        let result = ChainConfig::from_genesis_json(json);

        assert!(
            matches!(result, Err(GenesisError::UnknownMegaHardfork { key: actual }) if actual == *key),
            "{name}"
        );
    }
}

#[test]
fn test_genesis_rejects_malformed_megaeth_timestamps() {
    for (name, json) in [
        ("rex5-time-malformed", fixture!("rex5-time-malformed").as_slice()),
        ("rex6-time-malformed", fixture!("rex6-time-malformed")),
    ] {
        let result = ChainConfig::from_genesis_json(json);
        assert!(matches!(result, Err(GenesisError::Json(_))), "{name}: {result:?}");
    }
}

#[test]
fn test_genesis_rejects_a_missing_chain_id() {
    let result = ChainConfig::from_genesis_json(fixture!("missing-chain-id"));

    assert!(matches!(result, Err(GenesisError::MissingChainId)), "{result:?}");
}

#[test]
fn test_genesis_rejects_decreasing_forks_even_across_gaps() {
    for (json, (first_key, first), (second_key, second)) in [
        (
            fixture!("decreasing-adjacent").as_slice(),
            ("rexTime", MegaHardfork::Rex),
            ("rex1Time", MegaHardfork::Rex1),
        ),
        (
            fixture!("decreasing-across-gap"),
            ("miniRexTime", MegaHardfork::MiniRex),
            ("rexTime", MegaHardfork::Rex),
        ),
        (
            fixture!("rex6-before-rex5"),
            ("rex5Time", MegaHardfork::Rex5),
            ("rex6Time", MegaHardfork::Rex6),
        ),
    ] {
        let expected: Value = serde_json::from_slice(json).unwrap();

        let result = ChainConfig::from_genesis_json(json);

        let Err(GenesisError::Schedule(ScheduleError::UnorderedForks {
            earlier,
            earlier_timestamp,
            later,
            later_timestamp,
        })) = result
        else {
            panic!("{first_key}/{second_key}: {result:?}");
        };
        assert_eq!(
            (earlier, Some(earlier_timestamp)),
            (first, expected["config"][first_key].as_u64())
        );
        assert_eq!(
            (later, Some(later_timestamp)),
            (second, expected["config"][second_key].as_u64())
        );
    }
}

#[test]
fn test_genesis_requires_the_rex5_registry_for_rex6() {
    let result = ChainConfig::from_genesis_json(fixture!("rex6-without-rex5"));

    assert!(
        matches!(
            result,
            Err(GenesisError::Schedule(ScheduleError::SkippedRung {
                missing: MegaHardfork::Rex5,
                scheduled: MegaHardfork::Rex6,
            }))
        ),
        "{result:?}"
    );
}

/// The schedule is validated after the bootstrap fields are decoded, so a genesis that is out of
/// order and also lacks a scheduled fork's bootstrap reports the bootstrap error.
#[test]
fn test_genesis_reports_a_missing_bootstrap_before_a_schedule_error() {
    let json = serde_json::json!({
        "config": { "chainId": 1, "miniRexTime": 10, "rexTime": 5, "rex5Time": 20 }
    })
    .to_string();

    let result = ChainConfig::from_genesis_json(json.as_bytes());

    assert!(
        matches!(result, Err(GenesisError::MissingBootstrap { fork: MegaHardfork::Rex5, .. })),
        "{result:?}"
    );
}

#[test]
fn test_genesis_rejects_skipping_a_behavior_fork() {
    for (json, missing, scheduled) in [
        (fixture!("skipped-behavior-fork").as_slice(), MegaHardfork::Rex, MegaHardfork::Rex1),
        (fixture!("alias-without-base"), MegaHardfork::MiniRex, MegaHardfork::MiniRex1),
    ] {
        let result = ChainConfig::from_genesis_json(json);

        assert!(
            matches!(
                result,
                Err(GenesisError::Schedule(ScheduleError::SkippedRung { missing: actual_missing, scheduled: actual_scheduled }))
                    if (actual_missing, actual_scheduled) == (missing, scheduled)
            ),
            "{missing:?}/{scheduled:?}: {result:?}"
        );
    }
}

#[test]
fn test_genesis_rejects_op_forks_after_isthmus() {
    for (json, fork) in [
        (fixture!("jovian-time").as_slice(), OpHardfork::Jovian),
        (fixture!("karst-time"), OpHardfork::Karst),
        (fixture!("lagoon-time"), OpHardfork::Lagoon),
    ] {
        let result = ChainConfig::from_genesis_json(json);

        assert!(
            matches!(
                result, Err(GenesisError::UnsupportedOpHardfork { fork: actual }) if actual == fork.name()
            ),
            "{fork}: {result:?}"
        );
    }
}

#[test]
fn test_genesis_rejects_missing_or_malformed_registry_bootstrap_fields() {
    for (name, json, fork) in [
        ("rex5-bootstrap-absent", fixture!("rex5-bootstrap-absent").as_slice(), MegaHardfork::Rex5),
        (
            "rex5-bootstrap-sequencer-only",
            fixture!("rex5-bootstrap-sequencer-only"),
            MegaHardfork::Rex5,
        ),
        ("rex5-bootstrap-admin-only", fixture!("rex5-bootstrap-admin-only"), MegaHardfork::Rex5),
        (
            "rex5-bootstrap-malformed-sequencer",
            fixture!("rex5-bootstrap-malformed-sequencer"),
            MegaHardfork::Rex5,
        ),
        (
            "rex5-bootstrap-malformed-admin",
            fixture!("rex5-bootstrap-malformed-admin"),
            MegaHardfork::Rex5,
        ),
        ("rex6-bootstrap-absent", fixture!("rex6-bootstrap-absent"), MegaHardfork::Rex6),
        ("rex6-bootstrap-malformed", fixture!("rex6-bootstrap-malformed"), MegaHardfork::Rex6),
    ] {
        let result = ChainConfig::from_genesis_json(json);

        assert!(
            matches!(result, Err(GenesisError::MissingBootstrap { fork: actual, .. }) if actual == fork),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn test_genesis_rejects_zero_registry_bootstrap_values() {
    for (json, fork, error) in [
        (
            fixture!("rex5-bootstrap-zero-sequencer").as_slice(),
            MegaHardfork::Rex5,
            ParamsError::ZeroInitialSequencer,
        ),
        (fixture!("rex5-bootstrap-zero-admin"), MegaHardfork::Rex5, ParamsError::ZeroInitialAdmin),
        (fixture!("rex6-bootstrap-zero"), MegaHardfork::Rex6, ParamsError::ZeroMinRotationDelay),
    ] {
        let result = ChainConfig::from_genesis_json(json);

        assert!(
            matches!(
                result, Err(GenesisError::InvalidParams { fork: actual, source })
                    if actual == fork && source == error
            ),
            "{error:?}: {result:?}"
        );
    }
}

#[test]
fn test_genesis_rejects_zero_fee_params() {
    for (json, expected) in [
        (fixture!("optimism-zero-elasticity").as_slice(), "eip1559Elasticity"),
        (fixture!("optimism-zero-denominator"), "eip1559Denominator"),
        (fixture!("optimism-zero-canyon-denominator"), "eip1559DenominatorCanyon"),
        // A lone zero is rejected too, although an incomplete set selects Ethereum's parameters.
        (
            br#"{"config":{"chainId":123,"optimism":{"eip1559Denominator":0}}}"#,
            "eip1559Denominator",
        ),
    ] {
        let error = ChainConfig::from_genesis_json(json).unwrap_err();

        assert!(
            matches!(error, GenesisError::ZeroFeeParam { field } if field == expected),
            "{expected}: {error:?}"
        );
        assert!(error.to_string().contains(expected), "{error}");
    }
}

/// The loader's accept set, per fixture: every file under `tests/fixtures/genesis` is listed with
/// whether it loads, so a refactor of the loader cannot move a fixture across the line.
#[test]
fn test_genesis_fixture_accept_set_is_pinned() {
    use std::{collections::BTreeSet, path::Path, string::ToString};

    const ACCEPTED: &[&str] = &[
        "alias-only-gap",
        "complete-mega-schedule",
        "empty-schedule",
        "equal-timestamps",
        "mainnet",
        "mainnet-schedule-before-rex6",
        "mixed-op-and-mega-forks",
        "optimism-canyon-fee-params",
        "rex5-rex6-equal-timestamps",
        "rex5-time-null",
        "rex6-bootstrap-valid",
        "rex6-unscheduled-bootstrap-ignored",
        "testnet",
        "testnet-v2-schedule-before-rex6",
        "unrelated-config-key",
        "unscheduled-bootstrap-ignored",
    ];
    const REJECTED: &[&str] = &[
        "alias-without-base",
        "decreasing-across-gap",
        "decreasing-adjacent",
        "jovian-time",
        "karst-time",
        "lagoon-time",
        "miscased-mini-rex-time",
        "miscased-rex6-prefix",
        "miscased-rex6-suffix",
        "missing-chain-id",
        "optimism-zero-canyon-denominator",
        "optimism-zero-denominator",
        "optimism-zero-elasticity",
        "rex5-bootstrap-absent",
        "rex5-bootstrap-admin-only",
        "rex5-bootstrap-malformed-admin",
        "rex5-bootstrap-malformed-sequencer",
        "rex5-bootstrap-sequencer-only",
        "rex5-bootstrap-zero-admin",
        "rex5-bootstrap-zero-sequencer",
        "rex5-time-malformed",
        "rex6-before-rex5",
        "rex6-bootstrap-absent",
        "rex6-bootstrap-malformed",
        "rex6-bootstrap-zero",
        "rex6-time-malformed",
        "rex6-without-rex5",
        "skipped-behavior-fork",
        "unknown-mini-rex-time",
        "unknown-rex-time",
    ];

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/genesis");
    let on_disk: BTreeSet<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    let listed: BTreeSet<_> =
        ACCEPTED.iter().chain(REJECTED).map(|name| name.to_string()).collect();
    assert_eq!(on_disk, listed, "every fixture must be listed exactly once");

    for (names, accepted) in [(ACCEPTED, true), (REJECTED, false)] {
        for name in names {
            let json = std::fs::read(dir.join(format!("{name}.json"))).unwrap();
            let result = ChainConfig::from_genesis_json(&json);
            assert_eq!(result.is_ok(), accepted, "{name}: {result:?}");
        }
    }
}

/// The loader accepts exactly the `MegaETH` schedules that climb the ladder: activation times never
/// decrease in declaration order, and no behavior-introducing fork below the highest scheduled one
/// is missing (the alias forks `MiniRex1`/`MiniRex2` may be). Every subset of the `MegaETH` forks
/// is loaded with increasing times, with all times equal, and with each adjacent pair of scheduled
/// forks swapped; the bootstrap fields are always present and valid.
#[test]
fn test_genesis_accepts_exactly_the_ladder_climbing_schedules() {
    use std::vec::Vec;

    const KEYS: [&str; 10] = [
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
    ];
    // `MiniRex1` and `MiniRex2` roll behavior back and forth; every other fork introduces it.
    const ALIASES: [usize; 2] = [1, 2];

    let check = |scheduled: &[usize], times: &[u64]| {
        let mut config = serde_json::json!({
            "chainId": 1,
            "rex5InitialSequencer": "0x2222222222222222222222222222222222222222",
            "rex5InitialAdmin": "0x3333333333333333333333333333333333333333",
            "rex6MinRotationDelay": 3600,
        });
        for (fork, time) in scheduled.iter().zip(times) {
            config[KEYS[*fork]] = (*time).into();
        }
        let ordered = times.windows(2).all(|pair| pair[0] <= pair[1]);
        let top = scheduled.last().copied();
        let climbs = (0..KEYS.len())
            .filter(|fork| !ALIASES.contains(fork))
            .all(|fork| top.is_none_or(|top| fork > top) || scheduled.contains(&fork));
        let json = serde_json::json!({ "config": config }).to_string();

        let result = ChainConfig::from_genesis_json(json.as_bytes());

        assert_eq!(result.is_ok(), ordered && climbs, "{json}: {result:?}");
    };

    for mask in 0u32..1 << KEYS.len() {
        let scheduled: Vec<usize> = (0..KEYS.len()).filter(|fork| mask & 1 << fork != 0).collect();
        let increasing: Vec<u64> = (1..=scheduled.len() as u64).map(|i| 10 * i).collect();
        check(&scheduled, &increasing);
        check(&scheduled, &std::vec![0; scheduled.len()]);
        for swap in 1..scheduled.len() {
            let mut times = increasing.clone();
            times.swap(swap - 1, swap);
            check(&scheduled, &times);
        }
    }
}

/// The canonical mainnet and testnet configurations equal the ones loaded from their genesis
/// fixtures in everything but the pre-merge Ethereum forks. Those are block-numbered, every
/// `MegaETH` block is post-merge, and the block executor reads none of them but the ones both
/// sides activate at block 0: the genesis files follow the node's chainspec (no DAO fork, the
/// difficulty-bomb delays at block 0, a merge netsplit block) while the canonical schedules start
/// from [`MegaHardforkConfig::new`](mega_hardforks::MegaHardforkConfig::new).
#[test]
fn test_canonical_chains_equal_their_genesis_except_pre_merge_forks() {
    use EthereumHardfork::{ArrowGlacier, Dao, GrayGlacier, MuirGlacier, Paris};

    for (canonical, json) in [
        (ChainConfig::mainnet(), fixture!("mainnet").as_slice()),
        (ChainConfig::testnet(), fixture!("testnet")),
    ] {
        let mut loaded = ChainConfig::from_genesis_json(json).unwrap();
        let ttd = |fork_block| ForkCondition::TTD {
            activation_block_number: 0,
            fork_block,
            total_difficulty: alloy_primitives::U256::ZERO,
        };
        assert_eq!(loaded.hardforks.ethereum_fork_activation(Dao), ForkCondition::Never);
        assert_eq!(loaded.hardforks.ethereum_fork_activation(Paris), ttd(Some(0)));
        for fork in [MuirGlacier, ArrowGlacier, GrayGlacier] {
            assert_eq!(loaded.hardforks.ethereum_fork_activation(fork), ForkCondition::Block(0));
        }

        loaded.hardforks = loaded
            .hardforks
            .with_ethereum(Dao, ForkCondition::Block(0))
            .with_ethereum(Paris, ttd(None))
            .with_ethereum(MuirGlacier, ForkCondition::Never)
            .with_ethereum(ArrowGlacier, ForkCondition::Never)
            .with_ethereum(GrayGlacier, ForkCondition::Never);
        assert_eq!(loaded, canonical, "chain {}", canonical.chain_id);
    }
}
