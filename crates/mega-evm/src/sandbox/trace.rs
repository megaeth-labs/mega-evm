//! Shared helpers for tracing nested sandbox execution with `revm-inspectors`.
//!
//! A [`TracingInspector`] attached to the outer EVM never sees sandbox frames: the sandbox
//! is a separate EVM whose journal reports its top-level CREATE at depth 0, and recording that
//! into the outer arena would overwrite the CALL root. The pattern here is two recorders: the
//! outer [`TracingInspector`] installed on the EVM, and a [`SandboxTracer`] attached as the
//! keyless sandbox hook, which records the sandbox execution into an arena of its own. A
//! transaction runs at most one sandbox (the interceptor only sandboxes top-level calls), so the
//! tracer holds at most one recording. After the transaction returns, [`splice_sandbox_traces`]
//! grafts that arena under the outer `KeylessDeploy` CALL frame that started it.
//!
//! ```ignore
//! let (outer, sandbox) = paired(TracingInspectorConfig::all());
//! let mut evm = MegaEvm::new(ctx).with_inspector(outer.clone());
//! evm.set_keyless_sandbox_hook(sandbox.clone());
//! let result = evm.inspect_tx(tx)?;
//! splice_sandbox_traces(&mut outer.borrow_mut(), &mut sandbox.borrow_mut());
//! ```
//!
//! Splice right after the transaction returns, as above: before normalizing the outer root
//! (`set_transaction_gas_limit`, `set_transaction_caller`) and before `fuse`. The recording is
//! paired with its outer frame on the intercepted call's caller and gas limit, among other
//! fields, and that frame is the root those setters rewrite, so splicing after them, or after
//! `fuse`, drops the recording without an error.
//!
//! When the outer inspector is owned elsewhere (a node's tracing RPC hands out a plain
//! [`TracingInspector`]), attach [`SandboxTracer::handle`] on its own and splice into that
//! inspector after each transaction. Splicing consumes the recording, so it is idempotent and a
//! tracer reused across transactions never carries frames over: a recording whose outer frame is
//! not in the arena being spliced into is dropped.
//!
//! A host that executes other transactions before the traced one, such as a replay of a block's
//! earlier transactions, attaches [`SandboxTracer`] only while the traced transaction runs. That
//! holds whatever the host does with the outer tracer meanwhile: the `mega-evme` replay runs
//! those transactions with it recording and discards the records (`fuse`) before the target, so
//! only the sandbox recorder is scoped to the target. A recording is paired with the outer frame by
//! the intercepted call's depth, caller, gas limit, value, and input, so a sandbox recorded during
//! an earlier transaction and never spliced would be grafted under a later identical call that ran
//! no sandbox.
//!
//! Requires the `inspectors` feature.

#[cfg(not(feature = "std"))]
use alloc as std;
use core::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use alloy_primitives::{Address, Bytes, Log, U256};
use revm::{
    bytecode::opcode::{self, OpCode},
    context::ContextTr,
    handler::FrameResult,
    inspector::JournalExt,
    interpreter::{
        interpreter::EthInterpreter, CallInputs, CallOutcome, CreateInputs, CreateOutcome,
        FrameInput, InstructionResult, Interpreter,
    },
    Inspector,
};
use revm_inspectors::tracing::{
    types::{CallTraceNode, CallTraceStep, TraceMemberOrder},
    TracingInspector, TracingInspectorConfig,
};

use crate::{ExternalEnvTypes, MegaContext, MegaSpecId, KEYLESS_DEPLOY_ADDRESS};

use super::{
    inspector::{
        OuterCallInfo, SandboxCompletionKind, SandboxEndOutcome, SandboxInspector, SandboxStartInfo,
    },
    state::SandboxDb,
};

/// [`Inspector`] adapter over a [`TracingInspector`] shared via [`Rc`]/[`RefCell`].
///
/// Serves as the outer EVM inspector when the caller wants to keep a handle to read the
/// recorded traces after execution. It is the outer half of [`paired`]; the sandbox half is a
/// [`SandboxTracer`]. Do not attach a handle to this type as the sandbox hook: the sandbox
/// would record into the outer arena and overwrite the `KeylessDeploy` CALL root with its own
/// CREATE.
#[derive(Clone, Debug)]
pub struct SharedTracingInspector(Rc<RefCell<TracingInspector>>);

impl SharedTracingInspector {
    /// Wraps an existing [`TracingInspector`].
    pub fn new(inspector: TracingInspector) -> Self {
        Self(Rc::new(RefCell::new(inspector)))
    }

    /// Resets recorded traces so a subsequent transaction starts from a clean arena.
    pub fn fuse(&self) {
        self.0.borrow_mut().fuse();
    }

    /// Borrows the inner inspector.
    pub fn borrow(&self) -> Ref<'_, TracingInspector> {
        self.0.borrow()
    }

    /// Mutably borrows the inner inspector.
    pub fn borrow_mut(&self) -> RefMut<'_, TracingInspector> {
        self.0.borrow_mut()
    }
}

impl<CTX> Inspector<CTX> for SharedTracingInspector
where
    CTX: ContextTr<Journal: JournalExt>,
{
    fn initialize_interp(&mut self, interp: &mut Interpreter, context: &mut CTX) {
        Inspector::initialize_interp(&mut *self.0.borrow_mut(), interp, context);
    }

    fn step(&mut self, interp: &mut Interpreter, context: &mut CTX) {
        Inspector::step(&mut *self.0.borrow_mut(), interp, context);
    }

    fn step_end(&mut self, interp: &mut Interpreter, context: &mut CTX) {
        Inspector::step_end(&mut *self.0.borrow_mut(), interp, context);
    }

    fn log(&mut self, context: &mut CTX, log: Log) {
        Inspector::log(&mut *self.0.borrow_mut(), context, log);
    }

    fn log_full(&mut self, interp: &mut Interpreter, context: &mut CTX, log: Log) {
        Inspector::log_full(&mut *self.0.borrow_mut(), interp, context, log);
    }

    fn frame_start(
        &mut self,
        context: &mut CTX,
        frame_input: &mut FrameInput,
    ) -> Option<FrameResult> {
        Inspector::frame_start(&mut *self.0.borrow_mut(), context, frame_input)
    }

    fn frame_end(
        &mut self,
        context: &mut CTX,
        frame_input: &FrameInput,
        frame_result: &mut FrameResult,
    ) {
        Inspector::frame_end(&mut *self.0.borrow_mut(), context, frame_input, frame_result);
    }

    fn call(&mut self, context: &mut CTX, inputs: &mut CallInputs) -> Option<CallOutcome> {
        Inspector::call(&mut *self.0.borrow_mut(), context, inputs)
    }

    fn call_end(&mut self, context: &mut CTX, inputs: &CallInputs, outcome: &mut CallOutcome) {
        Inspector::call_end(&mut *self.0.borrow_mut(), context, inputs, outcome);
    }

    fn create(&mut self, context: &mut CTX, inputs: &mut CreateInputs) -> Option<CreateOutcome> {
        Inspector::create(&mut *self.0.borrow_mut(), context, inputs)
    }

    fn create_end(
        &mut self,
        context: &mut CTX,
        inputs: &CreateInputs,
        outcome: &mut CreateOutcome,
    ) {
        Inspector::create_end(&mut *self.0.borrow_mut(), context, inputs, outcome);
    }

    fn selfdestruct(&mut self, contract: Address, target: Address, value: U256) {
        <TracingInspector as Inspector<CTX>>::selfdestruct(
            &mut self.0.borrow_mut(),
            contract,
            target,
            value,
        );
    }
}

/// Builds an outer inspector and a sandbox tracer with the same `config`, ready to be
/// attached to one EVM: the first as its inspector, the second through
/// `set_keyless_sandbox_hook`.
pub fn paired(
    config: TracingInspectorConfig,
) -> (SharedTracingInspector, Rc<RefCell<SandboxTracer>>) {
    (SharedTracingInspector::new(TracingInspector::new(config)), SandboxTracer::handle(config))
}

/// One recorded sandbox execution, waiting to be grafted under its outer frame.
#[derive(Debug)]
struct SandboxTrace {
    /// Lifecycle context delivered at `sandbox_start`; carries the outer frame identity.
    start: SandboxStartInfo,
    /// Arena of the sandbox EVM, one per execution.
    tracer: TracingInspector,
}

impl SandboxTrace {
    /// Whether the arena recorded the sandbox's top-level frame.
    ///
    /// A fresh arena holds a default CALL node as its root until the first frame is recorded
    /// over it. The sandbox runs a contract-creation transaction, so its top-level frame is a
    /// CREATE, and a CALL can only run nested inside it: the root is a CREATE exactly when that
    /// frame was recorded. It is not when revm's validation rejected the sandbox before any
    /// frame, or when [`TracingInspector`]'s `create` hook returned without recording because
    /// it could not load the caller.
    fn recorded_root(&self) -> bool {
        self.tracer.traces().nodes().first().is_some_and(|node| node.trace.kind.is_any_create())
    }

    /// Finalizes the arena once the sandbox reported its outcome.
    fn finish(&mut self, outcome: &SandboxEndOutcome) {
        if !self.recorded_root() {
            return;
        }
        let nodes = self.tracer.traces_mut().nodes_mut();

        // A frame the sandbox never closed (a database error aborted the sandbox from inside
        // a nested frame, so revm unwound without `create_end`) would otherwise render as a
        // successful CREATE with no gas used. Close it the way revm reports the abort.
        for node in nodes.iter_mut() {
            if node.trace.status.is_none() {
                node.trace.status = Some(InstructionResult::FatalExternalError);
                node.trace.success = false;
                node.trace.gas_used = node.trace.gas_limit;
            }
        }

        // Pre-REX5, an empty-code deployment drops the constructor's logs from the receipt
        // even though the CREATE frame completed successfully (frozen behavior). Geth's
        // `withLog` rendering shows a log only when the receipt holds it, so strip them here.
        let logs_dropped = matches!(
            outcome,
            SandboxEndOutcome::Applied { completion: SandboxCompletionKind::EmptyCode, .. }
        ) && !self.start.spec.is_enabled(MegaSpecId::REX5);
        if logs_dropped {
            for node in nodes.iter_mut() {
                node.logs.clear();
                node.ordering.retain(|member| !matches!(member, TraceMemberOrder::Log(_)));
            }
        }
    }
}

/// Sandbox-side recorder, attached as the keyless sandbox hook.
///
/// Records a sandbox execution into a fresh [`TracingInspector`] arena and keeps it, together
/// with the identity of the outer `KeylessDeploy` frame that started it, until
/// [`splice_sandbox_traces`] grafts it into the outer trace. A transaction runs at most one
/// sandbox, so the tracer holds at most one recording. Attach it via
/// `set_keyless_sandbox_hook`; it implements [`SandboxInspector`] for every env type and never
/// intervenes: `frame_start` / `call` / `create` answer `None` and inputs and outcomes pass
/// through untouched.
///
/// Recording is per execution, so a tracer kept across transactions needs nothing beyond
/// this: splicing takes the recording, and [`Self::clear`] discards it. Do one or the other
/// after every transaction, before the outer inspector moves on: pairing matches a recorded
/// sandbox to an outer frame by the fields of the intercepted call, and a recording left
/// behind would match a later call with the same caller, gas, value, and calldata (a retry
/// of the same payload that the interceptor turns down before it reaches the sandbox, for
/// instance) even though it belongs to an earlier transaction.
///
/// A panicked transaction can leave a recording behind: a partial one still in flight when
/// the panic unwinds out of the sandbox, or a finished one when the panic comes later in the
/// same transaction, before the host splices. A host that discards the panicked transaction
/// (see `MegaEvm::discard_tx`) and keeps the tracer must call [`Self::clear`], as after any
/// transaction it does not splice: otherwise a later call that the interceptor turns down
/// before its sandbox starts (the retry above) gets the leftover spliced under it.
/// `sandbox_start` also drops whatever the tracer still holds, since a transaction runs at most
/// one sandbox (the interceptor only sandboxes top-level calls) and anything held then belongs
/// to an earlier transaction; that is a backstop for a host that skipped [`Self::clear`], not a
/// replacement for it.
#[derive(Debug)]
pub struct SandboxTracer {
    config: TracingInspectorConfig,
    /// The sandbox execution in flight, between `sandbox_start` and `sandbox_end`.
    current: Option<SandboxTrace>,
    /// The finished recording, until it is spliced or cleared.
    finished: Option<SandboxTrace>,
}

impl SandboxTracer {
    /// A tracer whose sandbox arenas use `config`.
    pub fn new(config: TracingInspectorConfig) -> Self {
        Self { config, current: None, finished: None }
    }

    /// [`Self::new`] wrapped for `set_keyless_sandbox_hook`.
    pub fn handle(config: TracingInspectorConfig) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self::new(config)))
    }

    /// Number of finished sandbox recordings not yet spliced: `0` or `1`.
    pub fn pending(&self) -> usize {
        usize::from(self.finished.is_some())
    }

    /// Discards the recording, finished or in flight.
    pub fn clear(&mut self) {
        self.current = None;
        self.finished = None;
    }

    fn with_current<R>(&mut self, f: impl FnOnce(&mut SandboxTrace) -> R) -> Option<R> {
        self.current.as_mut().map(f)
    }
}

impl<E: ExternalEnvTypes> SandboxInspector<E> for SandboxTracer {
    fn initialize_interp(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        context: &mut MegaContext<SandboxDb<'_>, E>,
    ) {
        self.with_current(|t| Inspector::initialize_interp(&mut t.tracer, interp, context));
    }

    fn step(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        context: &mut MegaContext<SandboxDb<'_>, E>,
    ) {
        self.with_current(|t| Inspector::step(&mut t.tracer, interp, context));
    }

    fn step_end(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        context: &mut MegaContext<SandboxDb<'_>, E>,
    ) {
        self.with_current(|t| Inspector::step_end(&mut t.tracer, interp, context));
    }

    fn log(&mut self, context: &mut MegaContext<SandboxDb<'_>, E>, log: Log) {
        self.with_current(|t| Inspector::log(&mut t.tracer, context, log));
    }

    fn log_full(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        log: Log,
    ) {
        self.with_current(|t| Inspector::log_full(&mut t.tracer, interp, context, log));
    }

    fn frame_start(
        &mut self,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        frame_input: &mut FrameInput,
    ) -> Option<FrameResult> {
        self.with_current(|t| {
            let _ = Inspector::frame_start(&mut t.tracer, context, frame_input);
        });
        None
    }

    fn frame_end(
        &mut self,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        frame_input: &FrameInput,
        frame_result: &mut FrameResult,
    ) {
        self.with_current(|t| {
            Inspector::frame_end(&mut t.tracer, context, frame_input, frame_result)
        });
    }

    fn call(
        &mut self,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        inputs: &mut CallInputs,
    ) -> Option<CallOutcome> {
        self.with_current(|t| {
            let _ = Inspector::call(&mut t.tracer, context, inputs);
        });
        None
    }

    fn call_end(
        &mut self,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        inputs: &CallInputs,
        outcome: &mut CallOutcome,
    ) {
        self.with_current(|t| Inspector::call_end(&mut t.tracer, context, inputs, outcome));
    }

    fn create(
        &mut self,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        inputs: &mut CreateInputs,
    ) -> Option<CreateOutcome> {
        self.with_current(|t| {
            let _ = Inspector::create(&mut t.tracer, context, inputs);
        });
        None
    }

    fn create_end(
        &mut self,
        context: &mut MegaContext<SandboxDb<'_>, E>,
        inputs: &CreateInputs,
        outcome: &mut CreateOutcome,
    ) {
        self.with_current(|t| Inspector::create_end(&mut t.tracer, context, inputs, outcome));
    }

    fn selfdestruct(&mut self, contract: Address, target: Address, value: U256) {
        self.with_current(|t| {
            <TracingInspector as Inspector<MegaContext<SandboxDb<'static>, E>>>::selfdestruct(
                &mut t.tracer,
                contract,
                target,
                value,
            );
        });
    }

    fn sandbox_start(&mut self, info: &SandboxStartInfo) {
        // The interceptor only sandboxes top-level calls, so a transaction runs at most one
        // sandbox and anything still held here belongs to an earlier transaction that the host
        // neither spliced nor cleared: a recording left in flight by a panic out of the sandbox,
        // or a finished one whose transaction panicked after the sandbox ended. The host
        // discarded that transaction, so neither has a trace to graft into, and a finished one
        // would otherwise pair with this transaction's outer frame when the call is the same.
        // Drop both as a backstop (the host's reset is `clear`); nothing else reads `current` or
        // `finished` between sandboxes.
        self.finished = None;
        self.current =
            Some(SandboxTrace { start: info.clone(), tracer: TracingInspector::new(self.config) });
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        if let Some(mut trace) = self.current.take() {
            trace.finish(outcome);
            self.finished = Some(trace);
        }
    }
}

/// Whether `node` is the outer frame described by `call`: the intercepted `KeylessDeploy`
/// CALL, matched on the fields revm's `call` hook recorded for it.
fn is_outer_frame(node: &CallTraceNode, call: &OuterCallInfo) -> bool {
    let trace = &node.trace;
    trace.address == KEYLESS_DEPLOY_ADDRESS &&
        !trace.kind.is_any_create() &&
        trace.depth == call.depth &&
        trace.caller == call.caller &&
        trace.gas_limit == call.gas_limit &&
        trace.value == call.value &&
        trace.data == call.data
}

/// Grafts the sandbox execution recorded by `sandbox` under the outer `KeylessDeploy` CALL
/// frame that started it, then leaves `sandbox` empty.
///
/// Call it right after the transaction returns, before normalizing the outer root
/// (`TracingInspector::set_transaction_gas_limit`, `TracingInspector::set_transaction_caller`)
/// and before `fuse`. The recording is paired with the first outer frame, in arena order, that
/// matches the call the sandbox reported at `sandbox_start` on depth, caller, gas limit, value,
/// and calldata. The interceptor only sandboxes a transaction's top-level call, so that frame
/// is the arena root, the node those setters rewrite: after either of them, or after `fuse`, no
/// frame matches and the recording is dropped without an error.
///
/// A recording whose frame is not in `outer` (the outer inspector was fused or normalized
/// before splicing, or belongs to another transaction) is dropped. A sandbox that never entered
/// a frame (a validate-reject) grafts nothing.
///
/// Sandbox execution uses a fresh journal whose top-level CREATE is depth 0. Depths and arena
/// indices are rewritten so the Geth call tree hangs the CREATE under the CALL.
///
/// Geth-style struct logs only descend into a child when the parent frame has a matching
/// call-like opcode in its steps. An intercepted `KeylessDeploy` CALL records no bytecode, so
/// a CREATE step is grafted onto the parent; without it the sandbox constructor steps would
/// be omitted from struct-log output instead of nested in execution order. That step reports
/// the outer frame's remaining gas at sandbox start as `gas` and the sandbox reservation as
/// `gasCost`; the contract never executed it.
pub fn splice_sandbox_traces(outer: &mut TracingInspector, sandbox: &mut SandboxTracer) {
    let Some(trace) = sandbox.finished.take() else {
        return;
    };
    if !trace.recorded_root() {
        return;
    }
    let parent_idx = outer
        .traces()
        .nodes()
        .iter()
        .position(|node| is_outer_frame(node, &trace.start.outer_call));
    if let Some(parent_idx) = parent_idx {
        graft(outer, parent_idx, trace);
    }
}

/// Moves the arena of `trace` under `outer`'s node `parent_idx`.
fn graft(outer: &mut TracingInspector, parent_idx: usize, mut trace: SandboxTrace) {
    let sandbox_nodes = core::mem::take(trace.tracer.traces_mut().nodes_mut());
    // An arena always holds its root node, so this only keeps a malformed recording from
    // linking `parent_idx` to a child index past the end of `outer`'s arena.
    if sandbox_nodes.is_empty() {
        return;
    }
    let depth_offset = outer.traces().nodes()[parent_idx].trace.depth + 1;
    let base = outer.traces().nodes().len();

    let remapped = sandbox_nodes.into_iter().enumerate().map(|(old_idx, mut node)| {
        node.idx = base + old_idx;
        // A step's depth is its frame's depth plus one, so moving the frame moves its steps.
        node.trace.depth += depth_offset;
        node.parent = Some(match node.parent {
            None => parent_idx,
            Some(parent) => base + parent,
        });
        for child in &mut node.children {
            *child += base;
        }
        node
    });

    outer.traces_mut().nodes_mut().extend(remapped);
    let parent = &mut outer.traces_mut().nodes_mut()[parent_idx];
    let child_slot = parent.children.len();
    parent.children.push(base);

    // Struct-log rendering pairs call-like parent steps with `children` in order. A missing
    // CREATE step here would leave the grafted child unreachable.
    let calllike = parent.trace.steps.iter().filter(|s| is_calllike_opcode(s.op.get())).count();
    if calllike < parent.children.len() {
        let step_idx = parent.trace.steps.len();
        parent.trace.steps.push(intercepted_create_step(
            trace.start.outer_call.gas_remaining,
            trace.start.effective_gas_limit,
        ));
        parent.ordering.push(TraceMemberOrder::Step(step_idx));
    }
    parent.ordering.push(TraceMemberOrder::Call(child_slot));
}

/// CREATE/CALL-family opcodes that struct-log rendering uses to walk into children.
fn is_calllike_opcode(op: u8) -> bool {
    matches!(
        op,
        opcode::CALL |
            opcode::DELEGATECALL |
            opcode::STATICCALL |
            opcode::CREATE |
            opcode::CALLCODE |
            opcode::CREATE2
    )
}

/// Placeholder CREATE recorded on an intercepted `KeylessDeploy` CALL so struct-log output can
/// descend into the spliced sandbox frame.
///
/// Like every recorded step, it renders one level below the frame that holds it and executes
/// in that frame's account, the `KeylessDeploy` contract.
///
/// `gas_remaining` is the outer frame's gas when the sandbox started; `gas_cost` is the gas
/// reserved for the sandbox, the way Geth reports the gas handed to a callee on the calling
/// step. Pre-REX5 the reservation is the caller's override and can exceed the outer frame's
/// gas; the sandbox pays for itself there.
fn intercepted_create_step(gas_remaining: u64, gas_cost: u64) -> CallTraceStep {
    CallTraceStep {
        pc: 0,
        op: OpCode::new(opcode::CREATE).expect("CREATE is a defined opcode"),
        stack: None,
        push_stack: None,
        memory: None,
        returndata: Bytes::new(),
        gas_remaining,
        gas_refund_counter: 0,
        gas_used: 0,
        gas_cost,
        storage_change: None,
        status: None,
        immediate_bytes: None,
        decoded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        sandbox::inspector::SandboxRejectKind,
        test_utils::{ErrorInjectingDatabase, MemoryDatabase},
        EmptyExternalEnv,
    };
    use alloy_primitives::address;
    use revm::{interpreter::CreateScheme, state::EvmState};
    use revm_inspectors::tracing::types::CallKind;

    const SIGNER: Address = address!("0x00000000000000000000000000000000000a11ce");

    fn start_info() -> SandboxStartInfo {
        SandboxStartInfo {
            spec: MegaSpecId::REX5,
            signer: SIGNER,
            deploy_address: SIGNER.create(0),
            gas_limit_override: 100_000,
            effective_gas_limit: 100_000,
            tx_gas_limit: 100_000,
            outer_call: OuterCallInfo {
                depth: 0,
                caller: address!("0x00000000000000000000000000000000000ca11e"),
                gas_limit: 500_000,
                gas_remaining: 400_000,
                value: U256::ZERO,
                data: Bytes::from_static(&[0xde, 0xad]),
            },
        }
    }

    /// An outer arena whose root is the intercepted `KeylessDeploy` CALL that `info` describes.
    fn outer_for(info: &SandboxStartInfo) -> TracingInspector {
        let mut outer = TracingInspector::new(TracingInspectorConfig::all());
        let root = &mut outer.traces_mut().nodes_mut()[0].trace;
        root.address = KEYLESS_DEPLOY_ADDRESS;
        root.caller = info.outer_call.caller;
        root.gas_limit = info.outer_call.gas_limit;
        root.value = info.outer_call.value;
        root.data = info.outer_call.data.clone();
        outer
    }

    /// Runs one sandbox lifecycle whose top-level CREATE reaches the tracer's `create` hook,
    /// with the signer's account load failing when `fail_signer_load` is set, and splices it.
    fn trace_one_create(fail_signer_load: bool) -> (TracingInspector, CallKind) {
        let info = start_info();
        let mut outer = outer_for(&info);
        let mut tracer = SandboxTracer::new(TracingInspectorConfig::all());

        let state = EvmState::default();
        let mut db = ErrorInjectingDatabase::new(MemoryDatabase::default());
        if fail_signer_load {
            db.fail_on_account = Some(SIGNER);
        }
        let mut context = MegaContext::new(SandboxDb::new(&state, &mut db), MegaSpecId::REX5);
        let mut inputs =
            CreateInputs::new(SIGNER, CreateScheme::Create, U256::ZERO, Bytes::new(), 100_000, 0);

        SandboxInspector::<EmptyExternalEnv>::sandbox_start(&mut tracer, &info);
        let answer =
            SandboxInspector::<EmptyExternalEnv>::create(&mut tracer, &mut context, &mut inputs);
        assert!(answer.is_none(), "the tracer never intervenes");
        let outcome = SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::ApplyFailed };
        SandboxInspector::<EmptyExternalEnv>::sandbox_end(&mut tracer, &outcome);
        assert_eq!(tracer.pending(), 1);

        let root = &tracer.finished.as_ref().expect("recorded").tracer.traces().nodes()[0];
        let root_kind = root.trace.kind;
        if fail_signer_load {
            assert_eq!(root.trace.status, None, "finish leaves the arena's placeholder root alone");
        }

        splice_sandbox_traces(&mut outer, &mut tracer);
        assert_eq!(tracer.pending(), 0, "splicing consumes the recording");
        (outer, root_kind)
    }

    /// `TracingInspector::create` records nothing when it cannot load the caller, which leaves
    /// the arena's default CALL root in place. That root is not grafted under `KeylessDeploy`,
    /// while the same lifecycle with a loadable signer grafts its CREATE under the same frame.
    #[test]
    fn test_unrecorded_sandbox_create_grafts_nothing() {
        let (outer, root_kind) = trace_one_create(true);
        assert_eq!(root_kind, CallKind::Call, "the arena still holds its placeholder root");
        let nodes = outer.traces().nodes();
        assert_eq!(nodes.len(), 1, "no placeholder CALL is grafted");
        assert!(nodes[0].children.is_empty());
        assert!(nodes[0].trace.steps.is_empty(), "no synthetic CREATE step either");

        let (outer, root_kind) = trace_one_create(false);
        assert_eq!(root_kind, CallKind::Create);
        let nodes = outer.traces().nodes();
        assert_eq!(nodes.len(), 2, "the recorded CREATE is grafted under the outer frame");
        assert_eq!(nodes[0].children, [1]);
        assert_eq!(nodes[1].trace.kind, CallKind::Create);
        assert_eq!(nodes[1].trace.address, SIGNER.create(0));
    }

    /// Grafting an arena with no nodes leaves the outer frame untouched instead of linking it
    /// to a child index past the end of the outer arena.
    #[test]
    fn test_graft_of_an_empty_arena_leaves_the_outer_frame_alone() {
        let info = start_info();
        let mut outer = outer_for(&info);
        let mut trace = SandboxTrace {
            start: info,
            tracer: TracingInspector::new(TracingInspectorConfig::all()),
        };
        trace.tracer.traces_mut().nodes_mut().clear();
        assert!(!trace.recorded_root());

        graft(&mut outer, 0, trace);
        let nodes = outer.traces().nodes();
        assert_eq!(nodes.len(), 1);
        assert!(nodes[0].children.is_empty());
        assert!(nodes[0].ordering.is_empty());
        assert!(nodes[0].trace.steps.is_empty());
    }
}
