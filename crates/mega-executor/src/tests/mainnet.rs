use std::{collections::BTreeMap, path::Path, process::Command, string::String, vec::Vec};

use alloy_consensus::{Header, TxReceipt};
use alloy_eips::Encodable2718;
use alloy_primitives::{Bytes, B256, B64};
use op_alloy_consensus::{OpReceipt, OpTxEnvelope};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    assemble_header, derive_block_env, derive_block_env_from_header, roots, BlockAttributes,
    ChainConfig, PrecomputedRoots,
};

#[derive(Deserialize)]
struct Cases {
    manifest: String,
    cases: Vec<Case>,
    expected_header_fields: Vec<String>,
}

#[derive(Deserialize)]
struct Case {
    number: u64,
    member: String,
}

#[derive(Deserialize)]
struct Manifest {
    archive: String,
    blocks: Vec<ManifestEntry>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    number: u64,
    member: String,
    hash: B256,
    spec: String,
}

#[derive(Deserialize)]
struct Capture {
    cache: Vec<Response>,
}

#[derive(Deserialize)]
struct Response {
    value: String,
}

struct CapturedBlock {
    child: Header,
    child_json: Value,
    parent: Header,
    transactions: Vec<OpTxEnvelope>,
    receipts: Vec<OpReceipt>,
}

#[test]
fn test_mainnet_captures_reproduce_block_environments_and_commitments() {
    let fixture: Cases =
        serde_json::from_str(include_str!("../../tests/fixtures/golden/mainnet.json")).unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest_path = workspace.join(&fixture.manifest);
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let archive = manifest_path.parent().unwrap().join(manifest.archive);
    let chain = ChainConfig::mainnet();

    for case in fixture.cases {
        let entry = manifest.blocks.iter().find(|entry| entry.number == case.number).unwrap();
        assert_eq!(case.member, entry.member, "block {}", case.number);
        let capture = read_block(&archive, &case.member, entry.hash);
        let attrs = child_attributes(&capture.child);

        let env = derive_block_env(&capture.parent, &attrs, &chain).unwrap();
        let replay_env = derive_block_env_from_header(&capture.child, &chain).unwrap();
        let commitments = commitments(&capture, &chain);
        let header = assemble_header(&env, &commitments, &chain).unwrap();

        assert_eq!(env, replay_env, "block {}", case.number);
        let active = entry.spec.parse().unwrap();
        assert_eq!(env.active_hardfork, Some(active), "block {}", case.number);
        #[cfg(feature = "evm")]
        assert_eq!(
            chain.spec_id(env.timestamp),
            crate::evm::hardfork_to_spec_id(active),
            "block {}",
            case.number
        );
        assert_eq!(header, capture.child, "block {}", case.number);
        assert_eq!(header.hash_slow(), entry.hash, "block {}", case.number);
        let raw_txs: Vec<Bytes> =
            capture.transactions.iter().map(|tx| tx.encoded_2718().into()).collect();
        assert_eq!(
            roots::calculate_raw_transactions_root(&raw_txs),
            header.transactions_root,
            "block {}",
            case.number
        );

        let mut assembled_fields = serde_json::to_value(&header).unwrap();
        assembled_fields["hash"] = serde_json::to_value(header.hash_slow()).unwrap();
        for field in &fixture.expected_header_fields {
            assert_eq!(
                assembled_fields[field], capture.child_json[field],
                "block {}, field {field}",
                case.number
            );
            assert!(assembled_fields.get(field).is_some(), "missing assembled field {field}");
        }
    }
}

fn read_block(archive: &Path, member: &str, hash: B256) -> CapturedBlock {
    let contents = Command::new("tar").arg("-xOf").arg(archive).arg(member).output().unwrap();
    assert!(contents.status.success(), "unable to read {member} from {}", archive.display());
    let capture: Capture = serde_json::from_slice(&contents.stdout).unwrap();
    let mut headers: BTreeMap<B256, Value> = BTreeMap::new();
    let mut transactions: BTreeMap<B256, OpTxEnvelope> = BTreeMap::new();
    let mut receipts: BTreeMap<B256, OpReceipt> = BTreeMap::new();
    for response in capture.cache {
        let mut response: Value = serde_json::from_str(&response.value).unwrap();
        let result = response["result"].take();
        if result.get("parentHash").is_some() && result.get("transactions").is_some() {
            headers.insert(serde_json::from_value(result["hash"].clone()).unwrap(), result);
        } else if result.get("cumulativeGasUsed").is_some() {
            let hash = serde_json::from_value(result["transactionHash"].clone()).unwrap();
            receipts.insert(hash, serde_json::from_value(result).unwrap());
        } else if result.get("type").is_some() && result.get("input").is_some() {
            let hash = serde_json::from_value(result["hash"].clone()).unwrap();
            transactions.insert(hash, serde_json::from_value(result).unwrap());
        }
    }

    let child_json = headers.remove(&hash).unwrap();
    let child: Header = serde_json::from_value(child_json.clone()).unwrap();
    let parent: Header =
        serde_json::from_value(headers.remove(&child.parent_hash).unwrap()).unwrap();
    let body: Vec<B256> = serde_json::from_value(child_json["transactions"].clone()).unwrap();
    let (transactions, receipts) = body
        .iter()
        .map(|hash| (transactions.remove(hash).unwrap(), receipts.remove(hash).unwrap()))
        .unzip();

    CapturedBlock { child, child_json, parent, transactions, receipts }
}

fn child_attributes(child: &Header) -> BlockAttributes {
    BlockAttributes {
        timestamp: child.timestamp,
        prev_randao: child.mix_hash,
        suggested_fee_recipient: child.beneficiary,
        parent_beacon_block_root: child.parent_beacon_block_root,
        gas_limit: child.gas_limit,
        eip1559_params: Some(B64::from_slice(&child.extra_data[1..])),
        min_base_fee: None,
        extra_data: None,
    }
}

fn commitments(capture: &CapturedBlock, chain: &ChainConfig) -> PrecomputedRoots {
    let child = &capture.child;
    PrecomputedRoots {
        state_root: child.state_root,
        transactions_root: roots::calculate_transactions_root(&capture.transactions),
        receipts_root: roots::calculate_receipt_root(&capture.receipts, chain, child.timestamp),
        logs_bloom: roots::calculate_logs_bloom(capture.receipts.iter().flat_map(TxReceipt::logs)),
        gas_used: capture.receipts.last().map_or(0, TxReceipt::cumulative_gas_used),
        withdrawals_root: roots::resolve_withdrawals_root(
            chain,
            child.timestamp,
            capture.parent.withdrawals_root,
            None,
        )
        .unwrap(),
        requests_hash: roots::calculate_requests_hash(chain, child.timestamp),
    }
}
