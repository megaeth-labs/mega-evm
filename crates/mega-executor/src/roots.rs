//! Transaction, receipt, and fork-specific header commitments.

use alloc::vec::Vec;

use core::fmt::Debug;

use alloy_consensus::{proofs, Eip2718EncodableReceipt, Eip658Value, Receipt, TxReceipt};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{Bloom, Log, B256};
use alloy_rlp::Encodable;
use mega_hardforks::alloy_op_hardforks::OpHardforks;
use op_alloy_consensus::{OpDepositReceipt, OpReceipt, OpReceiptEnvelope, OpTxReceipt};

/// Computes the ordered trie root of typed transactions.
pub fn calculate_transactions_root<T: Encodable2718>(txs: &[T]) -> B256 {
    proofs::calculate_transaction_root(txs)
}

/// Computes the ordered trie root of transactions already encoded as EIP-2718 bytes.
pub fn calculate_raw_transactions_root<B: AsRef<[u8]>>(raw_txs: &[B]) -> B256 {
    proofs::ordered_trie_root_encoded(raw_txs)
}

/// A receipt in the form the receipt trie commits to.
///
/// Implemented for [`OpReceipt`], whose bloom is computed from its logs, and for
/// [`OpReceiptEnvelope`], whose bloom is reused as cached.
pub trait TrieReceipt {
    /// Appends the receipt's EIP-2718 encoding with its bloom, without a deposit nonce if
    /// `strip_deposit_nonce`.
    fn encode_for_trie(&self, strip_deposit_nonce: bool, out: &mut Vec<u8>);
}

impl<T> TrieReceipt for OpReceipt<T>
where
    T: Encodable + Send + Sync + Clone + Debug + Eq + AsRef<Log>,
{
    fn encode_for_trie(&self, strip_deposit_nonce: bool, out: &mut Vec<u8>) {
        if strip_deposit_nonce && self.deposit_nonce().is_some() {
            encode_stripped_deposit(
                self.status_or_post_state(),
                self.cumulative_gas_used(),
                self.logs(),
                self.deposit_receipt_version(),
                &self.bloom(),
                out,
            );
        } else {
            self.with_bloom_ref().encode_2718(out);
        }
    }
}

impl TrieReceipt for OpReceiptEnvelope {
    fn encode_for_trie(&self, strip_deposit_nonce: bool, out: &mut Vec<u8>) {
        match self {
            Self::Deposit(deposit)
                if strip_deposit_nonce && deposit.receipt.deposit_nonce.is_some() =>
            {
                encode_stripped_deposit(
                    deposit.receipt.inner.status,
                    deposit.receipt.inner.cumulative_gas_used,
                    &deposit.receipt.inner.logs,
                    deposit.receipt.deposit_receipt_version,
                    &deposit.logs_bloom,
                    out,
                );
            }
            _ => self.encode_2718(out),
        }
    }
}

fn encode_stripped_deposit<T: Encodable>(
    status: Eip658Value,
    cumulative_gas_used: u64,
    logs: &[T],
    deposit_receipt_version: Option<u64>,
    bloom: &Bloom,
    out: &mut Vec<u8>,
) {
    OpReceipt::Deposit(OpDepositReceipt {
        inner: Receipt { status, cumulative_gas_used, logs: logs.iter().collect::<Vec<_>>() },
        deposit_nonce: None,
        deposit_receipt_version,
    })
    .eip2718_encode_with_bloom(bloom, out);
}

/// Computes the OP receipt trie root and applies the historical Regolith nonce rule.
pub fn calculate_receipt_root<R: TrieReceipt>(
    receipts: &[R],
    chain: &(impl OpHardforks + ?Sized),
    timestamp: u64,
) -> B256 {
    let strip_nonce = strips_deposit_nonce(chain, timestamp);
    proofs::ordered_trie_root_with_encoder(receipts, |receipt, out| {
        receipt.encode_for_trie(strip_nonce, out);
    })
}

/// Appends a receipt's EIP-2718 trie encoding to the output buffer.
pub fn encode_receipt_for_trie<R: TrieReceipt>(
    receipt: &R,
    chain: &(impl OpHardforks + ?Sized),
    timestamp: u64,
    out: &mut Vec<u8>,
) {
    receipt.encode_for_trie(strips_deposit_nonce(chain, timestamp), out);
}

fn strips_deposit_nonce(chain: &(impl OpHardforks + ?Sized), timestamp: u64) -> bool {
    chain.is_regolith_active_at_timestamp(timestamp) &&
        !chain.is_canyon_active_at_timestamp(timestamp)
}

/// Computes the block's logs bloom from its receipts' blooms.
pub fn calculate_logs_bloom<'a, R>(receipts: impl IntoIterator<Item = &'a R>) -> Bloom
where
    R: TxReceipt + 'a,
{
    receipts.into_iter().fold(Bloom::ZERO, |mut bloom, receipt| {
        bloom.accrue_bloom(&receipt.bloom());
        bloom
    })
}
