//! Transaction, receipt, and fork-specific header commitments.

use alloc::vec::Vec;

use alloy_consensus::{constants::EMPTY_WITHDRAWALS, proofs, Eip2718EncodableReceipt, Receipt};
use alloy_eips::{eip2718::Encodable2718, eip7685::EMPTY_REQUESTS_HASH};
use alloy_primitives::{logs_bloom, Bloom, Log, B256};
use alloy_rlp::Encodable;
use mega_hardforks::alloy_op_hardforks::OpHardforks;
use op_alloy_consensus::{OpDepositReceipt, OpReceipt, OpTxReceipt};

use crate::{config::ChainConfig, header::HeaderAssemblyError};

/// Computes the ordered trie root of typed transactions.
pub fn calculate_transactions_root<T: Encodable2718>(txs: &[T]) -> B256 {
    proofs::calculate_transaction_root(txs)
}

/// Computes the ordered trie root of transactions already encoded as EIP-2718 bytes.
pub fn calculate_raw_transactions_root<B: AsRef<[u8]>>(raw_txs: &[B]) -> B256 {
    proofs::ordered_trie_root_encoded(raw_txs)
}

/// Computes the OP receipt trie root and applies the historical Regolith nonce rule.
pub fn calculate_receipt_root<R>(receipts: &[R], chain: &ChainConfig, timestamp: u64) -> B256
where
    R: OpTxReceipt + Eip2718EncodableReceipt,
    R::Log: Encodable,
{
    let strip_nonce = strips_deposit_nonce(chain, timestamp);
    proofs::ordered_trie_root_with_encoder(receipts, |receipt, out| {
        encode_receipt(receipt, strip_nonce, out);
    })
}

/// Appends a receipt's EIP-2718 trie encoding to the output buffer.
pub fn encode_receipt_for_trie<R>(
    receipt: &R,
    chain: &ChainConfig,
    timestamp: u64,
    out: &mut Vec<u8>,
) where
    R: OpTxReceipt + Eip2718EncodableReceipt,
    R::Log: Encodable,
{
    encode_receipt(receipt, strips_deposit_nonce(chain, timestamp), out);
}

fn strips_deposit_nonce(chain: &ChainConfig, timestamp: u64) -> bool {
    chain.is_regolith_active_at_timestamp(timestamp) &&
        !chain.is_canyon_active_at_timestamp(timestamp)
}

fn encode_receipt<R>(receipt: &R, strip_nonce: bool, out: &mut Vec<u8>)
where
    R: OpTxReceipt + Eip2718EncodableReceipt,
    R::Log: Encodable,
{
    if strip_nonce && receipt.deposit_nonce().is_some() {
        let stripped = OpReceipt::Deposit(OpDepositReceipt {
            inner: Receipt {
                status: receipt.status_or_post_state(),
                cumulative_gas_used: receipt.cumulative_gas_used(),
                logs: receipt.logs().iter().collect(),
            },
            deposit_nonce: None,
            deposit_receipt_version: receipt.deposit_receipt_version(),
        });
        stripped.eip2718_encode_with_bloom(&receipt.bloom(), out);
    } else {
        receipt.with_bloom_ref().encode_2718(out);
    }
}

/// Computes the bloom of the block's logs.
pub fn calculate_logs_bloom<'a, I, L>(logs: I) -> Bloom
where
    I: IntoIterator<Item = &'a L>,
    L: AsRef<Log> + 'a,
{
    logs_bloom(logs.into_iter().map(AsRef::as_ref))
}

/// Returns the empty requests commitment from Isthmus onward.
pub fn calculate_requests_hash(chain: &ChainConfig, timestamp: u64) -> Option<B256> {
    chain.is_isthmus_active_at_timestamp(timestamp).then_some(EMPTY_REQUESTS_HASH)
}

/// Selects an updated or carried message passer root according to the OP fork.
pub fn resolve_withdrawals_root(
    chain: &ChainConfig,
    timestamp: u64,
    parent_root: Option<B256>,
    computed_root: Option<B256>,
) -> Result<Option<B256>, HeaderAssemblyError> {
    if chain.is_isthmus_active_at_timestamp(timestamp) {
        return computed_root
            .or(parent_root)
            .map(Some)
            .ok_or(HeaderAssemblyError::MissingWithdrawalsRoot);
    }

    Ok(chain.is_canyon_active_at_timestamp(timestamp).then_some(EMPTY_WITHDRAWALS))
}
