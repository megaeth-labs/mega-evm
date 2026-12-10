//! Genesis configuration decoding and validation.

use alloc::{collections::BTreeMap, string::String};
use core::num::NonZeroU64;

use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::{Address, U256};
use mega_hardforks::{
    alloy_hardforks::{EthereumHardfork, ForkCondition},
    alloy_op_hardforks::OpHardfork,
};
use serde::{de::value::MapDeserializer, Deserialize};
use serde_json::Value;

use super::{BaseFeeParamsKind, ChainConfig, MIN_BASE_FEE};
use mega_hardforks::{
    MegaHardfork, MegaHardforkConfig, MegaHardforks, ParamsError, ScheduleError,
    SequencerRegistryConfig, SequencerRegistryRex6Config,
};

/// A genesis configuration could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum GenesisError {
    /// Invalid JSON or invalid field type.
    #[error("failed to parse genesis JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The config has no chain ID.
    #[error("missing required `config.chainId` field")]
    MissingChainId,
    /// A `MegaETH` fork-time key is unknown or miscased.
    #[error("unknown or miscased MegaETH hardfork key `{key}`")]
    UnknownMegaHardfork {
        /// The original key.
        key: String,
    },
    /// An unsupported OP fork is scheduled.
    #[error("genesis schedules unsupported OP hardfork `{fork}`")]
    UnsupportedOpHardfork {
        /// The scheduled fork.
        fork: &'static str,
    },
    /// A later fork precedes an earlier fork.
    #[error("decreasing MegaETH hardfork timestamps: {later:?} ({later_time}) < {earlier:?} ({earlier_time})")]
    DecreasingForks {
        /// The earlier fork in ladder order.
        earlier: MegaHardfork,
        /// Activation time of the earlier fork.
        earlier_time: u64,
        /// The later fork in ladder order.
        later: MegaHardfork,
        /// Activation time of the later fork.
        later_time: u64,
    },
    /// Rex6 depends on Rex5's bootstrap.
    #[error("Rex6 scheduled ({rex6_time}) without Rex5")]
    Rex6WithoutRex5 {
        /// The scheduled Rex6 activation time.
        rex6_time: u64,
    },
    /// Bootstrap fields are missing or malformed.
    #[error("missing or malformed bootstrap config for {fork:?}: {message}")]
    MissingBootstrap {
        /// The fork that requires bootstrap parameters.
        fork: MegaHardfork,
        /// The JSON decoding error.
        message: String,
    },
    /// A bootstrap parameter violates an invariant.
    #[error("invalid params for {fork:?}: {source}")]
    InvalidParams {
        /// The fork with invalid parameters.
        fork: MegaHardfork,
        /// The violated invariant.
        #[source]
        source: ParamsError,
    },
    /// The schedule violates the `MegaETH` fork ladder.
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
}

#[derive(Deserialize)]
struct GenesisDocument {
    #[serde(default)]
    config: GenesisConfig,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenesisConfig {
    chain_id: Option<u64>,
    optimism: Option<FeeParams>,
    // Preserve unknown keys for the fork-name check.
    #[serde(flatten)]
    fields: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FeeParams {
    eip1559_elasticity: Option<u64>,
    eip1559_denominator: Option<u64>,
    eip1559_denominator_canyon: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rex5Params {
    rex5_initial_sequencer: Address,
    rex5_initial_admin: Address,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rex6Params {
    rex6_min_rotation_delay: u64,
}

const MEGA_FORK_KEYS: [(&str, MegaHardfork); 10] = [
    ("miniRexTime", MegaHardfork::MiniRex),
    ("miniRex1Time", MegaHardfork::MiniRex1),
    ("miniRex2Time", MegaHardfork::MiniRex2),
    ("rexTime", MegaHardfork::Rex),
    ("rex1Time", MegaHardfork::Rex1),
    ("rex2Time", MegaHardfork::Rex2),
    ("rex3Time", MegaHardfork::Rex3),
    ("rex4Time", MegaHardfork::Rex4),
    ("rex5Time", MegaHardfork::Rex5),
    ("rex6Time", MegaHardfork::Rex6),
];

const ETH_BLOCK_FORKS: [(&str, EthereumHardfork); 12] = [
    ("homesteadBlock", EthereumHardfork::Homestead),
    ("eip150Block", EthereumHardfork::Tangerine),
    ("eip155Block", EthereumHardfork::SpuriousDragon),
    ("byzantiumBlock", EthereumHardfork::Byzantium),
    ("constantinopleBlock", EthereumHardfork::Constantinople),
    ("petersburgBlock", EthereumHardfork::Petersburg),
    ("istanbulBlock", EthereumHardfork::Istanbul),
    ("muirGlacierBlock", EthereumHardfork::MuirGlacier),
    ("berlinBlock", EthereumHardfork::Berlin),
    ("londonBlock", EthereumHardfork::London),
    ("arrowGlacierBlock", EthereumHardfork::ArrowGlacier),
    ("grayGlacierBlock", EthereumHardfork::GrayGlacier),
];

const OP_TIME_FORKS: [(&str, OpHardfork); 7] = [
    ("regolithTime", OpHardfork::Regolith),
    ("canyonTime", OpHardfork::Canyon),
    ("ecotoneTime", OpHardfork::Ecotone),
    ("fjordTime", OpHardfork::Fjord),
    ("graniteTime", OpHardfork::Granite),
    ("holoceneTime", OpHardfork::Holocene),
    ("isthmusTime", OpHardfork::Isthmus),
];

pub(super) fn parse(json: &[u8]) -> Result<ChainConfig, GenesisError> {
    let GenesisDocument { config: GenesisConfig { chain_id, optimism, fields } } =
        serde_json::from_slice(json)?;
    let chain_id = chain_id.ok_or(GenesisError::MissingChainId)?;
    let hardforks = load_mega_schedule(&fields, MegaHardforkConfig::empty())?;
    let hardforks = load_bootstrap(&fields, hardforks)?;
    hardforks.validate_schedule()?;
    let hardforks = load_eth_and_op_schedule(&fields, hardforks)?;

    let base_fee_params = match optimism {
        Some(FeeParams {
            eip1559_elasticity: Some(elasticity),
            eip1559_denominator: Some(denominator),
            eip1559_denominator_canyon,
        }) => {
            let before = BaseFeeParams::new(denominator.into(), elasticity.into());
            eip1559_denominator_canyon.map_or(BaseFeeParamsKind::Constant(before), |denominator| {
                BaseFeeParamsKind::Canyon {
                    before,
                    after: BaseFeeParams::new(denominator.into(), elasticity.into()),
                }
            })
        }
        _ => BaseFeeParamsKind::Constant(BaseFeeParams::ethereum()),
    };

    Ok(ChainConfig { chain_id, hardforks, base_fee_params, min_base_fee: MIN_BASE_FEE })
}

fn load_mega_schedule(
    fields: &BTreeMap<String, Value>,
    mut hardforks: MegaHardforkConfig,
) -> Result<MegaHardforkConfig, GenesisError> {
    let mut timestamps = [None; MEGA_FORK_KEYS.len()];
    for ((key, _), timestamp) in MEGA_FORK_KEYS.into_iter().zip(&mut timestamps) {
        *timestamp = optional::<u64>(fields, key)?;
    }

    for key in fields.keys() {
        if looks_like_mega_fork_time(key) && !MEGA_FORK_KEYS.iter().any(|(known, _)| key == known) {
            return Err(GenesisError::UnknownMegaHardfork { key: key.clone() });
        }
    }

    let mut previous = None;
    for ((_, fork), timestamp) in MEGA_FORK_KEYS.into_iter().zip(timestamps) {
        let Some(time) = timestamp else { continue };
        if let Some((earlier, earlier_time)) = previous.filter(|&(_, last)| time < last) {
            return Err(GenesisError::DecreasingForks {
                earlier,
                earlier_time,
                later: fork,
                later_time: time,
            });
        }
        hardforks = hardforks.with_mega(fork, ForkCondition::Timestamp(time));
        previous = Some((fork, time));
    }

    if let (ForkCondition::Timestamp(rex6_time), ForkCondition::Never) = (
        hardforks.mega_fork_activation(MegaHardfork::Rex6),
        hardforks.mega_fork_activation(MegaHardfork::Rex5),
    ) {
        return Err(GenesisError::Rex6WithoutRex5 { rex6_time });
    }
    Ok(hardforks)
}

fn looks_like_mega_fork_time(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.strip_prefix("minirex")
        .or_else(|| key.strip_prefix("rex"))
        .and_then(|tail| tail.strip_suffix("time"))
        .is_some_and(|patch| patch.bytes().all(|byte| byte.is_ascii_digit()))
}

fn load_bootstrap(
    fields: &BTreeMap<String, Value>,
    mut hardforks: MegaHardforkConfig,
) -> Result<MegaHardforkConfig, GenesisError> {
    if hardforks.mega_fork_activation(MegaHardfork::Rex5) != ForkCondition::Never {
        let Rex5Params { rex5_initial_sequencer, rex5_initial_admin } =
            deserialize_bootstrap(fields, MegaHardfork::Rex5)?;
        let params = SequencerRegistryConfig::new(rex5_initial_sequencer, rex5_initial_admin)
            .map_err(|source| GenesisError::InvalidParams { fork: MegaHardfork::Rex5, source })?;
        hardforks = hardforks.with_sequencer_registry(params);
    }
    if hardforks.mega_fork_activation(MegaHardfork::Rex6) != ForkCondition::Never {
        let Rex6Params { rex6_min_rotation_delay } =
            deserialize_bootstrap(fields, MegaHardfork::Rex6)?;
        let delay =
            NonZeroU64::new(rex6_min_rotation_delay).ok_or(GenesisError::InvalidParams {
                fork: MegaHardfork::Rex6,
                source: ParamsError::ZeroMinRotationDelay,
            })?;
        hardforks = hardforks.with_sequencer_registry_rex6(SequencerRegistryRex6Config::new(delay));
    }
    Ok(hardforks)
}

fn deserialize_bootstrap<'a, T: Deserialize<'a>>(
    fields: &'a BTreeMap<String, Value>,
    fork: MegaHardfork,
) -> Result<T, GenesisError> {
    T::deserialize(MapDeserializer::<_, serde_json::Error>::new(
        fields.iter().map(|(k, v)| (k.as_str(), v)),
    ))
    .map_err(|error| GenesisError::MissingBootstrap {
        fork,
        message: alloc::string::ToString::to_string(&error),
    })
}

fn load_eth_and_op_schedule(
    fields: &BTreeMap<String, Value>,
    mut hardforks: MegaHardforkConfig,
) -> Result<MegaHardforkConfig, GenesisError> {
    hardforks = hardforks.with_ethereum(EthereumHardfork::Frontier, ForkCondition::Block(0));
    for (key, fork) in ETH_BLOCK_FORKS {
        if let Some(block) = block_number(fields, key)? {
            hardforks = hardforks.with_ethereum(fork, ForkCondition::Block(block));
        }
    }
    hardforks = hardforks.with_ethereum(
        EthereumHardfork::Paris,
        ForkCondition::TTD {
            activation_block_number: 0,
            fork_block: block_number(fields, "mergeNetsplitBlock")?,
            total_difficulty: U256::ZERO,
        },
    );
    if let Some(block) = optional::<u64>(fields, "bedrockBlock")? {
        hardforks = hardforks.with_op(OpHardfork::Bedrock, ForkCondition::Block(block));
    }
    for (key, fork) in OP_TIME_FORKS {
        if let Some(timestamp) = optional::<u64>(fields, key)? {
            hardforks = hardforks.with_op(fork, ForkCondition::Timestamp(timestamp));
            if let Some(eth_fork) = fork.activates_l1_fork() {
                hardforks = hardforks.with_ethereum(eth_fork, ForkCondition::Timestamp(timestamp));
            }
        }
    }
    for (key, fork) in [("jovianTime", "Jovian"), ("karstTime", "Karst"), ("lagoonTime", "Lagoon")]
    {
        if optional::<u64>(fields, key)?.is_some() {
            return Err(GenesisError::UnsupportedOpHardfork { fork });
        }
    }
    Ok(hardforks)
}

fn optional<'a, T: Deserialize<'a>>(
    fields: &'a BTreeMap<String, Value>,
    key: &str,
) -> serde_json::Result<Option<T>> {
    fields.get(key).map_or(Ok(None), Option::<T>::deserialize)
}

fn block_number(fields: &BTreeMap<String, Value>, key: &str) -> serde_json::Result<Option<u64>> {
    use alloy_primitives::U64;
    optional::<U64>(fields, key).map(|value| value.map(|block| block.to::<u64>()))
}
