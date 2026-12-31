//! The live system address runs no delegated code (`SATIN-MST-011`): a call opcode or a transaction
//! whose code address is that address, when its account holds an EIP-7702 delegation indicator, is
//! answered as a call to an account with no code. The delegate is not loaded and its access not
//! charged; the indicator stays in the account's code, which `EXTCODE*` and an authorization read
//! as for any account. Once the address is no longer the live system address, its delegation is
//! followed again.
//!
//! evm2 follows an indicator inside its call body and its first frame's preparation, with no hook
//! to skip it, so a call of the live system address takes [`call_with`] here, evm2's body without
//! the delegate's step, and a transaction's first frame is built here ([`first_frame`]) when its
//! recipient holds an indicator. Any other code at the address runs as evm2 runs it.

use crate::MegaTypes;
use alloy_primitives::{Address, Bytes, U256};
use core::ops::Range;
use evm2::{
    Evm, EvmTypesHost,
    bytecode::Bytecode,
    ethereum::InitialFrame,
    interpreter::{
        Gas, GasTracker, Host, InstrStop, InterpreterState, Message, MessageExt, MessageKind,
        MessageResult, StackMut, Word,
        instructions::{
            AccountLoadSite, BudgetUse, ReserveDraw, gas_budget, give_back_state_gas,
            merge_returned_gas, spend_reserve_first, spend_state_with_share_reserve_first,
        },
    },
    utils::WordExt,
    version::{GasId, StateGasSite},
};

type Result<T = ()> = core::result::Result<T, InstrStop>;

/// Takes the delegation indicator of the live system address, `live`, out of `message`, which was
/// to run it: the call is then answered as one to an account with no code. Reached by a call whose
/// target is that address, and by one whose target delegates to it.
pub fn drop_indicator<T: EvmTypesHost>(live: Option<Address>, message: &mut Message<T>) {
    if message.code.is_eip7702() && live == Some(message.code_address) {
        message.code = Bytecode::default();
    }
}

/// The first frame of a transaction calling `to`, when `to` is the live system address, `live`, and
/// holds a delegation indicator: a call to an account with no code on the whole of `tx_gas`. The
/// account is not empty, so its start charges nothing. `None` for every other transaction, whose
/// first frame evm2 prepares.
pub fn first_frame(
    host: &mut Evm<'_, MegaTypes>,
    live: Option<Address>,
    caller: Address,
    to: Address,
    input: &Bytes,
    value: U256,
    tx_gas: &GasTracker,
) -> evm2::registry::HandlerResult<Option<InitialFrame<MegaTypes>>> {
    if live != Some(to) || !host.state_mut().account(&to)?.load_code()?.is_eip7702() {
        return Ok(None);
    }
    let message = MessageExt {
        kind: MessageKind::Call,
        depth: host.initial_call_depth(),
        gas_limit: tx_gas.remaining(),
        reservoir: tx_gas.reservoir(),
        destination: to,
        call_target: to,
        caller,
        input: input.clone().into(),
        value,
        code_address: to,
        ..MessageExt::default()
    };
    Ok(Some(InitialFrame {
        message,
        charged_state_gas: 0,
        charged_state_gas_from_reservoir: 0,
        runtime_oog: false,
    }))
}

fn memory_range<T: EvmTypesHost>(
    gas: &mut Gas,
    state: &mut InterpreterState<'_, '_, T>,
    offset: Word,
    len: Word,
) -> Result<Range<usize>> {
    if len.is_zero() {
        return Ok(0..0);
    }
    let (offset, len) = (offset.to_usize()?, len.to_usize()?);
    state.resize_memory(gas, offset, len)?;
    Ok(offset..offset + len)
}

/// evm2's `instructions::call_with` for a call of the live system address: every step in its order
/// and at its price, but for the target's delegate, which is neither loaded nor charged.
/// A stop an inspector set during the call ends the frame in the step loop, once the instruction
/// returned, not here.
pub fn call_with<T: EvmTypesHost>(
    mut stack: StackMut<'_>,
    gas: &mut Gas,
    state: &mut InterpreterState<'_, '_, T>,
    kind: MessageKind,
    before: impl FnOnce(&mut Gas, &mut InterpreterState<'_, '_, T>, &mut Message<T>) -> Result,
    after: impl FnOnce(
        &mut Gas,
        &mut InterpreterState<'_, '_, T>,
        &Message<T>,
        &MessageResult<T>,
    ) -> Result,
) -> Result {
    let [gas_operand, to] = stack.popn::<2>()?;
    let value = match kind {
        MessageKind::Call | MessageKind::CallCode => stack.pop()?,
        _ => Word::ZERO,
    };
    let [input_offset, input_len, return_offset, return_len] = stack.popn::<4>()?;
    let to = to.to_address();
    let transfers_value = !value.is_zero();
    if state.is_static() && kind == MessageKind::Call && transfers_value {
        return Err(InstrStop::CallNotAllowedInsideStatic);
    }
    let input = memory_range(gas, state, input_offset, input_len)?;
    let output = memory_range(gas, state, return_offset, return_len)?;
    if transfers_value {
        gas.spend(state.gas_params().get(GasId::TransferValueCost))?;
    }

    T::before_account_load(state, &to, AccountLoadSite::CallTarget)?;
    let cold_cost = state.gas_params().cold_account_additional_cost();
    let skip_cold_load = gas_budget(gas, state, BudgetUse::ColdAccount) < cold_cost;
    let account =
        state.host().load_account(&to, true, skip_cold_load).map_err(|error| state.fail(error))?;
    let mut cost = if account.is_cold { cold_cost } else { 0 };
    let mut new_account = 0;
    if kind == MessageKind::Call && transfers_value && account.is_empty_for_new_account_gas {
        cost += state.gas_params().get(GasId::NewAccountCost);
        let (id, site) = (GasId::NewAccountState, StateGasSite::Account(to));
        new_account =
            T::state_gas_price(state.host(), id, site).map_err(|error| state.fail(error))?;
    }
    gas.spend(cost)?;
    let share = GasId::CallNewAccountStateLegacyShare;
    spend_state_with_share_reserve_first(gas, state, GasId::NewAccountState, share, new_account)?;
    let budget = gas_budget(gas, state, BudgetUse::Forward);
    let mut gas_limit =
        state.gas_params().call_stipend_reduction(budget).min(gas_operand.saturating_to::<u64>());
    spend_reserve_first(gas, state, gas_limit, ReserveDraw::Forward)?;
    if transfers_value {
        gas_limit = gas_limit.saturating_add(state.gas_params().get(GasId::CallStipend));
    }

    let input = Bytes::copy_from_slice(state.memory().slice(input.start, input.len()));
    let current = state.message();
    let (destination, caller, value) = match kind {
        MessageKind::CallCode => (current.destination, current.destination, value),
        MessageKind::DelegateCall => (current.destination, current.caller, current.value),
        _ => (to, current.destination, value),
    };
    let mut message = MessageExt {
        kind,
        depth: current.depth.saturating_add(1),
        gas_limit,
        reservoir: gas.reservoir(),
        destination,
        call_target: to,
        caller,
        input: input.into(),
        value,
        code: account.code,
        code_address: to,
        caller_is_static: state.is_static(),
        ..MessageExt::default()
    };
    before(gas, state, &mut message)?;

    let mut result =
        state.host().execute_message(&mut message).map_err(|error| state.fail(error))?;
    if result.stop.is_fatal() {
        return Err(result.stop);
    }
    merge_returned_gas(gas, state, result.gas, result.stop);
    if new_account != 0 && !result.is_success() {
        give_back_state_gas(gas, state, new_account);
    }
    after(gas, state, &message, &result)?;
    let copied = output.len().min(result.output.len());
    state.memory().set(output.start, &result.output[..copied]);
    core::mem::swap(state.return_data_mut(), &mut result.output);
    stack.push_u64(result.is_success() as u64)
}
