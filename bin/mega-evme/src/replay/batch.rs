//! Batch replay driver: replay many transactions inside a single process.
//!
//! The single-transaction path ([`super::cmd`]) builds a provider, forks state at
//! the parent block, and executes one block per process. Verifying a large corpus
//! that way pays the provider/cache setup once per transaction, which dominates
//! the actual EVM work. This module reuses one provider and one RPC cache for the
//! whole run, groups the requested transactions by their containing block, and
//! executes each block exactly once while recording the result of every target it
//! passes through.
//!
//! Plain batch replay uses the same RPC calls as single-transaction replay:
//! `eth_getTransactionByHash`, `eth_getBlockByNumber` with hash-only bodies,
//! and the state reads needed to fork the parent. Offline envelopes work for
//! either mode when they cover every required call.
//!
//! Receipt verification and fixture dumps need additional receipt evidence.
//! In whole-block mode one `eth_getBlockReceipts` request supplies receipts
//! by body index, including every occurrence of a repeated hash. A body with
//! unique hashes can use `eth_getTransactionReceipt` when the block receipt
//! request fails or returns null. A returned list must pass admission and
//! authentication. Explicit hash targets always use the by-hash call.
//! Missing evidence is an RPC failure and exits `3`.
//!
//! `--verify-block` (whole-block mode only) adds one verdict per block, after
//! the block's target lines. The served body is authenticated against the
//! header's transactions root before the block runs, and a body the header does
//! not commit to is reported without executing. Once the kernel hands back the
//! block it executed in full, the commitments it produces are compared against
//! the block's authenticated header ([`super::header`]). It issues no extra RPC
//! call: the body's transactions are fetched before the block runs, each once,
//! instead of while it runs.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    str::FromStr,
    time::{Duration, Instant},
};

use alloy_consensus::{transaction::Recovered, BlockHeader};
use alloy_primitives::{Bytes, B256};
use alloy_provider::Provider;
use alloy_rpc_types_eth::{Block, BlockId};
use mega_evm::{
    revm::{context::result::ExecutionResult, inspector::NoOpInspector, DatabaseRef},
    MegaHaltReason, MegaSpecId, MegaTxEnvelope,
};
use mega_executor::{spec_id_at, ChainConfig};
use op_alloy_consensus::OpReceiptEnvelope;
use op_alloy_rpc_types::{OpTransactionReceipt, Transaction};
use serde::Serialize;
use serde_json::value::RawValue;
use state_test::types::MegaEnv;
use tracing::{debug, info, warn};

use crate::{
    common::{
        print_transaction_report, BatchExitFloor, BatchFailureCounts, EvmeExternalEnvs,
        ExecutionSummary, ExitCode, OpTxReceipt, VerificationCounts,
    },
    replay::ReplayHardforks,
};

use super::{
    coherence::{self, Incoherence, MembershipClaim, TargetPlacement},
    fixture,
    header::{self, BlockSummary, BlockVerification},
    kernel,
    verify::{self, ReceiptFacts, VerificationOutcome},
    world, ReplayError, Result,
};

/// How a batch run reports its targets.
#[derive(Debug, Clone)]
pub(super) struct ReportArgs {
    /// Emit one NDJSON line per target instead of the human-readable summary.
    pub json: bool,
    /// Verify every target against its on-chain receipt.
    pub verify_receipt: bool,
    /// Verify every replayed block against its header. Only set for a
    /// whole-block run (`--block`), whose targets are the whole body.
    pub verify_block: bool,
    /// When set, dump a self-validating fixture for every successful target into
    /// this directory. Fixtures for repeated hashes include the block number
    /// and body index in their names.
    pub dump_fixture_dir: Option<PathBuf>,
    /// Replace existing fixture files under [`Self::dump_fixture_dir`].
    pub overwrite: bool,
}

/// Per-target fixture dump outcome reported on the NDJSON / human result line.
///
/// Exactly one field is set: the fixture was written, expectedly skipped
/// (fidelity mismatch, BLOCKHASH, unsupported shape), or could not be written.
/// A write failure — and an unanswered receipt question for the fidelity gate —
/// is reported here rather than replacing the target's result, so a target that
/// did replay keeps its result — including its receipt verification verdict —
/// and still fails the run.
#[derive(Debug, Clone, Serialize)]
struct FixtureReport {
    /// Absolute or as-written path of a successfully written fixture.
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    /// Why the fixture was not written for this target.
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<String>,
    /// Why writing the fixture failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// Batch tally class for [`Self::error`]. Construction and write failures
    /// are execution-class; an unanswered on-chain receipt (transport, pruned,
    /// divergent inclusion, missing from the offline envelope) is rpc-class; a
    /// draft discarded because the block aborted inherits the abort's class so
    /// a transient RPC abort does not become exit 1.
    /// Not serialized: the wire shape stays `path` / `skipped` / `error`.
    #[serde(skip)]
    error_kind: BatchErrorKind,
}

impl FixtureReport {
    fn written(path: &Path) -> Self {
        Self {
            path: Some(path.display().to_string()),
            skipped: None,
            error: None,
            error_kind: BatchErrorKind::Execution,
        }
    }

    fn skipped(reason: impl Into<String>) -> Self {
        Self {
            path: None,
            skipped: Some(reason.into()),
            error: None,
            error_kind: BatchErrorKind::Execution,
        }
    }

    /// Construction or write failure of this target's fixture (execution-class).
    fn error(message: impl Into<String>) -> Self {
        Self {
            path: None,
            skipped: None,
            error: Some(message.into()),
            error_kind: BatchErrorKind::Execution,
        }
    }

    /// Fidelity gate could not run because the on-chain receipt question went
    /// unanswered (transport, null, reorg, or offline envelope missing it).
    ///
    /// Distinct from a genuine skip (BLOCKHASH, unsupported shape, fidelity
    /// mismatch): the dump was requested and the receipt call failed, so the
    /// run exits non-zero as rpc-class.
    fn rpc_error(message: impl Into<String>) -> Self {
        Self {
            path: None,
            skipped: None,
            error: Some(message.into()),
            error_kind: BatchErrorKind::Rpc,
        }
    }

    /// Fixture discarded because the block aborted after the draft was built.
    ///
    /// The target keeps its execution result; only the fixture field fails, and
    /// the failure class matches the abort so the run exit reflects the cause.
    fn abort_error(message: impl Into<String>, kind: BatchErrorKind) -> Self {
        Self { path: None, skipped: None, error: Some(message.into()), error_kind: kind }
    }

    /// Whether the fixture the run was asked to write could not be written.
    const fn is_error(&self) -> bool {
        self.error.is_some()
    }

    /// One-line human summary printed under the transaction header.
    fn human_line(&self) -> String {
        if let Some(path) = &self.path {
            format!("fixture: written to {path}")
        } else if let Some(reason) = &self.skipped {
            format!("fixture: skipped ({reason})")
        } else if let Some(message) = &self.error {
            format!("fixture: FAILED ({message})")
        } else {
            "fixture: (no report)".to_string()
        }
    }
}

/// What a batch run was asked to replay.
#[derive(Debug)]
pub(super) enum BatchMode {
    /// Transaction hashes read from `--tx-file`, in file order.
    TxList(Vec<B256>),
    /// Every transaction of the block given by `--block`.
    Block(u64),
}

/// Why a target transaction produced no execution result.
///
/// Execution outcomes (success, revert, halt) are normal results and never map
/// to one of these kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchErrorKind {
    /// The transaction hash is unknown to the endpoint.
    NotFound,
    /// The transaction exists but is not mined yet (no block number).
    Pending,
    /// An RPC call failed or returned nothing.
    Rpc,
    /// The block executor rejected the transaction or the block setup failed.
    Execution,
}

impl BatchErrorKind {
    /// Wire name used in the NDJSON error line and the human-readable output.
    const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Pending => "pending",
            Self::Rpc => "rpc",
            Self::Execution => "execution",
        }
    }
}

/// Outcome of a single target transaction.
enum BatchEntry {
    /// The transaction executed and produced a result (success, revert, or halt).
    Executed(Box<ExecutedTx>),
    /// The transaction could not be executed.
    Failed(FailedTx),
}

impl BatchEntry {
    /// Hash of the target this entry reports on.
    const fn tx_hash(&self) -> B256 {
        match self {
            Self::Executed(tx) => tx.tx_hash,
            Self::Failed(tx) => tx.tx_hash,
        }
    }

    /// Index of a target placed in the block body.
    const fn tx_index(&self) -> Option<usize> {
        match self {
            Self::Executed(tx) => Some(tx.tx_index),
            Self::Failed(tx) => tx.tx_index,
        }
    }
}

/// A target transaction that ran to completion.
struct ExecutedTx {
    tx_hash: B256,
    block_number: u64,
    tx_index: usize,
    exec_result: ExecutionResult<MegaHaltReason>,
    exec_time: Duration,
    receipt: OpTxReceipt,
    /// On-chain receipt verdict, present iff `--verify-receipt` was given.
    verification: Option<VerificationOutcome>,
    /// Fixture dump outcome, present iff `--dump-fixture-dir` was given.
    fixture: Option<FixtureReport>,
}

/// A target transaction that hit an infrastructure failure.
struct FailedTx {
    tx_hash: B256,
    tx_index: Option<usize>,
    kind: BatchErrorKind,
    message: String,
}

/// One block's verdict against its header, present iff `--verify-block` was
/// given.
struct BlockReport {
    /// Number of the verified block.
    number: u64,
    /// Hash of the verified block: the authenticated header's own hash. Always
    /// known in whole-block mode, whose block is fetched before any job runs.
    hash: B256,
    /// The verdict.
    verification: BlockVerification,
    /// Whether the verdict went unanswered because the endpoint contradicted
    /// itself about the block — a body the header does not commit to, or a
    /// parent that does not link to it. No target line carries that failure, so
    /// the block itself is counted, as rpc-class. An unavailable verdict that is
    /// not unanswered (the block did not execute in full) is counted through
    /// its targets' own lines instead.
    unanswered: bool,
}

impl BlockReport {
    /// The verdict for a block that never reached execution. Its targets'
    /// failure lines say why and carry the class that decides the exit.
    fn not_executed(number: u64, hash: B256) -> Self {
        Self {
            number,
            hash,
            verification: BlockVerification::unavailable(
                "the block did not execute; its transactions' errors say why",
            ),
            unanswered: false,
        }
    }

    /// A verdict the block itself could not be given because the endpoint
    /// contradicted itself about it.
    fn unanswered(block: &Block<Transaction>, message: String) -> Self {
        warn!(block = block.header.number(), %message, "Block could not be verified");
        Self {
            number: block.header.number(),
            hash: block.hash(),
            verification: BlockVerification::unavailable(message),
            unanswered: true,
        }
    }

    /// A verdict reached about the block, compared or not, that no endpoint
    /// contradiction is behind.
    fn answered(block: &Block<Transaction>, verification: BlockVerification) -> Self {
        Self { number: block.header.number(), hash: block.hash(), verification, unanswered: false }
    }
}

/// Running tally of a batch run's per-target outcomes.
///
/// A batch reports each target as it goes and fails once at the end, so the
/// outcome classes are counted here rather than recovered from the emitted
/// lines.
///
/// Per-target counters ([`Self::counts`], [`Self::reported`]) stay strictly
/// about emitted target entries. A non-target abort's class is carried only as
/// [`Self::exit_floor`] so the human "N of M" totals stay truthful while the
/// run exit still reflects the root cause.
#[derive(Debug, Default)]
struct BatchTally {
    /// Targets the run reported on, one per emitted entry.
    reported: usize,
    /// Targets that produced an execution result.
    replayed: usize,
    /// Targets compared against an on-chain receipt.
    verified: usize,
    /// Blocks compared against their header.
    blocks_verified: usize,
    /// Failed and mismatched targets, by class (reported targets only), plus
    /// the blocks that did not reproduce their header.
    counts: BatchFailureCounts,
    /// Run-level exit floor from a non-target abort not carried by any target.
    exit_floor: BatchExitFloor,
}

impl BatchTally {
    /// Count one reported target.
    fn record(&mut self, entry: &BatchEntry) {
        match entry {
            BatchEntry::Executed(tx) => {
                self.record_executed(tx.verification.as_ref(), tx.fixture.as_ref());
            }
            // A transaction the endpoint does not know, or that is not mined
            // yet, is a definitive answer about the target rather than an
            // unanswered question, so it counts as an execution failure.
            BatchEntry::Failed(tx) => {
                self.reported += 1;
                match tx.kind {
                    BatchErrorKind::Rpc => self.counts.rpc += 1,
                    BatchErrorKind::NotFound |
                    BatchErrorKind::Pending |
                    BatchErrorKind::Execution => self.counts.execution += 1,
                }
            }
        }
    }

    /// Count the findings of one target that produced an execution result.
    ///
    /// A verdict and a fixture failure are independent findings about the same
    /// target: a replay that diverged from its receipt is counted as a mismatch
    /// whether or not its fixture could be written. An unanswered receipt
    /// question (verification unavailable, or dump-dir fidelity gate starved of
    /// a receipt) is rpc-class and does not count as verified.
    ///
    /// When both `--verify-receipt` and `--dump-fixture-dir` fail on the same
    /// unanswered receipt, both result fields stay on the line but the shared
    /// rpc failure is counted once.
    fn record_executed(
        &mut self,
        verification: Option<&VerificationOutcome>,
        fixture: Option<&FixtureReport>,
    ) {
        self.reported += 1;
        self.replayed += 1;
        let mut receipt_rpc_counted = false;
        if let Some(verification) = verification {
            if verification.is_unavailable() {
                // Compared path never ran: the receipt question went unanswered.
                self.counts.rpc += 1;
                receipt_rpc_counted = true;
            } else {
                self.verified += 1;
                if !verification.matched {
                    self.counts.mismatched += 1;
                }
            }
        }
        // A fixture the run was asked to write and could not is a failure of
        // that target, even though its replay produced a result. Construction
        // and write failures are execution-class; an unanswered receipt for the
        // fidelity gate is rpc-class; an abort-inherited discard uses the
        // abort's class (see [`FixtureReport::abort_error`]).
        if let Some(fixture) = fixture.filter(|f| f.is_error()) {
            match fixture.error_kind {
                BatchErrorKind::Rpc => {
                    // Same missing receipt as verification.error: one target,
                    // one rpc count. Independent fixture rpc failures (none
                    // today share the gate without verification) still count.
                    if !receipt_rpc_counted {
                        self.counts.rpc += 1;
                    }
                }
                BatchErrorKind::NotFound | BatchErrorKind::Pending | BatchErrorKind::Execution => {
                    self.counts.execution += 1
                }
            }
        }
    }

    /// Count one block's verdict against its header.
    ///
    /// A mismatch is a divergence finding like a receipt mismatch. A verdict
    /// the endpoint left unanswered — a body the header does not commit to — is
    /// an rpc-class failure of the block, which no target line carries. Any
    /// other unavailable verdict is not counted: it only arises when the block
    /// did not execute in full, and the targets' own lines (or the run's exit
    /// floor) already carry the failure that stopped it.
    fn record_block(&mut self, report: &BlockReport) {
        if report.unanswered {
            self.counts.blocks_unanswered += 1;
            return;
        }
        if report.verification.is_unavailable() {
            return;
        }
        self.blocks_verified += 1;
        if !report.verification.matched {
            self.counts.blocks_mismatched += 1;
        }
    }

    /// Record a mid-block abort whose root-cause class is not already carried by
    /// a per-target failure entry.
    ///
    /// Swept targets always stay `rpc` ("unanswered"). When the aborting
    /// transaction is not itself a reported target, that class would otherwise
    /// be lost and a deterministic executor abort would exit 3. The abort is
    /// recorded as an exit floor only: it does not emit an NDJSON line, does
    /// not increment `reported`, and does not inflate the per-target counters.
    fn record_uncounted_abort(&mut self, kind: BatchErrorKind) {
        let floor = match kind {
            BatchErrorKind::Rpc => BatchExitFloor::Rpc,
            BatchErrorKind::NotFound | BatchErrorKind::Pending | BatchErrorKind::Execution => {
                BatchExitFloor::Execution
            }
        };
        // Multiple blocks can each contribute a floor; keep the more severe.
        self.exit_floor = match (self.exit_floor, floor) {
            (BatchExitFloor::Execution, _) | (_, BatchExitFloor::Execution) => {
                BatchExitFloor::Execution
            }
            (BatchExitFloor::Rpc, _) | (_, BatchExitFloor::Rpc) => BatchExitFloor::Rpc,
            (BatchExitFloor::None, BatchExitFloor::None) => BatchExitFloor::None,
        };
    }

    /// Targets that failed, by any class other than a receipt mismatch.
    const fn failed(&self) -> usize {
        self.counts.execution + self.counts.rpc
    }

    /// The run's terminal error, or `None` when every target came out clean.
    ///
    /// Infrastructure failures are reported with their counts by class so the
    /// exit-code mapping resolves the precedence between them and a mismatch; a
    /// run whose only finding is divergence fails as the mismatch it is.
    /// Fixture skips never count as failures; a fixture that could not be
    /// written does, as an execution-class failure of its target.
    ///
    /// A non-target abort floor alone also fails the run (with empty target
    /// failure counters) so the exit still reflects the root cause, and so does
    /// a block that could not be verified.
    fn into_error(self) -> Option<ReplayError> {
        if self.failed() > 0 ||
            self.counts.blocks_unanswered > 0 ||
            self.exit_floor != BatchExitFloor::None
        {
            return Some(ReplayError::BatchFailed(BatchFailureCounts {
                total: self.reported,
                exit_floor: self.exit_floor,
                ..self.counts
            }));
        }
        if self.counts.mismatched > 0 || self.counts.blocks_mismatched > 0 {
            return Some(ReplayError::VerificationMismatch(VerificationCounts {
                receipts_mismatched: self.counts.mismatched,
                receipts_total: self.verified,
                blocks_mismatched: self.counts.blocks_mismatched,
                blocks_total: self.blocks_verified,
            }));
        }
        None
    }
}

/// One target of a [`BlockJob`], carrying the inclusion hash it resolved with.
///
/// Per-target inclusion (rather than a job-level first-seen anchor) keeps
/// outcomes order-independent: two same-height targets that report different
/// hashes each validate against the fetched block on their own.
struct JobTarget {
    hash: B256,
    /// Inclusion block hash from `eth_getTransactionByHash` (`--tx-file`).
    /// `None` for `--block` targets, which come from the body itself.
    inclusion_hash: Option<B256>,
    /// Body index for a block target, or the index reported by the by-hash lookup.
    tx_index: Option<u64>,
}

/// One block's worth of work.
struct BlockJob {
    /// Number of the block holding the targets.
    number: u64,
    /// Block body, present when planning already fetched it (`--block`).
    block: Option<Block<Transaction>>,
    /// Targets whose results are reported for this block.
    targets: Vec<JobTarget>,
}

/// Fixture work for one target, held until `finish()` succeeds.
///
/// Skips and construction failures are decided against the pre-commit state and
/// carried as a final report. A successfully built draft is written only after
/// the transaction commits and the block finishes — a commit-time rejection or
/// finish failure must not leave a fixture file on disk (and must not clobber a
/// pre-existing file under `--overwrite`).
enum DeferredFixture {
    /// Already decided (skip, construction error, or refused overwrite).
    Report(FixtureReport),
    /// Draft built against pre-commit state; write after `finish()` succeeds.
    /// Boxed so the enum is not dominated by the draft's size on the skip path.
    /// `overwrite` is enforced at materialization via noclobber persist — the
    /// prep-time existence check is only a fast path.
    Ready { draft: Box<fixture::FixtureDraft>, path: PathBuf, overwrite: bool },
}

/// Fixture dump destination and the environment every fixture of a block is
/// built against, present iff `--dump-fixture-dir` was given.
struct FixtureDumpEnv<'a> {
    /// Directory the fixture files are written into.
    dir: &'a Path,
    /// Replace an existing file at the target path.
    overwrite: bool,
    /// `MegaETH` external environment recorded into every fixture of this block.
    mega_env: MegaEnv,
}

/// The batch driver's participation in the kernel's block run.
///
/// A fixture draft has to be built while the database still reflects the state
/// the target started from, which is only true between its execution and its
/// commit. The draft is carried through the block's `finish()` and published by
/// the driver afterwards, so a block that never finishes leaves no file behind.
///
/// The other lifecycle points are the ones a plain replay does not need: a batch
/// target executes exactly as it was mined, and nothing inspects it.
struct FixtureDraftHook<'a> {
    /// Where and against what to dump, or `None` when no dump was requested.
    dump: Option<FixtureDumpEnv<'a>>,
    /// Chain the fixture declares.
    chain_id: u64,
    /// Spec the target actually executed under.
    executed_spec: MegaSpecId,
    /// Block the targets belong to.
    block: &'a Block<Transaction>,
    /// On-chain receipts prefetched for this block's targets, keyed by body index.
    onchain_receipts: &'a IndexedReceipts,
    /// Hashes with multiple body positions and position-suffixed fixture names.
    repeated_hashes: &'a HashSet<B256>,
}

impl kernel::TargetLifecycle for FixtureDraftHook<'_> {
    /// Nothing observes a batch replay step by step: the run reports receipts,
    /// not traces.
    type Inspector = NoOpInspector;
    const INSPECT: bool = false;
    /// A batch target is replayed as the chain mined it — overrides belong to
    /// the single-transaction path, which refuses them together with a dump.
    type Tx<'tx> = Recovered<&'tx MegaTxEnvelope>;
    type Draft = Option<DeferredFixture>;

    /// Replay the target exactly as the block body served it.
    fn before_target<'tx>(
        &mut self,
        tx: &'tx Transaction,
        _inspector: &mut NoOpInspector,
    ) -> Result<Self::Tx<'tx>> {
        Ok(tx.as_recovered())
    }

    /// Prepare this target's fixture against the pre-commit state.
    ///
    /// Every way a dump can fail for one target is folded into its own report
    /// and the run keeps going: a batch reports per target, so one target's
    /// unwritable fixture must not stop the block. The kernel's failure channel
    /// is therefore unused here.
    fn on_target_executed<DB>(
        &mut self,
        target: kernel::TargetExecution<'_, DB>,
        _inspector: &NoOpInspector,
    ) -> Result<Self::Draft>
    where
        DB: DatabaseRef,
        DB::Error: core::fmt::Display,
    {
        let Some(dump) = self.dump.as_ref() else { return Ok(None) };
        Ok(Some(self.prepare_fixture(dump, &target)))
    }
}

/// NDJSON line for a target that produced an execution result.
#[derive(Serialize)]
struct BatchResultLine<'a> {
    tx_hash: B256,
    block_number: u64,
    tx_index: usize,
    #[serde(flatten)]
    summary: &'a ExecutionSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    fixture: Option<&'a FixtureReport>,
}

/// NDJSON line carrying one block's verdict against its header.
///
/// It has no `tx_hash`, which is how a consumer tells it from a target line,
/// and its verdict sits under `block_verification` rather than `verification`
/// so a filter over the target lines' verdicts never matches it.
#[derive(Serialize)]
struct BatchBlockLine<'a> {
    block_number: u64,
    block_hash: B256,
    block_verification: &'a BlockVerification,
}

/// NDJSON line for a target that produced an infrastructure error.
#[derive(Serialize)]
struct BatchErrorLine<'a> {
    tx_hash: B256,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tx_index: Option<usize>,
    error: BatchErrorBody<'a>,
}

/// Error payload of a [`BatchErrorLine`].
#[derive(Serialize)]
struct BatchErrorBody<'a> {
    kind: &'static str,
    message: &'a str,
}

/// Replay every requested transaction, reporting one entry per target.
///
/// Returns an error when at least one target produced an infrastructure error
/// entry, so the process exits non-zero; execution outcomes never fail the run.
/// Fixture skips (fidelity gate, BLOCKHASH readers, unsupported tx shapes) do
/// not fail the run. The failure carries the counts by class
/// ([`ReplayError::BatchFailed`]), which decide the exit code. With
/// `--verify-receipt`, a run in which every target replayed but some diverged
/// from its on-chain receipt fails with [`ReplayError::VerificationMismatch`]
/// instead — a distinct variant, so a divergence is never confused with a
/// target that could not be replayed. A block that did not reproduce its
/// header under `--verify-block` counts as the same kind of divergence.
pub(super) async fn run<P>(
    provider: &P,
    chain_id: u64,
    mode: &BatchMode,
    external_envs: EvmeExternalEnvs,
    report: ReportArgs,
) -> Result<()>
where
    P: Provider<op_alloy_network::Optimism> + Clone + std::fmt::Debug + 'static,
{
    let start = Instant::now();
    let mut tally = BatchTally::default();
    let mut fixtures_written = 0usize;
    let mut fixtures_skipped = 0usize;
    let mut fixtures_failed = 0usize;

    if let Some(dir) = &report.dump_fixture_dir {
        std::fs::create_dir_all(dir).map_err(|e| {
            ReplayError::Other(format!(
                "failed to create --dump-fixture-dir '{}': {e}",
                dir.display()
            ))
        })?;
    }

    let jobs = match mode {
        BatchMode::Block(number) => {
            let block = fetch_block(provider, *number).await?;
            let targets: Vec<B256> = block.transactions.hashes().collect();
            info!(block = number, tx_count = targets.len(), "Batch replay of a whole block");
            if targets.is_empty() && !report.verify_block {
                // Nothing failed, so this is a clean exit — but a silent one is
                // indistinguishable from a run that produced no output for a bad
                // reason, so say why stdout is empty. No job is queued: with no
                // targets to report, forking the parent state would buy nothing.
                //
                // `--verify-block` still queues the block: an empty listing is a
                // claim about the block like any other, and the header has to
                // commit to it before the run can pass.
                eprintln!("Block {number} contains no transactions; nothing to replay");
                vec![]
            } else {
                vec![BlockJob {
                    number: *number,
                    block: Some(block),
                    // Whole-block mode takes its targets from the body, so there
                    // is no separate inclusion claim to reconcile later.
                    targets: targets
                        .into_iter()
                        .enumerate()
                        .map(|(index, hash)| JobTarget {
                            hash,
                            inclusion_hash: None,
                            tx_index: Some(index as u64),
                        })
                        .collect(),
                }]
            }
        }
        BatchMode::TxList(hashes) => {
            let (jobs, failures) = resolve_targets(provider, hashes).await;
            info!(
                requested = hashes.len(),
                blocks = jobs.len(),
                unresolved = failures.len(),
                "Batch replay of a transaction list",
            );
            for failure in failures {
                let entry = BatchEntry::Failed(failure);
                tally.record(&entry);
                emit(&entry, report.json, None);
            }
            jobs
        }
    };

    for job in jobs {
        let number = job.number;
        // Whole-block mode fetched the block before queuing the job, so its
        // authenticated hash is known even when the block never executes.
        let pinned_hash = job.block.as_ref().map(Block::hash);
        let repeated_block = job.block.as_ref().and_then(|block| {
            let mut seen = HashSet::new();
            block.transactions.hashes().any(|hash| !seen.insert(hash)).then_some(number)
        });
        let outcome = run_block_job(provider, chain_id, job, external_envs.clone(), &report).await;
        for entry in outcome.entries {
            if let BatchEntry::Executed(tx) = &entry {
                match &tx.fixture {
                    Some(fixture) if fixture.path.is_some() => fixtures_written += 1,
                    Some(fixture) if fixture.is_error() => fixtures_failed += 1,
                    Some(_) => fixtures_skipped += 1,
                    None => {}
                }
            }
            tally.record(&entry);
            emit(&entry, report.json, repeated_block);
        }
        // Root-cause class of a non-target abort is not on any per-target line.
        if let Some(kind) = outcome.uncounted_abort {
            tally.record_uncounted_abort(kind);
        }
        if report.verify_block {
            let block = outcome.block.unwrap_or_else(|| {
                let hash = pinned_hash.expect(
                    "--verify-block is only accepted with --block, whose job carries its block",
                );
                BlockReport::not_executed(number, hash)
            });
            tally.record_block(&block);
            emit_block(&block, report.json);
        }
    }

    info!(
        replayed = tally.replayed,
        failed = tally.failed(),
        elapsed = ?start.elapsed(),
        "Batch replay finished",
    );
    if report.verify_receipt {
        info!(
            verified = tally.verified,
            mismatched = tally.counts.mismatched,
            "On-chain receipt verification finished",
        );
    }
    if report.verify_block {
        info!(
            verified = tally.blocks_verified,
            mismatched = tally.counts.blocks_mismatched,
            unanswered = tally.counts.blocks_unanswered,
            "Block verification finished",
        );
    }
    if report.dump_fixture_dir.is_some() {
        info!(
            written = fixtures_written,
            skipped = fixtures_skipped,
            failed = fixtures_failed,
            "Fixture dump finished"
        );
    }

    tally.into_error().map_or(Ok(()), Err)
}

/// Resolve each requested hash to its containing block.
///
/// Returns the per-block jobs in ascending block order, plus the failures for
/// hashes that could not be resolved (in the order they were requested).
///
/// Grouping is by block number only. Each target keeps the inclusion hash its
/// own lookup reported; agreement with the fetched block is checked later in
/// [`run_block_job`], so two same-height targets that disagree with each other
/// still get independent outcomes instead of a first-seen race.
async fn resolve_targets<P>(provider: &P, hashes: &[B256]) -> (Vec<BlockJob>, Vec<FailedTx>)
where
    P: Provider<op_alloy_network::Optimism>,
{
    let mut grouped: BTreeMap<u64, Vec<JobTarget>> = BTreeMap::new();
    let mut failures = Vec::new();

    for hash in hashes {
        match provider.get_transaction_by_hash(*hash).await {
            Err(e) => failures.push(FailedTx {
                tx_hash: *hash,
                tx_index: None,
                kind: BatchErrorKind::Rpc,
                message: format!("Failed to fetch transaction: {e}"),
            }),
            Ok(None) => failures.push(FailedTx {
                tx_hash: *hash,
                tx_index: None,
                kind: BatchErrorKind::NotFound,
                message: "Transaction not found".to_string(),
            }),
            // Authenticate before reading anything out of the answer: a pending
            // verdict leaves planning immediately and would never reach the
            // authenticated lookup inside the execution kernel, so an endpoint
            // serving another (pending) transaction under this hash could
            // otherwise stamp the target as definitively pending — and capture
            // mode would persist that answer for offline reuse.
            //
            // Every (block_number, block_hash) shape the endpoint can return is
            // then classified by the shared judgment, so a contradictory row
            // cannot fall through into the pending arm. An unanchored or
            // contradictory row leaves the target unanswered (`rpc`); a
            // genuinely pending one is a definitive answer about it, which
            // batch mode reports as its own class.
            Ok(Some(tx)) => match verify::authenticate_transaction(&tx, *hash) {
                Err(message) => failures.push(FailedTx {
                    tx_hash: *hash,
                    tx_index: None,
                    kind: BatchErrorKind::Rpc,
                    message,
                }),
                Ok(_) => match coherence::classify_placement(tx.block_number, tx.block_hash) {
                    Ok(TargetPlacement::Mined { number, inclusion_hash }) => {
                        grouped.entry(number).or_default().push(JobTarget {
                            hash: *hash,
                            inclusion_hash: Some(inclusion_hash),
                            tx_index: tx.transaction_index,
                        });
                    }
                    Ok(TargetPlacement::Pending) => failures.push(FailedTx {
                        tx_hash: *hash,
                        tx_index: None,
                        kind: BatchErrorKind::Pending,
                        message: "Transaction is pending (no block number)".to_string(),
                    }),
                    Err(incoherence) => failures.push(incoherent_endpoint(*hash, &incoherence)),
                },
            },
        }
    }

    let jobs = grouped
        .into_iter()
        .map(|(number, targets)| BlockJob { number, block: None, targets })
        .collect();
    (jobs, failures)
}

/// Outcome of replaying one block's targets.
struct BlockReplayOutcome {
    /// One entry per target of the job (executed or failed).
    entries: Vec<BatchEntry>,
    /// Root-cause class of a mid-block abort that no reported entry carries.
    ///
    /// Present when the aborting transaction is not a target: swept targets stay
    /// `rpc`, and this class is tallied so the run exit reflects the abort.
    uncounted_abort: Option<BatchErrorKind>,
    /// The block's verdict against its header, present when `--verify-block`
    /// was given and the block reached execution.
    block: Option<BlockReport>,
}

impl BlockReplayOutcome {
    /// Order entries into documented stream order before returning.
    ///
    /// Pre-execution inclusion/membership failures are collected before the
    /// execute loop, while canonical results are appended after `finish()`.
    /// Without a final reorder, a later same-block target's inclusion failure
    /// would precede an earlier target's execution result.
    fn ordered(
        entries: Vec<BatchEntry>,
        job_targets: &[JobTarget],
        block_tx_order: Option<&[B256]>,
        uncounted_abort: Option<BatchErrorKind>,
    ) -> Self {
        Self {
            entries: order_block_entries(entries, job_targets, block_tx_order),
            uncounted_abort,
            block: None,
        }
    }

    /// Attach the block's verdict against its header.
    fn with_block(mut self, block: Option<BlockReport>) -> Self {
        self.block = block;
        self
    }
}

/// Order a block's entries: targets present in the body by ascending transaction
/// index, then targets the block cannot place (inclusion/membership failures)
/// last, in job input order.
fn order_block_entries(
    mut entries: Vec<BatchEntry>,
    job_targets: &[JobTarget],
    block_tx_order: Option<&[B256]>,
) -> Vec<BatchEntry> {
    if entries.iter().all(|entry| entry.tx_index().is_some()) {
        entries.sort_by_key(BatchEntry::tx_index);
        return entries;
    }
    // A hash target that failed its inclusion check has no admitted position.
    // Preserve its place in the stream when the fetched body still lists it.
    let mut body_positions = HashMap::new();
    if let Some(body) = block_tx_order {
        for (index, hash) in body.iter().enumerate() {
            body_positions.entry(*hash).or_insert(index);
        }
    }
    let job_positions: HashMap<_, _> =
        job_targets.iter().enumerate().map(|(index, target)| (target.hash, index)).collect();
    entries.sort_by_key(|entry| {
        let hash = entry.tx_hash();
        if let Some(index) = entry.tx_index().or_else(|| body_positions.get(&hash).copied()) {
            (false, index)
        } else {
            (true, job_positions.get(&hash).copied().unwrap_or(usize::MAX))
        }
    });
    entries
}

/// Replay one block, reporting an entry for every target it was asked about.
///
/// The block is executed exactly once: every transaction runs in order, and each
/// target's result is recorded before the transaction is committed. Receipts are
/// harvested from the finished block, which is why the block's entries are only
/// produced once the block is done.
///
/// When `--dump-fixture-dir` is set, each target's fixture draft is built from
/// the pre-commit state (same moment as the single-transaction dump), gated per
/// target for fidelity and BLOCKHASH, and written only after the block
/// `finish()` succeeds — so a commit-time rejection or finish failure cannot
/// leave a fixture file on disk.
async fn run_block_job<P>(
    provider: &P,
    chain_id: u64,
    job: BlockJob,
    external_envs: EvmeExternalEnvs,
    report: &ReportArgs,
) -> BlockReplayOutcome
where
    P: Provider<op_alloy_network::Optimism> + Clone + std::fmt::Debug + 'static,
{
    let BlockJob { number, block, targets: job_targets } = job;
    let verify_receipt = report.verify_receipt;
    let verify_block = report.verify_block;
    let dump_dir = report.dump_fixture_dir.as_deref();
    let overwrite = report.overwrite;
    let target_hashes = || job_targets.iter().map(|t| t.hash);

    // Distinct from `--block 0` (invalid request, exit 1): an endpoint that
    // resolves a hash into block 0 is contradictory endpoint data — the
    // same unanswered class as unanchored / contradictory metadata.
    if let Err(incoherence) = coherence::require_forkable_block(number) {
        return BlockReplayOutcome::ordered(
            fail_all(target_hashes(), BatchErrorKind::Rpc, &incoherence.to_string()),
            &job_targets,
            None,
            None,
        );
    }

    let whole_block = block.is_some();
    let block = match block {
        Some(block) => block,
        None => match fetch_block(provider, number).await {
            Ok(block) => block,
            Err(e) => {
                return BlockReplayOutcome::ordered(
                    fail_all(target_hashes(), BatchErrorKind::Rpc, &e.to_string()),
                    &job_targets,
                    None,
                    None,
                );
            }
        },
    };
    // Body order for the documented ascending `(block, tx_index)` stream.
    let block_tx_order: Vec<B256> = block.transactions.hashes().collect();

    // A whole-block run over an empty listing has nothing to execute, but the
    // listing is still a claim the header has to commit to.
    if verify_block && block_tx_order.is_empty() {
        let report = verify_empty_block(provider, &block).await;
        return BlockReplayOutcome::ordered(Vec::new(), &job_targets, None, None)
            .with_block(Some(report));
    }

    // Per-target inclusion and membership guards. `--tx-file` resolved each
    // target through `eth_getTransactionByHash`, which reported the block it
    // belongs to. Agreement is checked against the fetched body, not against
    // a first-seen peer, so two same-height targets that report different
    // hashes get independent outcomes. A target whose reported hash matches
    // the body but is missing from it is an endpoint self-contradiction (`rpc`),
    // not a definitive "unknown hash".
    //
    // When none of the job's targets appear in the body, every target already
    // has its definitive answer here — skip parent fetch, state forking, and
    // the execute loop entirely. Otherwise `last_target_index` would be `None`
    // and the foreign block would be walked for nothing.
    //
    // Pre-execution failures are buffered into `entries` and reordered with
    // executed results at return time so a later-index inclusion failure cannot
    // precede an earlier target's result line.
    let fetched = block.hash();
    let mut body_positions = HashMap::with_capacity(block_tx_order.len());
    let mut repeated_hashes = HashSet::new();
    for (index, hash) in block_tx_order.iter().enumerate() {
        if body_positions.insert(*hash, index).is_some() {
            repeated_hashes.insert(*hash);
        }
    }
    let mut entries = Vec::with_capacity(job_targets.len());
    let mut active = BTreeMap::new();
    for target in &job_targets {
        let (index, claim) = if let Some(reported) = target.inclusion_hash {
            if let Err(incoherence) = coherence::require_inclusion_anchor(number, fetched, reported)
            {
                entries.push(BatchEntry::Failed(incoherent_endpoint(target.hash, &incoherence)));
                continue;
            }
            (body_positions.get(&target.hash).copied(), MembershipClaim::ResolvedInclusion)
        } else {
            let index = target.tx_index.expect("whole-block target has a body index") as usize;
            let listed = block_tx_order.get(index) == Some(&target.hash);
            (listed.then_some(index), MembershipClaim::QueuedAgainstBlock)
        };
        if let Err(incoherence) =
            coherence::require_body_membership(number, fetched, target.hash, index.is_some(), claim)
        {
            entries.push(BatchEntry::Failed(incoherent_endpoint(target.hash, &incoherence)));
            continue;
        }
        let index = if target.inclusion_hash.is_some() && repeated_hashes.contains(&target.hash) {
            match coherence::repeated_tx_index(&block_tx_order, target.hash, target.tx_index) {
                Ok(index) => index,
                Err(message) => {
                    entries.push(failure(target.hash, BatchErrorKind::Rpc, message));
                    continue;
                }
            }
        } else {
            index.expect("membership check guarantees an index")
        };
        active.insert(index, target.hash);
    }
    // Every target either failed an inclusion/membership check or was a
    // `--block` target already taken from the body. Nothing left to execute.
    if active.is_empty() {
        return BlockReplayOutcome::ordered(entries, &job_targets, Some(&block_tx_order), None);
    }
    let targets = active;

    // Both guards below check the *headers* the endpoint served. The state
    // reads behind the fork are still addressed by block number, so an endpoint
    // that serves headers and state from different backends can still hand back
    // state for a different block at this height. Anchoring state reads to the
    // validated hash would need the fork to take a block hash rather than a
    // number, and would change every cached RPC key (alloy hashes the block id
    // into the cache key), invalidating every committed offline capture.
    //
    // Parent/block linkage guard: across a reorg or a load-balanced endpoint
    // serving divergent views, `eth_getBlockByNumber(N-1)` can return a block
    // that is not the parent of the block being replayed. Forking from that
    // state would silently execute against the wrong pre-state.
    let parent_block = match fetch_block(provider, number - 1).await {
        Ok(block) => block,
        Err(e) => {
            return BlockReplayOutcome::ordered(
                fail_remaining(&targets, entries, BatchErrorKind::Rpc, &e.to_string()),
                &job_targets,
                Some(&block_tx_order),
                None,
            );
        }
    };
    if let Err(incoherence) =
        coherence::require_parent_linkage(parent_block.hash(), block.header.parent_hash())
    {
        return BlockReplayOutcome::ordered(
            fail_remaining(&targets, entries, BatchErrorKind::Rpc, &incoherence.to_string()),
            &job_targets,
            Some(&block_tx_order),
            None,
        );
    }

    // Under `--verify-block` the served body is authenticated before anything
    // executes. A forged listing can make execution abort — a transaction left
    // out leaves the next one from its sender with a nonce gap — and an abort
    // would otherwise hide the forgery behind an execution failure. A body the
    // header does not commit to is the endpoint's failure: nothing is executed,
    // and every target goes unanswered with the block. The transactions fetched
    // here are handed to the kernel, so each is still fetched once; without the
    // flag the kernel fetches the body itself, as it always has.
    let served = if verify_block {
        match fetch_served_body(provider, &block, &block_tx_order).await {
            ServedBody::Committed(transactions) | ServedBody::Prefix(transactions) => transactions,
            ServedBody::Uncommitted(incoherence) => {
                let message = incoherence.to_string();
                return BlockReplayOutcome::ordered(
                    fail_remaining(&targets, entries, BatchErrorKind::Rpc, &message),
                    &job_targets,
                    Some(&block_tx_order),
                    None,
                )
                .with_block(Some(BlockReport::unanswered(&block, message)));
            }
        }
    } else {
        Vec::new()
    };

    // Fetch the on-chain receipts before the block runs. Needed for
    // `--verify-receipt` (mismatch vs unverified) and for `--dump-fixture-dir`
    // (fidelity gate). A receipt that cannot be fetched, or that describes a
    // different inclusion than this block, is recorded here and interpreted by
    // each feature below.
    let need_receipts = verify_receipt || dump_dir.is_some();
    let onchain_receipts = if need_receipts {
        fetch_target_receipts(
            provider,
            &targets,
            &block,
            &block_tx_order,
            &repeated_hashes,
            whole_block,
        )
        .await
    } else {
        BTreeMap::new()
    };

    // Snapshotted once, so every fixture of this block records the same megaEnv.
    let fixture_dump = dump_dir.map(|dir| FixtureDumpEnv {
        dir,
        overwrite,
        mega_env: fixture::mega_env_snapshot(&external_envs),
    });

    let chain = ChainConfig::from_chain_id(chain_id);
    let hardforks = &chain.hardforks;
    let timestamp = block.header.timestamp();
    let spec = spec_id_at(hardforks, timestamp);
    debug!(block = number, chain_id, spec = %spec, "Block configuration");

    let evm_env = match world::retrieve_block_env(&block, &chain, spec) {
        Ok(env) => env,
        Err(e) => {
            return BlockReplayOutcome::ordered(
                fail_remaining(&targets, entries, BatchErrorKind::Execution, &e.to_string()),
                &job_targets,
                Some(&block_tx_order),
                None,
            );
        }
    };
    let executed_spec = evm_env.cfg_env.spec;

    // A batch replays the chain's own schedule, so a block older than its first hardfork fails
    // here for want of limits to execute under.
    let block_ctx =
        match world::block_ctx(&ReplayHardforks::Chain(hardforks), &block, parent_block.hash()) {
            Ok(block_ctx) => block_ctx,
            Err(message) => {
                return BlockReplayOutcome::ordered(
                    fail_remaining(&targets, entries, BatchErrorKind::Execution, &message),
                    &job_targets,
                    Some(&block_tx_order),
                    None,
                );
            }
        };

    let target_set = targets.keys().copied().collect();
    // Prefer the already-collected body order so stream ordering and the kernel
    // walk the same sequence.
    let body: Vec<kernel::BodyEntry<'_>> = block_tx_order
        .iter()
        .enumerate()
        .map(|(index, tx_hash)| match served.get(index) {
            Some(tx) => kernel::BodyEntry::Served { tx_hash: *tx_hash, tx },
            None => kernel::BodyEntry::Listed(*tx_hash),
        })
        .collect();

    let mut hook = FixtureDraftHook {
        dump: fixture_dump,
        chain_id,
        executed_spec,
        block: &block,
        onchain_receipts: &onchain_receipts,
        repeated_hashes: &repeated_hashes,
    };
    let run = kernel::execute_until_targets(
        provider,
        kernel::MinedBlockRun {
            hardforks,
            external_envs,
            block_ctx,
            evm_env,
            inspector: NoOpInspector,
            fork_block: parent_block.header.number(),
            identity: kernel::BlockIdentity { number, timestamp, hash: block.hash() },
            body: &body,
            body_len: block_tx_order.len(),
            targets: &target_set,
        },
        &mut hook,
    )
    .await;

    // A block that never started reports the same failure for every target it
    // was asked about, classified by what stopped it: a failed fork is an
    // unanswered endpoint question, while a rejected configuration or rejected
    // pre-execution changes are the executor's own verdict on the block.
    let kernel::BlockRun { loop_outcome, finish } = match run {
        Ok(run) => run,
        Err(setup) => {
            let (kind, message) = match setup {
                kernel::SetupError::Fork(e) => (BatchErrorKind::Rpc, e.to_string()),
                kernel::SetupError::Config(e) | kernel::SetupError::PreExecution(e) => {
                    (classify(&e), e.to_string())
                }
            };
            return BlockReplayOutcome::ordered(
                fail_remaining(&targets, entries, kind, &message),
                &job_targets,
                Some(&block_tx_order),
                None,
            );
        }
    };

    // Judged before the harvest consumes the run: the verdict reads the whole
    // block the kernel handed back, or why it could not.
    let (block_report, block_floor) = if verify_block {
        let (report, floor) = verify_executed_block(&block, &chain, &loop_outcome, &finish);
        (Some(report), floor)
    } else {
        (None, None)
    };

    // `entries` already holds any inclusion/membership failure recorded before
    // the block started; the harvested targets are appended to it here.
    harvest_entries(&mut entries, finish, &loop_outcome, &onchain_receipts, verify_receipt, number);

    // Attribute an abort to the exact body position that raised it, then
    // report the remaining unanswered targets before ordering the entries.
    let uncounted_abort =
        attribute_unreported(&mut entries, &loop_outcome, &targets, number, fetched);

    BlockReplayOutcome::ordered(
        entries,
        &job_targets,
        Some(&block_tx_order),
        uncounted_abort.or(block_floor),
    )
    .with_block(block_report)
}

/// Append one entry per target the finished block reports on.
///
/// A target that executed keeps its result line, its receipt verdict and its
/// fixture report. Its fixture is written here, and only when the walk
/// completed; an aborted walk's drafts are reported as discarded. A block that
/// failed to finish leaves every target that executed a failure entry instead,
/// and no fixture is written or replaced.
fn harvest_entries(
    entries: &mut Vec<BatchEntry>,
    finish: kernel::FinishOutcome<Option<DeferredFixture>>,
    loop_outcome: &kernel::LoopOutcome,
    onchain_receipts: &IndexedReceipts,
    verify_receipt: bool,
    number: u64,
) {
    match finish {
        // The whole executed block is judged by the caller.
        kernel::FinishOutcome::Harvested { targets: harvest, whole_block: _ } => {
            for harvested in harvest {
                let target = match harvested {
                    kernel::TargetHarvest::Receipt(target) => target,
                    kernel::TargetHarvest::MissingReceipt { tx_hash, tx_index } => {
                        entries.push(failure_at(
                            tx_hash,
                            Some(tx_index),
                            BatchErrorKind::Execution,
                            format!("No receipt produced for transaction index {tx_index}"),
                        ));
                        continue;
                    }
                };
                // Keep the execution result even when the receipt question went
                // unanswered: the target did replay, so its summary, local
                // receipt, and timing stay on the result line. The verification
                // field carries the failure; the tally counts it as rpc.
                let verification = if verify_receipt {
                    match onchain_receipts.get(&target.tx_index) {
                        Some(Ok(onchain)) => Some(verify::compare(
                            onchain,
                            &ReceiptFacts::from_receipt(&target.receipt),
                        )),
                        Some(Err(message)) => {
                            Some(VerificationOutcome::unavailable(message.clone()))
                        }
                        None => Some(VerificationOutcome::unavailable(
                            "No on-chain receipt was fetched for this transaction",
                        )),
                    }
                } else {
                    None
                };
                // A fixture that could not be written stays on the target's own
                // result line: the target did replay, so its receipt and its
                // verification verdict are still what the run was asked for. The
                // failed dump fails the run through the tally, not by replacing
                // the result with an error entry.
                //
                // Materialize only when the block loop completed cleanly: a
                // mid-block abort after this target built a Ready draft must
                // not publish (or clobber) a fixture for a block that failed.
                // That is the kernel's rule, not this driver's discipline — a
                // draft is only redeemable against the run's clean-run proof,
                // and an aborted run has none to hand out. Keep the execution
                // result; only the fixture field fails, and it inherits the
                // abort's class so a transient RPC abort exits 3.
                let fixture = match loop_outcome {
                    kernel::LoopOutcome::Completed(clean) => {
                        target.draft.redeem(clean).map(materialize_deferred_fixture)
                    }
                    kernel::LoopOutcome::Aborted { error, .. } => {
                        target.draft.peek().as_ref().map(|draft| discarded_fixture(draft, error))
                    }
                };
                entries.push(BatchEntry::Executed(Box::new(ExecutedTx {
                    tx_hash: target.tx_hash,
                    block_number: number,
                    tx_index: target.tx_index,
                    exec_result: target.exec_result,
                    exec_time: target.exec_time,
                    receipt: target.receipt,
                    verification,
                    fixture,
                })));
            }
        }
        // The block itself failed to finish, so no target of it has a receipt
        // and no deferred fixture is written or replaced.
        kernel::FinishOutcome::Failed { error, executed } => {
            let kind = classify(&error);
            let message = error.to_string();
            for (tx_hash, index) in executed {
                entries.push(failure_at(tx_hash, Some(index), kind, message.clone()));
            }
        }
    }
}

/// Append an entry for every active target the run left without one, and
/// return the abort's class when no reported entry carries it.
///
/// After a completed walk such a target was absent from the body it was queued
/// against. After an abort, the target that raised it keeps the abort's own
/// class and every other one is swept up as unanswered; when the aborting
/// transaction is not a reported target, its class is returned so the run's
/// exit still reflects the root cause.
fn attribute_unreported(
    entries: &mut Vec<BatchEntry>,
    loop_outcome: &kernel::LoopOutcome,
    targets: &BTreeMap<usize, B256>,
    number: u64,
    fetched: B256,
) -> Option<BatchErrorKind> {
    let reported: HashSet<usize> = entries.iter().filter_map(BatchEntry::tx_index).collect();
    let unreported = targets.iter().filter(|(index, _)| !reported.contains(index));

    let mut uncounted_abort = None;
    match loop_outcome {
        kernel::LoopOutcome::Completed(_) => {
            // Active targets are already filtered for inclusion agreement; a
            // remaining absence from the body is still an endpoint
            // inconsistency (the target was queued against this block), not a
            // definitive not-found.
            for (index, tx_hash) in unreported {
                let incoherence = Incoherence::AbsentFromBody {
                    number,
                    block_hash: fetched,
                    tx_hash: *tx_hash,
                    claim: MembershipClaim::ResolvedInclusion,
                };
                entries.push(failure_at(
                    *tx_hash,
                    Some(*index),
                    BatchErrorKind::Rpc,
                    incoherence.to_string(),
                ));
            }
        }
        kernel::LoopOutcome::Aborted { error: e, tx_index: aborting } => {
            warn!(block = number, error = %e, "Aborted block replay; skipping its remaining targets");
            let root_kind = classify(e);
            let mut root_on_target = false;
            for (index, tx_hash) in unreported {
                if aborting == index {
                    // The abort is this target's own answer.
                    root_on_target = true;
                    entries.push(failure_at(*tx_hash, Some(*index), root_kind, e.to_string()));
                } else {
                    // The abort belongs to another transaction of the block, so
                    // nothing was established about this target: it went
                    // unanswered rather than being unknown or invalid.
                    entries.push(failure_at(
                        *tx_hash,
                        Some(*index),
                        swept_kind(e),
                        format!("Block replay aborted before this transaction: {e}"),
                    ));
                }
            }
            // When the aborter is not a reported target, no failure entry carries
            // the abort's own class. Tallied separately so the run exit reflects
            // the root cause (e.g. exit 1 for a deterministic non-target abort).
            // Fixture abort-errors on executed targets may also carry the class;
            // double-counting the same class still yields the correct exit.
            if !root_on_target {
                // If finish failed for pending targets that already include the
                // aborter as a Failed entry, the class is already counted.
                let already_counted = entries.iter().any(|entry| match entry {
                    BatchEntry::Failed(tx) => {
                        tx.tx_index == Some(*aborting) && tx.kind == root_kind
                    }
                    BatchEntry::Executed(_) => false,
                });
                // Abort-inherited fixture failures on executed targets already
                // contribute the abort class to the tally.
                let fixture_carries_class = entries.iter().any(|entry| match entry {
                    BatchEntry::Executed(tx) => tx
                        .fixture
                        .as_ref()
                        .is_some_and(|f| f.is_error() && f.error_kind == root_kind),
                    BatchEntry::Failed(_) => false,
                });
                if !already_counted && !fixture_carries_class {
                    uncounted_abort = Some(root_kind);
                }
            }
        }
    }
    uncounted_abort
}

/// Judge a block the kernel ran against its header.
///
/// Only a block whose whole body executed and finished is judged
/// ([`judge_block`]). When the walk aborted or the block could not be finished,
/// the verdict is unavailable and nothing is counted for it: the targets'
/// failure lines carry that cause. A walk that completed and finished without
/// handing back the whole block cannot happen in whole-block mode, whose targets
/// are the whole body; it is reported as an internal error, and the returned
/// class floors the run's exit so it cannot pass as a clean run.
fn verify_executed_block<D>(
    block: &Block<Transaction>,
    chain: &ChainConfig,
    loop_outcome: &kernel::LoopOutcome,
    finish: &kernel::FinishOutcome<D>,
) -> (BlockReport, Option<BatchErrorKind>) {
    let unavailable =
        |message: String| BlockReport::answered(block, BlockVerification::unavailable(message));
    match (loop_outcome, finish) {
        (_, kernel::FinishOutcome::Harvested { whole_block: Some(whole), .. }) => {
            let summary = BlockSummary::of(whole, chain, block.header.timestamp());
            (judge_block(block, &whole.transactions, &summary), None)
        }
        (kernel::LoopOutcome::Aborted { error, .. }, _) => {
            (unavailable(format!("the block body did not execute in full: {error}")), None)
        }
        (_, kernel::FinishOutcome::Failed { error, .. }) => {
            (unavailable(format!("the block could not be finished: {error}")), None)
        }
        (kernel::LoopOutcome::Completed(_), kernel::FinishOutcome::Harvested { .. }) => (
            unavailable(
                "internal error: the replay completed the block body but did not hand back the \
                 whole block"
                    .to_string(),
            ),
            Some(BatchErrorKind::Execution),
        ),
    }
}

/// Judge a block against its header, given the transactions its body served
/// and the execution commitments the replay produced for them.
///
/// The body comes first: a body the header does not commit to is the endpoint
/// contradicting itself ([`coherence::require_committed_body`]), so the verdict
/// goes unanswered (rpc-class). Only for a body the header commits to are the
/// execution outputs compared, where a difference is a mismatch.
fn judge_block(
    block: &Block<Transaction>,
    transactions: &[Bytes],
    summary: &BlockSummary,
) -> BlockReport {
    if let Err(incoherence) = coherence::require_committed_body(
        block.header.number(),
        block.hash(),
        block.header.transactions_root(),
        transactions,
    ) {
        return BlockReport::unanswered(block, incoherence.to_string());
    }
    let verification = header::compare(&block.header, summary);
    if let Some(diff) = &verification.diff {
        warn!(block = block.header.number(), ?diff, "Replayed block does not reproduce its header");
    }
    BlockReport::answered(block, verification)
}

/// The body transactions a `--verify-block` run fetches before executing.
enum ServedBody {
    /// Every listed transaction, each authenticated against its listed hash,
    /// and together they rebuild the header's transactions root.
    Committed(Vec<Transaction>),
    /// Every listed transaction, each authenticated, but the body does not
    /// rebuild the header's transactions root.
    Uncommitted(Incoherence),
    /// The transactions fetched and authenticated before one could not be.
    /// Without the whole body the root cannot be rebuilt, so the block executes
    /// as it would without the check: the kernel looks the rest up itself and
    /// meets the same failure, attributed to the transaction that raised it.
    Prefix(Vec<Transaction>),
}

/// Fetch every transaction `body` lists, authenticate each against its listed
/// hash, and check that the encodings rebuild `block`'s transactions root.
///
/// Fetching stops at the first transaction that cannot be fetched or
/// authenticated; that failure is left for the kernel to meet and report.
async fn fetch_served_body<P>(provider: &P, block: &Block<Transaction>, body: &[B256]) -> ServedBody
where
    P: Provider<op_alloy_network::Optimism>,
{
    let mut transactions = Vec::with_capacity(body.len());
    let mut encoded = Vec::with_capacity(body.len());
    for tx_hash in body {
        let Ok(Some(tx)) = provider.get_transaction_by_hash(*tx_hash).await else {
            return ServedBody::Prefix(transactions);
        };
        let Ok(encoding) = verify::authenticate_transaction(&tx, *tx_hash) else {
            return ServedBody::Prefix(transactions);
        };
        encoded.push(encoding);
        transactions.push(tx);
    }
    match coherence::require_committed_body(
        block.header.number(),
        block.hash(),
        block.header.transactions_root(),
        &encoded,
    ) {
        Ok(()) => ServedBody::Committed(transactions),
        Err(incoherence) => ServedBody::Uncommitted(incoherence),
    }
}

/// Judge a block whose body lists no transaction.
///
/// Nothing executes, so the commitments are those of an empty body
/// ([`BlockSummary::of_empty_body`]). The header is held to the same standard as
/// for an executed block — authenticated (already, when it was fetched), linked
/// to its parent, and committing to the served body — so an authentic header
/// that commits to transactions the listing left out goes unanswered rather
/// than passing.
async fn verify_empty_block<P>(provider: &P, block: &Block<Transaction>) -> BlockReport
where
    P: Provider<op_alloy_network::Optimism>,
{
    let parent = match fetch_block(provider, block.header.number() - 1).await {
        Ok(parent) => parent,
        Err(e) => return BlockReport::unanswered(block, e.to_string()),
    };
    if let Err(incoherence) =
        coherence::require_parent_linkage(parent.hash(), block.header.parent_hash())
    {
        return BlockReport::unanswered(block, incoherence.to_string());
    }
    judge_block(block, &[], &BlockSummary::of_empty_body())
}

impl FixtureDraftHook<'_> {
    /// Prepare a fixture for one successfully executed target against pre-commit state.
    ///
    /// Genuine skips (fidelity mismatch, BLOCKHASH, unsupported transaction shapes)
    /// become a final [`FixtureReport::skipped`] and never fail the run.
    /// An unanswered on-chain receipt (transport, pruned/null, divergent inclusion,
    /// or offline envelope lacking it) becomes a rpc-class fixture error so the run
    /// exits 3 while the target keeps its execution result line.
    /// Database and other construction failures become a fixture error (execution-class).
    /// A successfully built draft is carried as [`DeferredFixture::Ready`] and only
    /// written by [`materialize_deferred_fixture`] after `finish()` succeeds.
    ///
    /// `target.db` must reflect the pre-target-commit state (preceding txs
    /// committed, target not yet), matching the single-transaction dump.
    fn prepare_fixture<DB>(
        &self,
        dump: &FixtureDumpEnv<'_>,
        target: &kernel::TargetExecution<'_, DB>,
    ) -> DeferredFixture
    where
        DB: DatabaseRef,
        DB::Error: core::fmt::Display,
    {
        let accessed_block_hash_count = target.accessed_block_hash_count;
        let exec_result = &target.result_and_state.result;
        let chain_id = self.chain_id;
        let target_tx = target.tx;

        // Fidelity gate needs the on-chain receipt. When the receipt question went
        // unanswered the dump fails as rpc (not a fidelity-gate skip): the run was
        // asked to write a fixture and could not obtain the receipt it needs. Genuine
        // gate skips (BLOCKHASH, unsupported shape, fidelity mismatch) stay skips.
        let facts = match self.onchain_receipts.get(&target.tx_index) {
            Some(Ok(facts)) => facts,
            Some(Err(message)) => {
                return DeferredFixture::Report(FixtureReport::rpc_error(message.clone()));
            }
            None => {
                return DeferredFixture::Report(FixtureReport::rpc_error(
                    "no on-chain receipt was fetched for this transaction",
                ));
            }
        };

        if accessed_block_hash_count > 0 {
            return DeferredFixture::Report(FixtureReport::skipped(format!(
                "transaction reads block hashes (BLOCKHASH): {accessed_block_hash_count} block \
                 hash(es) were accessed and the fixture cannot faithfully reproduce them"
            )));
        }

        // The fidelity gate runs before the transaction's shape is checked, so a
        // replay that diverged is reported as the divergence it is.
        let anchor = fixture::anchor_from_receipt_facts(facts);
        let reproduced = match fixture::check_fidelity(exec_result, &anchor, chain_id) {
            Ok(reproduced) => reproduced,
            Err(reason) => {
                return DeferredFixture::Report(FixtureReport::skipped(format!(
                    "fidelity gate failed: {reason}"
                )));
            }
        };
        let dumpable = match fixture::check_dumpable(target_tx) {
            Ok(dumpable) => dumpable,
            Err(reason) => return DeferredFixture::Report(FixtureReport::skipped(reason)),
        };

        let draft = match fixture::build_draft(
            target.db,
            &target.result_and_state.state,
            chain_id,
            self.executed_spec,
            self.block,
            dumpable,
            fixture::FixtureInputs {
                mega_env: dump.mega_env.clone(),
                result: exec_result,
                reproduced,
                repeated_index: self
                    .repeated_hashes
                    .contains(&target.tx_hash)
                    .then_some(target.tx_index),
            },
        ) {
            Ok(draft) => draft,
            Err(e) => return DeferredFixture::Report(fixture_report_from_build_err(e)),
        };

        let path = dump.dir.join(draft.file_name());
        // Fast-path courtesy: refuse overwrite before carrying a ready draft so the
        // harvest path never confuses a finish failure with an overwrite refusal.
        // Correctness against a concurrent creator is still enforced at materialize
        // time via noclobber persist.
        if path.exists() && !dump.overwrite {
            return DeferredFixture::Report(FixtureReport::error(format!(
                "fixture already exists at {} (pass --overwrite to replace)",
                path.display()
            )));
        }

        DeferredFixture::Ready { draft: Box::new(draft), path, overwrite: dump.overwrite }
    }
}

/// Finalize a deferred fixture after the block `finish()` succeeded.
///
/// Ready drafts are self-validated and written here. Pre-decided reports pass
/// through unchanged. On finish failure the caller drops the deferred value
/// without calling this, so no file is written or replaced.
fn materialize_deferred_fixture(deferred: DeferredFixture) -> FixtureReport {
    match deferred {
        DeferredFixture::Report(report) => report,
        DeferredFixture::Ready { draft, path, overwrite } => {
            match fixture::finalize_and_write(*draft, &path, overwrite) {
                Ok(()) => {
                    info!(path = %path.display(), "Wrote self-validating fixture");
                    FixtureReport::written(&path)
                }
                Err(e) => {
                    let message = e.to_string();
                    // Noclobber / prep-time refusal already carry the full
                    // "already exists … --overwrite" text; do not wrap them.
                    if message.contains("already exists") {
                        FixtureReport::error(message)
                    } else {
                        FixtureReport::error(format!("fixture write failed: {message}"))
                    }
                }
            }
        }
    }
}

/// Report a deferred fixture the block aborted on before it could be written.
///
/// The kernel hands an aborted run's drafts back for reading only, which is
/// exactly what this needs: a pre-decided report is what it always was, and a
/// draft that was ready to write becomes a failure naming the file that was not
/// created, classified as the abort that prevented it.
fn discarded_fixture(deferred: &DeferredFixture, abort: &ReplayError) -> FixtureReport {
    match deferred {
        DeferredFixture::Report(report) => report.clone(),
        DeferredFixture::Ready { path, .. } => FixtureReport::abort_error(
            format!(
                "fixture not written: block aborted before a clean finish \
                 (draft for {} was discarded): {abort}",
                path.display()
            ),
            classify(abort),
        ),
    }
}

/// Classify a [`fixture::build_draft`] error as a skip (unsupported shape) or a
/// fixture construction error (database / other failures).
///
/// Unsupported shapes are expected in whole-block sweeps and must not fail the
/// run. Endpoint/DB failures during construction mean the requested artifact
/// could not be produced and fail the run as an execution-class fixture error.
/// The builder decides which is which at the point it knows, so rewording any of
/// its messages cannot silently reclassify a sweep.
fn fixture_report_from_build_err(err: fixture::FixtureBuildError) -> FixtureReport {
    match err {
        fixture::FixtureBuildError::Unsupported(reason) => FixtureReport::skipped(reason),
        fixture::FixtureBuildError::Construction(err) => {
            FixtureReport::error(format!("fixture construction failed: {err}"))
        }
    }
}

/// A receipt verdict input or an unanswered receipt question at each target index.
type IndexedReceipts = BTreeMap<usize, std::result::Result<ReceiptFacts, String>>;

/// Fetch receipts once for a whole-block job, or resolve hash targets individually.
async fn fetch_target_receipts<P>(
    provider: &P,
    targets: &BTreeMap<usize, B256>,
    block: &Block<Transaction>,
    body: &[B256],
    repeated_hashes: &HashSet<B256>,
    whole_block: bool,
) -> IndexedReceipts
where
    P: Provider<op_alloy_network::Optimism>,
{
    if whole_block {
        let number = block.header.number();
        // Decode the list after the call so a malformed list is rejected as receipt data.
        let response = provider
            .client()
            .request::<_, Option<Box<RawValue>>>("eth_getBlockReceipts", (BlockId::number(number),))
            .await;
        let fetched = match response {
            Ok(Some(raw)) => Ok(raw),
            Ok(None) => {
                Err(format!("eth_getBlockReceipts returned no receipts for block {number}"))
            }
            Err(error) => Err(format!("eth_getBlockReceipts failed for block {number}: {error}")),
        };
        let receipts = match fetched {
            Ok(raw) => serde_json::from_str(raw.get())
                .map_err(|error| {
                    ReplayError::RpcError(format!(
                        "Invalid eth_getBlockReceipts result for block {number}: {error}"
                    ))
                })
                .and_then(|receipts| admit_block_receipts(block, body, receipts)),
            Err(reason) if repeated_hashes.is_empty() => {
                debug!(block = number, %reason, "Falling back to receipts by hash");
                let mut receipts =
                    fetch_receipts_by_hash(provider, targets, block, repeated_hashes).await;
                for error in receipts.values_mut().filter_map(|receipt| receipt.as_mut().err()) {
                    error.push('\n');
                    error.push_str(&reason);
                }
                return receipts;
            }
            Err(reason) => Err(ReplayError::RpcError(reason)),
        };
        return receipts.unwrap_or_else(|error| {
            let message = receipt_error_message(error);
            warn!(block = number, %message, "Could not verify the block's on-chain receipts");
            targets.keys().map(|&index| (index, Err(message.clone()))).collect()
        });
    }

    fetch_receipts_by_hash(provider, targets, block, repeated_hashes).await
}

/// Match the served receipts to body positions and authenticate the resulting list.
fn admit_block_receipts(
    block: &Block<Transaction>,
    body: &[B256],
    mut receipts: Vec<OpTransactionReceipt>,
) -> Result<IndexedReceipts> {
    let number = block.header.number();
    if receipts.len() != body.len() {
        return Err(ReplayError::RpcError(format!(
            "eth_getBlockReceipts returned {} receipts for block {number}, whose body lists {} transactions",
            receipts.len(),
            body.len(),
        )));
    }

    receipts.sort_unstable_by_key(|receipt| receipt.inner.transaction_index);
    let block_hash = block.hash();
    let mut ordered = Vec::with_capacity(body.len());
    let mut facts = BTreeMap::new();
    for (index, (&hash, receipt)) in body.iter().zip(&receipts).enumerate() {
        verify::validate_block_receipt(receipt, hash, block_hash, index)?;
        ordered.push((hash, verify::consensus_receipt(receipt), receipt.inner.gas_used));
        facts.insert(index, Ok(ReceiptFacts::from_onchain(receipt)));
    }
    authenticate_whole_body(number, block_hash, block.header.receipts_root(), &ordered)
        .map_err(|incoherence| ReplayError::RpcError(incoherence.to_string()))?;
    Ok(facts)
}

/// Fetch the receipts of hash targets and authenticate them as a set if they cover the body.
async fn fetch_receipts_by_hash<P>(
    provider: &P,
    targets: &BTreeMap<usize, B256>,
    block: &Block<Transaction>,
    repeated_hashes: &HashSet<B256>,
) -> IndexedReceipts
where
    P: Provider<op_alloy_network::Optimism>,
{
    let block_hash = block.hash();
    let mut receipts = BTreeMap::new();
    let mut ordered = Vec::with_capacity(targets.len());
    for (&index, &hash) in targets {
        let repeated_index = repeated_hashes.contains(&hash).then_some(index);
        let fetched = match verify::ReceiptEvidence::admit(
            provider,
            hash,
            block_hash,
            repeated_index,
        )
        .await
        {
            Ok(evidence) => {
                let receipt = evidence.receipt();
                ordered.push((hash, verify::consensus_receipt(receipt), receipt.inner.gas_used));
                Ok(ReceiptFacts::from_onchain(receipt))
            }
            Err(error) => Err(receipt_error_message(error)),
        };
        if let Err(message) = &fetched {
            warn!(tx_hash = %hash, %message, "Could not fetch the on-chain receipt");
        }
        receipts.insert(index, fetched);
    }

    if ordered.len() == block.transactions.len() {
        let number = block.header.number();
        if let Err(incoherence) =
            authenticate_whole_body(number, block_hash, block.header.receipts_root(), &ordered)
        {
            let message = incoherence.to_string();
            warn!(block = number, %message, "On-chain receipts do not authenticate against the block");
            for fetched in receipts.values_mut() {
                *fetched = Err(message.clone());
            }
        }
    }
    receipts
}

/// Use the receipt failure's message directly because the report already carries the RPC class.
fn receipt_error_message(error: ReplayError) -> String {
    match error {
        ReplayError::RpcError(message) => message,
        other => other.to_string(),
    }
}

/// One admitted receipt of a whole body: its transaction, its consensus
/// receipt, and the `gasUsed` the endpoint served beside it.
type BodyReceipt = (B256, OpReceiptEnvelope, u64);

/// Authenticate the receipts served for a whole body, given in body order:
/// their consensus receipts must rebuild the header's receipts root
/// ([`coherence::require_committed_receipts`]), and each served `gasUsed`,
/// which that root does not cover, must be its share of the committed
/// cumulative gas ([`coherence::require_receipt_gas`]).
fn authenticate_whole_body(
    number: u64,
    block_hash: B256,
    receipts_root: B256,
    ordered: &[BodyReceipt],
) -> std::result::Result<(), Incoherence> {
    let envelopes: Vec<OpReceiptEnvelope> =
        ordered.iter().map(|(_, envelope, _)| envelope.clone()).collect();
    coherence::require_committed_receipts(number, block_hash, receipts_root, &envelopes)?;
    let served_gas: Vec<(B256, u64, u64)> = ordered
        .iter()
        .map(|(hash, envelope, gas_used)| (*hash, *gas_used, envelope.cumulative_gas_used()))
        .collect();
    coherence::require_receipt_gas(number, block_hash, &served_gas)
}

/// Fetch a block by number, using the same call shape as the single-transaction path.
///
/// Every block this driver executes against — the replayed block and the parent
/// it forks from — is fetched here, so the served header is authenticated here
/// too: a header that does not hash to the hash it was served under, or that
/// claims a height other than the one asked for, is rejected before any guard
/// consumes that hash and before the block environment is built from its fields.
/// The checks are local, so they issue no additional request.
async fn fetch_block<P>(provider: &P, number: u64) -> Result<Block<Transaction>>
where
    P: Provider<op_alloy_network::Optimism>,
{
    let block = provider
        .get_block_by_number(number.into())
        .await
        .map_err(|e| ReplayError::RpcError(format!("RPC transport error: {e}")))?
        .ok_or(ReplayError::BlockNotFound(number))?;
    coherence::authenticate_block_header(&block.header, number)
        .map_err(|incoherence| ReplayError::RpcError(incoherence.to_string()))?;
    Ok(block)
}

/// Map an error raised while replaying a block onto the kind reported for the
/// target the error is about.
///
/// This is a per-target reporting classification, not an exit-code decision:
/// the kinds are tallied across the run and [`ExitCode`] resolves the process
/// exit from those tallies, staying the single authority on what each class
/// exits with. Nothing here re-derives that judgment. The one arm where the
/// class is not visible in the variant — a block error whose real cause is a
/// failed state read, buried in the executor's error or stringified into a
/// validation message — asks [`ExitCode::from_evme_error`] rather than
/// re-implementing its unwrapping, so the two can never drift apart. Classify a
/// new error variant the same way: by delegating, never by copying the
/// authority's rules.
fn classify(err: &ReplayError) -> BatchErrorKind {
    match err {
        ReplayError::TransactionNotFound(_) => BatchErrorKind::NotFound,
        ReplayError::RpcError(_) |
        ReplayError::RpcTransportError(_) |
        ReplayError::BlockBodyTransactionNull(_) |
        ReplayError::BlockBodyTransactionFetch { .. } => BatchErrorKind::Rpc,
        // A block error the EVM raised because a state read failed is that
        // read's failure: the same classification the run-level exit code uses.
        ReplayError::BlockExecutionError(_)
            if ExitCode::from_evme_error(err) == ExitCode::RpcFailure =>
        {
            BatchErrorKind::Rpc
        }
        _ => BatchErrorKind::Execution,
    }
}

/// The kind reported for a target swept up by an abort caused elsewhere:
/// always `rpc`, whatever class the abort itself had.
///
/// The abort says nothing about this target: whatever class caused the block to
/// stop (unknown hash, RPC failure, executor/setup error on another
/// transaction), a non-aborting swept target is unanswered (`rpc`). Only the
/// transaction that caused the abort keeps its own classified kind (when it is
/// a reported target); otherwise the run tallies the abort class separately so
/// the exit code still reflects the root cause.
///
/// The abort's cause is therefore a parameter this function deliberately does
/// not read — hence the underscore. It stays in the signature so the decision is
/// stated where the cause is in hand: a change that wants to classify swept
/// targets by cause has to argue against the rule above rather than silently
/// add a parameter.
fn swept_kind(_abort_cause: &ReplayError) -> BatchErrorKind {
    BatchErrorKind::Rpc
}

/// Adapt a shared coherence verdict to this target's failure record.
///
/// An incoherent answer is the endpoint contradicting itself (a reorg in
/// progress, or a load-balanced endpoint serving divergent views), so nothing
/// definitive was established about the target: it stays unanswered (`rpc`),
/// with the verdict's own wording as its message.
fn incoherent_endpoint(tx_hash: B256, incoherence: &Incoherence) -> FailedTx {
    FailedTx {
        tx_hash,
        tx_index: None,
        kind: BatchErrorKind::Rpc,
        message: incoherence.to_string(),
    }
}

/// Build a failure entry.
fn failure(tx_hash: B256, kind: BatchErrorKind, message: String) -> BatchEntry {
    failure_at(tx_hash, None, kind, message)
}

fn failure_at(
    tx_hash: B256,
    tx_index: Option<usize>,
    kind: BatchErrorKind,
    message: String,
) -> BatchEntry {
    BatchEntry::Failed(FailedTx { tx_hash, tx_index, kind, message })
}

/// Report the same failure for every target of a block that never started.
fn fail_all(
    targets: impl IntoIterator<Item = B256>,
    kind: BatchErrorKind,
    message: &str,
) -> Vec<BatchEntry> {
    targets.into_iter().map(|hash| failure(hash, kind, message.to_string())).collect()
}

/// Append the same failure for every remaining target, keeping any entries
/// already recorded (for example inclusion mismatches decided earlier).
fn fail_remaining(
    targets: &BTreeMap<usize, B256>,
    mut entries: Vec<BatchEntry>,
    kind: BatchErrorKind,
    message: &str,
) -> Vec<BatchEntry> {
    entries.extend(
        targets
            .iter()
            .map(|(&index, &hash)| failure_at(hash, Some(index), kind, message.to_string())),
    );
    entries
}

/// Write one entry to stdout: a compact NDJSON line, or the human-readable
/// summary used by the single-transaction path.
fn emit(entry: &BatchEntry, json: bool, repeated_block: Option<u64>) {
    if json {
        let line = match entry {
            BatchEntry::Executed(tx) => {
                let mut summary = ExecutionSummary::of_transaction(
                    &tx.exec_result,
                    tx.receipt.contract_address,
                    Some(&tx.receipt),
                );
                summary.verification = tx.verification.as_ref().map(|verification| {
                    serde_json::to_value(verification).expect("failed to serialize verification")
                });
                serde_json::to_string(&BatchResultLine {
                    tx_hash: tx.tx_hash,
                    block_number: tx.block_number,
                    tx_index: tx.tx_index,
                    summary: &summary,
                    fixture: tx.fixture.as_ref(),
                })
            }
            BatchEntry::Failed(tx) => serde_json::to_string(&BatchErrorLine {
                tx_hash: tx.tx_hash,
                block_number: repeated_block.filter(|_| tx.tx_index.is_some()),
                tx_index: repeated_block.and(tx.tx_index),
                error: BatchErrorBody { kind: tx.kind.as_str(), message: &tx.message },
            }),
        };
        println!("{}", line.expect("failed to serialize output"));
        return;
    }

    match entry {
        BatchEntry::Executed(tx) => {
            println!();
            println!(
                "=== Transaction {} (block {}, index {}) ===",
                tx.tx_hash, tx.block_number, tx.tx_index
            );
            let notes: Vec<String> = tx
                .verification
                .iter()
                .map(|verification| verification.verdict_line())
                .chain(tx.fixture.iter().map(FixtureReport::human_line))
                .collect();
            print_transaction_report(
                &tx.exec_result,
                tx.receipt.contract_address,
                tx.exec_time,
                Some(&tx.receipt),
                &notes,
            );
        }
        BatchEntry::Failed(tx) => {
            println!();
            if let Some((number, index)) = repeated_block.zip(tx.tx_index) {
                println!("=== Transaction {} (block {number}, index {index}) ===", tx.tx_hash);
            } else {
                println!("=== Transaction {} ===", tx.tx_hash);
            }
            println!("Error ({}): {}", tx.kind.as_str(), tx.message);
        }
    }
}

/// Write one block's verdict to stdout, after the block's target entries.
fn emit_block(report: &BlockReport, json: bool) {
    if json {
        let line = serde_json::to_string(&BatchBlockLine {
            block_number: report.number,
            block_hash: report.hash,
            block_verification: &report.verification,
        });
        println!("{}", line.expect("failed to serialize output"));
        return;
    }
    println!();
    println!("=== Block {} ({}) ===", report.number, report.hash);
    println!("{}", report.verification.verdict_line());
}

/// Parse the newline-separated transaction hash list behind `--tx-file`.
///
/// Blank lines and `#`-prefixed comment lines are ignored. Duplicates are
/// dropped, keeping the first occurrence.
pub(super) fn parse_tx_hash_list(contents: &str) -> Result<Vec<B256>> {
    let mut hashes = Vec::new();
    let mut seen = HashSet::new();

    for (index, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_number = index + 1;
        let hash = B256::from_str(line).map_err(|e| {
            ReplayError::InvalidInput(format!(
                "invalid transaction hash on line {line_number}: '{line}' ({e})"
            ))
        })?;
        if seen.insert(hash) {
            hashes.push(hash);
        } else {
            warn!(
                tx_hash = %hash,
                line = line_number,
                "Duplicate transaction hash in --tx-file; replaying it once",
            );
        }
    }

    Ok(hashes)
}

/// `clap` value parser for `--block`, accepting decimal or `0x`-prefixed hex.
pub(super) fn parse_block_number(value: &str) -> std::result::Result<u64, String> {
    let trimmed = value.trim();
    match trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16)
            .map_err(|e| format!("invalid hex block number '{value}': {e}")),
        None => trimmed.parse::<u64>().map_err(|e| format!("invalid block number '{value}': {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExitCode;

    const HASH_A: &str = "0xde3d56dc739484166b8af1bea757bf7e3e9a4b9a0fb62d722703345570dfc1d6";
    const HASH_B: &str = "0x323ddc8e67dfc134284d78c65f3c1dc7ff45ba1db02eeaf62e211ae3253478ef";

    /// A verification verdict as a run would have reported it.
    fn verdict(matched: bool) -> VerificationOutcome {
        VerificationOutcome::compared((!matched).then(|| verify::VerificationDiff {
            gas_used: Some(verify::Mismatch { onchain: 1, replay: 2 }),
            ..Default::default()
        }))
    }

    /// Build a tally from the outcomes a run would have reported: `failures`
    /// error entries, plus `replayed` verified result lines of which
    /// `mismatched` diverged from their receipt.
    fn tally(failures: &[BatchErrorKind], replayed: usize, mismatched: usize) -> BatchTally {
        let mut tally = BatchTally::default();
        for kind in failures {
            tally.record(&failure(B256::ZERO, *kind, String::new()));
        }
        for index in 0..replayed {
            tally.record_executed(Some(&verdict(index >= mismatched)), None);
        }
        tally
    }

    /// The exit code a batch run with these outcomes ends with.
    fn exit_code(failures: &[BatchErrorKind], replayed: usize, mismatched: usize) -> ExitCode {
        tally(failures, replayed, mismatched)
            .into_error()
            .map_or(ExitCode::Success, |err| ExitCode::from_evme_error(&err))
    }

    /// A clean run has nothing to report and exits 0.
    #[test]
    fn test_batch_tally_clean_run_has_no_error() {
        assert!(tally(&[], 3, 0).into_error().is_none());
        assert_eq!(exit_code(&[], 3, 0), ExitCode::Success);
    }

    /// Mixed failures are ranked by class: an execution failure outranks the
    /// rest, an RPC failure outranks a mismatch.
    #[test]
    fn test_batch_tally_failure_precedence() {
        use BatchErrorKind::{Execution, NotFound, Pending, Rpc};

        assert_eq!(exit_code(&[Execution, Rpc], 1, 1), ExitCode::ExecutionError);
        assert_eq!(exit_code(&[Rpc, Rpc], 1, 1), ExitCode::RpcFailure);
        assert_eq!(exit_code(&[], 2, 1), ExitCode::VerificationMismatch);
        // A definitive answer about a target is an execution-class failure.
        assert_eq!(exit_code(&[NotFound], 1, 0), ExitCode::ExecutionError);
        assert_eq!(exit_code(&[Pending], 1, 0), ExitCode::ExecutionError);
    }

    /// The aggregate error carries the counts by class, not a formatted string
    /// the exit mapping would have to parse.
    #[test]
    fn test_batch_tally_aggregate_carries_counts() {
        use BatchErrorKind::{Execution, NotFound, Rpc};

        let err = tally(&[Execution, NotFound, Rpc], 2, 1).into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("infrastructure failures must aggregate: {err:?}");
        };
        assert_eq!(
            counts,
            BatchFailureCounts {
                execution: 2,
                rpc: 1,
                mismatched: 1,
                total: 5,
                ..Default::default()
            }
        );
        assert!(
            counts.to_string().contains("3 of 5 target transaction(s) failed"),
            "unexpected message: {counts}"
        );
    }

    /// A target whose fixture could not be written keeps its result line and
    /// its verdict, and still fails the run as an execution-class failure —
    /// including when that same target diverged from its on-chain receipt.
    #[test]
    fn test_batch_tally_counts_a_fixture_failure_and_its_mismatch() {
        let mut tally = BatchTally::default();
        tally.record_executed(Some(&verdict(false)), Some(&FixtureReport::error("disk full")));

        assert_eq!(tally.replayed, 1, "the target replayed");
        assert_eq!(tally.verified, 1, "the target was verified");
        assert_eq!(tally.counts.mismatched, 1, "its divergence is counted");
        assert_eq!(tally.counts.execution, 1, "its failed fixture is counted");

        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("a failed fixture must fail the run: {err:?}");
        };
        assert_eq!(
            counts,
            BatchFailureCounts {
                execution: 1,
                rpc: 0,
                mismatched: 1,
                total: 1,
                ..Default::default()
            }
        );
        assert_eq!(ExitCode::from_batch_failures(&counts), ExitCode::ExecutionError);
    }

    /// A written or skipped fixture is not a failure.
    #[test]
    fn test_batch_tally_ignores_written_and_skipped_fixtures() {
        let mut tally = BatchTally::default();
        tally.record_executed(None, Some(&FixtureReport::written(Path::new("/tmp/tx.json"))));
        tally.record_executed(None, Some(&FixtureReport::skipped("fidelity gate failed")));

        assert_eq!(tally.counts.execution, 0);
        assert!(tally.into_error().is_none(), "fixture skips never fail the run");
    }

    /// Every non-aborting swept target is unanswered (`rpc`), even when the
    /// abort itself is an execution-class failure of another transaction.
    ///
    /// The abort's own class is tallied separately when the aborter is not a
    /// target (`record_uncounted_abort`); swept entries stay `rpc`.
    #[test]
    fn test_swept_kind_always_rpc_regardless_of_abort_class() {
        // Unknown hash: already unanswered for the cause, and for swept peers.
        assert_eq!(swept_kind(&ReplayError::TransactionNotFound(B256::ZERO)), BatchErrorKind::Rpc);
        // Transport/RPC failure.
        assert_eq!(swept_kind(&ReplayError::RpcError("endpoint down".into())), BatchErrorKind::Rpc);
        // Block-body null is rpc-class for the aborting target and for sweeps.
        assert_eq!(
            swept_kind(&ReplayError::BlockBodyTransactionNull(B256::ZERO)),
            BatchErrorKind::Rpc
        );
        // Execution-class aborts (other, setup, internal) must not blame swept targets.
        assert_eq!(
            swept_kind(&ReplayError::Other("executor setup failed".into())),
            BatchErrorKind::Rpc
        );
        assert_eq!(
            swept_kind(&ReplayError::InvalidInput("bad hardfork schedule".into())),
            BatchErrorKind::Rpc
        );
        // classify itself still distinguishes execution for the aborting target.
        assert_eq!(
            classify(&ReplayError::Other("executor setup failed".into())),
            BatchErrorKind::Execution
        );
    }

    /// A block-body hash resolving to null is an RPC inconsistency, and its
    /// message names the vanished transaction the abort is attributed to.
    #[test]
    fn test_block_body_transaction_null_classifies_as_rpc_and_names_the_hash() {
        let hash = B256::repeat_byte(0xab);
        let err = ReplayError::BlockBodyTransactionNull(hash);
        assert_eq!(classify(&err), BatchErrorKind::Rpc);
        let message = err.to_string();
        assert!(
            message.contains(&hash.to_string()) || message.contains(&format!("{hash:#x}")),
            "unexpected message: {message}"
        );
        // Contrasts with the user-supplied unknown-hash definitive answer.
        assert_eq!(classify(&ReplayError::TransactionNotFound(hash)), BatchErrorKind::NotFound);
    }

    /// A block-body fetch failure (transport / cache miss) is rpc-class and
    /// names the hash, matching the null-answer pattern.
    #[test]
    fn test_block_body_transaction_fetch_classifies_as_rpc_and_names_the_hash() {
        let hash = B256::repeat_byte(0xcd);
        let err = ReplayError::BlockBodyTransactionFetch {
            tx_hash: hash,
            message: "cache miss in offline replay file".into(),
        };
        assert_eq!(classify(&err), BatchErrorKind::Rpc);
        let message = err.to_string();
        assert!(message.contains(&hash.to_string()) || message.contains(&format!("{hash:#x}")));
        assert!(message.contains("fetching it failed"), "unexpected message: {message}");
        assert!(message.contains("cache miss"), "unexpected message: {message}");
    }

    /// An uncounted non-target abort floors the exit class without a synthetic
    /// reported entry and without inflating per-target failure totals.
    #[test]
    fn test_batch_tally_uncounted_abort_drives_exit_class() {
        let mut tally = BatchTally::default();
        // Two targets swept as unanswered behind a non-target execution abort.
        tally.record(&failure(B256::repeat_byte(0x01), BatchErrorKind::Rpc, "swept".into()));
        tally.record(&failure(B256::repeat_byte(0x02), BatchErrorKind::Rpc, "swept".into()));
        tally.record_uncounted_abort(BatchErrorKind::Execution);

        assert_eq!(tally.reported, 2, "uncounted abort is not a reported target");
        assert_eq!(tally.counts.rpc, 2, "target counters stay per-target");
        assert_eq!(tally.counts.execution, 0, "abort must not inflate execution count");
        assert_eq!(tally.exit_floor, BatchExitFloor::Execution);
        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("expected batch failure: {err:?}");
        };
        assert_eq!(
            counts.to_string(),
            "2 of 2 target transaction(s) failed (0 execution, 2 rpc)",
            "aggregate message must stay truthful about targets"
        );
        assert_eq!(ExitCode::from_batch_failures(&counts), ExitCode::ExecutionError);
    }

    /// One unanswered receipt with both `--verify-receipt` and
    /// `--dump-fixture-dir` counts as a single rpc failure, while both result
    /// fields remain present on the executed entry.
    #[test]
    fn test_batch_tally_shared_receipt_failure_counted_once() {
        let mut tally = BatchTally::default();
        tally.record_executed(
            Some(&VerificationOutcome::unavailable("receipt pruned")),
            Some(&FixtureReport::rpc_error("no on-chain receipt was fetched for this transaction")),
        );

        assert_eq!(tally.reported, 1);
        assert_eq!(tally.replayed, 1);
        assert_eq!(tally.verified, 0);
        assert_eq!(tally.counts.rpc, 1, "shared receipt failure is one rpc count");
        assert_eq!(tally.counts.execution, 0);
        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("expected batch failure: {err:?}");
        };
        assert_eq!(counts.to_string(), "1 of 1 target transaction(s) failed (0 execution, 1 rpc)");
        assert_eq!(ExitCode::from_batch_failures(&counts), ExitCode::RpcFailure);
    }

    /// Independent findings on the same target still both count: a receipt
    /// mismatch plus a fixture write failure is not a shared root cause.
    #[test]
    fn test_batch_tally_mismatch_and_fixture_error_are_independent() {
        let mut tally = BatchTally::default();
        tally.record_executed(Some(&verdict(false)), Some(&FixtureReport::error("disk full")));

        assert_eq!(tally.counts.mismatched, 1);
        assert_eq!(tally.counts.execution, 1);
        assert_eq!(tally.counts.rpc, 0);
    }

    /// Documented stream order: body-index first, then absent targets last in
    /// job input order — independent of the order entries were collected.
    #[test]
    fn test_order_block_entries_body_index_before_absent_last() {
        let early = B256::repeat_byte(0x11);
        let mid = B256::repeat_byte(0x22);
        let late_absent = B256::repeat_byte(0x33);
        let job_targets = vec![
            JobTarget { hash: late_absent, inclusion_hash: Some(B256::ZERO), tx_index: None },
            JobTarget { hash: early, inclusion_hash: Some(B256::ZERO), tx_index: None },
            JobTarget { hash: mid, inclusion_hash: Some(B256::ZERO), tx_index: None },
        ];
        // Collected in the buggy pre-execution-first order: absent then results.
        let entries = vec![
            failure(late_absent, BatchErrorKind::Rpc, "inclusion".into()),
            failure(mid, BatchErrorKind::Rpc, "swept".into()),
            failure(early, BatchErrorKind::Rpc, "swept".into()),
        ];
        let body = [early, mid, B256::repeat_byte(0x99)];
        let ordered = order_block_entries(entries, &job_targets, Some(&body));
        let hashes: Vec<B256> = ordered.iter().map(BatchEntry::tx_hash).collect();
        assert_eq!(
            hashes,
            vec![early, mid, late_absent],
            "body order first, absent last: {hashes:?}"
        );
    }

    /// A fixture discarded after a transport abort counts as rpc, not execution,
    /// so the run exit matches the abort class.
    #[test]
    fn test_batch_tally_abort_inherited_fixture_error_is_rpc_class() {
        let mut tally = BatchTally::default();
        tally.record_executed(
            None,
            Some(&FixtureReport::abort_error(
                "fixture not written: block aborted: transport",
                BatchErrorKind::Rpc,
            )),
        );

        assert_eq!(tally.replayed, 1);
        assert_eq!(tally.counts.rpc, 1);
        assert_eq!(tally.counts.execution, 0);
        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("expected batch failure: {err:?}");
        };
        assert_eq!(ExitCode::from_batch_failures(&counts), ExitCode::RpcFailure);
    }

    /// An unanswered receipt for `--verify-receipt` keeps the target as
    /// replayed, counts as rpc (not mismatched), and is not "verified".
    #[test]
    fn test_batch_tally_verification_unavailable_is_rpc_and_still_replayed() {
        let mut tally = BatchTally::default();
        tally.record_executed(Some(&VerificationOutcome::unavailable("receipt pruned")), None);

        assert_eq!(tally.replayed, 1, "the target still replayed");
        assert_eq!(tally.verified, 0, "no comparison ran");
        assert_eq!(tally.counts.mismatched, 0, "unverified is not a mismatch");
        assert_eq!(tally.counts.rpc, 1);
        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("expected batch failure: {err:?}");
        };
        assert_eq!(ExitCode::from_batch_failures(&counts), ExitCode::RpcFailure);
    }

    /// An unanswered receipt for `--dump-fixture-dir` is a rpc-class fixture
    /// error, not a skip that exits 0.
    #[test]
    fn test_batch_tally_fixture_receipt_unavailable_is_rpc_class() {
        let mut tally = BatchTally::default();
        tally.record_executed(
            None,
            Some(&FixtureReport::rpc_error("no on-chain receipt was fetched for this transaction")),
        );

        assert_eq!(tally.replayed, 1);
        assert_eq!(tally.counts.rpc, 1);
        assert_eq!(tally.counts.execution, 0);
        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = err else {
            panic!("expected batch failure: {err:?}");
        };
        assert_eq!(ExitCode::from_batch_failures(&counts), ExitCode::RpcFailure);
    }

    /// A whole body's receipt with the given cumulative gas, as a block commits
    /// to it, beside the `gasUsed` the endpoint served for it.
    fn body_receipt(byte: u8, cumulative_gas_used: u64, served_gas_used: u64) -> BodyReceipt {
        let receipt = alloy_consensus::Receipt {
            status: alloy_consensus::Eip658Value::Eip658(true),
            cumulative_gas_used,
            logs: vec![],
        };
        (B256::repeat_byte(byte), OpReceiptEnvelope::Eip1559(receipt.with_bloom()), served_gas_used)
    }

    /// The root the header would commit to for these receipts.
    fn committed_root(receipts: &[BodyReceipt]) -> B256 {
        let envelopes: Vec<OpReceiptEnvelope> =
            receipts.iter().map(|(_, envelope, _)| envelope.clone()).collect();
        header::receipts_root(&envelopes)
    }

    /// An honest whole body authenticates: its receipts rebuild the root and
    /// every served `gasUsed` is its rise in cumulative gas.
    #[test]
    fn test_authenticate_whole_body_accepts_an_honest_body() {
        let body = [body_receipt(1, 40_000, 40_000), body_receipt(2, 61_000, 21_000)];

        assert_eq!(authenticate_whole_body(7, B256::ZERO, committed_root(&body), &body), Ok(()));
    }

    /// A served `gasUsed` the receipts root does not cover is still checked, and
    /// named at the receipt that carries it.
    #[test]
    fn test_authenticate_whole_body_rejects_a_forged_gas_used() {
        let body = [body_receipt(1, 40_000, 40_000), body_receipt(2, 61_000, 1)];

        assert!(matches!(
            authenticate_whole_body(7, B256::ZERO, committed_root(&body), &body),
            Err(Incoherence::InconsistentReceiptGas { tx_hash, served: 1, .. })
                if tx_hash == B256::repeat_byte(2)
        ));
    }

    /// The receipts root is checked first: a set the header does not commit to
    /// is reported as such, whatever its `gasUsed` fields say.
    #[test]
    fn test_authenticate_whole_body_checks_the_root_first() {
        let committed = [body_receipt(1, 40_000, 40_000), body_receipt(2, 61_000, 21_000)];
        let served = [body_receipt(1, 40_000, 40_000), body_receipt(2, 62_000, 1)];

        assert!(matches!(
            authenticate_whole_body(7, B256::ZERO, committed_root(&committed), &served),
            Err(Incoherence::UncommittedReceipts { .. })
        ));
    }

    /// A run whose only finding is divergence fails as the mismatch it is.
    #[test]
    fn test_batch_tally_mismatch_only_reports_the_verification_error() {
        let err = tally(&[], 4, 2).into_error().expect("run failed");
        assert!(
            matches!(
                err,
                ReplayError::VerificationMismatch(counts)
                    if counts == VerificationCounts::receipts(2, 4)
            ),
            "unexpected error: {err:?}"
        );
    }

    /// A block verdict as a run would have reported it.
    fn block_verdict(matched: bool) -> BlockReport {
        let diff = header::BlockDiff {
            gas_used: Some(verify::Mismatch { onchain: 1, replay: 2 }),
            ..Default::default()
        };
        block_report(BlockVerification::compared((!matched).then_some(diff)), false)
    }

    /// A block report carrying `verification`.
    fn block_report(verification: BlockVerification, unanswered: bool) -> BlockReport {
        BlockReport { number: 1, hash: B256::ZERO, verification, unanswered }
    }

    /// A block that did not reproduce its header is a divergence: alone it
    /// fails the run as a block-only mismatch (exit 2).
    #[test]
    fn test_batch_tally_block_mismatch_alone_exits_two() {
        let mut tally = tally(&[], 3, 0);
        tally.record_block(&block_verdict(false));

        assert_eq!(tally.blocks_verified, 1);
        assert_eq!(tally.counts.blocks_mismatched, 1);
        let err = tally.into_error().expect("run failed");
        assert_eq!(ExitCode::from_evme_error(&err), ExitCode::VerificationMismatch);
        assert_eq!(
            err.to_string(),
            "Block verification mismatch: 1 of 1 verified block(s) did not reproduce the block \
             header"
        );
    }

    /// Receipt and block divergences are counted side by side and both named.
    #[test]
    fn test_batch_tally_counts_receipt_and_block_mismatches_together() {
        let mut tally = tally(&[], 23, 10);
        tally.record_block(&block_verdict(false));

        let err = tally.into_error().expect("run failed");
        let ReplayError::VerificationMismatch(counts) = err else {
            panic!("a divergence-only run fails as a mismatch: {err:?}");
        };
        assert_eq!(
            counts,
            VerificationCounts {
                receipts_mismatched: 10,
                receipts_total: 23,
                blocks_mismatched: 1,
                blocks_total: 1,
            }
        );
    }

    /// A matching block adds nothing to fail on, and an unavailable verdict is
    /// not counted at all: the block's own target failures decide the exit.
    #[test]
    fn test_batch_tally_matching_and_unavailable_block_verdicts_add_no_failure() {
        let mut clean = tally(&[], 3, 0);
        clean.record_block(&block_verdict(true));
        assert_eq!(clean.blocks_verified, 1);
        assert!(clean.into_error().is_none(), "a matching block passes");

        // One target replayed, one swept behind an abort.
        let mut aborted = tally(&[BatchErrorKind::Rpc], 1, 0);
        aborted.record_block(&block_report(
            BlockVerification::unavailable("the block body did not execute"),
            false,
        ));
        assert_eq!(aborted.blocks_verified, 0, "an unavailable verdict was never compared");
        assert_eq!(aborted.counts.blocks_mismatched, 0);
        let err = aborted.into_error().expect("the swept target fails the run");
        assert_eq!(ExitCode::from_evme_error(&err), ExitCode::RpcFailure);
    }

    /// A block the endpoint contradicted itself about is counted as an
    /// unanswered block: it fails the run as rpc-class even when every target
    /// came out clean, and never counts as verified or mismatched.
    #[test]
    fn test_batch_tally_unanswered_block_fails_as_rpc() {
        let mut tally = tally(&[], 22, 0);
        tally.record_block(&block_report(
            BlockVerification::unavailable(
                "the endpoint served a body the header does not commit to",
            ),
            true,
        ));

        assert_eq!(tally.blocks_verified, 0);
        assert_eq!(tally.counts.blocks_mismatched, 0);
        assert_eq!(tally.counts.blocks_unanswered, 1);
        let err = tally.into_error().expect("an unanswered block fails the run");
        assert_eq!(ExitCode::from_evme_error(&err), ExitCode::RpcFailure);
        assert_eq!(
            err.to_string(),
            "1 block(s) could not be verified against the block header",
            "the message names the block, not a target count"
        );
    }

    /// A block mismatch never outranks an infrastructure failure: the run fails
    /// with the class counts, which still name the mismatched block.
    #[test]
    fn test_batch_tally_block_mismatch_ranks_below_infrastructure_failures() {
        let mut tally = tally(&[BatchErrorKind::Rpc], 2, 0);
        tally.record_block(&block_verdict(false));

        let err = tally.into_error().expect("run failed");
        let ReplayError::BatchFailed(counts) = &err else {
            panic!("an infrastructure failure aggregates: {err:?}");
        };
        assert_eq!(counts.blocks_mismatched, 1);
        assert_eq!(ExitCode::from_evme_error(&err), ExitCode::RpcFailure);
        assert!(
            counts
                .to_string()
                .ends_with("; 1 replayed block(s) did not reproduce the block header"),
            "unexpected message: {counts}"
        );
    }

    #[test]
    fn test_parse_tx_hash_list_skips_blanks_and_comments() {
        let contents =
            format!("# leading comment\n\n{HASH_A}\n   \n  # indented comment\n\t{HASH_B}  \n\n");

        let hashes = parse_tx_hash_list(&contents).expect("should parse");

        assert_eq!(hashes, vec![B256::from_str(HASH_A).unwrap(), B256::from_str(HASH_B).unwrap()]);
    }

    #[test]
    fn test_parse_tx_hash_list_deduplicates_preserving_order() {
        let contents = format!("{HASH_B}\n{HASH_A}\n{HASH_B}\n");

        let hashes = parse_tx_hash_list(&contents).expect("should parse");

        assert_eq!(hashes, vec![B256::from_str(HASH_B).unwrap(), B256::from_str(HASH_A).unwrap()]);
    }

    #[test]
    fn test_parse_tx_hash_list_reports_offending_line_number() {
        let contents = format!("# comment\n\n{HASH_A}\nnot-a-hash\n");

        let err = parse_tx_hash_list(&contents).expect_err("should reject the invalid hash");

        let message = err.to_string();
        assert!(message.contains("line 4"), "error should name the line, got: {message}");
        assert!(message.contains("not-a-hash"), "error should quote the line, got: {message}");
    }

    #[test]
    fn test_parse_tx_hash_list_accepts_empty_input() {
        let hashes = parse_tx_hash_list("# only a comment\n\n").expect("should parse");
        assert!(hashes.is_empty());
    }

    #[test]
    fn test_parse_block_number_decimal() {
        assert_eq!(parse_block_number("22945844"), Ok(22_945_844));
        assert_eq!(parse_block_number("  22945844 "), Ok(22_945_844));
        assert_eq!(parse_block_number("0"), Ok(0));
    }

    #[test]
    fn test_parse_block_number_hex() {
        assert_eq!(parse_block_number("0x15e2034"), Ok(22_945_844));
        assert_eq!(parse_block_number("0X15E2034"), Ok(22_945_844));
    }

    #[test]
    fn test_parse_block_number_rejects_garbage() {
        assert!(parse_block_number("").is_err());
        assert!(parse_block_number("0x").is_err());
        assert!(parse_block_number("0xzz").is_err());
        assert!(parse_block_number("-1").is_err());
        assert!(parse_block_number("12.5").is_err());
    }

    /// Unsupported shapes remain skips; construction failures become fixture
    /// errors so the run exits non-zero.
    ///
    /// Which builder rejection lands in which variant is decided inside
    /// `build_draft` and pinned by the integration tests that drive the real
    /// builder (injected pre-state failure); this test only pins the
    /// variant-to-report mapping, which no rewording can move.
    #[test]
    fn test_fixture_build_err_classifies_skips_vs_construction_errors() {
        let unsupported = fixture_report_from_build_err(fixture::FixtureBuildError::Unsupported(
            "--dump-fixture: spec FUTURE has no fixture mapping".into(),
        ));
        assert!(unsupported.skipped.is_some(), "unsupported shape is a skip: {unsupported:?}");
        assert!(unsupported.error.is_none());
        assert_eq!(
            unsupported.skipped.as_deref(),
            Some("--dump-fixture: spec FUTURE has no fixture mapping"),
            "the builder's reason is reported verbatim"
        );

        let construction = fixture_report_from_build_err(fixture::FixtureBuildError::Construction(
            ReplayError::Other(
                "pre-state read for 0x00000000000000000000000000000000000000aa: \
                     database unavailable"
                    .into(),
            ),
        ));
        assert!(
            construction.error.as_ref().is_some_and(|m| m.contains("construction failed")),
            "construction failure is a fixture error: {construction:?}"
        );
        assert!(construction.skipped.is_none());
    }

    /// A deposit transaction served by the endpoint, as a block body lists one.
    fn deposit_transaction() -> Transaction {
        let envelope = op_alloy_consensus::OpTxEnvelope::Deposit(alloy_primitives::Sealed::new(
            op_alloy_consensus::TxDeposit::default(),
        ));
        let inner = alloy_rpc_types_eth::Transaction {
            inner: Recovered::new_unchecked(envelope, alloy_primitives::Address::ZERO),
            block_hash: None,
            block_number: None,
            block_timestamp: None,
            transaction_index: None,
            effective_gas_price: None,
        };
        Transaction { inner, deposit_nonce: None, deposit_receipt_version: None }
    }

    /// Batch dump runs the fidelity gate before the shape check: a deposit
    /// whose replay diverged from its receipt is skipped as the divergence, and
    /// one whose replay is faithful is skipped as the unsupported shape.
    #[test]
    fn test_fixture_fidelity_gate_ranks_before_the_shape_check() {
        let result: ExecutionResult<MegaHaltReason> = ExecutionResult::Success {
            reason: mega_evm::revm::context::result::SuccessReason::Return,
            gas: Default::default(),
            logs: Vec::new(),
            output: mega_evm::revm::context::result::Output::Call(Bytes::new()),
        };
        let tx = deposit_transaction();
        let tx_hash = B256::repeat_byte(0x7e);
        let block = Block::<Transaction>::default();
        let dir = std::env::temp_dir();
        let dump = FixtureDumpEnv { dir: &dir, overwrite: false, mega_env: MegaEnv::default() };
        let result_and_state = mega_evm::revm::context::result::ResultAndState {
            result: result.clone(),
            state: Default::default(),
        };
        let skip_reason = |onchain_gas: u64| {
            let onchain_receipts = BTreeMap::from([(
                0,
                Ok(ReceiptFacts {
                    status: true,
                    gas_used: onchain_gas,
                    cumulative_gas_used: onchain_gas,
                    tx_type: 0x7e,
                    deposit_nonce: None,
                    deposit_receipt_version: None,
                    logs: Vec::new(),
                }),
            )]);
            let hook = FixtureDraftHook {
                dump: None,
                chain_id: 4326,
                executed_spec: MegaSpecId::REX6,
                block: &block,
                onchain_receipts: &onchain_receipts,
                repeated_hashes: &HashSet::new(),
            };
            let report = hook.prepare_fixture(
                &dump,
                &kernel::TargetExecution {
                    db: &mega_evm::revm::database::EmptyDB::default(),
                    tx_hash,
                    tx_index: 0,
                    tx: &tx,
                    accessed_block_hash_count: 0,
                    result_and_state: &result_and_state,
                },
            );
            match report {
                DeferredFixture::Report(report) => report.skipped.expect("a skip"),
                DeferredFixture::Ready { .. } => panic!("a deposit is never dumped"),
            }
        };

        let diverged = skip_reason(result.tx_gas_used() + 1);
        assert!(diverged.starts_with("fidelity gate failed: "), "skip={diverged}");
        let faithful = skip_reason(result.tx_gas_used());
        assert!(faithful.contains("deposit"), "skip={faithful}");
    }

    /// A pre-decided fixture report is never rewritten by materialization, so a
    /// finish failure that drops a Ready draft (without calling materialize)
    /// cannot leave a file and a Report never touches the filesystem.
    #[test]
    fn test_materialize_deferred_fixture_passes_reports_through() {
        let skipped = materialize_deferred_fixture(DeferredFixture::Report(
            FixtureReport::skipped("fidelity gate failed: gas_used"),
        ));
        assert_eq!(skipped.skipped.as_deref(), Some("fidelity gate failed: gas_used"));
        assert!(skipped.path.is_none());
        assert!(skipped.error.is_none());

        let err = materialize_deferred_fixture(DeferredFixture::Report(FixtureReport::error(
            "fixture construction failed: code fetch failed",
        )));
        assert!(err.error.as_ref().is_some_and(|m| m.contains("construction failed")));
        assert!(err.path.is_none());

        let rpc = materialize_deferred_fixture(DeferredFixture::Report(FixtureReport::rpc_error(
            "no on-chain receipt was fetched for this transaction",
        )));
        assert!(rpc.is_error());
        assert_eq!(rpc.error_kind, BatchErrorKind::Rpc);
        assert!(rpc.skipped.is_none());
    }
}
