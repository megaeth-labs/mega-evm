# AGENTS.md

## OVERVIEW
MegaEVM execution core that wraps revm/op-revm with MegaETH instruction tables, host behavior, and execution interfaces.

## STRUCTURE
- `mod.rs`: `MegaEvm` wrapper, inspector toggling, execution convenience APIs.
- `context.rs`: execution context composition and state wiring.
- `execution.rs`: transaction execution flow and result shaping.
- `factory.rs`: `MegaEvmFactory` builder for context and external env wiring.
- `instructions.rs`: spec-layered opcode table and extension wrappers.
- `host.rs`: host overrides for volatile tracking, oracle reads, SALT gas hooks.
- `limit.rs`: EVM-facing limit helpers and runtime-limit adaptation.
- `spec.rs`: `MegaSpecId` parsing/ordering utilities.

## KEY PATTERNS
- Instruction semantics are layered wrappers, not ad-hoc per-opcode mutations.
- Preserve wrapper ordering when changing opcode stacks.
- Spec upgrades extend prior tables by overriding changed opcodes only.
- Host methods mark volatile accesses before delegating to inner host behavior.
- Oracle `sload` handling forces cold semantics for deterministic replay.
- `MegaEvm` methods read aggregate resource usage from `additional_limit` after execution.
- Keep inspector and non-inspector paths behaviorally aligned.
- A transaction that unwinds with a panic skips the handler's cleanup; `MegaEvm::discard_tx` (`mod.rs`) is the embedder's reset for that case and `MegaContext::discard_tx` (`context.rs`) its `MegaETH` half.
  A new per-transaction field on `MegaContext` must be reset there unless every transaction overwrites it before reading it.
- `discard_tx` clears the entire journal, including any unfinalized `transact_one` / `transact_many` history.
- A call that fails with an error leaves no writes behind on any entry point: `MegaHandler::catch_error` reverts the failed call's journal, which op-revm only does for a failed deposit.
  It also clears the context's stashed database error, which the handler takes only when it builds the result, so an error returned before that (from post-execution, say) does not fail the next transaction.
  The exception is the pre-REX5 keyless-deploy sandbox merge, which writes the state map without journal entries (frozen behavior); only a finalize drops it, so a `_one` caller keeps it after an error.
  Every entry point that finalizes the journal on success also finalizes it on an error: `interfaces.rs` overrides the revm provided methods that would not (`transact_commit`, `inspect`, `inspect_tx`, `inspect_tx_commit`, `inspect_commit`, `system_call_with_caller`) and implements the required `replay` and the inherent `transact_system_call_with_gas_limit` the same way.
  When a revm upgrade adds a provided method that finalizes or commits, override it the same way and add it to the entry-point table in `crates/mega-executor/tests/block_executor/discard_transaction.rs`.
- State the next transaction inherits (the pre-REX1 detained compute gas limit) is recorded by `MegaContext::on_tx_end`, which the handler runs at the end of every run (`execution_result` and `catch_error`), so a discard restores what the previous transaction left even when the panic landed before `on_new_tx`.

## Keyless sandbox hook
One hook into nested keyless-deploy sandbox execution: `SandboxInspector`, attached on `MegaContext` via `set_keyless_sandbox_hook` (forwarded from `MegaEvm` / `MegaBlockExecutor`) and detached via `clear_keyless_sandbox_hook`; setting a hook replaces the previous one.
Hook signatures match revm's `Inspector` on the sandbox EVM: `&mut` inputs and override return values are forwarded, so interventions take effect inside the sandbox as they would on a top-level EVM, and a hook that returns `None` from `frame_start`/`call`/`create` and leaves its `&mut` inputs, outcomes, interpreter, and context unchanged observes without intervening (the same read-only notion the outer EVM's inspector has).
revm's `CreateInputs::created_address(nonce)` caches its first result and frame creation reuses it, so a hook that calls it before the frame exists must pass the creator's current nonce; a speculative nonce moves the created contract.
The slot is one type-erased handle (`Rc<RefCell<dyn SandboxInspector<E>>>`, held twice: parent env type and `EmptyExternalEnv`), and a sandbox's lifecycle events (`sandbox_start` / `sandbox_end`) go to the slot that also receives its opcode-level hooks: `EmptyExternalEnv` pre-REX4, the parent env from REX4 on.
The trait mirrors revm's `Inspector` hook for hook (`initialize_interp`, `step`, `step_end`, `log`, `log_full`, `frame_start`, `frame_end`, `call`, `call_end`, `create`, `create_end`, `selfdestruct`), each defaulting to observe nothing; `log_full` defaults to `log`, and a `frame_start` override skips the frame's `call`/`create` hook while `call_end`/`create_end` and `frame_end` still run.
When revm's `Inspector` gains or changes a hook, `SandboxInspector`, its blanket impl, and `InspectorBridge` change with it, so that no hook is silently dropped inside the sandbox.
Types generic over revm's `Inspector` get the hook through a blanket impl; hosts behind a generic EVM projection (a node's `ConfigureEvm::Evm`) name the attach operation on their own configuration type instead of on mega-evm.
With the `inspectors` feature, `sandbox::trace` ships the shared `revm-inspectors` pattern: a `SharedTracingInspector` for the outer EVM paired with a `SandboxTracer` attached as the hook, which records the transaction's sandbox execution in an arena of its own keyed by the intercepted call (a transaction runs at most one sandbox, so the tracer holds at most one recording), and `splice_sandbox_traces`, which grafts that arena under its `KeylessDeploy` CALL frame after execution and leaves the tracer empty; `mega-evme` and node tracing RPCs use the same implementation.
The hook slots are attached by the host, not per transaction, so `discard_tx` leaves them alone; a hook that keeps per-sandbox state resets it at `sandbox_start`.
A host that discards a transaction and keeps its `SandboxTracer` calls `clear()` on it: the discarded transaction can leave a recording behind (one a panic left in flight, or a finished one that a later panic in the same transaction kept from being spliced), and a later call that the interceptor turns down before its sandbox starts would otherwise get it spliced under it.
`SandboxTracer::sandbox_start` also drops leftovers, since a transaction runs at most one sandbox; that is a backstop, not the reset.
Splicing must still happen before the next transaction for a sandbox to appear in that transaction's trace.
Splice right after the transaction returns, before normalizing the outer root (`set_transaction_gas_limit`, `set_transaction_caller`) and before `fuse`: the intercepted call is the transaction's top-level call, so its frame is the outer root, and pairing matches that frame's caller and gas limit, which those setters rewrite; splicing after either of them, or after `fuse`, drops the recording without an error.
A host that executes other transactions before the traced one attaches the `SandboxTracer` only while the traced transaction runs, whatever it does with the outer tracer for those transactions (the `mega-evme` replay kernel runs them with the outer tracer recording and fuses it before the target, so only the sandbox recorder is target-scoped): a recording pairs with its outer frame by the intercepted call's shape, so a sandbox recorded earlier and never spliced would graft under a later identical call.

Contract:
1. With no hook attached, the sandbox's consensus output (result, state, gas, and the four resource dimensions) is what it was before the hook existed.
   The no-hook path is not the same statements: it adds hook-slot `Option` checks and handle clones, a read of the outer frame's remaining gas, and the created-address check ahead of the empty-code classification, which a sandbox without a hook always passes; none of them touches the journal, gas, or resource limits.
2. Attaching a hook without intervening leaves result, state, gas, and usage identical to the unattached path.
3. Interventions take effect inside the sandbox as they would on a top-level EVM; reported `gas_used` and usage are the post-intervention values, and the parent frame records them as-is without a conservation check.
   Malformed synthetic outcomes, such as a `memory_offset` outside the frame's memory, panic exactly as they would on a top-level EVM; the sandbox neither isolates nor amplifies that.
4. The hook is node-local and non-consensus; an intervening node may diverge from the network, and the caller accepts that risk.
5. Later specs measure interventions and refuse some shapes; integrators must not depend on this base being permissive.

## WHERE TO LOOK
- New spec opcode delta: `instructions.rs` (`mini_rex`, `rex`, `rex2`, `rex3`, `rex4`, `rex5`, `rex6` tables; `rex6` aliases its predecessor, expressing its deltas as `is_enabled` dispatch inside the shared handlers).
- Volatile access detention trigger changes: `host.rs` and volatile wrappers in `instructions.rs`.
- Call forwarding and stipend interplay: `instructions.rs` + `../limit/storage_call_stipend.rs`.
- New external gas pricing path: `host.rs` gas helper methods.
- Execution result fields exposed to callers: `execution.rs` and `mod.rs::execute_transaction`.
- State left behind by a panicked transaction: `mod.rs::discard_tx` and `context.rs::discard_tx`, pinned line by line in `crates/mega-executor/tests/block_executor/discard_transaction.rs`.
