//! Golden answers of the hardfork configurations this workspace builds.
//!
//! Every fork query is rendered for every configuration and compared with
//! `tests/fixtures/golden/schedule-answers.txt`, so a change to how a configuration is built or
//! stored cannot change what it answers. `MEGA_EXECUTOR_BLESS=1` rewrites the golden.

use core::fmt::Write;
use std::{
    collections::BTreeSet,
    format,
    path::Path,
    string::{String, ToString},
    vec,
    vec::Vec,
};

use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, ForkCondition},
    alloy_op_hardforks::OpHardfork,
    mainnet_hardforks, testnet_hardforks, MegaHardfork, MegaHardforkConfig, MegaHardforks,
    SequencerRegistryConfig, SequencerRegistryRex6Config,
};

use crate::ChainConfig;

const GOLDEN: &str = "tests/fixtures/golden/schedule-answers.txt";

#[test]
fn test_schedule_answers_match_the_golden() {
    let mut rendered = String::new();
    for (name, config) in configurations() {
        match config {
            Ok(config) => render(&mut rendered, &name, &config),
            Err(()) => writeln!(rendered, "[{name}]\nrejected").unwrap(),
        }
    }

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    if std::env::var("MEGA_EXECUTOR_BLESS").is_ok_and(|value| value == "1") {
        std::fs::write(&path, &rendered).unwrap();
        return;
    }
    let golden = std::fs::read_to_string(&path).unwrap();
    for (line, (actual, expected)) in rendered.lines().zip(golden.lines()).enumerate() {
        assert_eq!(actual, expected, "{GOLDEN}:{}", line + 1);
    }
    assert_eq!(rendered.lines().count(), golden.lines().count(), "{GOLDEN} line count");
}

/// Every configuration under test, named; `Err` marks a genesis fixture the loader rejects.
fn configurations() -> Vec<(String, Result<MegaHardforkConfig, ()>)> {
    let new = MegaHardforkConfig::new;
    let mut configs = vec![
        ("new", new()),
        ("empty", MegaHardforkConfig::from(core::iter::empty::<(MegaHardfork, ForkCondition)>())),
        ("mainnet", mainnet_hardforks()),
        ("testnet", testnet_hardforks()),
        ("all_activated", crate::all_activated_hardforks()),
        ("with_all_activated", new().with_all_activated()),
        (
            "override",
            new()
                .with(MegaHardfork::MiniRex, ForkCondition::Timestamp(10))
                .with(MegaHardfork::MiniRex, ForkCondition::Timestamp(20)),
        ),
        ("never_gap", new().with_all_activated().with(MegaHardfork::Rex4, ForkCondition::Never)),
        (
            "block_numbered",
            new()
                .with(MegaHardfork::MiniRex, ForkCondition::Block(0))
                .with(MegaHardfork::Rex, ForkCondition::Timestamp(0)),
        ),
        (
            "upstream_overrides",
            new()
                .with(EthereumHardfork::Frontier, ForkCondition::Block(3))
                .with(EthereumHardfork::Osaka, ForkCondition::Timestamp(7))
                .with(OpHardfork::Isthmus, ForkCondition::Never)
                .with(OpHardfork::Jovian, ForkCondition::Timestamp(5)),
        ),
    ]
    .into_iter()
    .map(|(name, config)| (name.to_string(), Ok(config)))
    .collect::<Vec<_>>();

    for target in core::iter::once(None).chain(MegaHardfork::VARIANTS.iter().copied().map(Some)) {
        configs.push((format!("through {target:?}"), Ok(new().with_all_activated_through(target))));
        configs.push((
            format!("activated then through {target:?}"),
            Ok(new().with_all_activated().with_all_activated_through(target)),
        ));
    }

    for (name, chain) in [
        ("chain mainnet", ChainConfig::mainnet()),
        ("chain testnet", ChainConfig::testnet()),
        ("chain 1337", ChainConfig::from_chain_id(1337)),
    ] {
        configs.push((name.to_string(), Ok(chain.hardforks)));
    }

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/genesis");
    let mut fixtures: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    fixtures.sort();
    for path in fixtures {
        let name = format!("genesis {}", path.file_stem().unwrap().to_str().unwrap());
        let loaded = ChainConfig::from_genesis_json(&std::fs::read(&path).unwrap());
        configs.push((name, loaded.map(|chain| chain.hardforks).map_err(|_| ())));
    }
    configs
}

fn render(out: &mut String, name: &str, hardforks: &impl MegaHardforks) {
    let mut stamps = BTreeSet::from([0, u64::MAX]);
    let mut note = |condition: ForkCondition| {
        if let ForkCondition::Timestamp(t) = condition {
            stamps.extend([t.saturating_sub(1), t, t.saturating_add(1)]);
        }
        format!("{condition:?}")
    };

    let ethereum = EthereumHardfork::VARIANTS
        .iter()
        .map(|fork| format!("{fork:?}={}", note(hardforks.ethereum_fork_activation(*fork))))
        .collect::<Vec<_>>();
    let op = OpHardfork::VARIANTS
        .iter()
        .map(|fork| format!("{fork:?}={}", note(hardforks.op_fork_activation(*fork))))
        .collect::<Vec<_>>();
    let mega = MegaHardfork::VARIANTS
        .iter()
        .map(|fork| format!("{fork:?}={}", note(hardforks.mega_fork_activation(*fork))))
        .collect::<Vec<_>>();
    let resolved = stamps
        .iter()
        .map(|timestamp| format!("{timestamp}={:?}", hardforks.hardfork(*timestamp)))
        .collect::<Vec<_>>();

    writeln!(out, "[{name}]").unwrap();
    writeln!(out, "ethereum: {}", ethereum.join(" ")).unwrap();
    writeln!(out, "op: {}", op.join(" ")).unwrap();
    writeln!(out, "mega: {}", mega.join(" ")).unwrap();
    writeln!(out, "hardfork: {}", resolved.join(" ")).unwrap();
    writeln!(out, "params: {}", params(hardforks)).unwrap();
    writeln!(out, "validate: {:?}", hardforks.validate_schedule()).unwrap();
}

fn params(hardforks: &impl MegaHardforks) -> String {
    let rex5 = hardforks
        .fork_params::<SequencerRegistryConfig>()
        .map(|params| (params.rex5_initial_sequencer, params.rex5_initial_admin));
    let rex6 = hardforks
        .fork_params::<SequencerRegistryRex6Config>()
        .map(|params| params.rex6_min_rotation_delay);
    format!("rex5={rex5:?} rex6={rex6:?}")
}
