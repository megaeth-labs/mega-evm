use std::{
    string::{String, ToString},
    vec,
    vec::Vec,
};

use alloy_consensus::{Header, Receipt, TxReceipt};
use alloy_eips::eip1559::BaseFeeParams;
use alloy_primitives::{logs_bloom, Address, Bloom, Bytes, Log, B256, B64};
use mega_hardforks::{
    alloy_hardforks::ForkCondition,
    alloy_op_hardforks::{OpHardfork, OpHardforks},
    MegaHardforkConfig,
};
use op_alloy_consensus::{OpDepositReceipt, OpReceipt, OpReceiptEnvelope};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    assemble_header, derive_block_env, derive_block_env_from_header, derive_extra_data, roots,
    BaseFeeParamsKind, BlockAttributes, BlockCommitments, ChainConfig, EnvDerivationError,
    HeaderAssemblyError,
};

const ENVIRONMENT: &str = include_str!("../../tests/fixtures/golden/environment.json");

#[derive(Deserialize)]
struct Attributes {
    timestamp: u64,
    prev_randao: B256,
    suggested_fee_recipient: Address,
    parent_beacon_block_root: Option<B256>,
    gas_limit: u64,
    eip1559_params: Option<B64>,
    min_base_fee: Option<u64>,
    extra_data: Option<Bytes>,
}

impl From<Attributes> for BlockAttributes {
    fn from(attrs: Attributes) -> Self {
        Self {
            timestamp: attrs.timestamp,
            prev_randao: attrs.prev_randao,
            suggested_fee_recipient: attrs.suggested_fee_recipient,
            parent_beacon_block_root: attrs.parent_beacon_block_root,
            gas_limit: attrs.gas_limit,
            eip1559_params: attrs.eip1559_params,
            min_base_fee: attrs.min_base_fee,
            extra_data: attrs.extra_data,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeaderFields {
    number: u64,
    timestamp: u64,
    gas_limit: u64,
    gas_used: u64,
    base_fee_per_gas: Option<u64>,
    extra_data: Bytes,
    withdrawals_root: Option<B256>,
    excess_blob_gas: Option<u64>,
    blob_gas_used: Option<u64>,
}

impl From<HeaderFields> for Header {
    fn from(fields: HeaderFields) -> Self {
        Self {
            number: fields.number,
            timestamp: fields.timestamp,
            gas_limit: fields.gas_limit,
            gas_used: fields.gas_used,
            base_fee_per_gas: fields.base_fee_per_gas,
            extra_data: fields.extra_data,
            withdrawals_root: fields.withdrawals_root,
            excess_blob_gas: fields.excess_blob_gas,
            blob_gas_used: fields.blob_gas_used,
            ..Self::default()
        }
    }
}

fn fixture_chain(genesis: &Value) -> ChainConfig {
    let config = &genesis["config"];
    let hardforks = [
        ("regolithTime", OpHardfork::Regolith),
        ("canyonTime", OpHardfork::Canyon),
        ("ecotoneTime", OpHardfork::Ecotone),
        ("holoceneTime", OpHardfork::Holocene),
        ("isthmusTime", OpHardfork::Isthmus),
    ]
    .into_iter()
    .filter_map(|(key, fork)| parse::<Option<u64>>(&config[key]).map(|time| (fork, time)))
    .fold(MegaHardforkConfig::empty(), |hardforks, (fork, time)| {
        hardforks.with_op(fork, ForkCondition::Timestamp(time))
    });

    let optimism = &config["optimism"];
    let base_fee_params = if optimism.is_null() {
        BaseFeeParamsKind::Constant(BaseFeeParams::ethereum())
    } else {
        let elasticity = parse(&optimism["eip1559Elasticity"]);
        let before = BaseFeeParams::new(parse(&optimism["eip1559Denominator"]), elasticity);
        let after = BaseFeeParams::new(parse(&optimism["eip1559DenominatorCanyon"]), elasticity);
        BaseFeeParamsKind::Canyon { before, after }
    };

    ChainConfig {
        chain_id: parse(&config["chainId"]),
        hardforks,
        base_fee_params,
        ..ChainConfig::mainnet()
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn test_next_block_fee_binds_only_below_the_chain_floor() {
    let fixture: Value = serde_json::from_str(ENVIRONMENT).unwrap();
    let mut chain = fixture_chain(&fixture["genesis"]);
    let base = &fixture["base_fee_floor"];
    let high = &fixture["base_fee_above_floor"];
    let attrs = BlockAttributes::from(parse::<Attributes>(&base["attributes"]));
    let parent = Header::from(parse::<HeaderFields>(&base["parent"]));
    let high_parent =
        Header { base_fee_per_gas: parse(&high["parent_base_fee_per_gas"]), ..parent.clone() };

    let floored = derive_block_env(&parent, &attrs, &chain).unwrap();
    let above_floor = derive_block_env(&high_parent, &attrs, &chain).unwrap();
    chain.min_base_fee = 0;
    let unfloored = derive_block_env(&parent, &attrs, &chain).unwrap();

    assert_eq!(floored.base_fee_per_gas, parse::<u64>(&base["expected_base_fee_per_gas"]));
    assert_eq!(above_floor.base_fee_per_gas, parse::<u64>(&high["expected_base_fee_per_gas"]));
    assert_eq!(
        unfloored.base_fee_per_gas,
        parse::<u64>(&base["expected_unfloored_base_fee_per_gas"])
    );
}

#[test]
fn test_derive_block_env_rejects_a_parent_with_the_last_block_number() {
    let fixture: Value = serde_json::from_str(ENVIRONMENT).unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let base = &fixture["base_fee_floor"];
    let attrs = BlockAttributes::from(parse::<Attributes>(&base["attributes"]));
    let parent = Header::from(parse::<HeaderFields>(&base["parent"]));

    let last = derive_block_env(&Header { number: u64::MAX - 1, ..parent.clone() }, &attrs, &chain);
    let overflow = derive_block_env(&Header { number: u64::MAX, ..parent }, &attrs, &chain);

    assert_eq!(last.unwrap().number, u64::MAX);
    assert!(matches!(overflow, Err(EnvDerivationError::BlockNumberOverflow)), "{overflow:?}");
}

#[test]
fn test_ecotone_header_mode_uses_the_op_blob_environment() {
    let fixture: Value = serde_json::from_str(ENVIRONMENT).unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let case = &fixture["header_mode_ecotone"];
    let header = Header::from(parse::<HeaderFields>(&case["header"]));

    let env = derive_block_env_from_header(&header, &chain).unwrap();

    assert_eq!(env.excess_blob_gas, parse(&case["expected"]["excess_blob_gas"]));
    assert_eq!(env.blob_gasprice, parse(&case["expected"]["blob_gasprice"]));
}

#[test]
fn test_extra_data_encodes_explicit_and_default_holocene_params() {
    #[derive(Deserialize)]
    struct FeeCase {
        eip1559_params: B64,
        expected_extra_data: Bytes,
    }

    let fixture: Value = serde_json::from_str(ENVIRONMENT).unwrap();
    let mut chain = fixture_chain(&fixture["genesis"]);
    let fee_fixture = &fixture["extra_data"];
    chain.base_fee_params = BaseFeeParamsKind::Constant(BaseFeeParams::new(
        parse(&fee_fixture["default_base_fee_params"]["max_change_denominator"]),
        parse(&fee_fixture["default_base_fee_params"]["elasticity_multiplier"]),
    ));

    for case in fee_fixture["cases"].as_array().unwrap() {
        let case: FeeCase = parse(case);
        let mut attrs =
            BlockAttributes::from(parse::<Attributes>(&fixture["base_fee_floor"]["attributes"]));
        attrs.eip1559_params = Some(case.eip1559_params);

        let encoded = derive_extra_data(&attrs, &chain).unwrap();

        assert_eq!(encoded, case.expected_extra_data, "{:?}", case.eip1559_params);
    }
}

#[test]
fn test_payload_minimum_base_fee_is_rejected() {
    let fixture: Value = serde_json::from_str(ENVIRONMENT).unwrap();
    let case = &fixture["reject_min_base_fee"];
    let mut genesis = fixture["genesis"].clone();
    genesis["config"]
        .as_object_mut()
        .unwrap()
        .extend(parse::<serde_json::Map<String, Value>>(&case["genesis_config_overrides"]));
    let chain = fixture_chain(&genesis);
    let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));

    let result = derive_extra_data(&attrs, &chain);

    assert_eq!(case["expected"]["outcome"], "reject");
    let Err(ref error @ EnvDerivationError::UnsupportedMinBaseFee) = result else {
        panic!("expected {case:?}, got {result:?}");
    };
    assert!(error.to_string().contains(case["expected"]["field"].as_str().unwrap()));
}

#[test]
fn test_receipt_root_strips_deposit_nonce_only_during_regolith_before_canyon() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/receipt-root.json"))
            .unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let receipts: Vec<_> = fixture["receipts"].as_array().unwrap().iter().map(receipt).collect();

    for case in fixture["cases"].as_array().unwrap() {
        let timestamp = parse::<u64>(&case["timestamp"]);
        let expected = parse::<B256>(&case["expected_receipts_root"]);

        let root = roots::calculate_receipt_root(&receipts, &chain, timestamp);

        assert_eq!(root, expected, "timestamp {timestamp}");
    }
}

#[test]
fn test_streamed_receipt_encodings_produce_the_golden_receipt_root() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/receipt-root.json"))
            .unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let receipts: Vec<_> = fixture["receipts"].as_array().unwrap().iter().map(receipt).collect();

    for case in fixture["cases"].as_array().unwrap() {
        let timestamp = parse::<u64>(&case["timestamp"]);
        let expected = parse::<B256>(&case["expected_receipts_root"]);
        let mut encoded = Vec::new();

        for receipt in &receipts {
            let mut out = Vec::new();
            roots::encode_receipt_for_trie(receipt, &chain, timestamp, &mut out);
            encoded.push(out);
        }

        assert_eq!(
            roots::calculate_raw_transactions_root(&encoded),
            expected,
            "timestamp {timestamp}"
        );
    }
}

#[test]
fn test_receipt_envelopes_commit_like_the_receipts_they_carry() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/receipt-root.json"))
            .unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let receipts: Vec<_> = fixture["receipts"].as_array().unwrap().iter().map(receipt).collect();
    let envelopes: Vec<OpReceiptEnvelope> =
        receipts.iter().cloned().map(|receipt| receipt.into_with_bloom().into()).collect();

    for case in fixture["cases"].as_array().unwrap() {
        let timestamp = parse::<u64>(&case["timestamp"]);
        for (receipt, envelope) in receipts.iter().zip(&envelopes) {
            let (mut from_receipt, mut from_envelope) = (Vec::new(), Vec::new());
            roots::encode_receipt_for_trie(receipt, &chain, timestamp, &mut from_receipt);
            roots::encode_receipt_for_trie(envelope, &chain, timestamp, &mut from_envelope);
            assert_eq!(from_envelope, from_receipt, "timestamp {timestamp}");
        }
        assert_eq!(
            roots::calculate_receipt_root(&envelopes, &chain, timestamp),
            parse::<B256>(&case["expected_receipts_root"]),
            "timestamp {timestamp}"
        );
    }

    let mut with_logs = receipts;
    with_logs.push(OpReceipt::Eip1559(Receipt {
        status: true.into(),
        cumulative_gas_used: 1,
        logs: vec![
            Log::new_unchecked(Address::repeat_byte(1), vec![B256::repeat_byte(2)], Bytes::new()),
            Log::new_unchecked(Address::repeat_byte(3), Vec::new(), Bytes::new()),
        ],
    }));
    let all_logs = logs_bloom(with_logs.iter().flat_map(|receipt| receipt.logs()));
    let envelopes: Vec<OpReceiptEnvelope> =
        with_logs.iter().cloned().map(|receipt| receipt.into_with_bloom().into()).collect();
    assert_ne!(all_logs, Bloom::ZERO);
    assert_eq!(roots::calculate_logs_bloom(&with_logs), all_logs);
    assert_eq!(roots::calculate_logs_bloom(&envelopes), all_logs);
}

fn receipt(value: &Value) -> OpReceipt {
    let inner = Receipt {
        status: parse::<bool>(&value["status"]).into(),
        cumulative_gas_used: parse(&value["cumulative_gas_used"]),
        logs: parse(&value["logs"]),
    };
    match value["type"].as_str().unwrap() {
        "0x2" => OpReceipt::Eip1559(inner),
        "0x7e" => OpReceipt::Deposit(OpDepositReceipt {
            inner,
            deposit_nonce: parse(&value["deposit_nonce"]),
            deposit_receipt_version: parse(&value["deposit_receipt_version"]),
        }),
        other => panic!("unhandled fixture receipt type {other}"),
    }
}

#[test]
fn test_empty_block_header_matches_upstream_across_withdrawals_forks() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/header-assembly.json"))
            .unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let inputs = &fixture["inputs"];
    let transactions = parse::<Vec<Bytes>>(&inputs["transactions"]);
    let receipts: Vec<OpReceipt> = parse(&inputs["receipts"]);

    for case in fixture["cases"].as_array().unwrap() {
        let name = &case["name"];
        let parent = Header::from(parse::<HeaderFields>(&case["parent"]));
        let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));
        let timestamp = parse::<u64>(&case["timestamp"]);
        let env = derive_block_env(&parent, &attrs, &chain).unwrap();
        let computed_root = parse::<bool>(&case["withdrawal_storage_changed"])
            .then(|| parse::<B256>(&inputs["computed_withdrawals_root_when_storage_changes"]));
        let commitments = BlockCommitments {
            state_root: parse(&inputs["state_root"]),
            gas_used: parse(&inputs["gas_used"]),
            transactions_root: roots::calculate_raw_transactions_root(&transactions),
            receipts_root: roots::calculate_receipt_root(&receipts, &chain, timestamp),
            logs_bloom: roots::calculate_logs_bloom(&receipts),
            withdrawals_root: super::message_passer_root(
                &chain,
                timestamp,
                parent.withdrawals_root,
                computed_root,
            ),
        };

        let header = assemble_header(&env, &commitments, &chain).unwrap();

        let expected = &case["expected"];
        assert_eq!(header.hash_slow(), parse::<B256>(&expected["header_hash"]), "{name}");
        assert_eq!(
            Bytes::from(alloy_rlp::encode(&header)),
            parse::<Bytes>(&expected["header_rlp"]),
            "{name}"
        );
        assert_eq!(
            header.transactions_root,
            parse::<B256>(&expected["transactions_root"]),
            "{name}"
        );
        assert_eq!(header.receipts_root, parse::<B256>(&expected["receipts_root"]), "{name}");
        assert_eq!(header.logs_bloom, parse::<Bloom>(&expected["logs_bloom"]), "{name}");
        assert_eq!(header.withdrawals_root, parse(&expected["withdrawals_root"]), "{name}");
        assert_eq!(header.requests_hash, parse(&expected["requests_hash"]), "{name}");
        assert_eq!(header.excess_blob_gas, parse(&expected["excess_blob_gas"]), "{name}");
        assert_eq!(header.blob_gas_used, parse(&expected["blob_gas_used"]), "{name}");
        assert_eq!(header.base_fee_per_gas, parse(&expected["base_fee_per_gas"]), "{name}");
        assert_eq!(header.extra_data, parse::<Bytes>(&expected["extra_data"]), "{name}");
        assert_eq!(env.excess_blob_gas, parse(&expected["blob_env"]["excess_blob_gas"]), "{name}");
        assert_eq!(env.blob_gasprice, parse(&expected["blob_env"]["blob_gasprice"]), "{name}");
    }
}

const FORK_BOUNDARIES: &str = include_str!("../../tests/fixtures/golden/fork-boundaries.json");

#[test]
fn test_parent_format_and_child_fork_select_the_next_base_fee() {
    let fixture: Value = serde_json::from_str(FORK_BOUNDARIES).unwrap();
    let mut chain = fixture_chain(&fixture["genesis"]);
    chain.hardforks = chain.hardforks.with_op(
        OpHardfork::Jovian,
        ForkCondition::Timestamp(parse(&fixture["synthetic_jovian_time"])),
    );

    for case in fixture["base_fee_cases"].as_array().unwrap() {
        let name = &case["name"];
        let parent = Header::from(parse::<HeaderFields>(&case["parent"]));
        let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));

        let env = derive_block_env(&parent, &attrs, &chain).unwrap();

        assert_eq!(
            env.base_fee_per_gas,
            parse::<u64>(&case["expected_base_fee_per_gas"]),
            "{name}"
        );
    }

    for case in fixture["rejected_cases"].as_array().unwrap() {
        let parent = Header::from(parse::<HeaderFields>(&case["parent"]));
        let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));

        let error = derive_block_env(&parent, &attrs, &chain).unwrap_err();

        assert_eq!(error.to_string(), case["expected_error"].as_str().unwrap(), "{}", case["name"]);
    }
}

#[test]
fn test_payload_minimum_base_fee_is_rejected_even_before_holocene() {
    let fixture: Value = serde_json::from_str(FORK_BOUNDARIES).unwrap();
    let case = &fixture["pre_holocene_min_base_fee"];
    let chain = fixture_chain(&fixture["genesis"]);
    let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));

    let error = derive_extra_data(&attrs, &chain).unwrap_err();

    assert!(matches!(error, EnvDerivationError::UnsupportedMinBaseFee));
    let upstream_field =
        case["upstream_error"].as_str().unwrap().split_ascii_whitespace().next().unwrap();
    assert!(error.to_string().contains(upstream_field));
}

#[test]
fn test_payload_extra_data_is_forwarded_before_holocene() {
    let fixture: Value = serde_json::from_str(FORK_BOUNDARIES).unwrap();
    let case = &fixture["pre_holocene_extra_data"];
    let chain = fixture_chain(&fixture["genesis"]);
    let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));

    let extra_data = derive_extra_data(&attrs, &chain).unwrap();

    assert_eq!(extra_data, parse::<Bytes>(&case["expected_extra_data"]));
}

#[test]
fn test_regolith_nonce_strip_preserves_the_other_deposit_receipt_fields() {
    let fixture: Value = serde_json::from_str(FORK_BOUNDARIES).unwrap();
    let case = &fixture["regolith_receipt"];
    let chain = fixture_chain(&fixture["genesis"]);
    let timestamp = parse(&case["timestamp"]);
    let receipts = [receipt(&case["receipt"])];

    let root = roots::calculate_receipt_root(&receipts, &chain, timestamp);

    assert_eq!(root, parse::<B256>(&case["expected_receipts_root"]));
}

#[test]
fn test_header_requires_the_message_passer_root_exactly_from_isthmus() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/header-assembly.json"))
            .unwrap();
    let chain = fixture_chain(&fixture["genesis"]);
    let supplied = B256::repeat_byte(0x11);

    for case in fixture["cases"].as_array().unwrap() {
        let parent = Header::from(parse::<HeaderFields>(&case["parent"]));
        let attrs = BlockAttributes::from(parse::<Attributes>(&case["attributes"]));
        let env = derive_block_env(&parent, &attrs, &chain).unwrap();
        let isthmus = chain.is_isthmus_active_at_timestamp(env.timestamp);
        let commitments = BlockCommitments {
            state_root: B256::ZERO,
            transactions_root: B256::ZERO,
            receipts_root: B256::ZERO,
            logs_bloom: Bloom::ZERO,
            gas_used: 0,
            withdrawals_root: (!isthmus).then_some(supplied),
        };

        let result = assemble_header(&env, &commitments, &chain);

        if isthmus {
            assert!(matches!(result, Err(HeaderAssemblyError::MissingWithdrawalsRoot)));
        } else {
            assert!(matches!(
                result,
                Err(HeaderAssemblyError::UnexpectedWithdrawalsRoot { supplied: root }) if root == supplied
            ));
        }
    }
}
