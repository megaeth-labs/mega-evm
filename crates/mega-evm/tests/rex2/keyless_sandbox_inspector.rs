//! Sandbox hook interventions: each case with a no-intervention control arm.

use std::{cell::RefCell, rc::Rc};

use alloy_primitives::{address, hex, Address, Bytes, U256};
use mega_evm::{
    revm::context::result::{ExecutionResult, ResultAndState},
    sandbox::{
        decode_error_result, KeylessDeployError, SandboxCompletionKind, SandboxEndOutcome,
        SandboxInspector, SandboxRejectKind, SandboxStartInfo,
    },
    test_utils::{
        deep_mixed_init, BytecodeBuilder, ErrorInjectingDatabase, MemoryDatabase, REVERTING_RUNTIME,
    },
    EmptyExternalEnv, EvmTxRuntimeLimits, LimitUsage, MegaContext, MegaEvm, MegaHaltReason,
    MegaSpecId, TestExternalEnvs,
};
use revm::{
    bytecode::opcode::{
        CALL, CODECOPY, ISZERO, JUMPDEST, JUMPI, LOG0, MSTORE8, POP, PUSH0, RETURN, SSTORE,
    },
    context::{ContextTr, JournalTr},
    handler::{EvmTr, FrameResult},
    inspector::NoOpInspector,
    interpreter::{
        interpreter::EthInterpreter, interpreter_types::Jumps, CallInputs, CallOutcome,
        CreateInputs, CreateOutcome, FrameInput, Gas, InstructionResult, Interpreter,
        InterpreterResult,
    },
};
use revm_inspectors::tracing::{TracingInspector, TracingInspectorConfig};

use super::keyless_sandbox_support::{
    assert_result_and_state_eq, assert_usage_eq, constructor_calls_identity_and_stores_return,
    constructor_calls_reverter, constructor_touches_sentinel, create_pre_eip155_deploy_tx,
    create_pre_eip155_deploy_tx_with_value, crowded_parent_env, empty_code_constructor, funded_db,
    keyless_deploy_call_tx, keyless_deploy_call_tx_with_outer_gas, parent_compute_gas_used,
    revert_constructor, run_keyless, run_keyless_with_usage, selfdestructing_constructor,
    split_create_initcode, success_constructor, RunConfig, DEFAULT_OUTER_GAS_LIMIT, IDENTITY_INPUT,
    IDENTITY_OVERRIDE, IDENTITY_PRECOMPILE, LARGE_GAS_LIMIT_OVERRIDE, LARGE_SIGNER_BALANCE,
    MERGE_FAIL_SENTINEL, REVERTER, SPECS,
};

const SUCCESS_TARGET: Address = address!("0000000000000000000000000000000000cccccc");
const OTHER_DEPLOY_ADDRESS: Address = address!("0000000000000000000000000000000000dddddd");
/// Contract whose runtime stores `msg.sender` in slot 0: `CALLER, PUSH1 0, SSTORE, STOP`.
const CALLER_SINK: Address = address!("0000000000000000000000000000000000511111");
const CALLER_SINK_RUNTIME: [u8; 5] = [0x33, 0x60, 0x00, 0x55, 0x00];
/// The account a prank substitutes as `msg.sender` or as the creator of a nested CREATE.
const PRANKED: Address = address!("00000000000000000000000000000000009a9a9a");
const JOURNAL_SLOT: U256 = U256::from_limbs([0x53, 0, 0, 0]);
const JOURNAL_VALUE: U256 = U256::from_limbs([0x54, 0, 0, 0]);
const STEP_GAS_SURCHARGE: u64 = 1_000;

fn constructor_calls_success_target() -> Bytes {
    let prefix = BytecodeBuilder::default()
        .push_number(0_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .push_address(SUCCESS_TARGET)
        .push_number(50_000_u32)
        .append(revm::bytecode::opcode::CALL)
        .append(ISZERO)
        .build_vec();
    let success_body = BytecodeBuilder::default()
        .push_number(1_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .append(CODECOPY)
        .push_number(1_u8)
        .push_number(0_u8)
        .append(RETURN)
        .build_vec();
    let revert_pc = prefix.len() + 3 + success_body.len();
    assert!(revert_pc <= 255, "revert dest must fit in PUSH1");
    let mut code = prefix;
    code.push(0x60);
    code.push(revert_pc as u8);
    code.push(JUMPI);
    code.extend(success_body);
    code.push(JUMPDEST);
    code.extend(BytecodeBuilder::default().revert().build_vec());
    Bytes::from(code)
}

/// Constructor that CALLs [`CALLER_SINK`] and returns a one-byte `STOP` runtime.
fn constructor_calls_caller_sink() -> Bytes {
    BytecodeBuilder::default()
        .push_number(0_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .push_number(0_u8)
        .push_address(CALLER_SINK)
        .push_number(50_000_u32)
        .append(CALL)
        .append(POP)
        .push_number(0_u8)
        .push_number(0_u8)
        .append(MSTORE8)
        .push_number(1_u8)
        .push_number(0_u8)
        .append(RETURN)
        .build()
}

struct InspectorRunConfig<'a, I> {
    spec: MegaSpecId,
    db: &'a mut MemoryDatabase,
    tx_bytes: Bytes,
    gas_limit_override: u64,
    inspector: Option<Rc<RefCell<I>>>,
    tx_limits: Option<EvmTxRuntimeLimits>,
    outer_gas_limit: u64,
}

fn run_keyless_inspector<I>(config: InspectorRunConfig<'_, I>) -> ResultAndState<MegaHaltReason>
where
    I: SandboxInspector<EmptyExternalEnv> + 'static,
{
    run_keyless_inspector_with_usage(config).0
}

fn run_keyless_inspector_with_usage<I>(
    config: InspectorRunConfig<'_, I>,
) -> (ResultAndState<MegaHaltReason>, LimitUsage)
where
    I: SandboxInspector<EmptyExternalEnv> + 'static,
{
    let mut context = MegaContext::new(config.db, config.spec);
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    if let Some(limits) = config.tx_limits {
        context = context.with_tx_runtime_limits(limits);
    }
    if let Some(inspector) = config.inspector {
        context.set_keyless_sandbox_hook(inspector);
    }
    let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
    let tx = keyless_deploy_call_tx_with_outer_gas(
        config.tx_bytes,
        config.gas_limit_override,
        config.outer_gas_limit,
    );
    let result = alloy_evm::Evm::transact_raw(&mut evm, tx).expect("keyless deploy transact");
    let usage = evm.ctx_ref().additional_limit.borrow().get_usage();
    (result, usage)
}

fn run_keyless_inspector_with_parent_env<I>(
    spec: MegaSpecId,
    db: &mut MemoryDatabase,
    tx_bytes: Bytes,
    env: TestExternalEnvs,
    inspector: Option<Rc<RefCell<I>>>,
) -> ResultAndState<MegaHaltReason>
where
    I: SandboxInspector<TestExternalEnvs> + SandboxInspector<EmptyExternalEnv> + 'static,
{
    let mut context = MegaContext::new(db, spec).with_external_envs(env.into());
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    if let Some(inspector) = inspector {
        context.set_keyless_sandbox_hook(inspector);
    }
    let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
    let tx = keyless_deploy_call_tx(tx_bytes, LARGE_GAS_LIMIT_OVERRIDE);
    alloy_evm::Evm::transact_raw(&mut evm, tx).expect("keyless deploy transact")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InspectedEvent {
    Start,
    End(SandboxEndOutcome),
    Step(u8),
    Call { target: Address },
    CallEnd { target: Address },
    Create,
    CreateEnd,
}

#[derive(Default)]
struct NopSandboxInspector;

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for NopSandboxInspector {}

#[derive(Default)]
struct RecordingInspector {
    events: Vec<InspectedEvent>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for RecordingInspector {
    fn step(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
    ) {
        self.events.push(InspectedEvent::Step(interp.bytecode.opcode()));
    }

    fn call(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &mut CallInputs,
    ) -> Option<CallOutcome> {
        self.events.push(InspectedEvent::Call { target: inputs.target_address });
        None
    }

    fn call_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &CallInputs,
        _outcome: &mut CallOutcome,
    ) {
        self.events.push(InspectedEvent::CallEnd { target: inputs.target_address });
    }

    fn create(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        _inputs: &mut CreateInputs,
    ) -> Option<CreateOutcome> {
        self.events.push(InspectedEvent::Create);
        None
    }

    fn create_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        _inputs: &CreateInputs,
        _outcome: &mut CreateOutcome,
    ) {
        self.events.push(InspectedEvent::CreateEnd);
    }

    fn sandbox_start(&mut self, _info: &SandboxStartInfo) {
        self.events.push(InspectedEvent::Start);
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.events.push(InspectedEvent::End(outcome.clone()));
    }
}

#[derive(Default)]
struct RecordingHook {
    events: Vec<InspectedEvent>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for RecordingHook {
    fn step(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
    ) {
        self.events.push(InspectedEvent::Step(interp.bytecode.opcode()));
    }

    fn create(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        _inputs: &mut revm::interpreter::CreateInputs,
    ) -> Option<CreateOutcome> {
        self.events.push(InspectedEvent::Create);
        None
    }

    fn sandbox_start(&mut self, _info: &SandboxStartInfo) {
        self.events.push(InspectedEvent::Start);
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.events.push(InspectedEvent::End(outcome.clone()));
    }
}

#[derive(Default)]
struct IdentityShortCircuit {
    events: Vec<InspectedEvent>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for IdentityShortCircuit {
    fn call(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &mut CallInputs,
    ) -> Option<CallOutcome> {
        self.events.push(InspectedEvent::Call { target: inputs.target_address });
        if inputs.target_address == IDENTITY_PRECOMPILE {
            return Some(CallOutcome::new(
                InterpreterResult::new(
                    InstructionResult::Return,
                    Bytes::from(IDENTITY_OVERRIDE.to_be_bytes::<32>()),
                    Gas::new(inputs.gas_limit),
                ),
                inputs.return_memory_offset.clone(),
            ));
        }
        None
    }

    fn call_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &CallInputs,
        _outcome: &mut CallOutcome,
    ) {
        self.events.push(InspectedEvent::CallEnd { target: inputs.target_address });
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.events.push(InspectedEvent::End(outcome.clone()));
    }
}

struct CreateShortCircuit {
    address: Option<Address>,
    output: Bytes,
    intercepted: bool,
    end: Option<SandboxEndOutcome>,
}

impl CreateShortCircuit {
    fn new(address: Option<Address>) -> Self {
        Self::with_output(address, Bytes::from_static(&[0x00]))
    }

    fn with_output(address: Option<Address>, output: Bytes) -> Self {
        Self { address, output, intercepted: false, end: None }
    }
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for CreateShortCircuit {
    fn create(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &mut CreateInputs,
    ) -> Option<CreateOutcome> {
        if self.intercepted {
            return None;
        }
        self.intercepted = true;
        Some(CreateOutcome::new(
            InterpreterResult::new(
                InstructionResult::Return,
                self.output.clone(),
                Gas::new(inputs.gas_limit()),
            ),
            self.address,
        ))
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

/// Replaces the root CREATE's reported address in `create_end` (with another address or
/// none). The frame's result and output stay as the constructor produced them unless
/// `force_return` is set, which also turns the result into a successful return.
struct CreateEndAddressRewriter {
    address: Option<Address>,
    force_return: bool,
    root_result: Option<InstructionResult>,
    end: Option<SandboxEndOutcome>,
}

impl CreateEndAddressRewriter {
    fn new(address: Option<Address>) -> Self {
        Self { address, force_return: false, root_result: None, end: None }
    }

    fn forcing_return(address: Option<Address>) -> Self {
        Self { force_return: true, ..Self::new(address) }
    }
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for CreateEndAddressRewriter {
    fn create_end(
        &mut self,
        context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        _inputs: &CreateInputs,
        outcome: &mut CreateOutcome,
    ) {
        if context.journal_ref().depth() == 0 {
            self.root_result = Some(outcome.result.result);
            outcome.address = self.address;
            if self.force_return {
                outcome.result.result = InstructionResult::Return;
            }
        }
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

/// Replaces the sandbox's resource-limit tracker with an unlimited one at the root
/// `frame_start`, so the sandbox's own limit checks stop seeing the parent's remaining budget,
/// and replaces the root CREATE's reported address in `create_end` (with another address or
/// none).
struct LimitTrackerSwap {
    spec: MegaSpecId,
    address: Option<Address>,
    swapped: bool,
    end: Option<SandboxEndOutcome>,
}

impl LimitTrackerSwap {
    fn new(spec: MegaSpecId, address: Option<Address>) -> Self {
        Self { spec, address, swapped: false, end: None }
    }
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for LimitTrackerSwap {
    fn frame_start(
        &mut self,
        context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        _frame_input: &mut FrameInput,
    ) -> Option<FrameResult> {
        if context.journal_ref().depth() == 0 && !self.swapped {
            *context.additional_limit.borrow_mut() =
                mega_evm::AdditionalLimit::new(self.spec, EvmTxRuntimeLimits::no_limits());
            self.swapped = true;
        }
        None
    }

    fn create_end(
        &mut self,
        context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        _inputs: &CreateInputs,
        outcome: &mut CreateOutcome,
    ) {
        if context.journal_ref().depth() == 0 {
            outcome.address = self.address;
        }
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

/// Short-circuits the identity precompile call from `frame_start` instead of `call`, with
/// the outcome [`IdentityShortCircuit`] returns.
#[derive(Default)]
struct FrameStartIdentityShortCircuit {
    events: Vec<InspectedEvent>,
    identity_frame_ends: usize,
    end: Option<SandboxEndOutcome>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for FrameStartIdentityShortCircuit {
    fn frame_start(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        frame_input: &mut FrameInput,
    ) -> Option<FrameResult> {
        let FrameInput::Call(inputs) = frame_input else { return None };
        (inputs.target_address == IDENTITY_PRECOMPILE).then(|| {
            FrameResult::Call(CallOutcome::new(
                InterpreterResult::new(
                    InstructionResult::Return,
                    Bytes::from(IDENTITY_OVERRIDE.to_be_bytes::<32>()),
                    Gas::new(inputs.gas_limit),
                ),
                inputs.return_memory_offset.clone(),
            ))
        })
    }

    fn call(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &mut CallInputs,
    ) -> Option<CallOutcome> {
        self.events.push(InspectedEvent::Call { target: inputs.target_address });
        None
    }

    fn call_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &CallInputs,
        _outcome: &mut CallOutcome,
    ) {
        self.events.push(InspectedEvent::CallEnd { target: inputs.target_address });
    }

    fn frame_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        frame_input: &FrameInput,
        _frame_result: &mut FrameResult,
    ) {
        if matches!(frame_input, FrameInput::Call(inputs) if inputs.target_address == IDENTITY_PRECOMPILE)
        {
            assert!(
                matches!(
                    self.events.last(),
                    Some(InspectedEvent::CallEnd { target }) if *target == IDENTITY_PRECOMPILE
                ),
                "frame_end must follow the short-circuited frame's call_end: {:?}",
                self.events
            );
            self.identity_frame_ends += 1;
        }
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

/// Reverts the call to [`SUCCESS_TARGET`] from `frame_end`, the rewrite
/// [`CallEndReverterRecorder`] makes from `call_end`.
#[derive(Default)]
struct FrameEndReverter {
    end: Option<SandboxEndOutcome>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for FrameEndReverter {
    fn frame_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        frame_input: &FrameInput,
        frame_result: &mut FrameResult,
    ) {
        if let (FrameInput::Call(inputs), FrameResult::Call(outcome)) = (frame_input, frame_result)
        {
            if inputs.target_address == SUCCESS_TARGET {
                outcome.result.result = InstructionResult::Revert;
                outcome.result.output = Bytes::new();
            }
        }
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

#[derive(Default)]
struct CallEndReverterRecorder {
    end: Option<SandboxEndOutcome>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for CallEndReverterRecorder {
    fn call_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &CallInputs,
        outcome: &mut CallOutcome,
    ) {
        if inputs.target_address == SUCCESS_TARGET {
            outcome.result.result = InstructionResult::Revert;
            outcome.result.output = Bytes::new();
        }
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

#[derive(Default)]
struct StepGasSurcharge {
    charged: bool,
    end: Option<SandboxEndOutcome>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for StepGasSurcharge {
    fn step(
        &mut self,
        interp: &mut Interpreter<EthInterpreter>,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
    ) {
        if !self.charged && interp.bytecode.opcode() == SSTORE {
            self.charged = true;
            let ok = interp.gas.record_regular_cost(STEP_GAS_SURCHARGE);
            assert!(ok, "surcharge must fit in remaining gas");
        }
    }

    fn sandbox_end(&mut self, outcome: &SandboxEndOutcome) {
        self.end = Some(outcome.clone());
    }
}

struct JournalWriter {
    deploy_address: Address,
    written: bool,
}

impl JournalWriter {
    fn new(deploy_address: Address) -> Self {
        Self { deploy_address, written: false }
    }
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for JournalWriter {
    fn step(
        &mut self,
        _interp: &mut Interpreter<EthInterpreter>,
        context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
    ) {
        if self.written {
            return;
        }
        self.written = true;
        context.journal_mut().load_account(self.deploy_address).expect("load deploy account");
        context
            .journal_mut()
            .sstore(self.deploy_address, JOURNAL_SLOT, JOURNAL_VALUE)
            .expect("journal sstore");
    }
}

/// Rewrites `msg.sender` of every CALL to `target` (a `prank`) and records the caller that
/// `call_end` is handed for that frame.
struct CallerPrank {
    target: Address,
    pranked: Address,
    call_end_caller: Option<Address>,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for CallerPrank {
    fn call(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &mut CallInputs,
    ) -> Option<CallOutcome> {
        if inputs.target_address == self.target {
            inputs.caller = self.pranked;
        }
        None
    }

    fn call_end(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &CallInputs,
        _outcome: &mut CallOutcome,
    ) {
        if inputs.target_address == self.target {
            self.call_end_caller = Some(inputs.caller);
        }
    }
}

/// Rewrites the creator of every CREATE issued by `creator` to `pranked`, leaving CREATEs
/// issued by anyone else (the sandbox's own top-level CREATE, deeper frames) untouched.
struct CreatorPrank {
    creator: Address,
    pranked: Address,
    rewritten: usize,
}

impl<E: mega_evm::ExternalEnvTypes> SandboxInspector<E> for CreatorPrank {
    fn create(
        &mut self,
        _context: &mut mega_evm::MegaContext<mega_evm::sandbox::SandboxDb<'_>, E>,
        inputs: &mut CreateInputs,
    ) -> Option<CreateOutcome> {
        if inputs.caller() == self.creator {
            inputs.set_call(self.pranked);
            self.rewritten += 1;
        }
        None
    }
}

fn slot_value(result: &ResultAndState<MegaHaltReason>, addr: Address, slot: U256) -> Option<U256> {
    result
        .state
        .get(&addr)
        .and_then(|account| account.storage.get(&slot).map(|storage| storage.present_value()))
}

fn account_has_code(result: &ResultAndState<MegaHaltReason>, addr: Address) -> bool {
    result.state.get(&addr).is_some_and(|account| {
        account.info.code.as_ref().is_some_and(|code| !code.is_empty()) ||
            account.info.code_hash != revm::primitives::KECCAK_EMPTY
    })
}

fn last_end(events: &[InspectedEvent]) -> SandboxEndOutcome {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            InspectedEvent::End(outcome) => Some(outcome.clone()),
            _ => None,
        })
        .expect("sandbox_end")
}

fn sandbox_applied_deployed_gas(events: &[InspectedEvent], case: &str) -> u64 {
    match last_end(events) {
        SandboxEndOutcome::Applied { completion: SandboxCompletionKind::Deployed, gas_used } => {
            gas_used
        }
        other => panic!("{case}: expected Applied(Deployed), got {other:?}"),
    }
}

/// No-intervention success deploy used as the control arm for CREATE short-circuit cases.
fn run_unintervened_success_deploy(
    spec: MegaSpecId,
    tx_bytes: Bytes,
    signer: Address,
) -> ResultAndState<MegaHaltReason> {
    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let mut db = funded_db(signer);
    let result = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::Applied { completion: SandboxCompletionKind::Deployed, .. } => {}
        other => panic!("{spec:?}: control arm expected Applied(Deployed), got {other:?}"),
    }
    assert!(account_has_code(&result, signer.create(0)), "{spec:?}: control arm deploys code");
    assert_control_signer_applied(&result, signer, spec);
    result
}

fn assert_control_signer_applied(
    result: &ResultAndState<MegaHaltReason>,
    signer: Address,
    spec: MegaSpecId,
) {
    let account = result.state.get(&signer).unwrap_or_else(|| {
        panic!("{spec:?}: control arm parent state must contain signer after apply")
    });
    assert!(account.is_touched(), "{spec:?}: control arm signer must be touched after apply");
    assert_eq!(account.info.nonce, 1, "{spec:?}: control arm signer nonce after apply");
    if spec.is_enabled(MegaSpecId::REX5) {
        assert_eq!(
            account.info.balance,
            U256::from(LARGE_SIGNER_BALANCE),
            "{spec:?}: REX5+ control arm signer balance stays at LARGE_SIGNER_BALANCE"
        );
    } else {
        assert!(
            account.info.balance < U256::from(LARGE_SIGNER_BALANCE),
            "{spec:?}: pre-REX5 control arm signer balance must drop, got {}",
            account.info.balance
        );
        let beneficiary = result.state.get(&Address::ZERO).unwrap_or_else(|| {
            panic!(
                "{spec:?}: pre-REX5 control arm parent state must contain beneficiary after apply"
            )
        });
        assert!(
            beneficiary.is_touched(),
            "{spec:?}: pre-REX5 control arm beneficiary must be touched after apply"
        );
        assert!(
            beneficiary.info.balance > U256::ZERO,
            "{spec:?}: pre-REX5 control arm beneficiary balance must increase after apply, got {}",
            beneficiary.info.balance
        );
    }
}

fn assert_parent_did_not_receive_sandbox_apply(
    result: &ResultAndState<MegaHaltReason>,
    signer: Address,
    deploy_address: Address,
    spec: MegaSpecId,
) {
    match result.state.get(&signer) {
        None => {}
        Some(account) => {
            assert!(
                !account.is_touched(),
                "{spec:?}: signer must not be touched when apply is skipped"
            );
            assert_eq!(
                account.info.balance,
                U256::from(LARGE_SIGNER_BALANCE),
                "{spec:?}: signer balance must stay at LARGE_SIGNER_BALANCE when apply is skipped"
            );
            assert_eq!(
                account.info.nonce, 0,
                "{spec:?}: signer nonce must stay 0 when apply is skipped"
            );
        }
    }

    // Tests use `MegaContext::new`, whose `BlockEnv` beneficiary defaults to `Address::ZERO`.
    // The outer tx still marks the coinbase touched; apply is visible here as a balance change.
    match result.state.get(&Address::ZERO) {
        None => {}
        Some(account) => {
            assert_eq!(
                account.info.balance,
                U256::ZERO,
                "{spec:?}: beneficiary balance must be unchanged when apply is skipped"
            );
        }
    }

    assert!(
        !account_has_code(result, deploy_address),
        "{spec:?}: parent must not hold code at deploy_address"
    );
    assert!(
        !account_has_code(result, OTHER_DEPLOY_ADDRESS),
        "{spec:?}: parent must not hold code at OTHER"
    );
    assert!(
        result.state.get(&OTHER_DEPLOY_ADDRESS).is_none_or(|account| {
            account.storage.is_empty() && account.info.code.as_ref().is_none_or(|c| c.is_empty())
        }),
        "{spec:?}: parent must not hold sandbox state at OTHER"
    );
    assert!(
        result.state.get(&deploy_address).is_none_or(|account| {
            account.storage.is_empty() && account.info.code.as_ref().is_none_or(|c| c.is_empty())
        }),
        "{spec:?}: parent must not hold sandbox state at deploy_address"
    );
}

#[test]
fn test_inspector_no_intervention_parity_across_specs_and_constructors() {
    let cases: [(&str, Bytes, bool, bool); 6] = [
        ("success", success_constructor(), false, false),
        ("revert", revert_constructor(), false, false),
        ("empty", empty_code_constructor(), false, false),
        ("calls_reverter", constructor_calls_reverter(), true, false),
        ("touches_sentinel", constructor_touches_sentinel(), false, true),
        ("split", split_create_initcode(), false, false),
    ];

    for spec in SPECS {
        for (name, init_code, with_reverter, with_sentinel) in &cases {
            let (tx_bytes, signer) = create_pre_eip155_deploy_tx(init_code.clone());
            let mut db_base = funded_db(signer);
            if *with_reverter {
                db_base.set_account_code(REVERTER, Bytes::from_static(&hex!("60006000fd")));
            }
            if *with_sentinel {
                db_base.set_account_balance(MERGE_FAIL_SENTINEL, U256::from(1));
            }
            let mut db_nop = db_base.clone();
            let mut db_tracer = db_base.clone();

            let (baseline, baseline_usage) = run_keyless_with_usage(RunConfig {
                spec,
                db: &mut db_base,
                tx_bytes: tx_bytes.clone(),
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                hook: None::<Rc<RefCell<RecordingHook>>>,
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });

            let nop = Rc::new(RefCell::new(NopSandboxInspector));
            let (nop_result, nop_usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
                spec,
                db: &mut db_nop,
                tx_bytes: tx_bytes.clone(),
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                inspector: Some(nop),
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });

            let case = format!("nop {name} {spec:?}");
            assert_result_and_state_eq(&nop_result, &baseline, &case);
            assert_usage_eq(nop_usage, baseline_usage, &case);

            let tracer = Rc::new(RefCell::new(TracingInspector::new(
                TracingInspectorConfig::default_parity(),
            )));
            let (traced, traced_usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
                spec,
                db: &mut db_tracer,
                tx_bytes,
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                inspector: Some(Rc::clone(&tracer)),
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });
            let case = format!("tracing {name} {spec:?}");
            assert_result_and_state_eq(&traced, &baseline, &case);
            assert_usage_eq(traced_usage, baseline_usage, &case);
            assert!(
                tracer.borrow().traces().nodes().iter().any(|node| node.trace.kind.is_any_create()),
                "{case}: TracingInspector must record a sandbox CREATE frame"
            );
        }
    }
}

#[test]
fn test_inspector_call_short_circuit_writes_override_and_still_emits_call_end() {
    for spec in SPECS {
        let (tx_bytes, signer) =
            create_pre_eip155_deploy_tx(constructor_calls_identity_and_stores_return());
        let deploy_address = signer.create(0);
        let mut db_ctrl = funded_db(signer);
        let mut db_int = db_ctrl.clone();

        let control = run_keyless(RunConfig {
            spec,
            db: &mut db_ctrl,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            hook: None::<Rc<RefCell<RecordingHook>>>,
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        assert_eq!(
            slot_value(&control, deploy_address, U256::ZERO),
            Some(IDENTITY_INPUT),
            "{spec:?}: control arm stores identity echo"
        );

        let inspector = Rc::new(RefCell::new(IdentityShortCircuit::default()));
        let result = run_keyless_inspector(InspectorRunConfig {
            spec,
            db: &mut db_int,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        assert_eq!(
            slot_value(&result, deploy_address, U256::ZERO),
            Some(IDENTITY_OVERRIDE),
            "{spec:?}: short-circuit arm stores override"
        );

        let events = inspector.borrow().events.clone();
        let call_ends = events
            .iter()
            .filter(|e| matches!(e, InspectedEvent::CallEnd { target } if *target == IDENTITY_PRECOMPILE))
            .count();
        assert_eq!(call_ends, 1, "{spec:?}: call_end on short-circuit frame once, got {events:?}");
        match last_end(&events) {
            SandboxEndOutcome::Applied { completion: SandboxCompletionKind::Deployed, .. } => {}
            other => panic!("{spec:?}: expected Applied(Deployed), got {other:?}"),
        }
    }
}

#[test]
fn test_inspector_create_short_circuit_address_mismatch_skips_apply() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
        let deploy_address = signer.create(0);

        let _control = run_unintervened_success_deploy(spec, tx_bytes.clone(), signer);

        let inspector = Rc::new(RefCell::new(CreateShortCircuit::new(Some(OTHER_DEPLOY_ADDRESS))));
        let mut db_int = funded_db(signer);
        let result = run_keyless_inspector(InspectorRunConfig {
            spec,
            db: &mut db_int,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        assert!(
            matches!(result.result, ExecutionResult::Revert { .. }),
            "{spec:?}: AddressMismatch is a reverting outer CALL: {:?}",
            result.result
        );
        let error = match &result.result {
            ExecutionResult::Revert { output, .. } => decode_error_result(output),
            other => panic!("{spec:?}: expected revert, got {other:?}"),
        };
        assert!(
            matches!(error, Some(KeylessDeployError::AddressMismatch)),
            "{spec:?}: expected AddressMismatch, got {error:?}"
        );
        match inspector.borrow().end.clone() {
            Some(SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::AddressMismatch }) => {}
            other => panic!("{spec:?}: expected NotApplied(AddressMismatch), got {other:?}"),
        }
        assert_parent_did_not_receive_sandbox_apply(&result, signer, deploy_address, spec);
    }
}

/// A `create` short-circuit that returns no address is rejected like an address mismatch:
/// the sandbox ran, so the outer call books the same gas and usage as the `Some(OTHER)`
/// arm, and nothing is applied.
#[test]
fn test_inspector_create_short_circuit_without_address_is_rejected() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
        let deploy_address = signer.create(0);
        let _control = run_unintervened_success_deploy(spec, tx_bytes.clone(), signer);

        let mut db_mismatch = funded_db(signer);
        let mismatch = Rc::new(RefCell::new(CreateShortCircuit::new(Some(OTHER_DEPLOY_ADDRESS))));
        let (mismatch_result, mismatch_usage) =
            run_keyless_inspector_with_usage(InspectorRunConfig {
                spec,
                db: &mut db_mismatch,
                tx_bytes: tx_bytes.clone(),
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                inspector: Some(Rc::clone(&mismatch)),
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });

        let mut db = funded_db(signer);
        let inspector = Rc::new(RefCell::new(CreateShortCircuit::new(None)));
        let (result, usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        assert_eq!(
            result.result.tx_gas_used(),
            mismatch_result.result.tx_gas_used(),
            "{spec:?}: address None books the same outer gas as an address mismatch"
        );
        assert_usage_eq(usage, mismatch_usage, &format!("{spec:?}: address None vs mismatch"));
        assert!(
            matches!(result.result, ExecutionResult::Revert { .. }),
            "{spec:?}: NoContractCreated reverts the outer CALL: {:?}",
            result.result
        );
        let error = match &result.result {
            ExecutionResult::Revert { output, .. } => decode_error_result(output),
            other => panic!("{spec:?}: expected revert, got {other:?}"),
        };
        assert!(
            matches!(error, Some(KeylessDeployError::NoContractCreated)),
            "{spec:?}: expected NoContractCreated, got {error:?}"
        );
        match inspector.borrow().end.clone() {
            Some(SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::Rejected }) => {}
            other => panic!("{spec:?}: expected NotApplied(Rejected), got {other:?}"),
        }
        assert!(
            result.state.get(&deploy_address).is_none_or(|account| {
                account.storage.is_empty() &&
                    account.info.code.as_ref().is_none_or(|c| c.is_empty())
            }),
            "{spec:?}: parent must not hold sandbox state"
        );
    }
}

/// Init code that emits one `LOG0` and returns empty runtime code.
fn logging_empty_code_constructor() -> Bytes {
    BytecodeBuilder::default().append_many([PUSH0, PUSH0, LOG0, PUSH0, PUSH0, RETURN]).build()
}

/// Asserts the outer call reverted with `AddressMismatch`, the hook saw
/// `NotApplied { AddressMismatch }`, and no sandbox state or log reached the parent.
fn assert_address_mismatch_not_applied(
    result: &ResultAndState<MegaHaltReason>,
    end: Option<SandboxEndOutcome>,
    signer: Address,
    case: &str,
    spec: MegaSpecId,
) {
    let error = match &result.result {
        ExecutionResult::Revert { output, .. } => decode_error_result(output),
        other => panic!("{case}: expected a reverting outer CALL, got {other:?}"),
    };
    assert!(
        matches!(error, Some(KeylessDeployError::AddressMismatch)),
        "{case}: expected AddressMismatch, got {error:?}"
    );
    match end {
        Some(SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::AddressMismatch }) => {}
        other => panic!("{case}: expected NotApplied(AddressMismatch), got {other:?}"),
    }
    assert!(result.result.logs().is_empty(), "{case}: no sandbox log reaches the parent");
    assert_parent_did_not_receive_sandbox_apply(result, signer, signer.create(0), spec);
}

/// The no-intervention control arm of an empty-code deploy: applied as `EmptyCode`, so the
/// signer's nonce bump reaches the parent.
fn run_unintervened_empty_code_deploy(spec: MegaSpecId, tx_bytes: Bytes, signer: Address) {
    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let mut db = funded_db(signer);
    let result = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::Applied { completion: SandboxCompletionKind::EmptyCode, .. } => {}
        other => panic!("{spec:?}: control arm expected Applied(EmptyCode), got {other:?}"),
    }
    assert_eq!(
        result.state.get(&signer).map(|account| account.info.nonce),
        Some(1),
        "{spec:?}: control arm applies the signer nonce bump"
    );
}

/// A `create_end` hook that moves the root CREATE to another address is rejected as
/// `AddressMismatch` when the constructor returns empty runtime code, exactly as it is for
/// a non-empty deploy: the address is checked before the empty-code classification. Covers
/// REX5+ `EmptyCode`, pre-REX5 `ExecutionFailed { EmptyCodeDeployed }`, and the REX6
/// same-transaction `SELFDESTRUCT` constructor.
#[test]
fn test_inspector_create_end_address_rewrite_with_empty_code_skips_apply() {
    let constructors = [
        ("logging_empty_code", logging_empty_code_constructor()),
        ("selfdestructing", selfdestructing_constructor()),
    ];
    for spec in SPECS {
        for (name, init_code) in &constructors {
            let case = format!("{name} {spec:?}");
            let (tx_bytes, signer) = create_pre_eip155_deploy_tx(init_code.clone());
            run_unintervened_empty_code_deploy(spec, tx_bytes.clone(), signer);

            let inspector =
                Rc::new(RefCell::new(CreateEndAddressRewriter::new(Some(OTHER_DEPLOY_ADDRESS))));
            let mut db = funded_db(signer);
            let result = run_keyless_inspector(InspectorRunConfig {
                spec,
                db: &mut db,
                tx_bytes,
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                inspector: Some(Rc::clone(&inspector)),
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });
            let end = inspector.borrow().end.clone();
            assert_address_mismatch_not_applied(&result, end, signer, &case, spec);
        }
    }
}

/// A `create` short-circuit that returns empty bytes at another address is rejected as
/// `AddressMismatch`, like the one-byte short-circuit in
/// `test_inspector_create_short_circuit_address_mismatch_skips_apply`.
#[test]
fn test_inspector_create_short_circuit_empty_output_address_mismatch_skips_apply() {
    for spec in SPECS {
        let case = format!("empty output {spec:?}");
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
        let _control = run_unintervened_success_deploy(spec, tx_bytes.clone(), signer);

        let inspector = Rc::new(RefCell::new(CreateShortCircuit::with_output(
            Some(OTHER_DEPLOY_ADDRESS),
            Bytes::new(),
        )));
        let mut db = funded_db(signer);
        let result = run_keyless_inspector(InspectorRunConfig {
            spec,
            db: &mut db,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let end = inspector.borrow().end.clone();
        assert_address_mismatch_not_applied(&result, end, signer, &case, spec);
    }
}

/// The outer call's own gas and usage, with nothing from a sandbox booked: the same keyless
/// call turned down before its sandbox runs anything. REX5+ uses the preflight, which refuses
/// it before any sandbox starts under a one-KV-update transaction limit (the outer call's own
/// update fills it, and the sandbox transaction needs one more). Pre-REX5 uses a signer that
/// cannot pay: the sandbox runner rejects it after `sandbox_start` and it returns through the
/// plain-rejection arm, which books nothing before REX5. Neither path goes through the
/// rejected-create arm under test, so the reference does not come from it.
fn outer_only_reference(spec: MegaSpecId, tx_bytes: Bytes, signer: Address) -> (u64, LimitUsage) {
    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (mut db, tx_limits, expected) = if spec.is_enabled(MegaSpecId::REX5) {
        (
            funded_db(signer),
            Some(EvmTxRuntimeLimits::no_limits().with_tx_kv_updates_limit(1)),
            "ParentBudgetExceeded",
        )
    } else {
        (MemoryDatabase::default(), None, "InsufficientBalance")
    };
    let (result, usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    let error = match &result.result {
        ExecutionResult::Revert { output, .. } => decode_error_result(output),
        other => panic!("{spec:?}: reference must revert, got {other:?}"),
    };
    let refused_before_the_sandbox = if spec.is_enabled(MegaSpecId::REX5) {
        matches!(error, Some(KeylessDeployError::ParentBudgetExceeded { .. })) &&
            rec.borrow().events.is_empty()
    } else {
        matches!(error, Some(KeylessDeployError::InsufficientBalance))
    };
    assert!(refused_before_the_sandbox, "{spec:?}: reference expected {expected}, got {error:?}");
    (result.result.tx_gas_used(), usage)
}

/// A successful root CREATE without the deploy address (no address, or another one) still
/// ran the sandbox. From REX5 the outer call books the sandbox's gas and usage and refunds the
/// rest of the reservation; before REX5 it books nothing from the sandbox.
#[test]
fn test_create_rejected_books_sandbox_usage_from_rex5_only() {
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    for spec in SPECS {
        let (reference_gas, reference) = outer_only_reference(spec, tx_bytes.clone(), signer);
        for (name, address, reason) in [
            ("mismatch", Some(OTHER_DEPLOY_ADDRESS), SandboxRejectKind::AddressMismatch),
            ("no address", None, SandboxRejectKind::Rejected),
        ] {
            let case = format!("{name} {spec:?}");
            let inspector = Rc::new(RefCell::new(CreateShortCircuit::new(address)));
            let mut db = funded_db(signer);
            let (result, usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
                spec,
                db: &mut db,
                tx_bytes: tx_bytes.clone(),
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                inspector: Some(Rc::clone(&inspector)),
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });
            assert_eq!(
                inspector.borrow().end,
                Some(SandboxEndOutcome::NotApplied { reason }),
                "{case}: sandbox end"
            );
            let gas = result.result.tx_gas_used();
            if spec.is_enabled(MegaSpecId::REX5) {
                assert!(
                    gas < LARGE_GAS_LIMIT_OVERRIDE,
                    "{case}: the unused reservation is refunded, got {gas}"
                );
                assert!(gas > reference_gas, "{case}: the sandbox's gas is charged, got {gas}");
                assert_eq!(
                    usage.kv_updates,
                    reference.kv_updates + 1,
                    "{case}: the sandbox transaction's account update is booked"
                );
                assert!(usage.data_size > reference.data_size, "{case}: sandbox data size booked");
                assert!(
                    usage.compute_gas > reference.compute_gas,
                    "{case}: sandbox compute gas booked"
                );
            } else {
                assert_eq!(gas, reference_gas, "{case}: no sandbox gas is charged");
                assert_usage_eq(usage, reference, &format!("{case}: no sandbox usage is booked"));
            }
        }
    }
}

/// From REX5 a sandbox that ran over the parent's budget halts the outer call as
/// `PostAccountingHalt`, even when a hook forces its root CREATE into a successful return at
/// another address or none. The limit is one below the compute gas a hook-free run of the same
/// deployment books. The over-budget root CREATE reaches the hook as a revert; the hook turns it
/// into a return, but the sandbox's own end-of-run limit check, which runs after every hook,
/// marks the run out of gas, so the outer call ends through the completed-run path. Without the
/// limit the same hook reaches the rejected-create path (`AddressMismatch` or `Rejected`). So
/// interventions on frames and outcomes never bring more than the parent's remaining budget
/// into the rejected-create path; `test_create_rejected_books_sandbox_usage_from_rex5_only` pins
/// what it books. A hook that replaces the sandbox's limit tracker does overflow it there
/// (`test_create_rejected_post_accounting_halts_when_a_hook_replaces_the_sandbox_limits`).
#[test]
fn test_create_end_forced_success_does_not_escape_the_parent_limit() {
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    for spec in [MegaSpecId::REX5, MegaSpecId::REX6] {
        let used = parent_compute_gas_used(spec, signer, tx_bytes.clone());
        let over_budget = EvmTxRuntimeLimits::no_limits().with_tx_compute_gas_limit(used - 1);
        for (name, address, rejection) in [
            ("mismatch", Some(OTHER_DEPLOY_ADDRESS), SandboxRejectKind::AddressMismatch),
            ("no address", None, SandboxRejectKind::Rejected),
        ] {
            for (limits, root_result, reason) in [
                (None, InstructionResult::Return, rejection),
                (
                    Some(over_budget),
                    InstructionResult::Revert,
                    SandboxRejectKind::PostAccountingHalt,
                ),
            ] {
                let case = format!("{name} {spec:?} limited={}", limits.is_some());
                let inspector =
                    Rc::new(RefCell::new(CreateEndAddressRewriter::forcing_return(address)));
                let mut db = funded_db(signer);
                let result = run_keyless_inspector(InspectorRunConfig {
                    spec,
                    db: &mut db,
                    tx_bytes: tx_bytes.clone(),
                    gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                    inspector: Some(Rc::clone(&inspector)),
                    tx_limits: limits,
                    outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
                });
                assert_eq!(
                    inspector.borrow().root_result,
                    Some(root_result),
                    "{case}: root CREATE before the hook"
                );
                assert_eq!(
                    inspector.borrow().end,
                    Some(SandboxEndOutcome::NotApplied { reason }),
                    "{case}: sandbox end"
                );
                if limits.is_some() {
                    assert!(
                        matches!(result.result, ExecutionResult::Halt { .. }),
                        "{case}: the outer call halts, got {:?}",
                        result.result
                    );
                }
                assert_parent_did_not_receive_sandbox_apply(
                    &result,
                    signer,
                    signer.create(0),
                    spec,
                );
            }
        }
    }
}

/// From REX5 the rejected-create path books the sandbox's usage before it reports the
/// rejection, and usage over the parent's limit halts the outer call as `PostAccountingHalt`.
/// Interventions on frames and outcomes cannot carry a successful CREATE past the sandbox's own
/// limit checks (`test_create_end_forced_success_does_not_escape_the_parent_limit`), but a hook
/// also holds the sandbox's context and can replace its limit tracker. The outer transaction
/// here allows two KV updates and the outer call uses one, so the sandbox's own limit would
/// stop it; with the tracker replaced the sandbox's root CREATE succeeds, the hook moves or
/// drops its address, and the usage the sandbox reports takes the parent to three. Without the
/// outer limit the same hook ends in the plain rejection, so the halt comes from the
/// rejected-create path's post-accounting.
#[test]
fn test_create_rejected_post_accounting_halts_when_a_hook_replaces_the_sandbox_limits() {
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    let kv_limit = EvmTxRuntimeLimits::no_limits().with_tx_kv_updates_limit(2);
    for spec in [MegaSpecId::REX5, MegaSpecId::REX6] {
        for (name, address, rejection) in [
            ("mismatch", Some(OTHER_DEPLOY_ADDRESS), SandboxRejectKind::AddressMismatch),
            ("no address", None, SandboxRejectKind::Rejected),
        ] {
            for (tx_limits, reason) in
                [(None, rejection), (Some(kv_limit), SandboxRejectKind::PostAccountingHalt)]
            {
                let case = format!("{name} {spec:?} limited={}", tx_limits.is_some());
                let inspector = Rc::new(RefCell::new(LimitTrackerSwap::new(spec, address)));
                let mut db = funded_db(signer);
                let result = run_keyless_inspector(InspectorRunConfig {
                    spec,
                    db: &mut db,
                    tx_bytes: tx_bytes.clone(),
                    gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                    inspector: Some(Rc::clone(&inspector)),
                    tx_limits,
                    outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
                });
                assert!(inspector.borrow().swapped, "{case}: the hook replaced the tracker");
                assert_eq!(
                    inspector.borrow().end,
                    Some(SandboxEndOutcome::NotApplied { reason }),
                    "{case}: sandbox end"
                );
                if tx_limits.is_some() {
                    match &result.result {
                        ExecutionResult::Halt { reason, .. } => assert_eq!(
                            *reason,
                            MegaHaltReason::KVUpdateLimitExceeded { limit: 2, actual: 3 },
                            "{case}: outer halt"
                        ),
                        other => panic!("{case}: the outer call halts, got {other:?}"),
                    }
                }
                assert_parent_did_not_receive_sandbox_apply(
                    &result,
                    signer,
                    signer.create(0),
                    spec,
                );
            }
        }
    }
}

#[test]
fn test_inspector_call_end_rewrite_reverts_constructor() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(constructor_calls_success_target());
        let mut db_ctrl = funded_db(signer);
        db_ctrl.set_account_code(SUCCESS_TARGET, Bytes::from_static(&[0x00]));
        let mut db_int = db_ctrl.clone();

        let control_rec = Rc::new(RefCell::new(RecordingInspector::default()));
        let control = run_keyless_inspector(InspectorRunConfig {
            spec,
            db: &mut db_ctrl,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&control_rec)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        match last_end(&control_rec.borrow().events) {
            SandboxEndOutcome::Applied { completion: SandboxCompletionKind::Deployed, .. } => {}
            other => panic!("{spec:?}: control expected Applied(Deployed), got {other:?}"),
        }
        assert!(control.result.is_success(), "{spec:?}: control deploys");

        let inspector = Rc::new(RefCell::new(CallEndReverterRecorder::default()));
        let result = run_keyless_inspector(InspectorRunConfig {
            spec,
            db: &mut db_int,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        match inspector.borrow().end.clone() {
            Some(SandboxEndOutcome::Applied {
                completion: SandboxCompletionKind::ExecutionFailed,
                ..
            }) => {}
            other => panic!("{spec:?}: expected Applied(ExecutionFailed), got {other:?}"),
        }
        assert!(result.result.is_success(), "{spec:?}: execution-failed is success-style outer");
    }
}

/// A `frame_start` short-circuit lands exactly like the same outcome returned from `call`:
/// the constructor stores the override, result, state, and usage match the `call` arm, the
/// `call` hook is skipped for the short-circuited frame, and `call_end` then `frame_end`
/// still close it once.
#[test]
fn test_inspector_frame_start_short_circuit_matches_the_call_short_circuit() {
    for spec in SPECS {
        let (tx_bytes, signer) =
            create_pre_eip155_deploy_tx(constructor_calls_identity_and_stores_return());
        let deploy_address = signer.create(0);
        let mut db_call = funded_db(signer);
        let mut db_frame = db_call.clone();

        let (call_arm, call_usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_call,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::new(RefCell::new(IdentityShortCircuit::default()))),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let inspector = Rc::new(RefCell::new(FrameStartIdentityShortCircuit::default()));
        let (frame_arm, frame_usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_frame,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });

        let case = format!("frame_start vs call short-circuit {spec:?}");
        assert_eq!(
            slot_value(&frame_arm, deploy_address, U256::ZERO),
            Some(IDENTITY_OVERRIDE),
            "{case}: the constructor stores the override"
        );
        assert_result_and_state_eq(&frame_arm, &call_arm, &case);
        assert_usage_eq(frame_usage, call_usage, &case);

        let inspector = inspector.borrow();
        let identity_calls = inspector
            .events
            .iter()
            .filter(
                |e| matches!(e, InspectedEvent::Call { target } if *target == IDENTITY_PRECOMPILE),
            )
            .count();
        let identity_call_ends = inspector
            .events
            .iter()
            .filter(|e| matches!(e, InspectedEvent::CallEnd { target } if *target == IDENTITY_PRECOMPILE))
            .count();
        assert_eq!(identity_calls, 0, "{case}: call is skipped: {:?}", inspector.events);
        assert_eq!(identity_call_ends, 1, "{case}: call_end still runs: {:?}", inspector.events);
        assert_eq!(inspector.identity_frame_ends, 1, "{case}: frame_end still runs once");
        match inspector.end.clone() {
            Some(SandboxEndOutcome::Applied {
                completion: SandboxCompletionKind::Deployed,
                ..
            }) => {}
            other => panic!("{case}: expected Applied(Deployed), got {other:?}"),
        }
    }
}

/// A `frame_end` rewrite of a call outcome is kept exactly like the same rewrite made in
/// `call_end`: the constructor sees the call revert, and result, state, and usage match.
#[test]
fn test_inspector_frame_end_rewrite_matches_the_call_end_rewrite() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(constructor_calls_success_target());
        let mut db_call_end = funded_db(signer);
        db_call_end.set_account_code(SUCCESS_TARGET, Bytes::from_static(&[0x00]));
        let mut db_frame_end = db_call_end.clone();

        let call_end_hook = Rc::new(RefCell::new(CallEndReverterRecorder::default()));
        let (call_end_arm, call_end_usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_call_end,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&call_end_hook)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let frame_end_hook = Rc::new(RefCell::new(FrameEndReverter::default()));
        let (frame_end_arm, frame_end_usage) =
            run_keyless_inspector_with_usage(InspectorRunConfig {
                spec,
                db: &mut db_frame_end,
                tx_bytes,
                gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
                inspector: Some(Rc::clone(&frame_end_hook)),
                tx_limits: None,
                outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
            });

        let case = format!("frame_end vs call_end rewrite {spec:?}");
        for (arm, end) in [
            ("call_end", call_end_hook.borrow().end.clone()),
            ("frame_end", frame_end_hook.borrow().end.clone()),
        ] {
            match end {
                Some(SandboxEndOutcome::Applied {
                    completion: SandboxCompletionKind::ExecutionFailed,
                    ..
                }) => {}
                other => {
                    panic!("{case}: {arm} arm expected Applied(ExecutionFailed), got {other:?}")
                }
            }
        }
        assert_result_and_state_eq(&frame_end_arm, &call_end_arm, &case);
        assert_usage_eq(frame_end_usage, call_end_usage, &case);
    }
}

#[test]
fn test_inspector_step_records_exact_sandbox_gas_surcharge() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
        let mut db_base = funded_db(signer);
        let mut db_int = db_base.clone();

        let control_rec = Rc::new(RefCell::new(RecordingInspector::default()));
        let (baseline, _) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_base,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&control_rec)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let baseline_sandbox = match last_end(&control_rec.borrow().events) {
            SandboxEndOutcome::Applied {
                completion: SandboxCompletionKind::Deployed,
                gas_used,
            } => gas_used,
            other => panic!("{spec:?}: baseline expected Applied(Deployed), got {other:?}"),
        };

        let inspector = Rc::new(RefCell::new(StepGasSurcharge::default()));
        let (result, _) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_int,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::clone(&inspector)),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        match inspector.borrow().end.clone() {
            Some(SandboxEndOutcome::Applied {
                completion: SandboxCompletionKind::Deployed,
                gas_used,
            }) => {
                assert_eq!(
                    gas_used,
                    baseline_sandbox + STEP_GAS_SURCHARGE,
                    "{spec:?}: sandbox_end.gas_used"
                );
            }
            other => panic!("{spec:?}: expected Applied(Deployed), got {other:?}"),
        }

        // Outer CALL gas: pre-REX5 the signer pays sandbox gas, so the surcharge stays
        // inside the sandbox. REX5+ pre-debits the reservation on the outer frame and
        // refunds unused, so the extra 1_000 is billed to the outer tx.
        let expected_outer_delta = match spec {
            MegaSpecId::REX2 | MegaSpecId::REX3 | MegaSpecId::REX4 => 0,
            MegaSpecId::REX5 | MegaSpecId::REX6 => STEP_GAS_SURCHARGE,
            other => panic!("unexpected spec {other:?}"),
        };
        assert_eq!(
            result.result.tx_gas_used(),
            baseline.result.tx_gas_used() + expected_outer_delta,
            "{spec:?}: outer gas_used (got {}, baseline {})",
            result.result.tx_gas_used(),
            baseline.result.tx_gas_used()
        );
    }
}

#[test]
fn test_inspector_journal_write_commits_on_success_and_rolls_back_on_revert() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
        let deploy_address = signer.create(0);
        let mut db_base = funded_db(signer);
        let mut db_int = db_base.clone();

        let (baseline, baseline_usage) = run_keyless_with_usage(RunConfig {
            spec,
            db: &mut db_base,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            hook: None::<Rc<RefCell<RecordingHook>>>,
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let inspector = Rc::new(RefCell::new(JournalWriter::new(deploy_address)));
        let (result, usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_int,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(inspector),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        assert_eq!(
            slot_value(&result, deploy_address, JOURNAL_SLOT),
            Some(JOURNAL_VALUE),
            "{spec:?}: successful deploy keeps journal write"
        );
        assert_usage_eq(usage, baseline_usage, &format!("journal success {spec:?}"));
        let _ = baseline;

        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(revert_constructor());
        let deploy_address = signer.create(0);
        let mut db_base = funded_db(signer);
        let mut db_int = db_base.clone();
        let (baseline, baseline_usage) = run_keyless_with_usage(RunConfig {
            spec,
            db: &mut db_base,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            hook: None::<Rc<RefCell<RecordingHook>>>,
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let inspector = Rc::new(RefCell::new(JournalWriter::new(deploy_address)));
        let (result, usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_int,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(inspector),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        assert_ne!(
            slot_value(&result, deploy_address, JOURNAL_SLOT),
            Some(JOURNAL_VALUE),
            "{spec:?}: reverted constructor must not keep journal write"
        );
        assert_usage_eq(usage, baseline_usage, &format!("journal revert {spec:?}"));
        let _ = baseline;
    }
}

fn run_inspector_empty_and_crowded_parent_env(
    spec: MegaSpecId,
    tx_bytes: Bytes,
    signer: Address,
) -> (ResultAndState<MegaHaltReason>, u64, ResultAndState<MegaHaltReason>, u64, Vec<InspectedEvent>)
{
    let mut db_empty = funded_db(signer);
    let mut db_crowded = db_empty.clone();

    let empty_rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let empty = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db_empty,
        tx_bytes: tx_bytes.clone(),
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&empty_rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    let empty_sandbox_gas =
        sandbox_applied_deployed_gas(&empty_rec.borrow().events, &format!("empty {spec:?}"));

    let crowded_rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let crowded = run_keyless_inspector_with_parent_env(
        spec,
        &mut db_crowded,
        tx_bytes,
        crowded_parent_env(),
        Some(Rc::clone(&crowded_rec)),
    );
    let crowded_events = crowded_rec.borrow().events.clone();
    let crowded_sandbox_gas =
        sandbox_applied_deployed_gas(&crowded_events, &format!("crowded {spec:?}"));

    (empty, empty_sandbox_gas, crowded, crowded_sandbox_gas, crowded_events)
}

#[test]
fn test_inspector_pre_rex4_crowded_parent_env_keeps_empty_env_gas() {
    for spec in [MegaSpecId::REX2, MegaSpecId::REX3] {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
        let (empty, empty_sandbox_gas, crowded, crowded_sandbox_gas, crowded_events) =
            run_inspector_empty_and_crowded_parent_env(spec, tx_bytes, signer);

        assert_eq!(
            crowded_sandbox_gas, empty_sandbox_gas,
            "{spec:?}: crowded parent env must not change pre-REX4 sandbox gas"
        );
        assert_eq!(
            crowded.result.tx_gas_used(),
            empty.result.tx_gas_used(),
            "{spec:?}: crowded parent env must not change pre-REX4 outer gas"
        );
        assert_result_and_state_eq(
            &crowded,
            &empty,
            &format!("pre-REX4 crowded vs empty parent env {spec:?}"),
        );
        assert!(
            crowded_events.iter().any(|e| matches!(e, InspectedEvent::Step(_))),
            "{spec:?}: opcode event stream must be non-empty: {crowded_events:?}"
        );
    }

    // REX4 shares the parent env, so crowded buckets must change sandbox gas.
    // This arm proves the equality above can fail when env freezing is absent.
    let spec = MegaSpecId::REX4;
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    let (_empty, empty_sandbox_gas, _crowded, crowded_sandbox_gas, _) =
        run_inspector_empty_and_crowded_parent_env(spec, tx_bytes, signer);
    assert_ne!(
        crowded_sandbox_gas, empty_sandbox_gas,
        "{spec:?}: crowded parent env must change sandbox gas once env sharing is on"
    );
    assert_eq!(empty_sandbox_gas, 129_528, "{spec:?}: empty-env sandbox gas (env-freeze baseline)");
    assert_eq!(
        crowded_sandbox_gas, 493_528,
        "{spec:?}: crowded-env sandbox gas (env-sharing witness)"
    );
}

#[test]
fn test_setting_a_hook_replaces_the_previous_and_clear_restores_parity() {
    let spec = MegaSpecId::REX5;
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());

    let mut db_obs_then_insp = funded_db(signer);
    let hook = Rc::new(RefCell::new(RecordingHook::default()));
    let inspector = Rc::new(RefCell::new(RecordingInspector::default()));
    let mut context = MegaContext::new(&mut db_obs_then_insp, spec);
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    context.set_keyless_sandbox_hook(Rc::clone(&hook));
    context.set_keyless_sandbox_hook(Rc::clone(&inspector));
    let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
    let tx = keyless_deploy_call_tx(tx_bytes.clone(), LARGE_GAS_LIMIT_OVERRIDE);
    alloy_evm::Evm::transact_raw(&mut evm, tx).expect("transact");
    assert!(
        hook.borrow().events.is_empty(),
        "the first hook must be displaced by the second: {:?}",
        hook.borrow().events
    );
    assert!(
        inspector.borrow().events.iter().any(|e| matches!(e, InspectedEvent::Start)),
        "the hook that replaced the first must receive events"
    );

    let mut db_insp_then_obs = funded_db(signer);
    let hook = Rc::new(RefCell::new(RecordingHook::default()));
    let inspector = Rc::new(RefCell::new(RecordingInspector::default()));
    let mut context = MegaContext::new(&mut db_insp_then_obs, spec);
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    context.set_keyless_sandbox_hook(Rc::clone(&inspector));
    context.set_keyless_sandbox_hook(Rc::clone(&hook));
    let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
    let tx = keyless_deploy_call_tx(tx_bytes.clone(), LARGE_GAS_LIMIT_OVERRIDE);
    alloy_evm::Evm::transact_raw(&mut evm, tx).expect("transact");
    assert!(
        inspector.borrow().events.is_empty(),
        "the first hook must be displaced by the second: {:?}",
        inspector.borrow().events
    );
    assert!(
        hook.borrow().events.iter().any(|e| matches!(e, InspectedEvent::Start)),
        "the hook that replaced the first must receive events"
    );

    let mut db_cleared = funded_db(signer);
    let mut db_base = db_cleared.clone();
    let mut context = MegaContext::new(&mut db_cleared, spec);
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    context.set_keyless_sandbox_hook(Rc::new(RefCell::new(NopSandboxInspector)));
    context.clear_keyless_sandbox_hook();
    let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
    let tx = keyless_deploy_call_tx(tx_bytes.clone(), LARGE_GAS_LIMIT_OVERRIDE);
    let cleared = alloy_evm::Evm::transact_raw(&mut evm, tx).expect("transact");
    let cleared_usage = evm.ctx_ref().additional_limit.borrow().get_usage();
    let (baseline, baseline_usage) = run_keyless_with_usage(RunConfig {
        spec,
        db: &mut db_base,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        hook: None::<Rc<RefCell<RecordingHook>>>,
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    assert_result_and_state_eq(&cleared, &baseline, "cleared hook");
    assert_usage_eq(cleared_usage, baseline_usage, "cleared hook");
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "set sandbox hook after external envs are wired")]
fn test_with_external_envs_panics_in_debug_when_inspector_is_attached() {
    let mut context = MegaContext::new(revm::database::EmptyDB::default(), MegaSpecId::REX4);
    context.set_keyless_sandbox_hook(Rc::new(RefCell::new(NopSandboxInspector)));
    let _ = context.with_external_envs(TestExternalEnvs::<std::convert::Infallible>::new().into());
}

#[test]
fn test_inspector_reaches_all_seven_sandbox_end_outcomes() {
    let spec = MegaSpecId::REX5;

    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    let mut db = funded_db(signer);
    let deployed = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::Applied { completion: SandboxCompletionKind::Deployed, .. } => {}
        other => panic!("Deployed: {other:?}"),
    }
    assert_control_signer_applied(&deployed, signer, spec);

    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(empty_code_constructor());
    let mut db = funded_db(signer);
    let _ = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::Applied { completion: SandboxCompletionKind::EmptyCode, .. } => {}
        other => panic!("EmptyCode: {other:?}"),
    }

    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(revert_constructor());
    let mut db = funded_db(signer);
    let _ = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::Applied {
            completion: SandboxCompletionKind::ExecutionFailed, ..
        } => {}
        other => panic!("ExecutionFailed: {other:?}"),
    }

    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (tx_bytes, _signer) =
        create_pre_eip155_deploy_tx_with_value(success_constructor(), U256::from(1));
    let mut db = MemoryDatabase::default();
    let _ = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::Rejected } => {}
        other => panic!("Rejected: {other:?}"),
    }

    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    let used = parent_compute_gas_used(spec, signer, tx_bytes.clone());
    let limits = EvmTxRuntimeLimits::no_limits().with_tx_compute_gas_limit(used.saturating_sub(1));
    let mut db = funded_db(signer);
    let _ = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: Some(limits),
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::PostAccountingHalt } => {}
        other => panic!("PostAccountingHalt: {other:?}"),
    }

    let rec = Rc::new(RefCell::new(RecordingInspector::default()));
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(constructor_touches_sentinel());
    let mut inner = funded_db(signer);
    inner.set_account_balance(MERGE_FAIL_SENTINEL, U256::from(1));
    let mut db = ErrorInjectingDatabase::new(inner);
    db.fail_on_account = Some(MERGE_FAIL_SENTINEL);
    db.fail_on_account_skip = 1;
    let mut context = MegaContext::new(&mut db, spec);
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    context.set_keyless_sandbox_hook(Rc::clone(&rec));
    let mut evm = MegaEvm::new(context).with_inspector(NoOpInspector);
    let tx = keyless_deploy_call_tx(tx_bytes, LARGE_GAS_LIMIT_OVERRIDE);
    alloy_evm::Evm::transact_raw(&mut evm, tx).expect("outer transact");
    match last_end(&rec.borrow().events) {
        SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::ApplyFailed } => {}
        other => panic!("ApplyFailed: {other:?}"),
    }

    let rec = Rc::new(RefCell::new(CreateShortCircuit::new(Some(OTHER_DEPLOY_ADDRESS))));
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(success_constructor());
    let deploy_address = signer.create(0);
    let mut db = funded_db(signer);
    let mismatch = run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes,
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(Rc::clone(&rec)),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    });
    let end = rec.borrow().end.clone();
    match end {
        Some(SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::AddressMismatch }) => {}
        other => panic!("AddressMismatch: {other:?}"),
    }
    assert_parent_did_not_receive_sandbox_apply(&mismatch, signer, deploy_address, spec);
}

/// Runs `tx_bytes` with `inspector` attached, after `setup` has seeded the funded database.
fn run_pranked<I>(
    spec: MegaSpecId,
    tx_bytes: &Bytes,
    signer: Address,
    inspector: Rc<RefCell<I>>,
    setup: impl Fn(&mut MemoryDatabase),
) -> ResultAndState<MegaHaltReason>
where
    I: SandboxInspector<EmptyExternalEnv> + 'static,
{
    let mut db = funded_db(signer);
    setup(&mut db);
    run_keyless_inspector(InspectorRunConfig {
        spec,
        db: &mut db,
        tx_bytes: tx_bytes.clone(),
        gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
        inspector: Some(inspector),
        tx_limits: None,
        outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
    })
}

fn address_word(address: Address) -> U256 {
    U256::from_be_slice(address.as_slice())
}

/// A `call` hook that rewrites `inputs.caller` — a Foundry-style `prank`. The callee sees the
/// pranked `msg.sender`, `call_end` is handed the rewritten inputs, and the rest of the
/// deployment (address, signer accounting, apply) matches the unpranked control arm.
#[test]
fn test_inspector_call_prank_rewrites_msg_sender() {
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(constructor_calls_caller_sink());
    let deploy_address = signer.create(0);
    let setup = |db: &mut MemoryDatabase| {
        db.set_account_code(CALLER_SINK, Bytes::from_static(&CALLER_SINK_RUNTIME));
    };

    for spec in SPECS {
        let control =
            run_pranked(spec, &tx_bytes, signer, Rc::new(RefCell::new(NopSandboxInspector)), setup);
        assert_eq!(
            slot_value(&control, CALLER_SINK, U256::ZERO),
            Some(address_word(deploy_address)),
            "{spec:?}: control arm: the constructor is the callee's msg.sender"
        );
        assert!(account_has_code(&control, deploy_address), "{spec:?}: control arm deploys");
        assert_control_signer_applied(&control, signer, spec);

        let prank = Rc::new(RefCell::new(CallerPrank {
            target: CALLER_SINK,
            pranked: PRANKED,
            call_end_caller: None,
        }));
        let pranked = run_pranked(spec, &tx_bytes, signer, Rc::clone(&prank), setup);
        assert_eq!(
            slot_value(&pranked, CALLER_SINK, U256::ZERO),
            Some(address_word(PRANKED)),
            "{spec:?}: the callee observed the pranked msg.sender"
        );
        assert_eq!(
            prank.borrow().call_end_caller,
            Some(PRANKED),
            "{spec:?}: call_end receives the rewritten inputs"
        );
        assert!(account_has_code(&pranked, deploy_address), "{spec:?}: prank arm still deploys");
        assert_control_signer_applied(&pranked, signer, spec);
        assert_eq!(
            pranked.result.tx_gas_used(),
            control.result.tx_gas_used(),
            "{spec:?}: rewriting the caller does not change the outer gas"
        );
    }
}

/// A `create` hook that rewrites the creator of the nested CREATE: the child lands at the
/// pranked account's address and consumes that account's nonce instead of the parent's, the
/// parent stores the moved address, and CREATEs issued by other frames (the sandbox's own
/// top-level CREATE, the grandchild) are untouched.
#[test]
fn test_inspector_create_prank_moves_nested_child_to_pranked_creator() {
    let (tx_bytes, signer) = create_pre_eip155_deploy_tx(deep_mixed_init(REVERTER));
    let parent = signer.create(0);
    let control_child = parent.create(1);
    let pranked_child = PRANKED.create(0);
    let grandchild = pranked_child.create(1);
    let setup = |db: &mut MemoryDatabase| {
        db.set_account_code(REVERTER, Bytes::from_static(&REVERTING_RUNTIME));
    };

    for spec in SPECS {
        let control =
            run_pranked(spec, &tx_bytes, signer, Rc::new(RefCell::new(NopSandboxInspector)), setup);
        assert!(account_has_code(&control, parent), "{spec:?}: control arm deploys the parent");
        assert!(account_has_code(&control, control_child), "{spec:?}: control child address");
        assert_eq!(
            slot_value(&control, parent, U256::ZERO),
            Some(address_word(control_child)),
            "{spec:?}: control arm stores the child at parent.create(1)"
        );
        assert_eq!(control.state[&parent].info.nonce, 2, "{spec:?}: the parent created once");
        assert!(!control.state.contains_key(&PRANKED), "{spec:?}: control arm never touches it");

        let prank =
            Rc::new(RefCell::new(CreatorPrank { creator: parent, pranked: PRANKED, rewritten: 0 }));
        let pranked = run_pranked(spec, &tx_bytes, signer, Rc::clone(&prank), setup);
        assert_eq!(prank.borrow().rewritten, 1, "{spec:?}: only the parent's CREATE is rewritten");
        assert!(account_has_code(&pranked, parent), "{spec:?}: prank arm deploys the parent");
        assert!(account_has_code(&pranked, pranked_child), "{spec:?}: child moved to PRANKED");
        assert!(!account_has_code(&pranked, control_child), "{spec:?}: nothing at the old slot");
        assert!(
            account_has_code(&pranked, grandchild),
            "{spec:?}: grandchild under the moved child"
        );
        assert_eq!(
            slot_value(&pranked, parent, U256::ZERO),
            Some(address_word(pranked_child)),
            "{spec:?}: the constructor stored the moved address"
        );
        assert_eq!(
            pranked.state[&parent].info.nonce, 1,
            "{spec:?}: the parent's nonce not consumed"
        );
        assert_eq!(
            pranked.state[&PRANKED].info.nonce, 1,
            "{spec:?}: the pranked creator's nonce is"
        );
        assert_control_signer_applied(&pranked, signer, spec);
    }
}

/// The trait's default `selfdestruct` body is inert: a defaults-only inspector attached to a
/// constructor that self-destructs leaves result, state, and usage identical to the no-hook run.
#[test]
fn test_defaults_only_inspector_is_inert_on_selfdestruct() {
    for spec in SPECS {
        let (tx_bytes, signer) = create_pre_eip155_deploy_tx(selfdestructing_constructor());
        let mut db_base = funded_db(signer);
        let mut db_nop = db_base.clone();

        let (baseline, baseline_usage) = run_keyless_with_usage(RunConfig {
            spec,
            db: &mut db_base,
            tx_bytes: tx_bytes.clone(),
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            hook: None::<Rc<RefCell<RecordingHook>>>,
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let (inspected, inspected_usage) = run_keyless_inspector_with_usage(InspectorRunConfig {
            spec,
            db: &mut db_nop,
            tx_bytes,
            gas_limit_override: LARGE_GAS_LIMIT_OVERRIDE,
            inspector: Some(Rc::new(RefCell::new(NopSandboxInspector))),
            tx_limits: None,
            outer_gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        });
        let case = format!("defaults-only inspector selfdestruct {spec:?}");
        assert!(baseline.result.is_success(), "{case}: {:?}", baseline.result);
        assert_result_and_state_eq(&inspected, &baseline, &case);
        assert_usage_eq(inspected_usage, baseline_usage, &case);
    }
}
