//! The inspected instruction loop's paths that do not involve SELFDESTRUCT.
//!
//! Inspected frames run on mega-evm's copy of revm-inspector's instruction loop. Besides the
//! selfdestruct callback, the loop has two paths that ordinary execution rarely takes: it stops
//! before an instruction when the inspector's `step` hook has already ended the frame, and it skips
//! the `log` callback when a LOG instruction halts the frame instead of appending a log.
//!
//! Both paths are independent of the spec, so each test runs on every spec. A test whose inspector
//! only observes also compares the inspected run with a run without an inspector (result, state
//! and resource usage); a test whose inspector ends the frame pins what the loop does instead.

use alloy_primitives::{Bytes, U256};
use mega_evm::{test_utils::BytecodeBuilder, MegaSpecId, MegaTransactionOutcome};
use revm::{
    bytecode::opcode::{CALL, GAS, LOG0, POP, PUSH0, SSTORE, STATICCALL},
    context::result::{ExecutionResult, SuccessReason},
    inspector::InspectorEvent,
    interpreter::{interpreter_types::Jumps, CallScheme, InstructionResult},
    primitives::Log,
};

use super::inspector_selfdestruct::{
    call_tx, funded_db, run_events, run_intervened, CONTRACT, OUTER,
};

/// The value of `CONTRACT`'s storage slot 0 after the transaction, if the transaction wrote it.
fn slot_zero(outcome: &MegaTransactionOutcome) -> Option<U256> {
    outcome
        .state
        .get(&CONTRACT)
        .and_then(|account| account.storage.get(&U256::ZERO))
        .map(|slot| slot.present_value)
}

/// An inspector that ends the frame from its `step` hook stops the loop before the instruction
/// runs: right after `step`, the loop sees the frame has ended and leaves without executing the
/// instruction or calling `step_end` for it.
///
/// `CONTRACT` runs `PUSH1 1, PUSH0, SSTORE, STOP`, and the inspector ends the frame with `Stop`
/// when it reaches `SSTORE`. Expected on every spec: without the intervention the transaction
/// writes slot 0; with it, the transaction succeeds with `Stop` and writes nothing, and the
/// inspector records three steps, of which the last, `SSTORE`, never ends.
#[test]
fn test_inspector_ending_frame_in_step_skips_the_instruction() {
    let code =
        BytecodeBuilder::default().push_number(1u8).append(PUSH0).append(SSTORE).stop().build();
    let db = funded_db().account_code(CONTRACT, code);
    let tx = call_tx(CONTRACT, 0);

    for &spec in MegaSpecId::ALL {
        // Without the intervention the SSTORE runs.
        let (observed, _) = run_events(spec, &db, &tx);
        assert!(observed.result.is_success(), "{spec:?}: got {:?}", observed.result);
        assert_eq!(slot_zero(&observed), Some(U256::from(1)), "{spec:?}");

        let (outcome, events) = run_intervened(spec, &db, &tx, |interp, _context| {
            if interp.bytecode.opcode() == SSTORE {
                interp.halt(InstructionResult::Stop);
            }
        });
        assert!(
            matches!(outcome.result, ExecutionResult::Success { reason: SuccessReason::Stop, .. }),
            "{spec:?}: got {:?}",
            outcome.result,
        );
        assert_eq!(slot_zero(&outcome), None, "{spec:?}: the skipped SSTORE wrote the slot");

        // `(opcode, whether step_end ran)` for every step the inspector saw.
        let steps: Vec<(String, bool)> = events
            .into_iter()
            .filter_map(|event| match event {
                InspectorEvent::Step(step) => Some((step.opcode_name, step.after.is_some())),
                _ => None,
            })
            .collect();
        assert_eq!(
            steps,
            vec![
                ("PUSH1".to_string(), true),
                ("PUSH0".to_string(), true),
                ("SSTORE".to_string(), false)
            ],
            "{spec:?}",
        );
    }
}

/// `CALL(gas, CONTRACT, 0, 0, 0, 0, 0)`, then `STATICCALL(gas, CONTRACT, 0, 0, 0, 0)`, each
/// followed by `POP`, then `STOP`.
fn call_then_staticcall_code() -> Bytes {
    BytecodeBuilder::default()
        .append_many([PUSH0, PUSH0, PUSH0, PUSH0, PUSH0])
        .push_address(CONTRACT)
        .append(GAS)
        .append(CALL)
        .append(POP)
        .append_many([PUSH0, PUSH0, PUSH0, PUSH0])
        .push_address(CONTRACT)
        .append(GAS)
        .append(STATICCALL)
        .append(POP)
        .stop()
        .build()
}

/// A LOG that halts its frame reports no `log` callback. The loop reads the new log as the
/// journal's last one, so it first checks whether the LOG ended the frame; a LOG in a STATICCALL
/// frame halts with `StateChangeDuringStaticCall` and appends nothing, which would leave an earlier
/// LOG's log in last place.
///
/// `OUTER` CALLs `CONTRACT` (`PUSH0, PUSH0, LOG0, STOP`), whose `LOG0` succeeds, then STATICCALLs
/// it, whose `LOG0` halts the inner frame. Expected on every spec: the transaction succeeds, the
/// STATICCALL frame ends with `StateChangeDuringStaticCall`, and the inspector receives exactly one
/// log, from the CALL, rather than that log a second time for the halted `LOG0`.
#[test]
fn test_log_halted_in_static_call_reports_no_log() {
    let log_code = BytecodeBuilder::default().append_many([PUSH0, PUSH0, LOG0]).stop().build();
    let db = funded_db()
        .account_code(OUTER, call_then_staticcall_code())
        .account_code(CONTRACT, log_code);
    let tx = call_tx(OUTER, 0);
    let emitted = Log::new_unchecked(CONTRACT, vec![], Bytes::new());

    for &spec in MegaSpecId::ALL {
        let (outcome, events) = run_events(spec, &db, &tx);
        assert!(outcome.result.is_success(), "{spec:?}: got {:?}", outcome.result);

        let static_call_results: Vec<InstructionResult> = events
            .iter()
            .filter_map(|event| match event {
                InspectorEvent::Call { inputs, outcome }
                    if inputs.scheme == CallScheme::StaticCall =>
                {
                    outcome.as_ref().map(|outcome| outcome.result.result)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            static_call_results,
            vec![InstructionResult::StateChangeDuringStaticCall],
            "{spec:?}",
        );

        let logs: Vec<Log> = events
            .into_iter()
            .filter_map(|event| match event {
                InspectorEvent::Log(log) => Some(log),
                _ => None,
            })
            .collect();
        assert_eq!(logs, vec![emitted.clone()], "{spec:?}");
    }
}
