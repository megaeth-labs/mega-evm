//! A block session of the engine, the counterpart of Satin's `MegaBlockExecutor`
//! (`crates/mega-evm/src/block/executor.rs`, `limit.rs` @ 5e3f30ad). A session is made only by
//! [`SatinFactory`](crate::factory::SatinFactory), which installs the fixed protocol parameters and
//! derives the block's activation facts from the chain configuration; it holds its EVM privately,
//! so nothing can change a protocol value under it.
//!
//! - **pre-block**, before the session is returned (`pre_block`): the EIP-2935 and EIP-4788 system
//!   calls (block zero makes neither, and its parent beacon block root must be zero), the EIP-7997
//!   factory's check in the block in which Satin activates, the five flat system contracts'
//!   deployment, the `SequencerRegistry`'s due-change read and its `applyPendingChanges()` call
//!   when due, the registry's deployment and the resolution of the block's live system address,
//!   each committed on its own in that order; no read of the L1 block contract is made before the
//!   transactions;
//! - **per candidate, before it runs** ([`BlockSession::execute_candidate`]): the activation
//!   block's deposit-only rule, the Mega System Transaction decision against the block's live
//!   system address (+ the system shape), `BlockLimiter::pre_execution_check` (the block's gas
//!   limit, the builder's size limits, two of the packing budgets: data size and KV updates; a
//!   deposit is held to none of them, a Mega System Transaction to all of them as any other
//!   non-deposit transaction), the DA footprint against the block's gas limit (its scalar read off
//!   the L1 block contract), the sender's account read; then `Evm::transact` and
//!   `ExecutedTx::detach` (nothing committed);
//! - **commit** ([`BlockSession::commit_candidate`]): the candidate's block, the room check again,
//!   the sender check again, the committed prefix it ran on, the third packing budget, state
//!   growth, which refuses a candidate that added some and no other
//!   (`BlockLimiter::check_state_growth`), the block's gas used against its gas limit (above it,
//!   which only a deposit can bring about, the block is invalid), the block's counters, the receipt
//!   (status, cumulative gas, logs; a deposit's nonce and receipt version), the L1 block reads it
//!   is the first to report, the state into the EVM's overlay and the block's change set
//!   (`BlockStateAccumulator`, the counterpart of revm's bundle), the state, whole, among the
//!   block's transaction states, and the L1 info cache it was priced from, if it is the first
//!   committed transaction the fee computation priced.
//!
//! States (`SATIN-WIT-005`, `SATIN-WIT-008`): every pre-block step's state and every committed
//! transaction's state are kept whole, read-only entries included, in commit order
//! ([`BlockSession::pre_block_states`], [`BlockSession::tx_states`]); the change set keeps only
//! what they changed. They and the exports are what a block's witness is built from
//! ([`crate::witness`]).
//!
//! Stale candidates: a candidate carries the committed prefix it ran on ([`Prefix`],
//! [`Candidate::prefix`]), and commits only at that prefix. Any commit between its run and its
//! commit makes it [`CandidateError::OtherPrefix`], a retry, before anything changes: its state was
//! computed on a state the block no longer has (two candidates that credit one fee vault would
//! otherwise both commit, and the block keep one credit). A candidate another session ran commits
//! when that session committed the same transactions in the same order.
//!
//! L1 block reads (`SATIN-WIT-003`, `SATIN-WIT-011`, [`crate::l1_reads`]): the footprint scalar the
//! block reads before a non-deposit candidate runs and the L1 block info its fee computation reads
//! travel with the candidate ([`Candidate::l1_reads`]); its commit adds each key no earlier commit
//! reported to its state as a read-only entry, so the first included transaction that read a key
//! reports it and a dropped candidate reports nothing. The L1 info cache is the block's as a
//! replay makes it: loaded by the first included transaction the fee computation prices, on the
//! state the transactions before it left, and kept for the rest of the block. Until such a
//! transaction is committed, a commit forgets the cache and its sources, so the next fee
//! computation loads it from the state the commit left (a dropped candidate's cache, loaded before
//! a deposit that changed the L1 block contract, prices nothing after it); the first such commit
//! keeps the cache its candidate was priced from, whichever session ran it.
//!
//! SALT (`SATIN-WIT-013`): every attempt begins with an empty multiplier cache, and its valid
//! lookups join the block's union ([`BlockSession::bucket_reads`]) whatever becomes of it — a
//! candidate dropped, one whose later lookup failed — and travel with its candidate
//! ([`Candidate::bucket_reads`]). Committing a candidate adds nothing to the union: a session that
//! executed candidates for another one hands its union over with
//! [`BlockSession::drain_bucket_reads`], which that session takes with
//! [`BlockSession::merge_bucket_reads`]. The pre-block calls price at `m = 1` and read no bucket.
//!
//! Block hashes (`SATIN-WIT-014`): every hash `BLOCKHASH` is served is recorded where it is
//! served, above every cache (`crate::block_hashes`). Every attempt begins with an empty record,
//! and what it was served joins the block's union ([`BlockSession::block_hash_reads`]) whatever
//! becomes of it — a candidate dropped, one that failed after the read — as a pre-block call's
//! does, and travels with its candidate ([`Candidate::block_hash_reads`]). The union starts empty
//! with the session, whatever a cache under it already holds, and is handed over and taken as the
//! SALT lookups are ([`BlockSession::drain_block_hash_reads`],
//! [`BlockSession::merge_block_hash_reads`]).
//!
//! The limits are Satin's `ProtocolLimits::for_spec(SATIN)`; the builder's policy is a
//! validator's (`BlockLimits::default()`: no limit). Failures are typed ([`crate::error`]): a
//! refusal names its rule; a failure that decides the block (an internal error or an invalid
//! block) is kept, and the session refuses every later candidate and cannot finish.

mod pre_block;
#[cfg(test)]
mod size_estimate_tests;

use crate::{
    Lite, MegaTypes, TxLimits,
    block_hashes::{BlockHashExport, BlockHashMergeRefusal, RefusedBlockHashExport},
    chain::{Activation, RegistryBootstrap},
    error::{
        BlockError, BlockIdentity, Budget, CandidateError, ErrorContext, Phase, Prefix, Refusal,
        TxContext,
    },
    l1_reads::L1Reads,
    salt::{BucketId, ForeignSaltExport, SaltExport, SnapshotId},
    tx::ORACLE,
};
use alloc::{
    boxed::Box,
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use alloy_consensus::{Transaction, transaction::Recovered};
use alloy_eips::Typed2718;
use alloy_primitives::{Address, B256, Bytes, Log, TxKind, U256};
use evm2::{
    Evm, EvmFeatures, TxResult,
    evm::{BlockStateAccumulator, PendingState, StateChangeSource, SystemTx, TxResultWithState},
};
#[cfg(not(test))]
use op_evm2::estimate_tx_compressed_size;
use op_evm2::{L1BlockInfo, OpTxEnvelope, constants::L1_BLOCK_CONTRACT};
#[cfg(test)]
use size_estimate_tests::estimate_tx_compressed_size;

/// Satin's `ProtocolLimits::for_spec(SATIN)` block budgets: data size, KV updates, state growth.
pub const BLOCK_BUDGETS: [u64; 3] = [13_107_200, 500_000, 1_000];
const COMPRESSED_SIZE_SCALE: u64 = 1_000_000;
pub const HISTORY_STORAGE: Address =
    alloy_primitives::address!("0x0000F90827F1C53a10cb7A02335B175320002935");
pub const BEACON_ROOTS: Address =
    alloy_primitives::address!("0x000F3df6D732807Ef1319fB7B8bB8522d0Beac02");

/// Satin's `estimated_da_size`: the FastLZ-based compressed size, in bytes.
pub fn estimated_da_size(encoded: &[u8]) -> u64 {
    estimate_tx_compressed_size(encoded) / COMPRESSED_SIZE_SCALE
}

/// What the block has used (Satin `BlockLimiter`, with a validator's policy: no builder limit).
#[derive(Clone, Debug, Default)]
pub struct BlockLimiter {
    /// The gas limit the block is held to: its header's, or `u64::MAX` in a simulation that skips
    /// it.
    pub block_gas_limit: u64,
    pub block_gas_used: u64,
    /// Data size, write records, state growth the committed transactions kept.
    pub usage: [u64; 3],
    pub block_tx_size_used: u64,
    pub block_da_size_used: u64,
    pub block_da_footprint_used: u64,
    /// Execution (regular, at least the floor), state, history gas and history bytes.
    pub gas: [u64; 4],
}

impl BlockLimiter {
    /// The checks made before a transaction runs, and again when it is committed. The builder's
    /// per-transaction and size limits are a validator's, none, so the gas limit and two of the
    /// packing budgets decide: data size and KV updates. The third, state growth, is checked on
    /// what the transaction added ([`Self::check_state_growth`]).
    ///
    /// A deposit is held to none of them, its declared gas limit included: the block's gas used
    /// once it is committed is ([`BlockError`]).
    pub fn pre_execution_check(
        &self,
        gas_limit: u64,
        is_deposit: bool,
        packing_exempt: bool,
    ) -> Result<(), Refusal> {
        let available = self.block_gas_limit.saturating_sub(self.block_gas_used);
        if !is_deposit && gas_limit > available {
            return Err(Refusal::BlockGasLimit { gas_limit, available });
        }
        if packing_exempt {
            return Ok(());
        }
        self.check_budget(Budget::DataSize)?;
        self.check_budget(Budget::KvUpdates)
    }

    /// Refuses a transaction that added `growth` new accounts and slots to a block that reached
    /// its state growth budget; one that added none is not held to it (`SATIN-BLK-003`).
    pub fn check_state_growth(&self, growth: u64, packing_exempt: bool) -> Result<(), Refusal> {
        if packing_exempt || growth == 0 {
            return Ok(());
        }
        self.check_budget(Budget::StateGrowth)
    }

    /// Refuses when the block reached `budget`: its counter is at or above it.
    const fn check_budget(&self, budget: Budget) -> Result<(), Refusal> {
        let (used, limit) = (self.usage[budget as usize], BLOCK_BUDGETS[budget as usize]);
        if used >= limit {
            return Err(Refusal::Packing { budget, used, limit });
        }
        Ok(())
    }

    pub fn check_da_footprint(&self, footprint: u64) -> Result<(), Refusal> {
        let available = self.block_gas_limit.saturating_sub(self.block_da_footprint_used);
        if footprint > available {
            return Err(Refusal::DaFootprint { footprint, available });
        }
        Ok(())
    }
}

/// A receipt as the block keeps it (OP: a deposit's carries its nonce and receipt version).
#[derive(Clone, Debug)]
pub struct Receipt {
    pub ty: u8,
    pub status: bool,
    pub cumulative_gas_used: u64,
    pub logs: Vec<Log>,
    /// The logs bloom, computed when the receipt is built (as alloy-op-evm's receipt builder
    /// builds `ReceiptWithBloom` in Satin's commit; a header needs it either way).
    pub bloom: alloy_primitives::Bloom,
    pub deposit_nonce: Option<u64>,
}

/// An executed, not yet committed transaction (Satin `MegaBlockTxResult`), bound to the block it
/// ran for and to how it ran (under consensus rules or a simulation's). Read-only: a commit takes
/// the candidate as its session made it.
#[derive(Debug)]
pub struct Candidate {
    ty: u8,
    gas_limit: u64,
    tx_size: u64,
    da_size: u64,
    da_footprint: u64,
    is_deposit: bool,
    is_system_transaction: bool,
    sender: Address,
    sender_nonce: u64,
    sender_balance: U256,
    result: TxResult<MegaTypes>,
    pending: PendingState,
    usage: [u64; 3],
    gas: [u64; 4],
    gas_used: u64,
    bucket_reads: Vec<BucketId>,
    block_hash_reads: Vec<(u64, B256)>,
    l1_reads: L1Reads,
    /// The L1 info cache it was priced from, when no transaction the fee computation prices was
    /// committed before it ran: the block's cache, if it is the first such transaction committed.
    l1_info: Option<Box<L1InfoCache>>,
    prefix: Prefix,
    /// What identifies it in a prefix ([`Prefix::identity`]).
    identity: B256,
    block: BlockIdentity,
    simulated: bool,
}

/// An L1 info cache and the keys it was loaded from.
#[derive(Debug)]
struct L1InfoCache {
    info: L1BlockInfo,
    sources: L1Reads,
}

impl Candidate {
    /// The transaction's EIP-2718 type.
    pub const fn ty(&self) -> u8 {
        self.ty
    }
    pub const fn gas_limit(&self) -> u64 {
        self.gas_limit
    }
    /// The transaction's encoded size and its estimated data-availability size, in bytes.
    pub const fn tx_size(&self) -> u64 {
        self.tx_size
    }
    pub const fn da_size(&self) -> u64 {
        self.da_size
    }
    /// The data-availability footprint it counts against the block's gas limit.
    pub const fn da_footprint(&self) -> u64 {
        self.da_footprint
    }
    pub const fn is_deposit(&self) -> bool {
        self.is_deposit
    }
    pub const fn is_system_transaction(&self) -> bool {
        self.is_system_transaction
    }
    pub const fn sender(&self) -> Address {
        self.sender
    }
    /// The sender's nonce and balance before it ran, which the commit checks again.
    pub const fn sender_nonce(&self) -> u64 {
        self.sender_nonce
    }
    pub const fn sender_balance(&self) -> U256 {
        self.sender_balance
    }
    pub const fn result(&self) -> &TxResult<MegaTypes> {
        &self.result
    }
    /// The state it leaves, its read-only entries included.
    pub const fn pending(&self) -> &PendingState {
        &self.pending
    }
    /// The engine's usage (data size, KV, growth), read when the transaction ended.
    pub const fn usage(&self) -> [u64; 3] {
        self.usage
    }
    /// The engine's ledgers (execution, state, history gas, history bytes).
    pub const fn gas(&self) -> [u64; 4] {
        self.gas
    }
    /// Receipt gas (`max(spent − refund, floor)`).
    pub const fn gas_used(&self) -> u64 {
        self.gas_used
    }
    /// The SALT buckets its execution read a valid capacity of, ascending: its attempt's export.
    pub fn bucket_reads(&self) -> &[BucketId] {
        &self.bucket_reads
    }
    /// The block hashes its `BLOCKHASH` was served, each with its block number, ascending: its
    /// attempt's export, whichever of them a cache answered.
    pub fn block_hash_reads(&self) -> &[(u64, B256)] {
        &self.block_hash_reads
    }
    /// The L1 block contract's account and slots its attempt read outside its journal
    /// (`SATIN-WIT-011`): the footprint scalar the block read before it ran, for a non-deposit
    /// transaction, and the L1 block info its fee computation read, cached or not. Its commit
    /// reports, in its state, those no earlier commit of the block reported.
    pub const fn l1_reads(&self) -> &L1Reads {
        &self.l1_reads
    }
    /// The committed prefix of the block it ran on, the only one it commits at.
    pub const fn prefix(&self) -> Prefix {
        self.prefix
    }
    /// The block the candidate ran for.
    pub const fn block(&self) -> BlockIdentity {
        self.block
    }
    /// Whether it ran under a simulation's switches.
    pub const fn is_simulated(&self) -> bool {
        self.simulated
    }
}

/// What a finished block produced.
#[derive(Debug)]
pub struct BlockOutput {
    pub receipts: Vec<Receipt>,
    /// The block's change set, pre-block states included.
    pub changes: BlockStateAccumulator,
    /// Whole pre-block states in commit order, including read-only accounts and slots; the change
    /// set holds what they changed. No deployment clears an account's storage: the registry seeded
    /// over an account without code writes the slots it seeds and keeps every other
    /// (`SATIN-REG-008`).
    pub pre_block_states: Vec<PendingState>,
    /// Every included transaction's whole state, in commit order: every account and slot it
    /// loaded, read-only entries included, and the L1 block contract's account and slots it was
    /// the first to read (`SATIN-WIT-005`, `SATIN-WIT-008`, `SATIN-WIT-011`).
    pub tx_states: Vec<PendingState>,
    /// The live system address the block's transactions were classified against: always resolved
    /// under consensus rules (`None` only in a comparison run under the reference's
    /// per-transaction classification, where the registry named none).
    pub system_address: Option<Address>,
    pub limiter: BlockLimiter,
    /// Valid SALT lookups of every attempt of the session, discarded candidates included, and of
    /// every export merged into it.
    pub bucket_reads: BTreeSet<BucketId>,
    /// The SALT snapshot the block read its capacities from.
    pub salt_snapshot: SnapshotId,
    /// Every block hash `BLOCKHASH` was served during the block, by block number
    /// (`SATIN-WIT-014`): in a pre-block call and in every attempt of the session, discarded
    /// candidates included, and of every export merged into it. Not what a cache holds: a hash an
    /// earlier block read and this one did not is not in it.
    pub block_hash_reads: BTreeMap<u64, B256>,
}

/// One block's execution over one `Evm` for the whole block.
pub struct BlockSession<'a> {
    evm: Evm<'a, MegaTypes>,
    limiter: BlockLimiter,
    receipts: Vec<Receipt>,
    /// The block's change set (revm's bundle counterpart).
    changes: BlockStateAccumulator,
    /// Whole pre-block states in commit order, including read-only accounts and slots.
    pre_block_states: Vec<PendingState>,
    /// Every committed transaction's whole state, in commit order.
    tx_states: Vec<PendingState>,
    /// The L1 block contract's account and slots a committed transaction's state reports
    /// (`SATIN-WIT-011`).
    l1_reported: L1Reads,
    /// Whether a committed transaction was priced by the fee computation: the L1 info cache is
    /// then the block's, kept to its end. Until then a commit forgets it.
    l1_info_kept: bool,
    /// The committed prefix: the transactions committed so far.
    prefix: Prefix,
    /// Valid SALT lookups of every attempt of the session, discarded candidates included, and of
    /// every export merged into it; emptied by a drain.
    bucket_reads: BTreeSet<BucketId>,
    /// The SALT snapshot the session reads, of the block's parent state.
    salt_snapshot: SnapshotId,
    /// Every block hash `BLOCKHASH` was served in a pre-block call or an attempt of the session,
    /// discarded candidates included, and of every export merged into it; emptied by a drain.
    block_hash_reads: BTreeMap<u64, B256>,
    identity: BlockIdentity,
    parent_beacon_block_root: Option<B256>,
    activation: Activation,
    /// The configuration's registry bootstrap values, which a new registry is seeded with.
    bootstrap: RegistryBootstrap,
    /// The live system address, resolved by the pre-block sequence.
    system_address: Option<Address>,
    /// The limits every candidate runs under: Satin's, or a simulation's.
    limits: TxLimits,
    simulation: bool,
    /// The failure that decided the block, once one did.
    fault: Option<BlockError>,
}

impl<'a> BlockSession<'a> {
    /// A session over `evm`, which the factory configured, its pre-block sequence run.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        evm: Evm<'a, MegaTypes>,
        identity: BlockIdentity,
        salt_snapshot: SnapshotId,
        parent_beacon_block_root: Option<B256>,
        activation: Activation,
        bootstrap: RegistryBootstrap,
        limits: TxLimits,
        simulation: bool,
    ) -> Result<Self, BlockError> {
        let mut evm = evm;
        // The session hands each execution's Oracle accesses over itself, once it has ended.
        evm.ext_mut().oracle.hand_over_by_session();
        // The session's own checks against the block's gas limit follow the EVM's switch.
        let block_gas_limit = if evm.feature(EvmFeatures::BLOCK_GAS_LIMIT_CHECK) {
            evm.block().gas_limit.saturating_to()
        } else {
            u64::MAX
        };
        let mut session = Self {
            evm,
            limiter: BlockLimiter { block_gas_limit, ..Default::default() },
            receipts: Vec::new(),
            changes: BlockStateAccumulator::new(),
            pre_block_states: Vec::new(),
            tx_states: Vec::new(),
            l1_reported: L1Reads::default(),
            l1_info_kept: false,
            prefix: Prefix::default(),
            bucket_reads: BTreeSet::new(),
            salt_snapshot,
            // Empty when the block starts, whatever a cache under the session holds.
            block_hash_reads: BTreeMap::new(),
            identity,
            parent_beacon_block_root,
            activation,
            bootstrap,
            system_address: None,
            limits,
            simulation,
            fault: None,
        };
        session.run_pre_block_sequence()?;
        Ok(session)
    }

    /// The session's EVM, read-only.
    pub const fn evm(&self) -> &Evm<'a, MegaTypes> {
        &self.evm
    }

    pub const fn limiter(&self) -> &BlockLimiter {
        &self.limiter
    }

    pub fn receipts(&self) -> &[Receipt] {
        &self.receipts
    }

    pub const fn changes(&self) -> &BlockStateAccumulator {
        &self.changes
    }

    pub fn pre_block_states(&self) -> &[PendingState] {
        &self.pre_block_states
    }

    /// Every committed transaction's whole state, in commit order, each with the L1 block reads it
    /// was the first to report (`SATIN-WIT-005`, `SATIN-WIT-011`).
    pub fn tx_states(&self) -> &[PendingState] {
        &self.tx_states
    }

    /// The committed prefix: what a candidate executed now runs on, and must commit at.
    pub const fn prefix(&self) -> Prefix {
        self.prefix
    }

    /// Valid SALT lookups of every attempt of the session — discarded candidates, a candidate
    /// whose later lookup failed — and of every export merged into it, since the session started
    /// or was last drained (`SATIN-WIT-013`). Committing a candidate adds nothing to it.
    pub const fn bucket_reads(&self) -> &BTreeSet<BucketId> {
        &self.bucket_reads
    }

    /// The live system address the pre-block sequence resolved, which every transaction of the
    /// block is classified against (`SATIN-REG-002`): always resolved under consensus rules, the
    /// block invalid otherwise (`None` only in a comparison run under the reference's
    /// per-transaction classification, where the registry named none).
    pub const fn system_address(&self) -> Option<Address> {
        self.system_address
    }

    /// The valid SALT lookups of the session's last attempt, ascending: after a candidate the
    /// candidate's own, after a failed one the lookups it made before it failed.
    pub fn last_attempt_bucket_reads(&self) -> Vec<BucketId> {
        self.evm.ext().salt.lookups()
    }

    /// The SALT snapshot the session reads.
    pub const fn salt_snapshot(&self) -> SnapshotId {
        self.salt_snapshot
    }

    /// Hands the session's lookups over to the session that builds the block (a worker's to its
    /// coordinator's, or a session that empties its set between transactions), and empties them.
    /// Available after a failure too: the lookups made before it are still the node's.
    pub fn drain_bucket_reads(&mut self) -> SaltExport {
        SaltExport {
            block: self.identity,
            snapshot: self.salt_snapshot,
            simulated: self.simulation,
            buckets: core::mem::take(&mut self.bucket_reads),
        }
    }

    /// Takes the lookups another session of this block made into this one's
    /// ([`Self::drain_bucket_reads`]). An export of another block, another snapshot or other
    /// rules (a simulation's into a consensus session, or the reverse) is refused and handed back
    /// (boxed: a refusal is rare, and the result stays small).
    pub fn merge_bucket_reads(&mut self, export: SaltExport) -> Result<(), Box<ForeignSaltExport>> {
        if export.block != self.identity ||
            export.snapshot != self.salt_snapshot ||
            export.simulated != self.simulation
        {
            return Err(Box::new(ForeignSaltExport {
                block: self.identity,
                snapshot: self.salt_snapshot,
                simulated: self.simulation,
                export,
            }));
        }
        self.bucket_reads.extend(export.buckets);
        Ok(())
    }

    /// Every block hash `BLOCKHASH` was served in a pre-block call or an attempt of the session —
    /// discarded candidates, a candidate that failed after the read — and of every export merged
    /// into it, by block number, since the session started or was last drained (`SATIN-WIT-014`).
    /// Committing a candidate adds nothing to it.
    pub const fn block_hash_reads(&self) -> &BTreeMap<u64, B256> {
        &self.block_hash_reads
    }

    /// The block hashes the session's last attempt was served, ascending by block number: after a
    /// candidate the candidate's own, after a failed one those served before it failed. A number
    /// that does not fit 64 bits is an error; a session's never is, since it serves only blocks
    /// before its own, whose number the header gives as a `u64`.
    pub fn last_attempt_block_hash_reads(
        &self,
    ) -> Result<Vec<(u64, B256)>, crate::block_hashes::UnexportableBlockNumber> {
        self.evm.ext().block_hashes.exported()
    }

    /// Hands the session's served block hashes over to the session that builds the block, and
    /// empties them, as [`Self::drain_bucket_reads`] does the SALT lookups. Available after a
    /// failure too.
    pub fn drain_block_hash_reads(&mut self) -> BlockHashExport {
        BlockHashExport {
            block: self.identity,
            simulated: self.simulation,
            hashes: core::mem::take(&mut self.block_hash_reads),
        }
    }

    /// Takes the block hashes another session of this block was served into this one's
    /// ([`Self::drain_block_hash_reads`]). An export of another block or other rules, and one that
    /// holds another hash for a number than this session was served, is refused whole and handed
    /// back.
    pub fn merge_block_hash_reads(
        &mut self,
        export: BlockHashExport,
    ) -> Result<(), Box<RefusedBlockHashExport>> {
        let reason = if export.block != self.identity || export.simulated != self.simulation {
            Some(BlockHashMergeRefusal::Foreign {
                block: self.identity,
                simulated: self.simulation,
            })
        } else {
            export.hashes.iter().find_map(|(number, merged)| {
                let held = self.block_hash_reads.get(number).filter(|held| *held != merged)?;
                Some(BlockHashMergeRefusal::Conflict {
                    number: *number,
                    held: *held,
                    merged: *merged,
                })
            })
        };
        if let Some(reason) = reason {
            return Err(Box::new(RefusedBlockHashExport { reason, export }));
        }
        self.block_hash_reads.extend(export.hashes);
        Ok(())
    }

    /// What the schedule decided for the block.
    pub const fn activation(&self) -> &Activation {
        &self.activation
    }

    pub const fn identity(&self) -> BlockIdentity {
        self.identity
    }

    /// Whether the session runs under a simulation's switches rather than consensus rules.
    pub const fn is_simulation(&self) -> bool {
        self.simulation
    }

    /// The failure that decided the block, once one did.
    pub const fn fault(&self) -> Option<&BlockError> {
        self.fault.as_ref()
    }

    /// The block's output; an error when a failure decided the block.
    pub fn finish(self) -> Result<BlockOutput, BlockError> {
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        Ok(BlockOutput {
            receipts: self.receipts,
            changes: self.changes,
            pre_block_states: self.pre_block_states,
            tx_states: self.tx_states,
            system_address: self.system_address,
            limiter: self.limiter,
            bucket_reads: self.bucket_reads,
            salt_snapshot: self.salt_snapshot,
            block_hash_reads: self.block_hash_reads,
        })
    }

    fn system_call(&mut self, target: Address, data: Bytes) -> Result<PendingState, BlockError> {
        self.evm.ext_mut().begin_system_call();
        let executed =
            self.evm.system_call(SystemTx::new(target, data)).map(|executed| executed.detach());
        // What the call's `BLOCKHASH` was served is the block's, as an attempt's is
        // (`SATIN-WIT-014`).
        let served = self.last_attempt_block_hash_reads().map_err(|e| {
            BlockError::block_hash_number(e, Phase::PreBlockCall, ErrorContext::account(target))
        })?;
        self.block_hash_reads.extend(served);
        // The call's Oracle accesses go to the observer once it has ended, whatever its result.
        let success = executed.as_ref().is_ok_and(|e| e.result.status);
        self.evm.ext_mut().oracle.end_system_call(target, success);
        let TxResultWithState { result: r, pending_state, .. } =
            executed.map_err(|e| BlockError::system_call(target, e))?;
        if !r.status {
            return Err(BlockError::system_call_failed(target, r.stop));
        }
        Ok(pending_state)
    }

    fn commit_pre_block_state(&mut self, state: PendingState) {
        self.evm.commit_source(&state);
        let _ = state.visit(&mut self.changes);
        self.pre_block_states.push(state);
    }

    /// Whether the registry has a role change due in this block (`SATIN-PBLK-004`), read off the
    /// block's state as it stands: each role's pending value, and its activation block when one is
    /// pending. A read the database cannot serve is an internal error.
    pub fn registry_due(&mut self) -> Result<bool, BlockError> {
        match self.read_registry_due() {
            Ok((due, _)) => Ok(due),
            Err(e) => {
                // A read that fails decides the block, as during the pre-block sequence.
                self.fault.get_or_insert_with(|| e.clone());
                Err(e)
            }
        }
    }

    /// Whether a transaction escapes the three packing budgets: a deposit does (`SATIN-BLK-006`); a
    /// Mega System Transaction is held to them as any other non-deposit transaction is
    /// (`SATIN-BLK-007`), except under the reference's rule (comparison only).
    fn packing_exempt(&self, is_deposit: bool, is_system_transaction: bool) -> bool {
        is_deposit ||
            is_system_transaction &&
                crate::under_reference_rule(
                    self.evm.ext(),
                    crate::ReferenceRule::MstPackingExempt,
                )
    }

    /// Whether `tx` is a Mega System Transaction: sent from the block's live system address, which
    /// the pre-block sequence resolved, with the system shape (a transaction of another shape from
    /// that address is refused when the engine validates it). Nothing is read.
    fn is_system_transaction(&self, tx: &Recovered<OpTxEnvelope>) -> bool {
        let shape = tx.inner().ty() == 0 && tx.inner().kind() == TxKind::Call(ORACLE);
        shape && self.system_address == Some(tx.signer())
    }

    /// The kept failure, if one decided the block.
    fn check_fault(&self) -> Result<(), CandidateError> {
        match &self.fault {
            Some(fault) => Err(CandidateError::Block(fault.clone())),
            None => Ok(()),
        }
    }

    /// Keeps a failure that decides the block (the first one) and hands the error back.
    fn decide(&mut self, error: CandidateError) -> CandidateError {
        if let CandidateError::Block(e) = &error &&
            self.fault.is_none()
        {
            self.fault = Some(e.clone());
        }
        error
    }

    /// Runs `tx` (its 2718 bytes `encoded`) against the block's rules; nothing is committed. The
    /// attempt's Oracle accesses are handed to the session's observer before this returns, as the
    /// record of the candidate it returns (see [`crate::oracle::OracleObserver`]).
    pub fn execute_candidate(
        &mut self,
        tx: &Recovered<OpTxEnvelope>,
        encoded: &[u8],
    ) -> Result<Candidate, CandidateError> {
        // The attempt's Oracle accesses go to the observer once it has ended, during this call:
        // executed when it returned a candidate, not executed (none of its writes) when it did
        // not. The index is the number of transactions this session has committed.
        let index = self.receipts.len();
        self.evm.ext_mut().oracle.begin();
        let candidate = self.check_fault().and_then(|()| self.run(tx, encoded));
        self.evm.ext_mut().oracle.end_attempt(index, candidate.is_ok());
        candidate.map_err(|e| self.decide(e))
    }

    fn run(
        &mut self,
        tx: &Recovered<OpTxEnvelope>,
        encoded: &[u8],
    ) -> Result<Candidate, CandidateError> {
        // An attempt reads its buckets afresh (`SATIN-STATE-006`), and exports only its own
        // lookups, block hashes and L1 block reads, also when it is refused before it runs.
        self.evm.ext_mut().begin_attempt();
        let env = tx.inner();
        let ty = env.ty();
        let is_deposit = env.is_deposit();
        let sender = tx.signer();
        let context = TxContext { index: self.receipts.len(), sender, ty };
        if self.activation.deposits_only() && !is_deposit {
            return Err(Refusal::OnlyDeposits.into());
        }
        // Satin's limits (a simulation's when the session is one), whatever ran before.
        self.evm.ext_mut().limits = self.limits;
        let tx_size = encoded.len() as u64;
        let compressed_size = estimate_tx_compressed_size(encoded);
        let da_size = compressed_size / COMPRESSED_SIZE_SCALE;
        let gas_limit = env.gas_limit();
        let is_system_transaction = !is_deposit && self.is_system_transaction(tx);
        self.limiter.pre_execution_check(
            gas_limit,
            is_deposit,
            self.packing_exempt(is_deposit, is_system_transaction),
        )?;
        // The L1 block reads the block makes for the candidate, outside its execution.
        let mut l1_reads = L1Reads::default();
        let da_footprint = if is_deposit {
            0
        } else {
            let scalar = self.read_footprint_scalar(context, &mut l1_reads)?;
            let footprint = da_size.saturating_mul(scalar as u64);
            self.limiter.check_da_footprint(footprint)?;
            footprint
        };
        let before = self
            .evm
            .read_account_info(&sender)
            .map_err(|e| {
                let context = ErrorContext::account(sender).with_transaction(context);
                BlockError::read(Phase::Bookkeeping, e, context)
            })?
            .unwrap_or_default();
        // The fee is priced from the envelope's bytes: it takes the estimate only of equal ones.
        let same_bytes = env.enveloped_tx().is_some_and(|enveloped| enveloped[..] == *encoded);
        let known_size = same_bytes.then_some(compressed_size);
        let executed = Lite::with_known_compressed_size(&mut self.evm, known_size, |evm| {
            evm.transact(tx).map(|executed| executed.detach())
        });
        // The attempt's valid lookups join the block's union whatever became of it: kept when a
        // later lookup failed, and when the candidate is dropped (`SATIN-WIT-013`). Committing an
        // outcome executed elsewhere adds no lookup here.
        let bucket_reads = self.evm.ext().salt.lookups();
        self.bucket_reads.extend(bucket_reads.iter().copied());
        // So does every block hash it was served (`SATIN-WIT-014`, `SATIN-WIT-016`).
        let block_hash_reads = self.last_attempt_block_hash_reads().map_err(|e| {
            let context = ErrorContext::default().with_transaction(context);
            BlockError::block_hash_number(e, Phase::Transaction, context)
        })?;
        self.block_hash_reads.extend(block_hash_reads.iter().copied());
        let TxResultWithState { result, pending_state, .. } =
            executed.map_err(|e| CandidateError::from_execution(e, context))?;
        // Its fee computation's L1 block reads join the footprint's (`SATIN-WIT-011`).
        l1_reads.merge(&self.evm.ext().l1_reads);
        let ext = self.evm.ext();
        // The cache it was priced from becomes the block's if it is the first such transaction
        // committed.
        let l1_info = (ext.l1_priced && !self.l1_info_kept)
            .then(|| Box::new(L1InfoCache { info: ext.l1, sources: ext.l1_sources.clone() }));
        // Its bytes: the 2718 bytes given, else the envelope's, else a deposit's fields.
        let fields;
        let bytes = match (env.enveloped_tx(), &env.tx) {
            _ if !encoded.is_empty() => encoded,
            (Some(enveloped), _) => &enveloped[..],
            (None, op_evm2::OpTypedTx::Deposit(deposit)) => {
                fields = deposit_fields(deposit);
                &fields[..]
            }
            (None, _) => &[],
        };
        let identity = Prefix::identity(sender, before.nonce, bytes);
        let usage = ext.usage(result.status);
        let (history, history_bytes) = ext.history(result.status);
        let state = result.state_gas_spent.saturating_sub(history);
        let gas = [result.execution_gas_spent(), state, history, history_bytes];
        let gas_used = result.tx_gas_used();
        Ok(Candidate {
            ty,
            gas_limit,
            tx_size,
            da_size,
            da_footprint,
            is_deposit,
            is_system_transaction,
            sender,
            sender_nonce: before.nonce,
            sender_balance: before.balance,
            result,
            pending: pending_state,
            usage,
            gas,
            gas_used,
            bucket_reads,
            block_hash_reads,
            l1_reads,
            l1_info,
            prefix: self.prefix,
            identity,
            block: self.identity,
            simulated: self.simulation,
        })
    }

    /// The footprint gas scalar the block reads before a non-deposit transaction runs
    /// (`SATIN-BASE-009`, `SATIN-WIT-011`): the L1 block contract's account, then, when it holds
    /// one, its slot 8; zero, with no slot read, when it does not. Both reads are recorded in
    /// `reads`. A read the database cannot serve is an internal error, whatever the database
    /// declares (`SATIN-VAL-010`).
    fn read_footprint_scalar(
        &mut self,
        context: TxContext,
        reads: &mut L1Reads,
    ) -> Result<u16, BlockError> {
        let state = self.evm.state_mut();
        let account = state.account_info_untracked(&L1_BLOCK_CONTRACT).map_err(|e| {
            let error_context = ErrorContext::account(L1_BLOCK_CONTRACT).with_transaction(context);
            BlockError::read(Phase::Bookkeeping, e, error_context)
        })?;
        let exists = account.is_some();
        reads.record_account(account);
        if !exists {
            return Ok(0);
        }
        L1BlockInfo::fetch_da_footprint_gas_scalar_with(state, &mut |slot, value| {
            reads.record_slot(slot, value)
        })
        .map_err(|e| {
            let error_context = ErrorContext {
                slot: Some(op_evm2::constants::DA_FOOTPRINT_GAS_SCALAR_SLOT),
                ..ErrorContext::account(L1_BLOCK_CONTRACT)
            }
            .with_transaction(context);
            BlockError::read(Phase::Bookkeeping, e, error_context)
        })
    }

    /// Re-checks the candidate's block, the block's room, the sender and the committed prefix it
    /// ran on, holds the state growth it added to the block's budget, then commits `out` (Satin
    /// `commit_transaction_outcome`). Returns the receipt's gas. A refused candidate changes
    /// nothing.
    pub fn commit_candidate(&mut self, out: Candidate) -> Result<u64, CandidateError> {
        self.check_fault()?;
        self.commit(out).map_err(|e| self.decide(e))
    }

    fn commit(&mut self, out: Candidate) -> Result<u64, CandidateError> {
        if out.block != self.identity {
            return Err(CandidateError::Foreign { expected: self.identity, found: out.block });
        }
        if out.simulated != self.simulation {
            return Err(CandidateError::OtherRules { simulated: out.simulated });
        }
        // The activation policy holds at the commit too, whichever session ran the candidate.
        if self.activation.deposits_only() && !out.is_deposit {
            return Err(Refusal::OnlyDeposits.into());
        }
        let exempt = self.packing_exempt(out.is_deposit, out.is_system_transaction);
        self.limiter.pre_execution_check(out.gas_limit, out.is_deposit, exempt)?;
        self.limiter.check_da_footprint(out.da_footprint)?;
        let tx = TxContext { index: self.receipts.len(), sender: out.sender, ty: out.ty };
        let now = self
            .evm
            .read_account_info(&out.sender)
            .map_err(|e| {
                let context = ErrorContext::account(out.sender).with_transaction(tx);
                BlockError::read(Phase::Commit, e, context)
            })?
            .unwrap_or_default();
        if (now.nonce, now.balance) != (out.sender_nonce, out.sender_balance) {
            return Err(CandidateError::Stale { sender: out.sender });
        }
        // Its state is the block's next only on the state it ran on.
        if out.prefix != self.prefix {
            return Err(CandidateError::OtherPrefix { expected: self.prefix, found: out.prefix });
        }
        // What it added is known only on that state: a candidate of another prefix runs again.
        self.limiter.check_state_growth(out.usage[2], exempt)?;
        let l = &mut self.limiter;
        // A deposit's declared gas was held to nothing: the block it takes above its gas limit is
        // invalid, since its gas used only rises.
        let block_gas_used = l.block_gas_used.saturating_add(out.gas_used);
        if block_gas_used > l.block_gas_limit {
            let error = BlockError::gas_used_above_limit(block_gas_used, l.block_gas_limit, tx);
            return Err(error.into());
        }
        l.block_gas_used = block_gas_used;
        for i in 0..3 {
            l.usage[i] = l.usage[i].saturating_add(out.usage[i]);
        }
        for i in 0..4 {
            l.gas[i] = l.gas[i].saturating_add(out.gas[i]);
        }
        l.block_tx_size_used = l.block_tx_size_used.saturating_add(out.tx_size);
        if !out.is_deposit {
            l.block_da_size_used = l.block_da_size_used.saturating_add(out.da_size);
            l.block_da_footprint_used = l.block_da_footprint_used.saturating_add(out.da_footprint);
        }
        let Candidate {
            ty,
            is_deposit,
            sender_nonce,
            result,
            mut pending,
            gas_used,
            l1_reads,
            l1_info,
            identity,
            ..
        } = out;
        let status = result.status && !result.ext.failed_deposit;
        let bloom = alloy_primitives::logs_bloom(result.logs.iter());
        self.receipts.push(Receipt {
            ty,
            status,
            cumulative_gas_used: self.limiter.block_gas_used,
            bloom,
            logs: result.logs,
            deposit_nonce: is_deposit.then_some(sender_nonce),
        });
        // The L1 block reads no earlier commit reported are this transaction's to report, as
        // read-only entries of its state (`SATIN-WIT-011`).
        l1_reads.attach(&mut pending, &mut self.l1_reported);
        self.evm.commit_source(&pending);
        let _ = pending.visit(&mut self.changes);
        self.tx_states.push(pending);
        self.prefix = self.prefix.extended(identity);
        // The L1 info cache, until a transaction priced from it is committed, is valid only on the
        // prefix it was loaded on; the first such commit makes its candidate's the block's.
        if !self.l1_info_kept {
            let ext = self.evm.ext_mut();
            match l1_info {
                Some(cache) => {
                    ext.l1 = cache.info;
                    ext.l1_sources = cache.sources;
                    self.l1_info_kept = true;
                }
                None => ext.forget_l1_info(),
            }
        }
        Ok(gas_used)
    }
}

/// A deposit's fields, for its identity in a prefix when it comes without its bytes: its source
/// hash, recipient, mint, value, gas limit, system flag and input.
fn deposit_fields(deposit: &op_evm2::TxDeposit) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + 21 + 16 + 32 + 8 + 1 + deposit.input.len());
    out.extend_from_slice(deposit.source_hash.as_slice());
    match deposit.to {
        TxKind::Create => out.push(0),
        TxKind::Call(to) => {
            out.push(1);
            out.extend_from_slice(to.as_slice());
        }
    }
    out.extend_from_slice(&deposit.mint.to_be_bytes());
    out.extend_from_slice(&deposit.value.to_be_bytes::<32>());
    out.extend_from_slice(&deposit.gas_limit.to_be_bytes());
    out.push(deposit.is_system_transaction.into());
    out.extend_from_slice(&deposit.input);
    out
}

/// A receipt's EIP-2718 encoding, as op-alloy's `OpReceiptEnvelope` encodes it: the type byte
/// (none for legacy) and the RLP list of status, cumulative gas, logs bloom and logs, plus a
/// deposit's nonce and receipt version (1, Canyon).
pub fn encode_receipt(r: &Receipt) -> Vec<u8> {
    use alloy_rlp::Encodable;
    let bloom = r.bloom;
    let mut payload = Vec::new();
    r.status.encode(&mut payload);
    r.cumulative_gas_used.encode(&mut payload);
    bloom.encode(&mut payload);
    r.logs.encode(&mut payload);
    if let Some(n) = r.deposit_nonce {
        n.encode(&mut payload);
        1u64.encode(&mut payload);
    }
    let mut out = Vec::new();
    if r.ty != 0 {
        out.push(r.ty);
    }
    alloy_rlp::Header { list: true, payload_length: payload.len() }.encode(&mut out);
    out.extend_from_slice(&payload);
    out
}
