//! The inspector's `selfdestruct` callback must describe the SELFDESTRUCT that just ran.
//!
//! The inspected loop reports a SELFDESTRUCT through the journal entry that the opcode appended:
//! `AccountDestroyed` for a contract created in the same transaction, `BalanceTransfer` for a
//! pre-existing contract sending its balance elsewhere. Under EIP-6780 a pre-existing contract that
//! names itself as the beneficiary changes no state and appends no entry. Its SELFDESTRUCT must
//! fire no callback; it must not report whichever older entry happens to be last in the journal,
//! such as the value transfer of the transaction or of the enclosing CALL.
//!
//! Every [`MegaSpecId`] runs revm's journal with Prague rules (`into_op_spec` is `ISTHMUS` for all
//! of them), so EIP-6780 applies wherever SELFDESTRUCT executes. Where it executes, per spec:
//!
//! | Spec                                    | SELFDESTRUCT handler                      |
//! | --------------------------------------- | ----------------------------------------- |
//! | `EQUIVALENCE`, `MINI_REX_1`             | revm's opcode, mainnet table              |
//! | `MINI_REX`, `MINI_REX_2`, `REX`, `REX1` | `control::invalid`: the transaction halts |
//! | `REX2`, `REX3`                          | compute-gas wrapper around revm's opcode  |
//! | `REX4`                                  | adds the beneficiary volatile guard       |
//! | `REX5`, `REX6`                          | adds new-beneficiary storage gas          |
//!
//! None of the wrappers appends a journal entry (the REX5+ storage-gas wrapper reads accounts
//! through `inspect_account`, which does not warm them), so on every executing spec the entries a
//! SELFDESTRUCT appends are exactly revm's. The expected callbacks below are therefore the same on
//! every executing spec.
//!
//! Every test whose inspector only observes also runs the transaction without an inspector and
//! asserts that the result, the state and the resource usage are identical: the fix changes the
//! callback only. One test uses an inspector that executes a SELFDESTRUCT itself; it pins the
//! callback the loop gives such an inspector instead.

use alloy_primitives::{address, Address, Bytes, U256};
use mega_evm::{
    test_utils::{BytecodeBuilder, MemoryDatabase},
    EmptyExternalEnv, MegaContext, MegaEvm, MegaSpecId, MegaTransaction, MegaTransactionNew as _,
    MegaTransactionOutcome,
};
use revm::{
    bytecode::opcode::{ADDRESS, CALL, GAS, POP, PUSH0, SELFDESTRUCT},
    context::{
        result::{ExecutionResult, SuccessReason},
        tx::TxEnvBuilder,
        TxEnv,
    },
    inspector::{InspectorEvent, InspectorEvmTr, TestInspector},
    interpreter::{
        interpreter::EthInterpreter,
        interpreter_types::{InputsTr, Jumps},
        CallInputs, CallOutcome, CreateInputs, CreateOutcome, Host, InstructionResult, Interpreter,
    },
    primitives::Log,
    Inspector,
};

const CALLER: Address = address!("0000000000000000000000000000000000380500");
pub(super) const CONTRACT: Address = address!("0000000000000000000000000000000000380501");
pub(super) const OUTER: Address = address!("0000000000000000000000000000000000380502");
const BENEFICIARY: Address = address!("0000000000000000000000000000000000380599");

const CALLER_BALANCE: u64 = 1_000_000_000_000;
const GAS_LIMIT: u64 = 10_000_000;

/// The specs on which SELFDESTRUCT executes.
const SELFDESTRUCT_SPECS: [MegaSpecId; 7] = [
    MegaSpecId::EQUIVALENCE,
    MegaSpecId::MINI_REX_1,
    MegaSpecId::REX2,
    MegaSpecId::REX3,
    MegaSpecId::REX4,
    MegaSpecId::REX5,
    MegaSpecId::REX6,
];

/// The specs whose instruction table maps SELFDESTRUCT to `control::invalid`.
const SELFDESTRUCT_DISABLED_SPECS: [MegaSpecId; 4] =
    [MegaSpecId::MINI_REX, MegaSpecId::MINI_REX_2, MegaSpecId::REX, MegaSpecId::REX1];

/// One `Inspector::selfdestruct` callback: `(contract, beneficiary, value)`.
type Selfdestruct = (Address, Address, U256);

/// The context every test runs on.
pub(super) type TestContext = MegaContext<MemoryDatabase, EmptyExternalEnv>;

fn context(spec: MegaSpecId, db: MemoryDatabase) -> TestContext {
    let mut context = MegaContext::new(db, spec);
    context.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });
    context
}

fn mega_tx(tx: &TxEnv) -> MegaTransaction {
    let mut tx = MegaTransaction::new(tx.clone());
    tx.enveloped_tx = Some(Bytes::new());
    tx
}

/// Runs `tx` on `spec` once with a [`TestInspector`] and once without an inspector.
///
/// Asserts that both runs produce the same result, state and resource usage, then returns the
/// inspected outcome and every event the inspector recorded.
pub(super) fn run_events(
    spec: MegaSpecId,
    db: &MemoryDatabase,
    tx: &TxEnv,
) -> (MegaTransactionOutcome, Vec<InspectorEvent>) {
    let mut plain_evm = MegaEvm::new(context(spec, db.clone()));
    let plain = plain_evm.execute_transaction(mega_tx(tx)).expect("plain run must execute");

    let mut inspected_evm =
        MegaEvm::new(context(spec, db.clone())).with_inspector(TestInspector::new());
    let inspected =
        inspected_evm.execute_transaction(mega_tx(tx)).expect("inspected run must execute");

    assert_eq!(inspected.result, plain.result, "{spec:?}: the inspector changed the result");
    assert_eq!(inspected.state, plain.state, "{spec:?}: the inspector changed the state");
    assert_eq!(
        (
            inspected.data_size,
            inspected.kv_updates,
            inspected.compute_gas_used,
            inspected.state_growth_used
        ),
        (plain.data_size, plain.kv_updates, plain.compute_gas_used, plain.state_growth_used),
        "{spec:?}: the inspector changed the resource usage",
    );

    let events = InspectorEvmTr::inspector(&mut inspected_evm).get_events();
    (inspected, events)
}

/// The selfdestruct callbacks among `events`, in order.
fn selfdestructs(events: Vec<InspectorEvent>) -> Vec<Selfdestruct> {
    events
        .into_iter()
        .filter_map(|event| match event {
            InspectorEvent::Selfdestruct { address, beneficiary, value } => {
                Some((address, beneficiary, value))
            }
            _ => None,
        })
        .collect()
}

/// [`run_events`], keeping only the selfdestruct callbacks.
fn run(
    spec: MegaSpecId,
    db: &MemoryDatabase,
    tx: &TxEnv,
) -> (MegaTransactionOutcome, Vec<Selfdestruct>) {
    let (outcome, events) = run_events(spec, db, tx);
    (outcome, selfdestructs(events))
}

/// A [`TestInspector`] that also acts from its `step` hook.
///
/// It records every callback as [`TestInspector`] does. In `step`, after recording the step, it
/// passes the interpreter and the context to `intervene`, which may change them, for example by
/// ending the frame.
struct InterveningInspector<F> {
    recorder: TestInspector,
    intervene: F,
}

impl<F> Inspector<TestContext, EthInterpreter> for InterveningInspector<F>
where
    F: FnMut(&mut Interpreter<EthInterpreter>, &mut TestContext),
{
    fn step(&mut self, interp: &mut Interpreter<EthInterpreter>, context: &mut TestContext) {
        self.recorder.step(interp, context);
        (self.intervene)(interp, context);
    }

    fn step_end(&mut self, interp: &mut Interpreter<EthInterpreter>, context: &mut TestContext) {
        self.recorder.step_end(interp, context);
    }

    fn log(&mut self, context: &mut TestContext, log: Log) {
        Inspector::<TestContext, EthInterpreter>::log(&mut self.recorder, context, log);
    }

    fn call(&mut self, context: &mut TestContext, inputs: &mut CallInputs) -> Option<CallOutcome> {
        Inspector::<TestContext, EthInterpreter>::call(&mut self.recorder, context, inputs)
    }

    fn call_end(
        &mut self,
        context: &mut TestContext,
        inputs: &CallInputs,
        outcome: &mut CallOutcome,
    ) {
        Inspector::<TestContext, EthInterpreter>::call_end(
            &mut self.recorder,
            context,
            inputs,
            outcome,
        );
    }

    fn create(
        &mut self,
        context: &mut TestContext,
        inputs: &mut CreateInputs,
    ) -> Option<CreateOutcome> {
        Inspector::<TestContext, EthInterpreter>::create(&mut self.recorder, context, inputs)
    }

    fn create_end(
        &mut self,
        context: &mut TestContext,
        inputs: &CreateInputs,
        outcome: &mut CreateOutcome,
    ) {
        Inspector::<TestContext, EthInterpreter>::create_end(
            &mut self.recorder,
            context,
            inputs,
            outcome,
        );
    }

    fn selfdestruct(&mut self, contract: Address, target: Address, value: U256) {
        Inspector::<TestContext, EthInterpreter>::selfdestruct(
            &mut self.recorder,
            contract,
            target,
            value,
        );
    }
}

/// Runs `tx` on `spec` with an [`InterveningInspector`] that calls `intervene` from every `step`.
///
/// An inspector that intervenes may change the execution, so unlike [`run_events`] this does not
/// compare the run with one without an inspector. Returns the outcome and every recorded event.
pub(super) fn run_intervened<F>(
    spec: MegaSpecId,
    db: &MemoryDatabase,
    tx: &TxEnv,
    intervene: F,
) -> (MegaTransactionOutcome, Vec<InspectorEvent>)
where
    F: FnMut(&mut Interpreter<EthInterpreter>, &mut TestContext),
{
    let inspector = InterveningInspector { recorder: TestInspector::new(), intervene };
    let mut evm = MegaEvm::new(context(spec, db.clone())).with_inspector(inspector);
    let outcome = evm.execute_transaction(mega_tx(tx)).expect("inspected run must execute");
    let events = InspectorEvmTr::inspector(&mut evm).recorder.get_events();
    (outcome, events)
}

fn balance(outcome: &MegaTransactionOutcome, address: Address) -> U256 {
    outcome.state.get(&address).map(|account| account.info.balance).unwrap_or_default()
}

/// `ADDRESS SELFDESTRUCT`: the contract names itself as the beneficiary.
fn selfdestruct_to_self_code() -> Bytes {
    BytecodeBuilder::default().append(ADDRESS).append(SELFDESTRUCT).build()
}

/// `PUSH20 BENEFICIARY SELFDESTRUCT`.
fn selfdestruct_to_beneficiary_code() -> Bytes {
    BytecodeBuilder::default().push_address(BENEFICIARY).append(SELFDESTRUCT).build()
}

/// `CALL(gas, CONTRACT, value, 0, 0, 0, 0)` followed by `POP` and `STOP`.
fn call_contract_code(value: u64) -> Bytes {
    BytecodeBuilder::default()
        .append_many([PUSH0, PUSH0, PUSH0, PUSH0])
        .push_number(value)
        .push_address(CONTRACT)
        .append(GAS)
        .append(CALL)
        .append(POP)
        .stop()
        .build()
}

pub(super) fn call_tx(to: Address, value: u64) -> TxEnv {
    TxEnvBuilder::default()
        .caller(CALLER)
        .call(to)
        .value(U256::from(value))
        .gas_limit(GAS_LIMIT)
        .build_fill()
}

fn create_tx(init_code: Bytes, value: u64) -> TxEnv {
    TxEnvBuilder::default()
        .caller(CALLER)
        .create()
        .data(init_code)
        .value(U256::from(value))
        .gas_limit(GAS_LIMIT)
        .build_fill()
}

pub(super) fn funded_db() -> MemoryDatabase {
    MemoryDatabase::default().account_balance(CALLER, U256::from(CALLER_BALANCE))
}

/// A pre-existing contract that selfdestructs to itself, called by a transaction with value.
///
/// The SELFDESTRUCT appends no journal entry, so the last entry is the transaction's value
/// transfer `CALLER -> CONTRACT`. Reporting that entry was the bug: the callback fired as
/// `(CALLER, CONTRACT, value)`. Expected per spec: on every executing spec the transaction
/// succeeds, the value stays with the contract and no callback fires; on every disabled spec the
/// transaction halts and no callback fires.
#[test]
fn test_selfdestruct_to_self_reports_no_stale_tx_value_transfer() {
    const VALUE: u64 = 459;
    let db = funded_db().account_code(CONTRACT, selfdestruct_to_self_code());
    let tx = call_tx(CONTRACT, VALUE);

    // Together the two lists name every spec, so a new spec has to be classified here.
    let mut classified: Vec<MegaSpecId> =
        SELFDESTRUCT_SPECS.iter().chain(&SELFDESTRUCT_DISABLED_SPECS).copied().collect();
    classified.sort();
    assert_eq!(classified, MegaSpecId::ALL, "every spec must be classified");

    // Collect every spec before asserting, so a failure lists all of them.
    let mut observed = Vec::new();
    for &spec in MegaSpecId::ALL {
        let (outcome, selfdestructs) = run(spec, &db, &tx);
        if SELFDESTRUCT_SPECS.contains(&spec) {
            assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
            assert_eq!(balance(&outcome, CONTRACT), U256::from(VALUE), "{spec:?}");
        } else {
            assert!(outcome.result.is_halt(), "{spec:?}: got {:?}", outcome.result);
        }
        observed.push((spec, selfdestructs));
    }
    let expected: Vec<_> = MegaSpecId::ALL.iter().map(|&spec| (spec, vec![])).collect();
    assert_eq!(
        observed, expected,
        "a selfdestruct to self that appends no journal entry must not report the transaction's \
         value transfer, and a disabled SELFDESTRUCT must not report at all",
    );
}

/// The same bug shape one frame down: the enclosing CALL's value transfer `OUTER -> CONTRACT` is
/// the last journal entry when the pre-existing `CONTRACT` selfdestructs to itself. Expected on
/// every executing spec: the inner call succeeds (the value stays with `CONTRACT`) and no callback
/// fires.
#[test]
fn test_nested_selfdestruct_to_self_reports_no_stale_call_value_transfer() {
    const VALUE: u64 = 77;
    let db = funded_db()
        .account_code(OUTER, call_contract_code(VALUE))
        .account_balance(OUTER, U256::from(VALUE))
        .account_code(CONTRACT, selfdestruct_to_self_code());
    let tx = call_tx(OUTER, 0);

    // Collect every spec before asserting, so a failure lists all of them.
    let mut observed = Vec::new();
    for spec in SELFDESTRUCT_SPECS {
        let (outcome, selfdestructs) = run(spec, &db, &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
        // The inner call kept the value, so it reached and completed its SELFDESTRUCT.
        assert_eq!(balance(&outcome, CONTRACT), U256::from(VALUE), "{spec:?}");
        observed.push((spec, selfdestructs));
    }
    let expected: Vec<_> = SELFDESTRUCT_SPECS.iter().map(|&spec| (spec, vec![])).collect();
    assert_eq!(
        observed, expected,
        "a selfdestruct to self that appends no journal entry must not report the enclosing \
         call's value transfer",
    );
}

/// A pre-existing contract with a balance selfdestructs to another address. The opcode appends
/// `BalanceTransfer(CONTRACT -> BENEFICIARY, balance)`, where the balance includes the
/// transaction's value. Expected on every executing spec: exactly that callback.
#[test]
fn test_selfdestruct_to_other_address_reports_contract_balance() {
    const PRESET: u64 = 1_000;
    const VALUE: u64 = 23;
    let db = funded_db()
        .account_code(CONTRACT, selfdestruct_to_beneficiary_code())
        .account_balance(CONTRACT, U256::from(PRESET));
    let tx = call_tx(CONTRACT, VALUE);
    let balance_at_selfdestruct = U256::from(PRESET + VALUE);

    for spec in SELFDESTRUCT_SPECS {
        let (outcome, selfdestructs) = run(spec, &db, &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
        assert_eq!(balance(&outcome, BENEFICIARY), balance_at_selfdestruct, "{spec:?}");
        assert_eq!(
            selfdestructs,
            vec![(CONTRACT, BENEFICIARY, balance_at_selfdestruct)],
            "{spec:?}"
        );
    }
}

/// A pre-existing contract with no balance selfdestructs to another address. The opcode still
/// appends `BalanceTransfer(CONTRACT -> BENEFICIARY, 0)`. Expected on every executing spec: exactly
/// that callback, with a zero value.
#[test]
fn test_selfdestruct_with_zero_balance_reports_zero_value() {
    let db = funded_db().account_code(CONTRACT, selfdestruct_to_beneficiary_code());
    let tx = call_tx(CONTRACT, 0);

    for spec in SELFDESTRUCT_SPECS {
        let (outcome, selfdestructs) = run(spec, &db, &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
        assert_eq!(selfdestructs, vec![(CONTRACT, BENEFICIARY, U256::ZERO)], "{spec:?}");
    }
}

/// A contract created by the transaction selfdestructs in its init code to another address. The
/// opcode appends `AccountDestroyed(created -> BENEFICIARY, value)`. Expected on every executing
/// spec: exactly that callback.
#[test]
fn test_same_tx_created_selfdestruct_to_other_address_reports_destroyed_account() {
    const VALUE: u64 = 31;
    let created = CALLER.create(0);
    let tx = create_tx(selfdestruct_to_beneficiary_code(), VALUE);

    for spec in SELFDESTRUCT_SPECS {
        let (outcome, selfdestructs) = run(spec, &funded_db(), &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
        assert_eq!(balance(&outcome, BENEFICIARY), U256::from(VALUE), "{spec:?}");
        assert_eq!(selfdestructs, vec![(created, BENEFICIARY, U256::from(VALUE))], "{spec:?}");
    }
}

/// A contract created by the transaction selfdestructs in its init code to itself. Unlike a
/// pre-existing contract, it is destroyed, and the opcode appends
/// `AccountDestroyed(created -> created, value)`. Expected on every executing spec: exactly that
/// callback.
#[test]
fn test_same_tx_created_selfdestruct_to_self_reports_destroyed_account() {
    const VALUE: u64 = 41;
    let created = CALLER.create(0);
    let tx = create_tx(selfdestruct_to_self_code(), VALUE);

    for spec in SELFDESTRUCT_SPECS {
        let (outcome, selfdestructs) = run(spec, &funded_db(), &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
        assert_eq!(selfdestructs, vec![(created, created, U256::from(VALUE))], "{spec:?}");
    }
}

/// A pre-existing contract with a balance selfdestructs to another address inside a nested call.
/// Expected on every executing spec: exactly the inner frame's
/// `BalanceTransfer(CONTRACT -> BENEFICIARY, balance)` callback.
#[test]
fn test_nested_selfdestruct_to_other_address_reports_contract_balance() {
    const PRESET: u64 = 500;
    let db = funded_db()
        .account_code(OUTER, call_contract_code(0))
        .account_code(CONTRACT, selfdestruct_to_beneficiary_code())
        .account_balance(CONTRACT, U256::from(PRESET));
    let tx = call_tx(OUTER, 0);

    for spec in SELFDESTRUCT_SPECS {
        let (outcome, selfdestructs) = run(spec, &db, &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);
        assert_eq!(balance(&outcome, BENEFICIARY), U256::from(PRESET), "{spec:?}");
        assert_eq!(selfdestructs, vec![(CONTRACT, BENEFICIARY, U256::from(PRESET))], "{spec:?}");
    }
}

/// An inspector that executes a SELFDESTRUCT itself from its `step` hook, as the first instruction
/// after a frame resumes, gets no callback for it. This boundary comes with the revm #3805 change:
/// the loop marks where an instruction's journal entries begin only before an instruction it runs
/// itself, and a frame that resumes after a call enters the loop afresh, with no mark.
///
/// `OUTER` calls `CONTRACT`. When `OUTER` resumes, before its `POP` runs, the inspector
/// selfdestructs `OUTER` to `BENEFICIARY` through the host and ends the frame with `SelfDestruct`.
/// The inspector bypasses the instruction table, so the path is the same on every spec, including
/// those whose table disables the opcode. Expected on every spec: the transaction succeeds with
/// `SelfDestruct`, `OUTER`'s balance has moved to `BENEFICIARY` (so the journal holds the
/// transfer), and no callback fires.
#[test]
fn test_inspector_executed_selfdestruct_on_frame_resume_reports_nothing() {
    const PRESET: u64 = 700;
    let db = funded_db()
        .account_code(OUTER, call_contract_code(0))
        .account_balance(OUTER, U256::from(PRESET))
        .account_code(CONTRACT, BytecodeBuilder::default().stop().build());
    let tx = call_tx(OUTER, 0);

    for &spec in MegaSpecId::ALL {
        let (outcome, events) = run_intervened(spec, &db, &tx, |interp, context| {
            // `POP` is the first instruction `OUTER` runs after its CALL returns.
            let frame = interp.input.target_address();
            if frame == OUTER && interp.bytecode.opcode() == POP {
                Host::selfdestruct(context, frame, BENEFICIARY, false)
                    .expect("the beneficiary must load");
                interp.halt(InstructionResult::SelfDestruct);
            }
        });
        assert!(
            matches!(
                outcome.result,
                ExecutionResult::Success { reason: SuccessReason::SelfDestruct, .. }
            ),
            "{spec:?}: got {:?}",
            outcome.result,
        );
        assert_eq!(balance(&outcome, BENEFICIARY), U256::from(PRESET), "{spec:?}");
        assert_eq!(balance(&outcome, OUTER), U256::ZERO, "{spec:?}");
        assert_eq!(selfdestructs(events), vec![], "{spec:?}");
    }
}
