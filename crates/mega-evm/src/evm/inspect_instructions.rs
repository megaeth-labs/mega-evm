//! A copy of revm-inspector 21.0.3 `handler::inspect_instructions` with revm #3805 applied.
//!
//! After a SELFDESTRUCT, revm-inspector 21.0.3 passes the last journal entry to
//! [`Inspector::selfdestruct`], even when that entry is older than the instruction. A SELFDESTRUCT
//! that appends no entry (under EIP-6780, a pre-existing contract that names itself as the
//! beneficiary) is then reported with an older entry's values, such as the transaction's value
//! transfer. revm #3805 records the journal length before each instruction and reads only the
//! entries appended after that point. These are the SELFDESTRUCT's own entries, unless an
//! inspector's `step_end` hook also writes to the journal.
//!
//! mega-evm stays on revm 40, whose revm-inspector does not have that change, so the inspected
//! frame loop (`inspect_frame_run`) calls this copy instead of revm's. Apart from the #3805 change,
//! the copy differs from revm only in import paths and visibility.
//!
//! Delete this module and switch `inspect_frame_run` back to revm-inspector's
//! `inspect_instructions` once the revm-inspector that mega-evm depends on contains #3805: its
//! `handler.rs` then tracks `instruction_journal_i`.

// The copy keeps revm's formatting rather than this repository's, so it diffs cleanly against
// revm-inspector's `handler.rs`.
#![cfg_attr(rustfmt, rustfmt::skip)]

use revm::{
    bytecode::opcode,
    context::{ContextTr, JournalEntry, JournalTr},
    inspector::{Inspector, JournalExt},
    interpreter::{
        instructions::{GasTable, InstructionTable},
        interpreter_types::{Jumps, LoopControl},
        Host, InstructionResult, Interpreter, InterpreterAction, InterpreterTypes,
    },
    primitives::hints_util::cold_path,
};

/// Run Interpreter loop with inspection support.
///
/// This function is used to inspect the Interpreter loop.
/// It will call [`Inspector::step`] and [`Inspector::step_end`] after each instruction.
/// And [`Inspector::log`],[`Inspector::selfdestruct`] for each log and selfdestruct instruction.
pub(super) fn inspect_instructions<CTX, IT>(
    context: &mut CTX,
    interpreter: &mut Interpreter<IT>,
    mut inspector: impl Inspector<CTX, IT>,
    instructions: &InstructionTable<IT, CTX>,
    gas_table: &GasTable,
) -> InterpreterAction
where
    CTX: ContextTr<Journal: JournalExt> + Host,
    IT: InterpreterTypes,
{
    let mut instruction_journal_i = None;
    loop {
        inspector.step(interpreter, context);
        if interpreter.bytecode.is_end() {
            cold_path();
            break;
        }

        let opcode = interpreter.bytecode.opcode();
        instruction_journal_i = Some(context.journal().journal().len());
        if let Err(e) = interpreter.step(instructions, gas_table, context) {
            cold_path();
            if interpreter.bytecode.action().is_none() {
                interpreter.halt(e);
            }
        }

        if (opcode::LOG0..=opcode::LOG4).contains(&opcode) {
            inspect_log(interpreter, context, &mut inspector);
        }

        inspector.step_end(interpreter, context);

        if interpreter.bytecode.is_end() {
            cold_path();
            break;
        }
    }

    let next_action = interpreter.take_next_action();

    // Handle selfdestruct.
    if let InterpreterAction::Return(result) = &next_action {
        if result.result == InstructionResult::SelfDestruct {
            if let Some(journal_i) = instruction_journal_i {
                inspect_selfdestruct(context, &mut inspector, journal_i);
            }
        }
    }

    next_action
}

#[inline(never)]
#[cold]
fn inspect_log<CTX, IT>(
    interpreter: &mut Interpreter<IT>,
    context: &mut CTX,
    inspector: &mut impl Inspector<CTX, IT>,
) where
    CTX: ContextTr<Journal: JournalExt> + Host,
    IT: InterpreterTypes,
{
    // `LOG*` instruction reverted.
    if interpreter
        .bytecode
        .action()
        .as_ref()
        .is_some_and(|x| x.is_return())
    {
        return;
    }

    let log = context.journal_mut().logs().last().unwrap().clone();
    inspector.log_full(interpreter, context, log);
}

#[inline(never)]
#[cold]
fn inspect_selfdestruct<CTX, IT>(
    context: &mut CTX,
    inspector: &mut impl Inspector<CTX, IT>,
    journal_i: usize,
) where
    CTX: ContextTr<Journal: JournalExt> + Host,
    IT: InterpreterTypes,
{
    let entry = context
        .journal_mut()
        .journal()
        .get(journal_i..)
        .and_then(|entries| entries.last());

    if let Some(
        JournalEntry::AccountDestroyed {
            address: contract,
            target: to,
            had_balance: balance,
            ..
        }
        | JournalEntry::BalanceTransfer {
            from: contract,
            to,
            balance,
            ..
        },
    ) = entry
    {
        inspector.selfdestruct(*contract, *to, *balance);
    }
}
