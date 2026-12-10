use std::format;

use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::Address;
use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, EthereumHardforks, ForkCondition},
    alloy_op_hardforks::{OpHardfork, OpHardforks},
};
use serde_json::Value;

use mega_hardforks::{
    MegaHardfork, MegaHardforks, ScheduleError, SequencerRegistryConfig,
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

    let rex5 = expected["rex5Time"].as_u64().map(|_| SequencerRegistryConfig {
        rex5_initial_sequencer: parse_address(&expected["rex5InitialSequencer"]),
        rex5_initial_admin: parse_address(&expected["rex5InitialAdmin"]),
    });
    let rex6 = expected["rex6Time"].as_u64().map(|_| SequencerRegistryRex6Config {
        rex6_min_rotation_delay: expected["rex6MinRotationDelay"].as_u64().unwrap(),
    });
    assert_eq!(chain.fork_params::<SequencerRegistryConfig>(), rex5.as_ref(), "{case}");
    assert_eq!(chain.fork_params::<SequencerRegistryRex6Config>(), rex6.as_ref(), "{case}");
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

        let Err(GenesisError::DecreasingForks { earlier, earlier_time, later, later_time }) =
            result
        else {
            panic!("{first_key}/{second_key}: {result:?}");
        };
        assert_eq!((earlier, Some(earlier_time)), (first, expected["config"][first_key].as_u64()));
        assert_eq!((later, Some(later_time)), (second, expected["config"][second_key].as_u64()));
    }
}

#[test]
fn test_genesis_requires_the_rex5_registry_for_rex6() {
    let json = fixture!("rex6-without-rex5");
    let expected: Value = serde_json::from_slice(json).unwrap();

    let result = ChainConfig::from_genesis_json(json);

    assert!(
        matches!(
            result,
            Err(GenesisError::Rex6WithoutRex5 { rex6_time }) if Some(rex6_time) == expected["config"]["rex6Time"].as_u64()
        ),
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
    for (json, fork, field) in [
        (
            fixture!("rex5-bootstrap-zero-sequencer").as_slice(),
            MegaHardfork::Rex5,
            "initial_sequencer",
        ),
        (fixture!("rex5-bootstrap-zero-admin"), MegaHardfork::Rex5, "initial_admin"),
        (fixture!("rex6-bootstrap-zero"), MegaHardfork::Rex6, "min_rotation_delay"),
    ] {
        let result = ChainConfig::from_genesis_json(json);

        assert!(
            matches!(
                result, Err(GenesisError::InvalidParams { fork: actual, ref source })
                    if actual == fork && source.message.contains(field)
            ),
            "{field}: {result:?}"
        );
    }
}
