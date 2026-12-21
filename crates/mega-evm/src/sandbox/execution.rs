//! Keyless deploy sandbox execution.
//!
//! Implements Nick's Method deterministic deployment via an isolated sandbox. See the
//! module-level `Spam Protection` section in `sandbox/mod.rs` for the invariants that
//! govern when each path is taken (normal completion / Rex5 preflight reject / Rex5
//! residual-overflow reject / Rex5 sandbox-`validate()` reject).
//!
//! The Rex5 defense layers are implemented here as: `sandbox_runtime_limits` (upfront
//! cap), `sandbox_intrinsic_overflow_error` (preflight), and `reject_if_tx_limit_overflow`
//! (post-merge safety net).
//!
//! Rex5+ runs the sandbox transaction as an OP deposit-like transaction
//! (`gas_price = 0` plus `deposit.source_hash` set, via
//! `build_fee_free_sandbox_deposit_tx`). The deposit-style sandbox tx never debits
//! the inner signer for gas, never credits coinbase or any OP fee vault, and is
//! covered by the outer transaction's own fee model: `gas_limit_override` is
//! pre-debited from the outer `Gas` counter before the sandbox runs and
//! `refund_unused_sandbox_gas` returns the unused portion on exit, mirroring revm's
//! standard message-call accounting. The signer's only state change is the
//! `make_create_frame` nonce bump that serves as the replay barrier.
//!
//! A Rex5 sandbox-`validate()` rejection — the final Mega-side intrinsic / floor
//! gas check inside `MegaHandler::validate` — surfaces in two distinct ways:
//! op-revm's deposit `catch_error` converts tx-validation errors into
//! `Ok(Halt(FailedDeposit, gas_used = gas_limit))`; `process_sandbox_transact_result`
//! maps that back to `KeylessDeployError::InvalidTransaction` so the outer
//! keyless-deploy call surfaces as `Revert`, the sandbox state (including the
//! deposit-`catch_error` nonce bump) is dropped, and `apply_sandbox_post_accounting`
//! is never invoked. Pre-Rex5 specs run the sandbox as a non-deposit transaction:
//! sandbox `pre_execution` debits the signer at the signed gas price, and
//! validation errors propagate as standard `Err(InvalidTransaction)`.

#[cfg(not(feature = "std"))]
use alloc as std;
use std::{rc::Rc, vec::Vec};

use alloy_consensus::{Signed, Transaction as AlloyTransaction, TxLegacy};
use alloy_evm::{Database as AlloyDatabase, Evm};
use alloy_primitives::{Address, Bytes, Log, TxKind, U256};
use alloy_sol_types::SolCall;
use mega_system_contracts::keyless_deploy::IKeylessDeploy;
use op_revm::{handler::IsTxError, L1BlockInfo};
use revm::{
    context::{
        result::{ExecutionResult, ResultAndState},
        BlockEnv, Cfg, ContextTr, TxEnv,
    },
    context_interface::Transaction,
    handler::FrameResult,
    interpreter::{CallOutcome, Gas, Host, InstructionResult, InterpreterResult},
    primitives::KECCAK_EMPTY,
    state::{AccountInfo, EvmState},
    Database as RevmDatabase, Inspector,
};
use tracing::{error, warn};

use crate::{
    constants, inspect_account_code_hash, mark_frame_result_as_exceeding_limit, AdditionalLimit,
    BucketId, EmptyExternalEnv, EvmTxRuntimeLimits, ExternalEnvTypes, JournalInspectTr, LimitCheck,
    LimitUsage, MegaContext, MegaEvm, MegaHaltReason, MegaSpecId, MegaTransaction, TxRuntimeLimit,
    VolatileDataAccess, SANDBOX_TX_SOURCE_HASH,
};

use super::{
    state_merge::apply_sandbox_state,
    tx::{calculate_keyless_deploy_address, decode_keyless_tx, recover_signer},
};

use super::{
    error::{encode_error_result, KeylessDeployError},
    inspector::{
        InspectorBridge, OuterCallInfo, SandboxCompletionKind, SandboxEndOutcome,
        SandboxHookHandle, SandboxRejectKind, SandboxStartInfo,
    },
    state::SandboxDb,
};

/// Executes a keyless deploy call and returns the frame result.
///
/// Implements Nick's Method contract deployment:
///
/// 1. Validates the call (no ether transfer).
/// 2. Decodes the pre-EIP-155 transaction from calldata.
/// 3. Rex5+: pre-checks `keyless_tx.input().len() <= cfg().max_initcode_size()` — op-revm's deposit
///    path bypasses revm's `validate_env`, so the sandbox enforces the configured initcode size
///    limit itself.
/// 4. Validates the gas limit override against the transaction's gas limit.
/// 5. Recovers the signer and calculates the deploy address.
/// 6. Rex5+: pre-charges `new_account_storage_gas(deploy_signer)` against the outer Gas counter
///    when the parent-visible signer is unmaterialized (alongside `KEYLESS_DEPLOY_OVERHEAD_GAS`,
///    retained on every sandbox outcome — see `charge_caller_materialization_pre_sandbox`), then
///    preflights known sandbox intrinsic usage against the parent's remaining resource envelope and
///    reverts with `ParentBudgetExceeded` if it would not fit.
/// 7. Executes contract creation in an isolated sandbox environment. Rex5+ runs the sandbox tx as
///    an OP deposit-like, fee-free transaction with `gas_limit_override` pre-debited from the outer
///    Gas counter.
/// 8. On sandbox completion, refunds the unused portion of the reservation to the outer Gas counter
///    and either merges state (normal path) or rejects without merging (Rex5 overflow safety net),
///    via `apply_sandbox_post_accounting`.
///
/// Must only be called at `depth == 0` (enforced by `evm/execution.rs`); a wrapping contract
/// must not be able to intercept and revert the charge. See the module-level `Spam Protection`
/// section for the full payment invariants across the Rex5 defense layers (preflight,
/// upfront cap, post-merge safety net, sandbox-`validate()` rejection).
pub fn execute_keyless_deploy_call<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &mut MegaContext<DB, ExtEnvs>,
    call_inputs: &revm::interpreter::CallInputs,
    tx_bytes: &Bytes,
    gas_limit_override: U256,
) -> FrameResult {
    // The interceptor only dispatches top-level calls, so the intercepted frame is at depth 0.
    execute_keyless_deploy_call_at_depth(ctx, call_inputs, 0, tx_bytes, gas_limit_override)
}

/// [`execute_keyless_deploy_call`] with the intercepted frame's call depth, which the
/// interceptor knows and reports to hooks through `OuterCallInfo::depth`.
pub(crate) fn execute_keyless_deploy_call_at_depth<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &mut MegaContext<DB, ExtEnvs>,
    call_inputs: &revm::interpreter::CallInputs,
    depth: usize,
    tx_bytes: &Bytes,
    gas_limit_override: U256,
) -> FrameResult {
    let mut gas = Gas::new(call_inputs.gas_limit);
    let return_memory_offset = call_inputs.return_memory_offset.clone();

    // Frame-result constructors. Using macros (rather than closures) so each call site
    // can move `gas` / `return_memory_offset` without borrow-checker conflicts.
    // `make_halt!` delegates to the module-level `oog_frame_result` so the OOG shape is
    // shared with `reject_if_tx_limit_overflow`.
    macro_rules! make_halt {
        () => {
            oog_frame_result(gas.limit(), &return_memory_offset)
        };
    }

    macro_rules! make_error {
        ($error:expr) => {
            FrameResult::Call(CallOutcome::new(
                InterpreterResult::new(InstructionResult::Revert, encode_error_result($error), gas),
                return_memory_offset,
            ))
        };
    }

    macro_rules! make_success {
        ($gas_used:expr, $deployed_address:expr) => {
            FrameResult::Call(CallOutcome::new(
                InterpreterResult::new(
                    InstructionResult::Return,
                    IKeylessDeploy::keylessDeployCall::abi_encode_returns(
                        &IKeylessDeploy::keylessDeployReturn {
                            gasUsed: $gas_used,
                            deployedAddress: $deployed_address,
                            errorData: Bytes::new(),
                        },
                    )
                    .into(),
                    gas,
                ),
                return_memory_offset,
            ))
        };
    }

    // Builds a success-style frame result with the error encoded in `errorData`. Used for
    // in-sandbox failures (paired with `apply_sandbox_state` so the consumed replay barrier
    // — the signer nonce bump from `make_create_frame` — is merged into the parent).
    macro_rules! make_execution_failure {
        ($gas_used:expr, $error:expr) => {
            FrameResult::Call(CallOutcome::new(
                InterpreterResult::new(
                    InstructionResult::Return, // Success, not Revert
                    IKeylessDeploy::keylessDeployCall::abi_encode_returns(
                        &IKeylessDeploy::keylessDeployReturn {
                            gasUsed: $gas_used,
                            deployedAddress: Address::ZERO,
                            errorData: encode_error_result($error).to_vec().into(),
                        },
                    )
                    .into(),
                    gas,
                ),
                return_memory_offset,
            ))
        };
    }

    // Step 1: charge the fixed dispatch overhead (100K covers RLP decoding, sig recovery,
    // state filtering). Rex3+ also records it as compute gas.
    let cost = constants::rex2::KEYLESS_DEPLOY_OVERHEAD_GAS;
    let has_sufficient_gas = gas.record_regular_cost(cost);
    if !has_sufficient_gas {
        return make_halt!();
    }
    if ctx.spec.is_enabled(MegaSpecId::REX3) {
        let mut additional_limit = ctx.additional_limit.borrow_mut();
        if !additional_limit.record_compute_gas(cost) {
            let crate::LimitCheck::ExceedsLimit { limit, used, frame_local, .. } =
                additional_limit.compute_gas.check_limit()
            else {
                unreachable!()
            };
            return if frame_local {
                // Frame-local: revert; gas returns to caller.
                make_error!(KeylessDeployError::InsufficientComputeGas { limit, used })
            } else {
                // TX-level: halt with OOG, marked as exceeding.
                //
                // REX6+: rescue the outer `Gas`'s unspent portion (after the
                // `KEYLESS_DEPLOY_OVERHEAD_GAS` charge) so it is refunded to the sender,
                // matching the per-opcode `compute_gas!` path's TX-level-exceed rescue.
                // The eventual `make_halt!` spends `gas.limit()` at the frame level;
                // `last_frame_result` then erases `rescued_gas` from the final spend, so
                // the receipt's `gas_used` excludes the rescued amount. Pre-REX6 specs
                // leave the un-rescued full-spend in place for replay parity.
                if ctx.spec.is_enabled(MegaSpecId::REX6) {
                    additional_limit.try_rescue_gas(&gas);
                }
                let mut result = make_halt!();
                mark_frame_result_as_exceeding_limit(
                    &mut result,
                    crate::AdditionalLimit::EXCEEDING_LIMIT_INSTRUCTION_RESULT,
                    Default::default(),
                );
                result
            };
        }
    }

    // Step 2: keyless deploys are fee-free.
    if !call_inputs.value.get().is_zero() {
        return make_error!(KeylessDeployError::NoEtherTransfer);
    }

    // Step 3: decode the keyless transaction (Nick's Method requires nonce = 0).
    let keyless_tx = match decode_keyless_tx(tx_bytes, ctx.spec) {
        Ok(tx) => tx,
        Err(e) => return make_error!(e),
    };
    if keyless_tx.nonce() != 0 {
        return make_error!(KeylessDeployError::NonZeroTxNonce { tx_nonce: keyless_tx.nonce() });
    }

    // Rex5+: enforce the configured init code size limit. Pre-Rex5 specs run the sandbox
    // through op-revm's non-deposit path, where revm's `validate_env` enforces it for us.
    if ctx.spec.is_enabled(MegaSpecId::REX5) {
        let max = ctx.cfg().max_initcode_size();
        let size = keyless_tx.input().len();
        if size > max {
            return make_error!(KeylessDeployError::InitCodeTooLarge {
                size: size as u64,
                max: max as u64,
            });
        }
    }

    // Step 4: validate `gasLimitOverride` covers the keyless tx's own gas limit. The
    // Rex5+ cap is deferred to step 4b below so it observes the materialization charge.
    let tx_gas_limit = keyless_tx.gas_limit();
    let gas_limit_override_u64: u64 = gas_limit_override.try_into().unwrap_or(u64::MAX);
    if gas_limit_override_u64 < tx_gas_limit {
        return make_error!(KeylessDeployError::GasLimitTooLow {
            tx_gas_limit,
            provided_gas_limit: gas_limit_override_u64,
        });
    }

    // Step 5: recover the signer and restrict keyless deploys to signer nonce ≤ 1.
    // Allowing 1 keeps deploys possible when the signer previously attempted the raw
    // keyless tx and failed under MegaETH's gas regime.
    let deploy_signer = match recover_signer(&keyless_tx) {
        Ok(addr) => addr,
        Err(e) => return make_error!(e),
    };
    let deploy_address = calculate_keyless_deploy_address(deploy_signer);

    // Rex5+ reads the deploy signer's parent-state account info once via a cold-marked
    // `inspect_account`, then drives the upcoming nonce check, EIP-3607 enforcement, and
    // materialization charge from that single source. The helper itself gates `load_code`
    // on `cfg.disable_eip3607` to preserve the canonical revm
    // `validate_account_nonce_and_code` no-`code_by_hash` short-circuit. Pre-Rex5 keeps
    // the raw-DB `get_account_nonce` path unchanged to preserve stable-spec semantics
    // (no journal cache write for the signer).
    let rex5_signer_info = if ctx.spec.is_enabled(MegaSpecId::REX5) {
        match inspect_signer_parent_state(ctx, deploy_signer) {
            Ok(info) => Some(info),
            Err(e) => return make_error!(e),
        }
    } else {
        None
    };

    let signer_nonce = if let Some(info) = &rex5_signer_info {
        info.nonce
    } else {
        match get_account_nonce(ctx, deploy_signer) {
            Ok(nonce) => nonce,
            Err(e) => return make_error!(e),
        }
    };
    if signer_nonce > 1 {
        return make_error!(KeylessDeployError::SignerNonceTooHigh { signer_nonce });
    }

    if let Some(signer_info) = &rex5_signer_info {
        // Rex5+: re-enforce the EIP-3607 caller-with-code check that the deposit-style
        // sandbox would otherwise bypass via op-revm's
        // `validate_against_state_and_deduct_caller`.
        if let Err(e) = validate_signer_code(ctx, signer_info) {
            return make_error!(e);
        }

        // Rex5+: pre-charge deploy-signer materialization gas (and record the state-growth
        // event) before the sandbox is constructed, alongside `KEYLESS_DEPLOY_OVERHEAD_GAS`.
        // Upfront timing makes the charge symmetric across all sandbox outcomes (success,
        // in-sandbox failure, sandbox-validate reject) and prevents the relayer from sizing
        // the outer budget to exclude materialization.
        match charge_caller_materialization_pre_sandbox(
            ctx,
            &mut gas,
            deploy_signer,
            signer_info,
            &return_memory_offset,
        ) {
            Err(e) => return make_error!(e),
            Ok(Some(halt)) => return halt,
            Ok(None) => {}
        }
    }

    // Step 4b: Rex5+ cap of the granted sandbox gas to the outer's remaining gas.
    // Runs after materialization has been debited so the reservation in step 8b
    // only covers the sandbox envelope itself. Pre-REX5 grants the decoded override
    // unchanged.
    //
    // After the cap, re-enforce the signer's "must execute with at least `tx_gas_limit`"
    // guarantee. The relayer can shrink the outer envelope so that `gas.remaining()`
    // drops below the keyless `tx_gas_limit`, in which case the cap brings the granted
    // gas below the signed minimum. Rejecting here with the same `GasLimitTooLow` shape
    // surfaces the failure cleanly instead of letting the sandbox OOG silently. The
    // pre-cap check above (Step 4) is retained so a relayer passing
    // `override < tx_gas_limit` outright still fails before the signer-recovery /
    // materialization work.
    let mut effective_gas_limit = gas_limit_override_u64;
    if ctx.spec.is_enabled(MegaSpecId::REX5) {
        effective_gas_limit = effective_gas_limit.min(gas.remaining());
        if effective_gas_limit < tx_gas_limit {
            return make_error!(KeylessDeployError::GasLimitTooLow {
                tx_gas_limit,
                provided_gas_limit: effective_gas_limit,
            });
        }
    }

    // Step 6: build the sandbox transaction (nonce forced to 0, raw keyless RLP carried
    // in `enveloped_tx`). Rex5+ runs the sandbox tx as an OP deposit-like transaction
    // (gas_price=0, source_hash set) so caller balance is never debited for gas; pre-Rex5
    // keeps the original signed gas price.
    let sandbox_tx = if ctx.spec.is_enabled(MegaSpecId::REX5) {
        build_fee_free_sandbox_deposit_tx(deploy_signer, &keyless_tx, tx_bytes, effective_gas_limit)
    } else {
        let tx = TxEnv {
            caller: deploy_signer,
            kind: TxKind::Create,
            data: keyless_tx.input().clone(),
            value: keyless_tx.value(),
            gas_limit: effective_gas_limit,
            gas_price: keyless_tx.effective_gas_price(None),
            nonce: 0,
            ..Default::default()
        };
        let mut mega_tx = crate::MegaTransaction(op_revm::OpTransaction::new(tx));
        mega_tx.enveloped_tx = Some(tx_bytes.clone());
        mega_tx
    };

    // Step 7: check the deterministic deploy address isn't already occupied.
    //
    // REX6 reads occupancy through the journaled, cold `inspect_account_code_hash` so the deploy
    // address lands in the returned `EvmState` / witness; pre-REX6 keeps the raw `database.basic`
    // read that bypasses the journal. The gate is load-bearing: the pre-REX5 legacy merge
    // (`apply_sandbox_state_legacy`, `merge_status = false`) does not carry `AccountStatus` through
    // an already-`Occupied` journal entry, so journaling this read there would drop a deployed
    // address's `Created|Touched` status and let `commit()` discard it — silently losing successful
    // pre-REX5 deploys (guarded by
    // `test_keyless_deploy_pre_rex6_success_still_commits_deployed_code`). Only the witness
    // changes, not the `ContractAlreadyExists` decision — the interceptor fires only at
    // `depth == 0`, so while access-list warming may already have journaled `deploy_address`
    // (read-only, same `code_hash` as the database), no reachable path can have changed its
    // `code_hash` before this check (writing EIP-7702 delegation code to it would require the
    // deploy address's own signing key, which does not exist for a CREATE-derived address).
    //
    // `inspect_account_code_hash` (not `inspect_account(.., false)`) because the occupancy decision
    // needs only `code_hash`: `inspect_account`'s already-resident branch force-loads `info.code`
    // via `code_by_hash` regardless of `load_code`, so if the outer tx's access list pre-warmed an
    // occupied `deploy_address`, that read would demand the address's bytecode in a stateless
    // witness carrying only its account proof and turn the expected revert into a spurious DB
    // error.
    if ctx.spec.is_enabled(MegaSpecId::REX6) {
        let deploy_code_hash = inspect_account_code_hash(ctx.journal_mut(), deploy_address)
            .map_err(|e| {
                error!(
                    error = %e,
                    deploy_address = ?deploy_address,
                    "keyless deploy deploy-address state read failed",
                );
                KeylessDeployError::InternalError
            });
        match deploy_code_hash {
            Ok(code_hash) if code_hash != KECCAK_EMPTY => {
                return make_error!(KeylessDeployError::ContractAlreadyExists);
            }
            Err(e) => return make_error!(e),
            _ => {}
        }
    } else {
        let deploy_account = ctx.journal_mut().database.basic(deploy_address).map_err(|e| {
            error!(
                error = %e,
                deploy_address = ?deploy_address,
                "keyless deploy deploy-address state read failed",
            );
            KeylessDeployError::InternalError
        });
        match deploy_account {
            Ok(Some(info)) if info.code_hash != KECCAK_EMPTY => {
                return make_error!(KeylessDeployError::ContractAlreadyExists);
            }
            Err(e) => return make_error!(e),
            _ => {}
        }
    }

    // Step 8: Rex5+ preflight. Short-circuits before sandbox setup when the sandbox's
    // pre-frame intrinsic alone would exceed the parent's envelope.
    let sandbox_tx_limits =
        ctx.spec.is_enabled(MegaSpecId::REX5).then(|| sandbox_runtime_limits(ctx));
    if let Some(error) = sandbox_intrinsic_overflow_error(ctx.spec, &sandbox_tx, sandbox_tx_limits)
    {
        return make_error!(error);
    }

    // Step 8b: Rex5+ pre-debit the sandbox's gas reservation from the outer gas counter,
    // mirroring revm's standard message-call shape (pre-debit on entry, refund unused on
    // exit). The unconditional success follows from step 4b's
    // `gas_limit_override.min(gas.remaining())` cap — there is no intervening gas
    // movement between the cap and this debit.
    let outer_gas_remaining = gas.remaining();
    if ctx.spec.is_enabled(MegaSpecId::REX5) {
        let ok = gas.record_regular_cost(effective_gas_limit);
        debug_assert!(
            ok,
            "Rex5+ sandbox pre-debit must succeed: effective_gas_limit is capped to gas.remaining()",
        );
    }

    // Step 9: Execute sandbox and apply state changes.
    //
    // INVARIANT: when a hook is attached, `sandbox_start` and `sandbox_end`
    // fire exactly once on this path, covering every terminal arm below.
    // Lifecycle events go to the slot that also receives this sandbox's opcode-level
    // hooks, so a hook with one impl per env sees the whole sandbox on one impl.
    let lifecycle = LifecycleHook::select(ctx);
    lifecycle.start(|| SandboxStartInfo {
        spec: ctx.spec,
        signer: deploy_signer,
        deploy_address,
        gas_limit_override: gas_limit_override_u64,
        effective_gas_limit,
        tx_gas_limit,
        outer_call: OuterCallInfo {
            depth,
            caller: call_inputs.caller,
            gas_limit: call_inputs.gas_limit,
            gas_remaining: outer_gas_remaining,
            value: call_inputs.call_value(),
            data: call_inputs.input.bytes(ctx),
        },
    });

    match execute_keyless_deploy_sandbox(ctx, sandbox_tx, sandbox_tx_limits) {
        SandboxRun::Outcome(SandboxOutcome::Completed {
            state,
            completion,
            limit_usage,
            volatile_accesses,
        }) => {
            let gas_used = completion.gas_used();

            if ctx.spec.is_enabled(MegaSpecId::REX5) {
                if let Some(halt) = apply_sandbox_post_accounting(
                    ctx,
                    &mut gas,
                    limit_usage,
                    volatile_accesses,
                    effective_gas_limit,
                    gas_used,
                    &return_memory_offset,
                ) {
                    lifecycle.end(SandboxEndOutcome::NotApplied {
                        reason: SandboxRejectKind::PostAccountingHalt,
                    });
                    return halt;
                }
            }

            // Every successful create reaching this arm landed at `deploy_address`:
            // `process_sandbox_transact_result` turns any other address into
            // `CreateRejected` before it classifies the completion, so nothing below
            // applies state from a create that a hook moved.
            if let Err(e) = apply_sandbox_state(ctx, state, deploy_signer) {
                lifecycle
                    .end(SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::ApplyFailed });
                return make_error!(e);
            }

            // Dispatch ABI return shape. `Deployed` and `EmptyCode` both forward
            // constructor logs into the parent receipt (run-to-completion EVM side
            // effect); `ExecutionFailed` (Revert / Halt) does not, because a failed
            // sandbox result reaches here with an empty log list.
            match completion {
                SandboxCompletion::Deployed { gas_used, deploy_address: deployed, logs } => {
                    for log in logs {
                        ctx.log(log);
                    }
                    lifecycle.end(SandboxEndOutcome::Applied {
                        completion: SandboxCompletionKind::Deployed,
                        gas_used,
                    });
                    make_success!(gas_used, deployed)
                }
                SandboxCompletion::EmptyCode { gas_used, logs } => {
                    for log in logs {
                        ctx.log(log);
                    }
                    lifecycle.end(SandboxEndOutcome::Applied {
                        completion: SandboxCompletionKind::EmptyCode,
                        gas_used,
                    });
                    make_execution_failure!(
                        gas_used,
                        KeylessDeployError::EmptyCodeDeployed { gas_used }
                    )
                }
                SandboxCompletion::ExecutionFailed { gas_used, error } => {
                    // Success-style outer return so the merged sandbox state (signer
                    // nonce bump from `make_create_frame`, plus any committed sandbox
                    // writes) persists; outer caller sees the failure reason in
                    // `errorData`.
                    //
                    // Pre-REX5 empty-code deploys travel this arm on the wire (logs
                    // dropped, frozen behavior); the hook still learns what the sandbox
                    // EVM did, so the completion kind is `EmptyCode` on every spec.
                    let completion =
                        if matches!(error, KeylessDeployError::EmptyCodeDeployed { .. }) {
                            SandboxCompletionKind::EmptyCode
                        } else {
                            SandboxCompletionKind::ExecutionFailed
                        };
                    lifecycle.end(SandboxEndOutcome::Applied { completion, gas_used });
                    make_execution_failure!(gas_used, error)
                }
            }
        }
        SandboxRun::CreateRejected { error, gas_used, limit_usage, volatile_accesses } => {
            // The sandbox's top-level create succeeded with no address or at another
            // address, which only a hook override can produce. The sandbox did execute, so
            // REX5+ books its gas and usage first, exactly like a completed run; nothing is
            // applied.
            if ctx.spec.is_enabled(MegaSpecId::REX5) {
                if let Some(halt) = apply_sandbox_post_accounting(
                    ctx,
                    &mut gas,
                    limit_usage,
                    volatile_accesses,
                    effective_gas_limit,
                    gas_used,
                    &return_memory_offset,
                ) {
                    lifecycle.end(SandboxEndOutcome::NotApplied {
                        reason: SandboxRejectKind::PostAccountingHalt,
                    });
                    return halt;
                }
            }
            let reason = match error {
                KeylessDeployError::AddressMismatch => SandboxRejectKind::AddressMismatch,
                _ => SandboxRejectKind::Rejected,
            };
            lifecycle.end(SandboxEndOutcome::NotApplied { reason });
            make_error!(error)
        }
        SandboxRun::Outcome(SandboxOutcome::Rejected(e)) => {
            // Sandbox bailed before producing a frame — typically a validate-reject
            // (`FailedDeposit` → `InvalidTransaction`) or an internal error. Refund
            // the full reservation; the materialization charge already applied
            // upfront is intentionally retained, mirroring the upfront
            // `KEYLESS_DEPLOY_OVERHEAD_GAS` charge.
            if ctx.spec.is_enabled(MegaSpecId::REX5) {
                gas.erase_cost(effective_gas_limit);
            }
            lifecycle.end(SandboxEndOutcome::NotApplied { reason: SandboxRejectKind::Rejected });
            make_error!(e)
        }
    }
}

/// Builds a sandbox transaction that runs as an OP deposit-like transaction.
///
/// Rex5+ only: `source_hash` makes op-revm treat the tx as a deposit (skips L1/operator
/// fee, `validate_env`, balance / nonce check, and `reward_beneficiary` distribution);
/// `gas_price = 0` keeps the deposit-path caller balance escrow at zero so the inner
/// signer is never charged for sandbox gas. `deposit.mint` is explicitly `None` to
/// guarantee no ETH is minted to the signer.
fn build_fee_free_sandbox_deposit_tx(
    deploy_signer: Address,
    keyless_tx: &Signed<TxLegacy>,
    raw_tx_bytes: &Bytes,
    gas_limit: u64,
) -> MegaTransaction {
    let tx = TxEnv {
        caller: deploy_signer,
        kind: TxKind::Create,
        data: keyless_tx.input().clone(),
        value: keyless_tx.value(),
        gas_limit,
        gas_price: 0,
        nonce: 0,
        ..Default::default()
    };
    let mut mega_tx = crate::MegaTransaction(op_revm::OpTransaction::new(tx));
    mega_tx.enveloped_tx = Some(raw_tx_bytes.clone());
    mega_tx.deposit.source_hash = SANDBOX_TX_SOURCE_HASH;
    mega_tx.deposit.mint = None;
    mega_tx
}

/// Executes the contract creation in a sandbox environment.
///
/// Uses a type-erased `SandboxDb` to prevent infinite type instantiation.
///
/// # Arguments
///
/// * `ctx` - The parent context to execute in
/// * `sandbox_tx` - The transaction to execute, with `enveloped_tx` set to the original raw keyless
///   deploy transaction bytes
pub(crate) fn execute_keyless_deploy_sandbox<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &mut MegaContext<DB, ExtEnvs>,
    sandbox_tx: MegaTransaction,
    sandbox_tx_limits: Option<EvmTxRuntimeLimits>,
) -> SandboxRun {
    let deploy_signer = sandbox_tx.caller();
    let gas_limit = sandbox_tx.gas_limit();
    let gas_price = sandbox_tx.gas_price();
    let value = sandbox_tx.value();

    // Extract values we need BEFORE borrowing the journal
    let mega_spec = ctx.mega_spec();
    let block = ctx.block().clone();
    let chain = ctx.chain().clone();
    // Clone hook handles before `journal_mut()` mutably borrows `ctx`.
    // REX4+ opcode hooks use the parent-env slot; pre-REX4 uses the
    // EmptyExternalEnv slot. Env construction itself does not depend on
    // whether a hook is attached.
    let parent_hook = ctx.keyless_sandbox_hook.clone();
    let empty_hook = ctx.keyless_sandbox_hook_empty.clone();

    // REX4+: share the parent's salt and oracle envs. Pre-REX4 always builds
    // EmptyExternalEnv (minimum bucket capacity, no oracle data).
    let shared_external_envs = mega_spec
        .is_enabled(MegaSpecId::REX4)
        .then(|| (Rc::clone(&ctx.salt_env), Rc::clone(&ctx.oracle_env)));

    // Keep the sandbox's `DynamicGasCost` multiplier cache isolated from the parent context so
    // sandbox pricing cannot affect the parent's cache or gas behavior. On REX4+ (where the
    // sandbox shares `ctx.salt_env`), merge ONLY the accessed `BucketId` set back into the
    // parent's `DynamicGasCost` after the sandbox returns so `MegaEvm::get_accessed_bucket_ids`
    // includes every SALT bucket queried during sandbox execution (whether it succeeds, reverts,
    // halts, or errors).
    let journal = ctx.journal_mut();

    // Create type-erased sandbox database with split borrows:
    // - Immutable reference to journal state (for cached accounts)
    // - Mutable reference to underlying database (for cache misses)
    // Override the signer's nonce to 0 for keyless deploy (Nick's Method requires nonce=0)
    let mut sandbox_db = SandboxDb::new(&journal.inner.state, &mut journal.database)
        .with_nonce_override(deploy_signer);

    // Check signer balance
    let signer_account = match sandbox_db.basic(deploy_signer) {
        Ok(info) => info.unwrap_or_default(),
        Err(e) => {
            error!(
                error = %e,
                deploy_signer = ?deploy_signer,
                "keyless deploy signer balance read failed",
            );
            return SandboxRun::rejected(KeylessDeployError::InternalError);
        }
    };

    // Ensure signer can cover the transfer (and pre-Rex5 also the gas escrow).
    // Rex5+ runs the sandbox as a fee-free deposit-like tx (gas_price=0), so the only
    // remaining requirement is enough balance for `value`. Pre-Rex5 keeps the
    // `gas_cost + value` check, matching its non-deposit sandbox path.
    let total_cost = if mega_spec.is_enabled(MegaSpecId::REX5) {
        value
    } else {
        let gas_cost = U256::from(gas_limit) * U256::from(gas_price);
        match gas_cost.checked_add(value) {
            Some(total) => total,
            None => return SandboxRun::rejected(KeylessDeployError::InsufficientBalance),
        }
    };
    if signer_account.balance < total_cost {
        return SandboxRun::rejected(KeylessDeployError::InsufficientBalance);
    }

    // Execute sandbox - using type-erased SandboxDb prevents infinite type instantiation.
    // REX4+ shares the parent's salt and oracle envs and attaches the parent-env
    // hook slot. Pre-REX4 always builds EmptyExternalEnv and attaches the
    // EmptyExternalEnv hook slot. Everything after context construction is
    // factored into `run_sandbox_ctx`.
    if let Some((salt_env, oracle_env)) = shared_external_envs {
        let sandbox_ctx = MegaContext::<_, ExtEnvs>::new_with_shared_ext_envs(
            sandbox_db, mega_spec, salt_env, oracle_env,
        );
        let (run, sandbox_buckets) =
            run_sandbox_ctx(sandbox_ctx, sandbox_tx, sandbox_tx_limits, block, chain, parent_hook);
        ctx.dynamic_storage_gas_cost.borrow_mut().record_accessed_bucket_ids(sandbox_buckets);
        run
    } else {
        let sandbox_ctx = MegaContext::new(sandbox_db, mega_spec);
        let (run, _) =
            run_sandbox_ctx(sandbox_ctx, sandbox_tx, sandbox_tx_limits, block, chain, empty_hook);
        run
    }
}

/// Applies the shared sandbox-context configuration, runs the sandbox tx, and returns the
/// processed outcome together with every SALT [`BucketId`] queried by the sandbox's
/// `DynamicGasCost`. Factored out of `execute_keyless_deploy_sandbox` so the REX4+ and
/// pre-REX4 branches only differ in the `MegaContext` constructor and hook slot.
fn run_sandbox_ctx<'db, ExtEnvs: ExternalEnvTypes>(
    sandbox_ctx: MegaContext<SandboxDb<'db>, ExtEnvs>,
    sandbox_tx: MegaTransaction,
    sandbox_tx_limits: Option<EvmTxRuntimeLimits>,
    block: BlockEnv,
    chain: L1BlockInfo,
    hook: Option<SandboxHookHandle<ExtEnvs>>,
) -> (SandboxRun, Vec<BucketId>) {
    let sandbox_ctx = match sandbox_tx_limits {
        Some(limits) => sandbox_ctx.with_tx_runtime_limits(limits),
        None => sandbox_ctx,
    };
    let sandbox_ctx = sandbox_ctx.with_block(block).with_chain(chain).with_inside_sandbox(true);
    let is_rex5_enabled = sandbox_ctx.mega_spec().is_enabled(MegaSpecId::REX5);
    let is_rex6_enabled = sandbox_ctx.mega_spec().is_enabled(MegaSpecId::REX6);
    let deploy_address = calculate_keyless_deploy_address(sandbox_tx.caller());
    match hook {
        Some(hook) => {
            let sandbox_evm = MegaEvm::new(sandbox_ctx).with_inspector(InspectorBridge::new(hook));
            finish_sandbox(
                sandbox_evm,
                sandbox_tx,
                deploy_address,
                is_rex5_enabled,
                is_rex6_enabled,
            )
        }
        None => {
            // No hook attached: the sandbox EVM runs without an inspector, as it did
            // before the hook existed.
            let sandbox_evm = MegaEvm::new(sandbox_ctx);
            finish_sandbox(
                sandbox_evm,
                sandbox_tx,
                deploy_address,
                is_rex5_enabled,
                is_rex6_enabled,
            )
        }
    }
}

/// Runs `sandbox_tx` on an already-constructed `sandbox_evm`, extracts its resource usage,
/// volatile accesses, and accessed SALT buckets, and builds the final [`SandboxRun`].
fn finish_sandbox<'db, INSP, ExtEnvs>(
    mut sandbox_evm: MegaEvm<SandboxDb<'db>, INSP, ExtEnvs>,
    sandbox_tx: MegaTransaction,
    deploy_address: Address,
    is_rex5_enabled: bool,
    is_rex6_enabled: bool,
) -> (SandboxRun, Vec<BucketId>)
where
    INSP: Inspector<MegaContext<SandboxDb<'db>, ExtEnvs>>,
    ExtEnvs: ExternalEnvTypes,
{
    let result = sandbox_evm.transact_raw(sandbox_tx);
    let limit_usage = sandbox_evm.ctx.additional_limit.borrow().get_usage();
    let volatile_accesses =
        sandbox_evm.ctx.volatile_data_tracker.borrow().get_volatile_data_accessed();
    let accessed_buckets = sandbox_evm.get_accessed_bucket_ids();
    let run = process_sandbox_transact_result(
        result,
        deploy_address,
        limit_usage,
        volatile_accesses,
        is_rex5_enabled,
        is_rex6_enabled,
    );
    (run, accessed_buckets)
}

/// The hook slot that receives one sandbox's lifecycle events.
///
/// Mirrors the slot selection of `execute_keyless_deploy_sandbox`: REX4+ sandboxes share
/// the parent env and dispatch opcode-level hooks through the parent-env slot, pre-REX4
/// sandboxes run on `EmptyExternalEnv` and dispatch through that slot. Lifecycle events
/// follow the same rule so a hook with one impl per env sees a sandbox on one impl only.
enum LifecycleHook<ExtEnvs: ExternalEnvTypes> {
    Parent(Option<SandboxHookHandle<ExtEnvs>>),
    Empty(Option<SandboxHookHandle<EmptyExternalEnv>>),
}

impl<ExtEnvs: ExternalEnvTypes> LifecycleHook<ExtEnvs> {
    fn select<DB: AlloyDatabase>(ctx: &MegaContext<DB, ExtEnvs>) -> Self {
        if ctx.spec.is_enabled(MegaSpecId::REX4) {
            Self::Parent(ctx.keyless_sandbox_hook.clone())
        } else {
            Self::Empty(ctx.keyless_sandbox_hook_empty.clone())
        }
    }

    /// Delivers `sandbox_start` when a hook is attached; `info` is only built then, so the
    /// no-hook path never materializes the intercepted call's calldata.
    fn start(&self, info: impl FnOnce() -> SandboxStartInfo) {
        match self {
            Self::Parent(Some(hook)) => hook.borrow_mut().sandbox_start(&info()),
            Self::Empty(Some(hook)) => hook.borrow_mut().sandbox_start(&info()),
            Self::Parent(None) | Self::Empty(None) => {}
        }
    }

    fn end(&self, outcome: SandboxEndOutcome) {
        match self {
            Self::Parent(Some(hook)) => hook.borrow_mut().sandbox_end(&outcome),
            Self::Empty(Some(hook)) => hook.borrow_mut().sandbox_end(&outcome),
            Self::Parent(None) | Self::Empty(None) => {}
        }
    }
}

/// Outcome of sandbox execution.
///
/// Splits the two questions the caller actually has to answer separately:
///
/// - **`Completed` vs `Rejected`** — did the sandbox EVM run far enough to produce merge-able side
///   effects (state / resource usage / volatile-access footprint / logs)? `Rejected` means the
///   sandbox bailed before producing a frame (validate-reject or internal error); nothing should be
///   applied to the parent context.
/// - **`SandboxCompletion::{Deployed, EmptyCode, ExecutionFailed}`** — when the sandbox did
///   complete, what wire shape should the outer caller report?
///
/// Logs naturally live on the completion variants where the EVM ran to a
/// non-reverted exit (`Deployed` and `EmptyCode`). `ExecutionFailed` covers
/// Revert / Halt, whose results arrive with an empty log list — see the note on
/// that variant for why.
#[derive(Debug)]
pub enum SandboxOutcome {
    /// Sandbox EVM ran to a frame exit (success, empty-code success, revert, or
    /// halt). State, resource usage, and volatile-access footprint are
    /// merge-able into the parent context.
    Completed {
        /// Sandbox state to merge into the parent context.
        state: EvmState,
        /// Wire-shape dispatch for what the outer caller should report.
        completion: SandboxCompletion,
        /// Resource usage from the sandbox's additional limit trackers.
        limit_usage: LimitUsage,
        /// Volatile-access footprint to merge into the parent after sandbox return.
        volatile_accesses: VolatileDataAccess,
    },
    /// Sandbox bailed before producing a frame (validate-reject `InvalidTransaction`
    /// or `InternalError`). No state, resource usage, or volatile-access footprint
    /// applies — the outer caller must refund the full pre-debited reservation.
    Rejected(KeylessDeployError),
}

/// What one sandbox run produced, as seen by the interceptor.
///
/// Wraps the public [`SandboxOutcome`] with the one shape that is not an outcome the outer
/// caller can report as-is: a successful top-level create that did not land at the keyless
/// deploy address.
#[derive(Debug)]
pub(crate) enum SandboxRun {
    /// The sandbox completed or was rejected; see [`SandboxOutcome`]. A successful create
    /// in `Completed` always landed at the keyless deploy address.
    Outcome(SandboxOutcome),
    /// Sandbox EVM ran, and its top-level create succeeded but produced no address or an
    /// address other than the keyless deploy address. Only a hook override (`create`,
    /// `create_end`, `frame_start` or `frame_end`) reaches this arm; the no-hook path
    /// always creates at the deploy address. The sandbox executed, so gas and resource
    /// usage are charged like `Completed`, while no state is applied.
    CreateRejected {
        /// `NoContractCreated` (no address) or `AddressMismatch` (another address).
        error: KeylessDeployError,
        /// Gas consumed by the sandbox EVM execution.
        gas_used: u64,
        /// Resource usage from the sandbox's additional limit trackers.
        limit_usage: LimitUsage,
        /// Volatile-access footprint to merge into the parent after sandbox return.
        volatile_accesses: VolatileDataAccess,
    },
}

impl SandboxRun {
    fn rejected(error: KeylessDeployError) -> Self {
        Self::Outcome(SandboxOutcome::Rejected(error))
    }
}

/// Wire-shape dispatch for a completed sandbox execution.
///
/// `Deployed` and `EmptyCode` both surface as success-shape outer returns: the
/// outer caller forwards their logs into the parent receipt before encoding the
/// ABI response. `EmptyCodeDeployed` is an ABI-layer "deploy did not stick"
/// signal — it is *not* an EVM execution failure. Pre-REX5 collapses
/// `EmptyCode` into `ExecutionFailed { error: EmptyCodeDeployed }` so logs are
/// dropped, preserving the frozen replay behavior.
///
/// `ExecutionFailed` covers Revert / Halt. Those results carry no logs by the time
/// the sandbox hands them over, so there is nothing to forward to the parent.
#[derive(Debug)]
pub enum SandboxCompletion {
    /// Inner CREATE succeeded with non-empty runtime bytecode.
    Deployed {
        /// Gas consumed by the sandbox EVM execution.
        gas_used: u64,
        /// Address at which the contract was deployed.
        deploy_address: Address,
        /// Logs emitted by the constructor; forwarded into the parent receipt.
        logs: Vec<Log>,
    },
    /// Inner CREATE succeeded but returned empty runtime bytecode.
    ///
    /// REX5+ only. Pre-REX5 routes empty-code through `ExecutionFailed` with
    /// `EmptyCodeDeployed` so logs are dropped, preserving the frozen replay
    /// behavior.
    EmptyCode {
        /// Gas consumed by the sandbox EVM execution.
        gas_used: u64,
        /// Logs emitted by the constructor; forwarded into the parent receipt
        /// per the keyless-deploy spec's "merged state includes ... logs when
        /// applicable" rule.
        logs: Vec<Log>,
    },
    /// Sandbox EVM execution did not result in a successful deploy reachable
    /// by the parent.
    ///
    /// Covers two cases that share an ABI wire shape but have different
    /// underlying reasons for not forwarding logs:
    /// - `ExecutionResult::Revert` and `ExecutionResult::Halt` — a failed sandbox result carries
    ///   no logs. A frame that fails during execution has them truncated by its checkpoint revert;
    ///   a frame whose successful result is rewritten to a failure afterwards keeps them in the
    ///   journal, and they are dropped where the transaction result is finalized. Either way the
    ///   list is empty here. Note that the second case is the reason this cannot be phrased as
    ///   "revm rolled them back" — on that path revm committed the frame and never sees the
    ///   failure.
    /// - Pre-REX5 `EmptyCodeDeployed` — the constructor ran successfully and emitted logs, but
    ///   pre-REX5 deliberately drops them at this layer for replay parity. REX5+ uses
    ///   [`SandboxCompletion::EmptyCode`] to forward them instead.
    ExecutionFailed {
        /// Gas consumed by the sandbox EVM execution before the failure.
        gas_used: u64,
        /// ABI-encoded failure reason.
        error: KeylessDeployError,
    },
}

impl SandboxCompletion {
    /// Returns the gas consumed by the sandbox EVM. Used by the outer caller to
    /// compute the unused reservation to refund.
    pub(crate) fn gas_used(&self) -> u64 {
        match self {
            Self::Deployed { gas_used, .. } |
            Self::EmptyCode { gas_used, .. } |
            Self::ExecutionFailed { gas_used, .. } => *gas_used,
        }
    }
}

/// Processes the result of sandbox EVM execution into a [`SandboxOutcome`].
///
/// Handles all execution result variants (success, revert, halt) and transact errors.
///
/// `transact_raw` errors are split into two `KeylessDeployError` variants by selector
/// so relayer-side decoders can tell them apart:
/// - `InvalidTransaction` when `IsTxError::is_tx_error()` returns `true`.
/// - `InternalError` for everything else (DB I/O, header validation, `EVMError::Custom`).
///
/// A successful create is checked against `deploy_address` first, before the empty-code
/// classification below drops the created address: no address or any other address
/// returns [`SandboxRun::CreateRejected`], whatever the runtime code.
///
/// `is_rex5_enabled` gates the empty-code branch: REX5+ produces
/// [`SandboxCompletion::EmptyCode`] (which forwards the constructor's emitted logs into
/// the parent receipt per the keyless-deploy spec), pre-REX5 collapses to
/// [`SandboxCompletion::ExecutionFailed`] with `EmptyCodeDeployed` so logs are dropped
/// for replay parity.
///
/// `is_rex6_enabled` enables the EIP-6780 SELFDESTRUCT check: when revm reports
/// `Success { Output::Create(bytecode, addr) }` but the sandbox-state account at `addr` has
/// `is_selfdestructed() == true` (same-tx create + SELFDESTRUCT), `apply_sandbox_state`'s
/// `apply_sandbox_created_selfdestruct` will zero balance/storage and leave no code at the
/// merged address — so reporting `Deployed { addr }` would surface a non-zero
/// `deployedAddress` for an address that has no on-chain code after merge. REX6 collapses
/// this case onto the same empty-code branch as `bytecode.is_empty()` (REX6 implies REX5,
/// so logs forward via `SandboxCompletion::EmptyCode`); the outer caller returns
/// `EmptyCodeDeployed` with `deployedAddress = 0x0`. Pre-REX6 specs preserve the original
/// surface (`Deployed { addr }` returned for create+SELFDESTRUCT) for replay parity.
fn process_sandbox_transact_result<E: core::fmt::Display + IsTxError>(
    result: Result<ResultAndState<MegaHaltReason>, E>,
    deploy_address: Address,
    limit_usage: LimitUsage,
    volatile_accesses: VolatileDataAccess,
    is_rex5_enabled: bool,
    is_rex6_enabled: bool,
) -> SandboxRun {
    let completed = |state, completion| {
        SandboxRun::Outcome(SandboxOutcome::Completed {
            state,
            completion,
            limit_usage,
            volatile_accesses,
        })
    };

    match result {
        Ok(ResultAndState { result: exec_result, state: sandbox_state }) => match exec_result {
            ExecutionResult::Success { gas, output, logs, .. } => {
                let gas_used = gas.tx_gas_used();
                let revm::context::result::Output::Create(bytecode, Some(created_addr)) = output
                else {
                    // Contract creation returned no address. The sandbox tx always asks for
                    // `TxKind::Create`, so revm never produces this on its own; an
                    // inspector `create` override answering `address: None` does. The
                    // sandbox executed, so its gas and usage are reported for charging.
                    return SandboxRun::CreateRejected {
                        error: KeylessDeployError::NoContractCreated,
                        gas_used,
                        limit_usage,
                        volatile_accesses,
                    };
                };
                // Check the address before the empty-code branch below drops it, so a create
                // a hook moved is rejected whether or not it returned runtime code. Without a
                // hook the root create always lands at `deploy_address`.
                if created_addr != deploy_address {
                    return SandboxRun::CreateRejected {
                        error: KeylessDeployError::AddressMismatch,
                        gas_used,
                        limit_usage,
                        volatile_accesses,
                    };
                }
                // REX6: also treat same-tx create + SELFDESTRUCT as empty-code. revm reports
                // `Success` with the constructor's returned bytecode, but
                // `apply_sandbox_created_selfdestruct` zeroes the account on merge — so the
                // parent-visible code at `created_addr` is empty. Folding into the same arm
                // as `bytecode.is_empty()` produces a consistent `EmptyCodeDeployed` outcome
                // (logs forwarded under REX5+).
                let selfdestructed = is_rex6_enabled &&
                    sandbox_state
                        .get(&created_addr)
                        .is_some_and(|account| account.is_selfdestructed());
                if bytecode.is_empty() || selfdestructed {
                    // REX5+: surface as `EmptyCode` so the outer caller forwards the
                    // constructor's logs into the parent receipt before returning
                    // success-style `EmptyCodeDeployed` errorData. Pre-REX5 collapses
                    // back to `ExecutionFailed { EmptyCodeDeployed }` so logs are
                    // dropped, preserving the frozen replay behavior.
                    if is_rex5_enabled {
                        return completed(
                            sandbox_state,
                            SandboxCompletion::EmptyCode { gas_used, logs },
                        );
                    }
                    return completed(
                        sandbox_state,
                        SandboxCompletion::ExecutionFailed {
                            gas_used,
                            error: KeylessDeployError::EmptyCodeDeployed { gas_used },
                        },
                    );
                }
                completed(
                    sandbox_state,
                    SandboxCompletion::Deployed { gas_used, deploy_address: created_addr, logs },
                )
            }
            ExecutionResult::Revert { gas, output, .. } => {
                let gas_used = gas.tx_gas_used();
                completed(
                    sandbox_state,
                    SandboxCompletion::ExecutionFailed {
                        gas_used,
                        error: KeylessDeployError::ExecutionReverted { gas_used, output },
                    },
                )
            }
            ExecutionResult::Halt { gas, reason, .. } => {
                let gas_used = gas.tx_gas_used();
                // `FailedDeposit` on this path means op-revm's deposit `catch_error` wrapped a
                // sandbox tx-validation failure into a synthetic halt. Runtime halts under the
                // deposit-style sandbox tx are intercepted in `MegaHandler::execution_result`
                // and surface here with their real halt reason instead, so they fall through to
                // the normal `ExecutionHalted` failure branch and consume the Nick's-Method
                // replay barrier as expected. Validation rejects must NOT consume the barrier,
                // so we drop the discarded sandbox state and surface as Rejected.
                if matches!(reason, MegaHaltReason::Base(op_revm::OpHaltReason::FailedDeposit)) {
                    warn!(gas_used, "keyless deploy sandbox failed deposit (validation-reject)",);
                    return SandboxRun::rejected(KeylessDeployError::InvalidTransaction);
                }
                // The halt `reason` is dropped on the ABI wire (the Solidity error
                // carries only `gasUsed`) and `decode_error_result` synthesizes a
                // placeholder on the way back, so node-side `tracing` is the only
                // place the real cause is observable.
                warn!(
                    reason = ?reason,
                    gas_used,
                    "keyless deploy sandbox halted",
                );
                completed(
                    sandbox_state,
                    SandboxCompletion::ExecutionFailed {
                        gas_used,
                        error: KeylessDeployError::ExecutionHalted { gas_used, reason },
                    },
                )
            }
        },
        // Split tx-validation rejections (selector `InvalidTransaction`) from genuine
        // internal failures (selector `InternalError`) so relayer-side decoders can tell
        // them apart. Both are selector-only on the wire — see `encode_error_result`.
        Err(e) if e.is_tx_error() => {
            warn!(
                error = %e,
                "keyless deploy sandbox transaction rejected during validation",
            );
            SandboxRun::rejected(KeylessDeployError::InvalidTransaction)
        }
        Err(e) => {
            error!(
                error = %e,
                "keyless deploy sandbox failed with internal error",
            );
            SandboxRun::rejected(KeylessDeployError::InternalError)
        }
    }
}

/// Rex5+ post-sandbox accounting. Order is load-bearing:
///   (a) merge multidim usage         — always; survives any later halt
///   (b) merge volatile bitmap        — always; survives any later halt
///   (c) refund unused sandbox gas    — always; pure `erase_cost`, never halts
///   (d) reject if tx-level overflow  — may halt with exceeding mark
///
/// (a) and (b) run before the halt-deciding helper so the parent transaction's
/// reported footprint reflects what the sandbox actually accessed even on halt
/// paths. The caller invokes `apply_sandbox_state` only after this returns
/// `None`, following the standard "halted transactions commit only
/// pre-execution state" convention.
///
/// `reservation` is the amount pre-debited from the outer `gas` before the
/// sandbox ran (step 8b in `execute_keyless_deploy_call`); `sandbox_gas_used` is
/// the amount the sandbox actually consumed (read from
/// [`SandboxCompletion::gas_used`]). Their difference is the unused reservation
/// that must be returned to the outer frame — mirroring revm's standard CALL
/// semantics.
///
/// Caller-side spec gating keeps this path Rex5-only.
fn apply_sandbox_post_accounting<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &MegaContext<DB, ExtEnvs>,
    gas: &mut Gas,
    limit_usage: LimitUsage,
    volatile_accesses: VolatileDataAccess,
    reservation: u64,
    sandbox_gas_used: u64,
    return_memory_offset: &core::ops::Range<usize>,
) -> Option<FrameResult> {
    merge_sandbox_limit_usage(ctx, limit_usage);
    ctx.volatile_data_tracker.borrow_mut().merge_accesses_from_bitmap(volatile_accesses);
    refund_unused_sandbox_gas(gas, reservation, sandbox_gas_used);
    reject_if_tx_limit_overflow(ctx, gas, return_memory_offset)
}

/// If the deploy signer is unmaterialized in the parent journal-visible state,
/// pre-charges `new_account_storage_gas(deploy_signer)` against the outer Gas
/// counter and records a deposit-caller state-growth event. Mirrors the upfront
/// `KEYLESS_DEPLOY_OVERHEAD_GAS` charge in step 1: paid before the sandbox runs,
/// retained even when the sandbox is never constructed (e.g., sandbox-validate
/// reject), so the relayer cannot squeeze the sandbox into a budget that excludes
/// the parent's materialization-side state-growth invariant.
///
/// `signer_info` is the parent-state `AccountInfo` loaded by
/// `inspect_signer_parent_state`. Treating absent/empty alike via `is_empty()`
/// (rather than re-reading the DB) keeps the materialization decision aligned with
/// what the upstream `make_create_frame` will observe for the same signer.
///
/// Returns:
/// - `Ok(None)` when the signer was already materialized, or the charge fit and the resulting
///   state-growth event was within the parent's TX-level budget;
/// - `Ok(Some(halt))` when either the outer Gas could not absorb the charge (plain OOG), or
///   recording the state-growth event tripped a non-frame-local TX-level limit (canonical
///   exceeding-limit OOG, with parent gas rescued — see `reject_if_tx_limit_overflow`);
/// - `Err(InternalError)` when the dynamic-gas computation fails.
fn charge_caller_materialization_pre_sandbox<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &MegaContext<DB, ExtEnvs>,
    gas: &mut Gas,
    deploy_signer: Address,
    signer_info: &AccountInfo,
    return_memory_offset: &core::ops::Range<usize>,
) -> Result<Option<FrameResult>, KeylessDeployError> {
    if !signer_info.is_empty() {
        return Ok(None);
    }

    // Call `DynamicGasCost::new_account_gas` directly rather than the `HostExt` helper:
    // the helper stashes the SALT/env error into `ctx.error()`, which the outer transaction's
    // own `execution_result` would later drain into an EVM-level `Err(Custom)` — breaking
    // the spec contract that this failure surfaces as a `Revert(InternalError())` selector
    // and leaves the outer transaction otherwise well-formed.
    let caller_storage_gas =
        ctx.dynamic_storage_gas_cost.borrow_mut().new_account_gas(deploy_signer).map_err(|e| {
            error!(
                error = %e,
                deploy_signer = ?deploy_signer,
                "pre-sandbox caller storage gas computation failed",
            );
            KeylessDeployError::InternalError
        })?;
    if !gas.record_regular_cost(caller_storage_gas) {
        return Ok(Some(oog_frame_result(gas.limit(), return_memory_offset)));
    }
    // `record_deposit_caller_creation` can latch `has_exceeded_limit` to a non-frame-local
    // `StateGrowthLimitExceeded`. Convert it to the canonical exceeding-limit OOG halt
    // (with rescued gas) here — interceptor short-circuit bypasses `after_frame_run`'s
    // standard `try_rescue_gas` hook, so any subsequent Revert-shaped error in this
    // function would let `before_frame_return_result::<true>` convert it to a Halt
    // without ever rescuing the parent gas.
    ctx.additional_limit.borrow_mut().record_deposit_caller_creation();
    if let Some(halt) = reject_if_tx_limit_overflow(ctx, gas, return_memory_offset) {
        return Ok(Some(halt));
    }
    Ok(None)
}

/// Merges the sandbox's multidim usage into the parent's trackers.
///
/// This merge is intentionally not undone on later halt paths, because
/// block-level multidim counters survive halts.
fn merge_sandbox_limit_usage<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &MegaContext<DB, ExtEnvs>,
    limit_usage: LimitUsage,
) {
    ctx.additional_limit.borrow_mut().merge_usage(limit_usage);
}

/// Returns the unused portion of the sandbox's pre-debited gas reservation to the
/// outer frame. Mirrors revm's standard CALL semantics: pre-debit on entry, refund
/// `reservation - used` on exit. Pure `Gas::erase_cost`, never halts.
fn refund_unused_sandbox_gas(gas: &mut Gas, reservation: u64, sandbox_gas_used: u64) {
    // Sandbox cannot consume more than the reservation it was given (revm's frame
    // accounting enforces `gas_used ≤ gas_limit`), but `saturating_sub` keeps the
    // arithmetic defensive against any future change in how `gas_used` is reported.
    let unused = reservation.saturating_sub(sandbox_gas_used);
    if unused > 0 {
        gas.erase_cost(unused);
    }
}

/// Rejects the outer call when already-merged sandbox usage pushes the parent
/// over a non-frame-local TX-level limit.
///
/// Returns `Some(FrameResult)` when the outer handler must short-circuit
/// (rescue remaining gas, return as exceeding-limit OOG), `None` when the
/// merged usage fits.
///
/// State must not be merged after this returns `Some(_)`; the footprint
/// side effects already applied by `apply_sandbox_post_accounting` remain.
fn reject_if_tx_limit_overflow<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &MegaContext<DB, ExtEnvs>,
    gas: &Gas,
    return_memory_offset: &core::ops::Range<usize>,
) -> Option<FrameResult> {
    let mut limit = ctx.additional_limit.borrow_mut();
    let limit_check = limit.check_limit();
    if !limit_check.exceeded_limit() || limit_check.is_frame_local() {
        return None;
    }
    limit.rescue_gas(gas);
    let mut result = oog_frame_result(gas.limit(), return_memory_offset);
    mark_frame_result_as_exceeding_limit(
        &mut result,
        crate::AdditionalLimit::EXCEEDING_LIMIT_INSTRUCTION_RESULT,
        Default::default(),
    );
    Some(result)
}

/// Single source of truth for the `OutOfGas` halt `FrameResult` shape (empty return
/// data, all gas consumed). Callers that need the exceeding-limit marker apply
/// `mark_frame_result_as_exceeding_limit` on the returned value.
fn oog_frame_result(gas_limit: u64, return_memory_offset: &core::ops::Range<usize>) -> FrameResult {
    FrameResult::Call(CallOutcome::new(
        InterpreterResult::new(
            InstructionResult::OutOfGas,
            Bytes::new(),
            Gas::new_spent_with_reservoir(gas_limit, 0),
        ),
        return_memory_offset.clone(),
    ))
}

/// Rex5+ preflight: rejects the outer call when the sandbox's known pre-frame intrinsic
/// usage alone would not fit inside the parent's remaining envelope.
///
/// Running such a sandbox is guaranteed to fail internally, so this short-circuits before
/// sandbox EVM construction, signer balance DB read, and halt/rescue teardown — using a
/// lightweight trial-run via `AdditionalLimit::intrinsic_check_for_tx`.
///
/// Returns `Some(KeylessDeployError::ParentBudgetExceeded { .. })` when the outer call
/// should revert, or `None` when the sandbox is permitted to start.
fn sandbox_intrinsic_overflow_error(
    spec: MegaSpecId,
    sandbox_tx: &MegaTransaction,
    sandbox_tx_limits: Option<EvmTxRuntimeLimits>,
) -> Option<KeylessDeployError> {
    let limits = sandbox_tx_limits?;
    match AdditionalLimit::intrinsic_check_for_tx(spec, sandbox_tx, limits) {
        LimitCheck::ExceedsLimit { kind, limit, used, .. } => {
            Some(KeylessDeployError::ParentBudgetExceeded { kind, limit, used })
        }
        // `intrinsic_check_for_tx` builds a fresh trial tracker that never has `Exempt` stamped,
        // so only the two real outcomes are reachable here.
        LimitCheck::WithinLimit | LimitCheck::Exempt => None,
    }
}

/// Derives the sandbox's TX runtime limits from the parent's remaining budgets.
///
/// Tightens the four resource dimensions (compute gas, data size, KV updates, state growth)
/// to the parent's frame-local remaining capacity. The base is the parent's active
/// `EvmTxRuntimeLimits` (not spec defaults), so any custom detention caps
/// (`block_env_access_compute_gas_limit`, `oracle_access_compute_gas_limit`) are
/// preserved.
///
/// Intrinsic usage is NOT pre-subtracted here — the sandbox's own tracker records it
/// during transaction startup, so double-subtracting would leave the sandbox
/// under-budgeted. Pre-frame intrinsic overflow is instead caught by
/// `sandbox_intrinsic_overflow_error`, and any future TX-level persistent contribution
/// added before the first sandbox frame MUST be mirrored in
/// `AdditionalLimit::intrinsic_check_for_tx` to keep the preflight estimator sound.
fn sandbox_runtime_limits<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &MegaContext<DB, ExtEnvs>,
) -> EvmTxRuntimeLimits {
    let parent_limit = ctx.additional_limit.borrow();
    let limits = parent_limit.limits;

    limits
        .with_tx_compute_gas_limit(parent_limit.current_call_remaining_compute_gas())
        .with_tx_data_size_limit(parent_limit.current_call_remaining_data_size())
        .with_tx_kv_updates_limit(parent_limit.current_call_remaining_kv_updates())
        .with_tx_state_growth_limit(parent_limit.current_call_remaining_state_growth())
}

/// Reads an account nonce from the journal cache first, then falls back to the backing database.
fn get_account_nonce<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &mut MegaContext<DB, ExtEnvs>,
    address: Address,
) -> Result<u64, KeylessDeployError> {
    let journal = ctx.journal_mut();
    if let Some(acc) = journal.state.get(&address) {
        return Ok(acc.info.nonce);
    }
    Ok(journal
        .database
        .basic(address)
        .map_err(|e| {
            error!(
                error = %e,
                address = ?address,
                "keyless deploy nonce read failed",
            );
            KeylessDeployError::InternalError
        })?
        .map(|info| info.nonce)
        .unwrap_or(0))
}

/// Loads the deploy signer's parent-state `AccountInfo` via `JournalInspectTr::inspect_account`
/// (cold-marked) for Rex5+.
///
/// The single lookup feeds the nonce check, the EIP-3607 caller-with-code check, and the
/// materialization `is_empty()` check from one source — keeping the "cold-marked, no
/// EIP-2929 pollution" contract documented in one place.
///
/// `load_code` is derived from `!cfg.disable_eip3607`: EIP-3607 needs the bytecode to
/// distinguish a real contract from an EIP-7702 delegation designation, but when
/// `disable_eip3607 = true` the canonical revm `validate_account_nonce_and_code`
/// short-circuits without touching `code_by_hash`. The nonce check reads `info.nonce`
/// and the materialization check reads `info.is_empty()` (which uses `code_hash`, not the
/// hydrated bytes), so neither requires the bytecode to be loaded.
///
/// Edge case — the `disable_eip3607 = true` no-`code_by_hash` short-circuit holds only when
/// the signer is not already present in the parent journal cache as a lazy-code occupied
/// entry. `inspect_account`'s occupied branch unconditionally invokes `code_by_hash` on
/// `code_hash != KECCAK_EMPTY && info.code.is_none()` regardless of `load_code` — this
/// hydration is load-bearing for the pre-REX5 EIP-7702 detection path in
/// `inspect_account_delegated` (see `evm/host.rs`) and changing it would shift behavior on
/// frozen specs. In the normal third-party relayer keyless-deploy flow the signer is
/// recovered from the inner RLP at step 5 of `execute_keyless_deploy_call` and the outer
/// EVM has not touched it before that, so the signer's journal entry is vacant when this
/// helper runs. If an outer transaction or replay harness has already cached the signer
/// (e.g., the relayer happens to be the signer, or a witness / stateless harness pre-fills
/// the journal with lazy-code entries), the occupied-entry caveat above applies.
fn inspect_signer_parent_state<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &mut MegaContext<DB, ExtEnvs>,
    address: Address,
) -> Result<AccountInfo, KeylessDeployError> {
    let load_code = !ctx.cfg().disable_eip3607;
    let account = ctx.journal_mut().inspect_account(address, load_code).map_err(|e| {
        error!(
            error = %e,
            address = ?address,
            "keyless deploy signer parent-state inspection failed",
        );
        KeylessDeployError::InternalError
    })?;
    Ok(account.info.clone())
}

/// Enforces the EIP-3607 caller-with-code rule against the provided parent-state info,
/// honoring `cfg.disable_eip3607` exactly like the canonical revm path.
///
/// The op-revm deposit path skips this check in `validate_against_state_and_deduct_caller`,
/// so the sandbox enforces it itself for Rex5+ to keep the no-contract-sender invariant.
/// The lookup itself lives in `inspect_signer_parent_state`; this function only inspects
/// the resulting info.
fn validate_signer_code<DB: AlloyDatabase, ExtEnvs: ExternalEnvTypes>(
    ctx: &MegaContext<DB, ExtEnvs>,
    signer_info: &AccountInfo,
) -> Result<(), KeylessDeployError> {
    if ctx.cfg().disable_eip3607 {
        return Ok(());
    }
    if let Some(code) = &signer_info.code {
        if !code.is_empty() && !code.is_eip7702() {
            return Err(KeylessDeployError::SignerHasCode);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use revm::context::result::Output;
    use std::rc::Rc;

    /// Test error type that lets us drive `process_sandbox_transact_result`'s
    /// `Err` arms (which map to `SandboxOutcome::Rejected`) directly without
    /// standing up a full sandbox EVM. The two arms differ only by
    /// `IsTxError::is_tx_error()`, so a single struct with a configurable flag
    /// covers both selector mappings.
    struct FakeTxErr {
        is_tx: bool,
        msg: &'static str,
    }

    impl core::fmt::Display for FakeTxErr {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl IsTxError for FakeTxErr {
        fn is_tx_error(&self) -> bool {
            self.is_tx
        }
    }

    /// The sandbox's create transaction always asks for `TxKind::Create`, but if revm
    /// ever surfaces a `Success` with `Output::Call` for that input shape the merge code
    /// would otherwise unwrap into an address-less success. Pin the defensive
    /// `NoContractCreated` mapping.
    #[test]
    fn test_process_result_call_output_maps_to_no_contract_created() {
        let result: Result<ResultAndState<MegaHaltReason>, FakeTxErr> = Ok(ResultAndState {
            result: ExecutionResult::Success {
                reason: revm::context::result::SuccessReason::Stop,
                gas: revm::context::result::ResultGas::default().with_total_gas_spent(1),
                logs: Vec::new(),
                output: Output::Call(Bytes::new()),
            },
            state: EvmState::default(),
        });
        let out = process_sandbox_transact_result(
            result,
            Address::ZERO,
            LimitUsage::default(),
            VolatileDataAccess::empty(),
            true,
            false,
        );
        assert!(
            matches!(
                out,
                SandboxRun::CreateRejected {
                    error: KeylessDeployError::NoContractCreated,
                    gas_used: 1,
                    ..
                }
            ),
            "unexpected: {out:?}",
        );
    }

    /// `Output::Create(_, None)` — the create frame produced no address (an inspector `create`
    /// override). Same `NoContractCreated` shape as the Call branch, carrying the gas used so
    /// the caller can charge it.
    #[test]
    fn test_process_result_create_without_address_maps_to_no_contract_created() {
        let result: Result<ResultAndState<MegaHaltReason>, FakeTxErr> = Ok(ResultAndState {
            result: ExecutionResult::Success {
                reason: revm::context::result::SuccessReason::Stop,
                gas: revm::context::result::ResultGas::default().with_total_gas_spent(1),
                logs: Vec::new(),
                output: Output::Create(Bytes::from_static(&[0x60, 0x00]), None),
            },
            state: EvmState::default(),
        });
        let out = process_sandbox_transact_result(
            result,
            Address::ZERO,
            LimitUsage::default(),
            VolatileDataAccess::empty(),
            true,
            false,
        );
        assert!(
            matches!(
                out,
                SandboxRun::CreateRejected {
                    error: KeylessDeployError::NoContractCreated,
                    gas_used: 1,
                    ..
                }
            ),
            "unexpected: {out:?}",
        );
    }

    /// A successful create at an address other than `deploy_address` maps to
    /// `AddressMismatch` before the empty-code classification, on every spec gate and
    /// whether or not runtime code came back. At `deploy_address` the same results classify
    /// as usual.
    #[test]
    fn test_process_result_create_elsewhere_maps_to_address_mismatch() {
        let deploy_address = Address::repeat_byte(0x11);
        let elsewhere = Address::repeat_byte(0x22);
        let run = |created: Address, code: &'static [u8], rex5: bool, rex6: bool| {
            let result: Result<ResultAndState<MegaHaltReason>, FakeTxErr> = Ok(ResultAndState {
                result: ExecutionResult::Success {
                    reason: revm::context::result::SuccessReason::Return,
                    gas: revm::context::result::ResultGas::default().with_total_gas_spent(1),
                    logs: Vec::new(),
                    output: Output::Create(Bytes::from_static(code), Some(created)),
                },
                state: EvmState::default(),
            });
            process_sandbox_transact_result(
                result,
                deploy_address,
                LimitUsage::default(),
                VolatileDataAccess::empty(),
                rex5,
                rex6,
            )
        };
        for (rex5, rex6) in [(false, false), (true, false), (true, true)] {
            for code in [&[][..], &[0x00][..]] {
                let out = run(elsewhere, code, rex5, rex6);
                assert!(
                    matches!(
                        out,
                        SandboxRun::CreateRejected {
                            error: KeylessDeployError::AddressMismatch,
                            gas_used: 1,
                            ..
                        }
                    ),
                    "rex5={rex5} rex6={rex6} code={code:?}: unexpected {out:?}",
                );
            }
            let out = run(deploy_address, &[0x00], rex5, rex6);
            assert!(
                matches!(
                    out,
                    SandboxRun::Outcome(SandboxOutcome::Completed {
                        completion: SandboxCompletion::Deployed { deploy_address: at, .. },
                        ..
                    }) if at == deploy_address
                ),
                "rex5={rex5} rex6={rex6}: unexpected {out:?}",
            );
            let out = run(deploy_address, &[], rex5, rex6);
            let expected_empty = if rex5 {
                matches!(
                    out,
                    SandboxRun::Outcome(SandboxOutcome::Completed {
                        completion: SandboxCompletion::EmptyCode { .. },
                        ..
                    })
                )
            } else {
                matches!(
                    out,
                    SandboxRun::Outcome(SandboxOutcome::Completed {
                        completion: SandboxCompletion::ExecutionFailed {
                            error: KeylessDeployError::EmptyCodeDeployed { .. },
                            ..
                        },
                        ..
                    })
                )
            };
            assert!(expected_empty, "rex5={rex5} rex6={rex6}: unexpected {out:?}");
        }
    }

    /// `transact_raw` error where `is_tx_error()` is `false` (DB I/O, header validation,
    /// `EVMError::Custom`, etc.) MUST map to the selector-only `InternalError`. Pinned
    /// because a regression that re-collapses this into `InvalidTransaction` would
    /// silently re-classify infrastructure failures as user-input rejections.
    #[test]
    fn test_process_result_non_tx_error_maps_to_internal_error() {
        let result: Result<ResultAndState<MegaHaltReason>, FakeTxErr> =
            Err(FakeTxErr { is_tx: false, msg: "db blew up" });
        let out = process_sandbox_transact_result(
            result,
            Address::ZERO,
            LimitUsage::default(),
            VolatileDataAccess::empty(),
            true,
            false,
        );
        assert!(
            matches!(
                out,
                SandboxRun::Outcome(SandboxOutcome::Rejected(KeylessDeployError::InternalError))
            ),
            "unexpected: {out:?}",
        );
    }

    /// Mirror of the above for `is_tx_error() == true`: MUST map to
    /// `InvalidTransaction` with its dedicated selector.
    #[test]
    fn test_process_result_tx_error_maps_to_invalid_transaction() {
        let result: Result<ResultAndState<MegaHaltReason>, FakeTxErr> =
            Err(FakeTxErr { is_tx: true, msg: "intrinsic gas too low" });
        let out = process_sandbox_transact_result(
            result,
            Address::ZERO,
            LimitUsage::default(),
            VolatileDataAccess::empty(),
            true,
            false,
        );
        assert!(
            matches!(
                out,
                SandboxRun::Outcome(SandboxOutcome::Rejected(
                    KeylessDeployError::InvalidTransaction
                ))
            ),
            "unexpected: {out:?}",
        );
    }

    /// `get_account_nonce`: cache miss path on a failing DB MUST map the underlying
    /// `DBError` to selector-only `InternalError`. This is the only sandbox-internal
    /// call site that reads a nonce via the parent journal database directly (rather
    /// than via the journal cache or `SandboxDb` fallthrough), so the `error!` `map_err`
    /// is the only place the failure can be classified.
    #[test]
    fn test_get_account_nonce_db_error_maps_to_internal_error() {
        use crate::{
            test_utils::{ErrorInjectingDatabase, MemoryDatabase},
            EmptyExternalEnv,
        };
        use alloy_primitives::address;

        let signer = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0001");
        let mut db = ErrorInjectingDatabase::new(MemoryDatabase::default());
        db.fail_on_account = Some(signer);

        let mut ctx = MegaContext::<_, EmptyExternalEnv>::new(db, MegaSpecId::REX5);
        // Cache is empty → cache miss → DB fallback → injected error.
        let out = get_account_nonce(&mut ctx, signer);
        assert!(matches!(out, Err(KeylessDeployError::InternalError)), "unexpected: {out:?}");
    }

    /// `get_account_nonce` MUST take the journal-cache branch (without re-reading the
    /// database) when the address is already present in `journal.inner.state`. Pinned
    /// because the cache-hit branch and the DB-fallback branch return identical values on
    /// the happy path; only an end-to-end harness or a direct unit assertion can tell them
    /// apart.
    #[test]
    fn test_get_account_nonce_returns_cached_nonce_without_touching_database() {
        use crate::{
            test_utils::{ErrorInjectingDatabase, MemoryDatabase},
            EmptyExternalEnv,
        };
        use alloy_primitives::address;
        use revm::{primitives::KECCAK_EMPTY, state::AccountInfo};

        let signer = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0001");
        // DB fails on every `basic(signer)` call. The cache-hit branch is the only way
        // `get_account_nonce` can return successfully — if the DB-fallback branch is taken,
        // the test fails with the injected error.
        let mut db = ErrorInjectingDatabase::new(MemoryDatabase::default());
        db.fail_on_account = Some(signer);

        let mut ctx = MegaContext::<_, EmptyExternalEnv>::new(db, MegaSpecId::REX5);
        // Seed the journal cache directly so `get_account_nonce` finds the signer in
        // `journal.inner.state` and short-circuits before reaching the DB fallback.
        let cached_info = AccountInfo {
            nonce: 7,
            balance: U256::ZERO,
            code_hash: KECCAK_EMPTY,
            code: None,
            account_id: None,
        };
        ctx.journal_mut().inner.state.insert(signer, cached_info.into());

        let nonce = get_account_nonce(&mut ctx, signer).expect("cache hit must not error");
        assert_eq!(nonce, 7, "cache-hit nonce must reflect the seeded journal entry");
    }

    /// `inspect_signer_parent_state` MUST surface an `inspect_account` DB failure as
    /// `Err(KeylessDeployError::InternalError)`. This is the only Rex5+ pre-sandbox call
    /// site that performs the parent-state read — every downstream check (`signer_nonce`,
    /// `validate_signer_code`, materialization) inspects the returned `AccountInfo`
    /// without touching the DB again, so the `error!` `map_err` here is the only place
    /// the failure can be classified.
    #[test]
    fn test_inspect_signer_parent_state_db_error_maps_to_internal_error() {
        use crate::{
            test_utils::{ErrorInjectingDatabase, MemoryDatabase},
            EmptyExternalEnv,
        };
        use alloy_primitives::address;

        let signer = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0001");
        let mut db = ErrorInjectingDatabase::new(MemoryDatabase::default());
        db.fail_on_account = Some(signer);

        let mut ctx = MegaContext::<_, EmptyExternalEnv>::new(db, MegaSpecId::REX5);
        let out = inspect_signer_parent_state(&mut ctx, signer);
        assert!(
            matches!(out, Err(KeylessDeployError::InternalError)),
            "inspect_account DB error must map to InternalError; got {out:?}",
        );
    }

    /// `inspect_signer_parent_state` MUST NOT invoke `code_by_hash` when
    /// `cfg.disable_eip3607 = true` AND the signer is not yet present in the parent
    /// journal cache — i.e., the vacant-branch path used by the normal keyless-deploy flow
    /// when the signer is not pre-cached in the parent journal (signer recovered from inner
    /// RLP at step 5 of `execute_keyless_deploy_call`, after which only this helper
    /// inspects it).
    ///
    /// Pin the contract that the canonical revm `validate_account_nonce_and_code`
    /// short-circuits without hydrating the signer's bytecode on the vacant path; without
    /// this, a DB whose `code_by_hash` fails turns an EIP-3607-disabled precheck into
    /// `InternalError`. The pre-cached lazy-code occupied path is a documented edge case
    /// (see `inspect_signer_parent_state` docstring) — `inspect_account`'s occupied branch
    /// unconditionally hydrates and that behavior is load-bearing for stable specs.
    ///
    /// The workspace's `MemoryDatabase` eagerly inlines `AccountInfo.code` inside `basic()`,
    /// so the in-tree integration tests cannot exercise this lazy-code shape — hence a
    /// dedicated `revm::Database` impl here that mirrors reth's
    /// `StateProviderDatabase::basic` contract (`code: None`, real `code_hash`).
    #[test]
    fn test_inspect_signer_parent_state_skips_code_by_hash_on_vacant_when_eip3607_disabled() {
        use alloy_primitives::{address, keccak256, B256};
        use revm::{bytecode::Bytecode, primitives::Bytes as PrimitivesBytes};

        #[derive(Debug, Default)]
        struct LazyCodeSignerDb {
            signer: Address,
            signer_info: AccountInfo,
        }

        impl RevmDatabase for LazyCodeSignerDb {
            type Error = core::convert::Infallible;

            fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Self::Error> {
                if address == self.signer {
                    // Mirror reth's `StateProviderDatabase::basic`: return AccountInfo with
                    // `code: None` even when `code_hash` references real on-chain bytecode.
                    Ok(Some(self.signer_info.clone()))
                } else {
                    Ok(None)
                }
            }

            fn code_by_hash(&mut self, _code_hash: B256) -> Result<Bytecode, Self::Error> {
                panic!(
                    "code_by_hash must not be called on the vacant signer path when \
                     disable_eip3607 = true (canonical validate_account_nonce_and_code \
                     short-circuit)",
                );
            }

            fn storage(&mut self, _address: Address, _index: U256) -> Result<U256, Self::Error> {
                Ok(U256::ZERO)
            }

            fn block_hash(&mut self, _number: u64) -> Result<B256, Self::Error> {
                Ok(B256::ZERO)
            }
        }

        let signer = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0001");
        let bytecode = PrimitivesBytes::from_static(&[0x60, 0x00, 0x60, 0x00, 0xf3]);
        let code_hash = keccak256(&bytecode);
        let signer_info =
            AccountInfo { nonce: 0, balance: U256::ZERO, code_hash, code: None, account_id: None };
        let db = LazyCodeSignerDb { signer, signer_info };

        let mut ctx = MegaContext::<_, crate::EmptyExternalEnv>::new(db, MegaSpecId::REX5);
        ctx.modify_cfg(|cfg| cfg.disable_eip3607 = true);

        let info = inspect_signer_parent_state(&mut ctx, signer)
            .expect("lookup must succeed without hydrating code");
        assert_eq!(info.code_hash, code_hash, "code_hash must propagate from the DB");
        assert!(
            info.code.is_none(),
            "disable_eip3607 = true must leave info.code as None on the vacant branch",
        );
    }

    /// `validate_signer_code` MUST be a no-op when `cfg.disable_eip3607 = true`, even
    /// when the provided `AccountInfo` has bytecode that would otherwise trip the
    /// caller-with-code check. Mirrors the canonical revm `validate_account_nonce_and_code`
    /// semantics and pins the early-return contract.
    #[test]
    fn test_validate_signer_code_disable_eip3607_short_circuits() {
        use crate::{test_utils::MemoryDatabase, EmptyExternalEnv};
        use revm::{
            bytecode::Bytecode,
            primitives::{keccak256, Bytes as PrimitivesBytes},
        };

        let code_bytes = PrimitivesBytes::from_static(&[0x60, 0x00, 0x60, 0x00, 0xf3]);
        let code_hash = keccak256(&code_bytes);
        let signer_info = AccountInfo {
            nonce: 0,
            balance: U256::ZERO,
            code_hash,
            code: Some(Bytecode::new_raw(code_bytes)),
            account_id: None,
        };

        let mut ctx =
            MegaContext::<_, EmptyExternalEnv>::new(MemoryDatabase::default(), MegaSpecId::REX5);
        ctx.modify_cfg(|cfg| cfg.disable_eip3607 = true);

        let out = validate_signer_code(&ctx, &signer_info);
        assert!(
            matches!(out, Ok(())),
            "disable_eip3607 must short-circuit before the code inspection; got {out:?}",
        );
    }

    /// `charge_caller_materialization_pre_sandbox` MUST surface a SALT/dynamic-gas failure
    /// as `Err(KeylessDeployError::InternalError)` without writing to `ctx.error()`.
    ///
    /// The contract is load-bearing: op-revm's `Handler::execution_result` drains
    /// `ctx.error()` and converts any non-empty `ContextError` into an EVM-level
    /// `Err(Custom(...))`. Routing a SALT failure through the
    /// `HostExt::new_account_storage_gas` helper — which stashes the error into
    /// `ctx.error()` — would promote an interceptor-level failure into a whole-transaction
    /// execution error and break the `InternalError()` selector contract. The
    /// pre-sandbox charge path must therefore call `DynamicGasCost::new_account_gas`
    /// directly and keep the error local.
    #[test]
    fn test_charge_caller_materialization_salt_failure_returns_internal_error_without_ctx_pollution(
    ) {
        use crate::{test_utils::MemoryDatabase, BucketId, OracleEnv, SaltEnv};
        use alloy_primitives::{address, B256};
        use core::fmt::{self, Display, Formatter};

        // Minimal `SaltEnv` whose `get_bucket_capacity` always fails. This drives
        // `DynamicGasCost::new_account_gas` (called from
        // `charge_caller_materialization_pre_sandbox`) to return `Err`, exercising the
        // failure-handling path under test.
        #[derive(Debug, Clone, Copy)]
        struct AlwaysFailSalt;

        #[derive(Debug, Clone)]
        struct InjectedSaltError;
        impl Display for InjectedSaltError {
            fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
                f.write_str("injected SALT failure")
            }
        }

        impl SaltEnv for AlwaysFailSalt {
            type Error = InjectedSaltError;
            fn get_bucket_capacity(&self, _bucket_id: BucketId) -> Result<u64, Self::Error> {
                Err(InjectedSaltError)
            }
            fn bucket_id_for_account(_account: Address) -> BucketId {
                0
            }
            fn bucket_id_for_slot(_address: Address, _key: U256) -> BucketId {
                0
            }
        }

        #[derive(Debug, Clone, Copy)]
        struct NoopOracle;
        impl OracleEnv for NoopOracle {
            fn get_oracle_storage(&self, _slot: U256) -> Option<U256> {
                None
            }
            fn on_hint(&self, _from: Address, _topic: B256, _data: Bytes) {}
        }

        let signer = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0001");
        let db = MemoryDatabase::default();
        let envs: crate::ExternalEnvs<(AlwaysFailSalt, NoopOracle)> =
            crate::ExternalEnvs { salt_env: AlwaysFailSalt, oracle_env: NoopOracle };
        let mut ctx = MegaContext::new(db, MegaSpecId::REX5).with_external_envs(envs);

        let mut gas = Gas::new(10_000_000);
        let return_memory_offset = 0..0;

        // Signer is unmaterialized (default `AccountInfo` is `is_empty()` == true)
        // → the materialization branch fires.
        let signer_info = AccountInfo::default();
        let out = charge_caller_materialization_pre_sandbox(
            &ctx,
            &mut gas,
            signer,
            &signer_info,
            &return_memory_offset,
        );
        assert!(
            matches!(out, Err(KeylessDeployError::InternalError)),
            "SALT failure must surface as InternalError, got {out:?}",
        );

        // The whole point of the fix: ctx.error() must NOT have been polluted, so the outer
        // transaction's `execution_result` doesn't drain it into `Err(Custom)`.
        let ctx_error = core::mem::replace(ctx.error(), Ok(()));
        assert!(
            matches!(ctx_error, Ok(())),
            "ctx.error() must remain Ok after a SALT failure in the pre-sandbox charge; \
             got {ctx_error:?}",
        );

        // record_deposit_caller_creation must NOT have fired either.
        assert_eq!(
            ctx.additional_limit.borrow().get_usage().state_growth,
            0,
            "deposit-caller state-growth must not be recorded when the storage gas computation fails",
        );
    }

    /// The REX5 keyless-deploy sandbox runs as a fee-free deposit-like transaction, so its
    /// balance precheck must ignore the gas price. Force a non-zero `gas_price` here (the
    /// production caller always builds `gas_price = 0`) and pin that a signer holding exactly
    /// `value` still clears the precheck: gating the fee-free branch one fork later would add
    /// `gas_limit * gas_price` and reject the deploy.
    #[test]
    fn test_rex5_sandbox_balance_precheck_ignores_gas_price() {
        use crate::test_utils::MemoryDatabase;
        use alloy_primitives::{address, Bytes, TxKind, U256};
        use revm::context::TxEnv;

        let signer = address!("0x00000000000000000000000000000000000000aa");
        let value = U256::from(100u64);
        let gas_price: u128 = 7;
        let gas_limit: u64 = 100_000;

        let mut db = MemoryDatabase::default().account_balance(signer, value);

        let tx = TxEnv {
            caller: signer,
            kind: TxKind::Create,
            data: Bytes::from_static(&[0x60, 0x00, 0x60, 0x00, 0xf3]),
            value,
            gas_limit,
            gas_price,
            nonce: 0,
            ..Default::default()
        };
        let mut sandbox_tx = crate::MegaTransaction(op_revm::OpTransaction::new(tx));
        sandbox_tx.enveloped_tx = Some(Bytes::new());

        let mut ctx = crate::MegaContext::new(&mut db, MegaSpecId::REX5);
        let outcome = execute_keyless_deploy_sandbox(
            &mut ctx,
            sandbox_tx,
            Some(EvmTxRuntimeLimits::from_spec(MegaSpecId::REX5)),
        );
        assert!(
            !matches!(
                outcome,
                SandboxRun::Outcome(SandboxOutcome::Rejected(
                    KeylessDeployError::InsufficientBalance
                ))
            ),
            "REX5 must not charge the gas price in the sandbox balance precheck: {outcome:?}"
        );
    }

    const SPLIT_CREATE_CALLER: Address = Address::repeat_byte(0x20);
    const SPLIT_CREATE_SLOT: U256 = U256::from_limbs([2, 0, 0, 0]);
    const SPLIT_CREATE_CODE_LEN: u32 = 8_000;
    const SPLIT_CREATE_COMPUTE_BUDGET: u64 = 1_000_000;

    fn split_create_initcode() -> Bytes {
        let code_len = SPLIT_CREATE_CODE_LEN.to_be_bytes();
        Bytes::from(vec![
            revm::bytecode::opcode::PUSH1,
            0x2a,
            revm::bytecode::opcode::PUSH1,
            0x02,
            revm::bytecode::opcode::SSTORE,
            revm::bytecode::opcode::PUSH1,
            0x16,
            revm::bytecode::opcode::PUSH1,
            0x00,
            revm::bytecode::opcode::KECCAK256,
            revm::bytecode::opcode::POP,
            revm::bytecode::opcode::PUSH3,
            code_len[1],
            code_len[2],
            code_len[3],
            revm::bytecode::opcode::PUSH1,
            0x00,
            revm::bytecode::opcode::RETURN,
        ])
    }

    struct SplitNopHook;

    impl<E: ExternalEnvTypes> crate::sandbox::SandboxInspector<E> for SplitNopHook {}

    fn assert_sandbox_outcomes_eq(left: &SandboxOutcome, right: &SandboxOutcome, case: &str) {
        match (left, right) {
            (
                SandboxOutcome::Completed {
                    state: left_state,
                    completion: left_completion,
                    volatile_accesses: left_accesses,
                    ..
                },
                SandboxOutcome::Completed {
                    state: right_state,
                    completion: right_completion,
                    volatile_accesses: right_accesses,
                    ..
                },
            ) => {
                assert_eq!(
                    core::mem::discriminant(left_completion),
                    core::mem::discriminant(right_completion),
                    "{case}: completion kind"
                );
                assert_eq!(left_completion.gas_used(), right_completion.gas_used(), "{case}: gas");
                assert_eq!(left_accesses, right_accesses, "{case}: volatile accesses");
                assert_eq!(left_state.len(), right_state.len(), "{case}: account count");
                for (addr, account) in left_state {
                    let other = right_state.get(addr).unwrap_or_else(|| {
                        panic!("{case}: missing account {addr:?} in hooked state")
                    });
                    assert_eq!(account, other, "{case}: account {addr:?}");
                }
            }
            (SandboxOutcome::Rejected(left_err), SandboxOutcome::Rejected(right_err)) => {
                assert_eq!(left_err, right_err, "{case}: rejected error");
            }
            _ => panic!("{case}: outcome variants differ: {left:?} vs {right:?}"),
        }
    }

    fn run_split_create_fixture(
        spec: MegaSpecId,
        hook: Option<SandboxHookHandle<crate::EmptyExternalEnv>>,
    ) -> SandboxOutcome {
        use crate::test_utils::MemoryDatabase;
        use revm::state::EvmState;
        let mut db = MemoryDatabase::default();
        db.set_account_balance(SPLIT_CREATE_CALLER, U256::from(10_000_000_000_000_000_000u128));
        let parent_state = EvmState::default();
        let sandbox_db = SandboxDb::new(&parent_state, &mut db);
        let mut context = MegaContext::new(sandbox_db, spec);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        let block = context.block().clone();
        let chain = context.chain().clone();

        let tx_env = TxEnv {
            caller: SPLIT_CREATE_CALLER,
            kind: TxKind::Create,
            gas_limit: 100_000_000,
            gas_price: 0,
            data: split_create_initcode(),
            value: U256::ZERO,
            ..Default::default()
        };
        let mut tx = crate::MegaTransaction(op_revm::OpTransaction::new(tx_env));
        tx.enveloped_tx = Some(Bytes::new());
        if spec.is_enabled(MegaSpecId::REX5) {
            tx.deposit.source_hash = SANDBOX_TX_SOURCE_HASH;
        }

        let limits =
            EvmTxRuntimeLimits::no_limits().with_tx_compute_gas_limit(SPLIT_CREATE_COMPUTE_BUDGET);
        match run_sandbox_ctx(context, tx, Some(limits), block, chain, hook).0 {
            SandboxRun::Outcome(outcome) => outcome,
            other => panic!("split-create fixture produced no outcome: {other:?}"),
        }
    }

    fn split_create_slot(outcome: &SandboxOutcome) -> (bool, Option<U256>) {
        match outcome {
            SandboxOutcome::Completed { state, .. } => {
                let deployed = SPLIT_CREATE_CALLER.create(0);
                let created = state.get(&deployed).is_some_and(|account| account.is_created());
                let slot = state.get(&deployed).and_then(|account| {
                    account.storage.get(&SPLIT_CREATE_SLOT).map(|slot| slot.present_value())
                });
                (created, slot)
            }
            SandboxOutcome::Rejected(_) => (false, None),
        }
    }

    #[test]
    fn test_hook_parity_pre_rex5_split_create_commits_sstore() {
        for spec in [MegaSpecId::REX2, MegaSpecId::REX3, MegaSpecId::REX4] {
            let baseline = run_split_create_fixture(spec, None);
            let hook: SandboxHookHandle<crate::EmptyExternalEnv> =
                Rc::new(RefCell::new(SplitNopHook));
            let observed = run_split_create_fixture(spec, Some(hook));

            let (created, slot) = split_create_slot(&baseline);
            assert!(created, "{spec:?}: pre-REX5 split CREATE must leave the account created");
            assert_eq!(
                slot,
                Some(U256::from(0x2a)),
                "{spec:?}: SSTORE must survive the failed deploy"
            );
            assert_sandbox_outcomes_eq(&observed, &baseline, &format!("split-CREATE {spec:?}"));
        }
    }

    #[test]
    fn test_hook_parity_rex5_atomic_create_failure() {
        let baseline = run_split_create_fixture(MegaSpecId::REX5, None);
        let hook: SandboxHookHandle<crate::EmptyExternalEnv> = Rc::new(RefCell::new(SplitNopHook));
        let observed = run_split_create_fixture(MegaSpecId::REX5, Some(hook));

        let (created, slot) = split_create_slot(&baseline);
        assert!(!created, "REX5 atomic CREATE failure must not leave a created account");
        assert!(slot.is_none() || slot == Some(U256::ZERO));
        assert_sandbox_outcomes_eq(&observed, &baseline, "atomic CREATE-failure REX5");
    }
}
