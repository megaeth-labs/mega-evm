# AGENTS.md

## OVERVIEW
Block execution orchestration for MegaETH (the `evm` module of `mega-executor`), including hardfork-to-spec resolution, system pre/post calls, and block-level resource admission.
Hardfork identities, the fork-order `MegaHardforks` trait, per-fork params and the canonical chain schedules, including `hardfork_schedule` with its all-activated fallback for unknown chains, live in `mega-hardforks` (`crates/mega-hardforks/src/`).

## STRUCTURE
- `executor.rs`: `MegaBlockExecutor` lifecycle, pre/post execution changes, tx commit policy.
- `factory.rs`: executor factory wiring from hardfork config and EVM factory.
- `spec.rs`: fork→spec mapping (`hardfork_to_spec_id`, `spec_id_to_hardfork`, `spec_id_at`) and the compile-time ladder checks.
- `limit.rs`: `BlockLimits` config and `BlockLimiter` admission checks and usage tracking.
- `eips.rs`: EIP system calls (blockhashes, beacon root, balance increments).
- `helpers.rs`: utility helpers for block execution.
- `result.rs`: per-transaction outcome (`BlockTxOutcome`, `TxParts`, `TxCommitMeta`), limit and configuration error types.
- `run.rs`: block-level entry points (`build_block_on_state`, `replay_block_on_state`, `replay_block_on_state_with_inspector`, their owned-database wrappers, `execute_single_tx`) and stepwise executor constructors (`new_block_executor`, `new_block_executor_with_inspector`, `BlockExecutorFor`) over the stepwise executor.

## KEY PATTERNS
- Pre-execution and post-execution limits are intentionally separated.
- Pre-checks reject/skip before execution.
- Commit runs the pre-check again and can reject an outcome before anything is committed.
- System contract deployments are idempotent state patches, position-gated on the resolved spec.
- `MegaBlockExecutor::try_new` checks hardfork/spec and gas-limit coherence in every build, and rejects blocks before Paris, OP forks beyond Isthmus, and block numbers or timestamps above `u64::MAX`; `new` panics on the same checks, and the `test-utils` constructors `new_unchecked` / `create_executor*_unchecked` skip them.
- Block limiter state is cumulative and must be updated only on committed outcomes.
- `discard_transaction` is the counterpart of `run_transaction` for a transaction whose execution panicked: an embedder that catches the panic calls it before executing the next transaction.
  The executor has nothing of its own to undo (limiter counters and receipts change only on commit), so it forwards to `MegaEvm::discard_tx`.
- `pre_execution_changes` collects `Option<EvmState>` outcomes from each helper into a vector; `commit_system_call_outcomes` walks them and calls `db.commit(state)` for every entry. The state hook that feeds the stateless witness generator lives on the revm `State` database (`State::set_state_hook`) and fires from inside `DatabaseCommit::commit`, so committing is what records the outcome. Helpers must therefore return all accounts and slots they touched (including reads). See `crates/mega-evm/src/system/AGENTS.md` → `PRE-BLOCK STATE CHANGE CONTRACT` for the helper-side contract.
- `MegaSystemCallOutcome.source` no longer reaches the hook (which sees only the state diff); it is retained for in-crate use.
- Commit-time block-limit re-validation: `commit_transaction_outcome` re-runs `BlockLimiter::pre_execution_check` and returns `Err` without committing anything, because another transaction may have filled the block between execute and commit. The infallible `BlockExecutor::commit_transaction` cannot return that error, so it latches it into `pending_commit_error` and `finish` fails the block with it.

## INVARIANT MAP
The structural invariants of the spec ladder and fork schedule, indexed by where each is enforced and when it fires.
Guards live next to the tables they guard; this map is the index, not the home.

Compile time (const assertions and exhaustive matches; a violation fails `cargo build`):
- `MegaSpecId::ALL` lists every spec in ladder order without gaps: `is_ladder_prefix` assertion in `crates/mega-evm/src/evm/spec.rs`.
- The `behavior()` projection is flat — no alias chains or cycles, no upward targets: `is_flat_projection` assertion in `crates/mega-evm/src/evm/spec.rs`.
- `MegaHardfork::VARIANTS` lists every fork in declaration order: `follows_declaration_order` assertion in `crates/mega-hardforks/src/hardfork.rs`.
- The fork→spec map is strictly ascending and therefore 1:1: `climbs_the_spec_ladder` assertion in `spec.rs`.
- A fork is an alias exactly when the spec it schedules is one: `alias_set_matches_specs` assertion in `spec.rs`.
- Every new spec must be placed everywhere it matters: exhaustive matches in `ladder_index` (`crates/mega-evm/src/evm/spec.rs`), the instruction table (`crates/mega-evm/src/evm/instructions.rs`), precompiles (`crates/mega-evm/src/evm/precompiles.rs`), and runtime limits (`crates/mega-evm/src/evm/limit.rs`) fail compilation until the variant is wired; its fork is forced the same way by the matches on the fork enum in `hardfork_to_spec_id` (`spec.rs`), `MegaHardfork::name` (`crates/mega-hardforks/src/hardfork.rs`) and block limits (`limit.rs`).

Chain-config load time:
- A published schedule climbs the ladder in activation order with required params attached: `MegaHardforks::validate_schedule` (`crates/mega-hardforks/src/hardfork.rs`); `hardfork_schedule` (`crates/mega-hardforks/src/chain.rs`) debug-asserts it, and node startup should call it.
- Per-fork params invariants hold by construction: `SequencerRegistryConfig::new` and `SequencerRegistryRex6Config::new` reject invalid values (`ParamsError`, non-zero types), so a bad value fails at load time, not at the fork's first block.

Block execution time:
- The cfg spec equals the schedule's resolution: `MegaBlockExecutor::try_new` checks it in every build (`new` panics on it; only the `test-utils` `*_unchecked` constructors skip it). Pre-block setup reads the same cfg spec as `resolve_system_address`, so the pre-block changes and the system address follow the executed spec.
- A scheduled fork whose params are missing fails closed at its first block: registry checks in `executor.rs` and `system/sequencer_registry.rs`.

Test time (`cargo test`):
- Alias dispatch grouping agrees with `behavior()`: reconciliation tests in `crates/mega-evm/src/evm/instructions.rs`, `crates/mega-evm/src/evm/precompiles.rs`, `crates/mega-evm/src/evm/limit.rs`, and `limit.rs`.
- The resolved spec equals the maximum over activated forks on every schedule shape: `test_resolved_spec_is_the_maximum_over_activated_forks` (`spec.rs`).
- Position projections coincide with raw activation events: parity tests on every canonical schedule (`spec.rs`) and on a fully staged synthetic ladder (`tests/mutation/block.rs`).
- The const checkers themselves reject malformed inputs (the real tables can never exercise the negative path): `test_is_ladder_prefix_rejects_malformed_lists`, `test_is_flat_projection_rejects_malformed_tables`, `test_climbs_the_spec_ladder_rejects_malformed_lists`, `test_follows_declaration_order_rejects_malformed_lists`.
  `alias_set_matches_specs` reads each fork's own alias flag and spec, so no input can disagree with itself; only the build exercises it.
- Golden tables pin what derivation cannot: spec names and discriminant positions (`ALL_SPECS` in `crates/mega-evm/src/evm/spec.rs`), the exact fork→spec pairs (`spec.rs`), and the pairing of load-time and pre-block params rules (`tests/block_executor/partial_ladder.rs`).

CI:
- Spec-gate mutation testing probes boundary shifts and dispatch misroutes: `mutants/operators/spec-gate/` (behavior-introducing specs only; alias rungs are not on the behavior axis).

## ANTI-PATTERNS
- Do not apply post-execution limit counters before a tx outcome is commit-eligible.
- Do not bypass `pre_execution_changes` in replay or simulation paths that aim for chain equivalence.
- Do not infer spec from tx fields.
- Gate on the one resolved spec through the right projection: `spec.is_enabled(MegaSpecId::X)` compares BEHAVIOR (both sides project through `behavior()`, so alias windows roll semantics back), `spec.reaches(MegaSpecId::X)` compares POSITION (one-way setup; alias windows do not retract it). The `is_<fork>_active_at_timestamp` predicates are position projections for behavior-introducing forks and raw event queries for alias forks (`is_mini_rex_1/2_active_at_timestamp`), whose occurrence is not recoverable from the ladder; `mega_fork_activation` answers raw scheduling for any fork.
- A published chain schedule must pass `MegaHardforks::validate_schedule` (rung gaps, activation ordering, required per-fork params). The execution layer stays tolerant of malformed schedules — position-compared setup stays additive — but that tolerance is the fail-safe, not permission to publish one; `hardfork_schedule` debug-asserts it and node startup should check it. A new params type must be registered in `validate_schedule`.
- One spec, two projections. `spec_id_at` is monotone (forks map 1:1 onto an ascending ladder; rollbacks are alias rungs like `MINI_REX_1`). Behavior (`is_enabled`) gates execution semantics: EVM behavior, block limits, transaction classification — it rolls back inside an alias window. Position (`reaches`) gates one-way chain setup: system-contract predeploys, pre-block rules, expected installed bytecode versions — retracting it during a rollback window would drop the Oracle predeploys' read-only witness entries that the on-state hook feeds to stateless proofs and the state-sync transition shard.
- Do not express "a chain running spec N" as `with_all_activated().with_mega(fork, ForkCondition::Never)`. Removing a middle rung leaves later forks active, so the resolved spec stays at the top of the ladder. Use `with_all_activated_through(spec_id_to_hardfork(MegaSpecId::N))`.
- Do not hardcode gas-limit assumptions outside `BlockLimits` plumbing.
- Do not apply pre-block state changes by any route other than `db.commit`. The witness recorder hooks `commit`, so a change written around it is invisible to stateless proofs.
- Do not `expect`/`unwrap` a commit-time limit re-validation. It fails on a legitimate parallel-execution race, not on a broken invariant.

## WHERE TO LOOK
- Add a new hardfork activation condition: `crates/mega-hardforks/src/hardfork.rs` and `MegaHardforkConfig` wiring; map it to its spec in `spec.rs`.
- Change when a fork activates on mainnet/testnet: `crates/mega-hardforks/src/chain.rs`; the unknown-chain fallback: `all_activated_hardforks` in the same file.
- Change tx inclusion behavior under block pressure: `limit.rs` and `executor.rs::run_transaction`/commit methods.
- Add pre-block or post-block system call: `eips.rs` and `executor.rs::{pre_execution_changes,post_execution_changes}`.
- Change block-level default limits for a spec: `BlockLimits::from_spec` (`limit.rs`).
- Surface new block execution metadata: `result.rs`.
