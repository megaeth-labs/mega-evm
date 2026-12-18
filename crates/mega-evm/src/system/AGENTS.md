# AGENTS.md

## OVERVIEW
System contract integration layer with canonical addresses, deployment transactions, and frame-init interception logic.

## STRUCTURE
- `deploy.rs`: shared deployment primitive — declarative `SystemContractSpec`, the uniform `transact_deploy` state patch, and the `flat_system_contract_specs()` registry of all flat (storage-less) contracts.
- `oracle.rs`: oracle contract address, code constants, spec builder.
- `keyless_deploy.rs`: keyless deploy address, code constants, spec builder.
- `control.rs`: MegaAccessControl address, selectors, spec builder, revert payload builders.
- `limit_control.rs`: MegaLimitControl address and spec builder.
- `sequencer_registry.rs`: SequencerRegistry address, `SequencerRegistrySeed`, `SequencerRegistryError`, seeded deploy, role-change application, system-address resolution.
- `intercept.rs`: interceptor dispatch and synthetic frame-result handling.
- `tx.rs`: helpers for system/deposit-like transaction construction.

## KEY PATTERNS
- Deployment helpers are idempotent and keyed by code hash equality.
- Gating happens in each contract's `<name>_spec()` builder, which takes the resolved `MegaSpecId` and gates on `spec.reaches(...)` — POSITION comparison, so alias (rollback) windows do not retract deploys.
  Nothing in this module takes a hardfork schedule: every helper receives the resolved `MegaSpecId` and plain data (`SequencerRegistrySeed`), so a per-fork activation gate cannot be reintroduced.
  Resolving the spec, building the seed from the fork params, and ordering the pre-block calls belong to the block executor.
- `SequencerRegistry` helpers return `SequencerRegistryError`; the block executor maps it to `BlockExecutionError`.
- Builders must never gate on `is_enabled` (behavior): predeploys are one-way, and a hardfork that rolls behavior back does not un-deploy them or change which bytecode version is expected to be installed.
- Interceptors return `None` to fall through to on-chain bytecode on unknown selectors.
- View/control interceptors reject non-zero transfer values with `NonZeroTransfer()`.
- Synthetic interceptor results bypass normal child-frame init and require empty tracking frame push by caller.
- Keep selector constants and ABI encode/decode paths aligned with `mega-system-contracts` interfaces.
- Pre-block helpers (`transact_deploy_*`, `transact_apply_pending_changes`, etc.) return `Option<EvmState>` and let the block executor commit. They never call `db.commit(...)` directly — the state hook that feeds the stateless witness generator lives on the revm `State` database (`State::set_state_hook`) and fires from inside `DatabaseCommit::commit`, so committing is what records the outcome. See `PRE-BLOCK STATE CHANGE CONTRACT` below.

## PRE-BLOCK STATE CHANGE CONTRACT

Pre-block helpers in this module participate in the `pre_execution_changes` → `commit_system_call_outcomes` pipeline on `MegaBlockExecutor`. The contract for a new or modified helper:

- **Never call `db.commit(...)` inside the helper.** Return the prepared state; let the executor commit.
- **Return `Ok(None)` only when the step is gated out entirely** — wrong hardfork, feature disabled, etc. Not as an "already up to date" shortcut.
- **On an idempotent no-change path** (e.g., the contract is already deployed with the correct code hash), return `Some(EvmState)` that carries the observed account as a read-only entry: `Account { info, ..Default::default() }` with no `touched`/`created` flags. Returning `None` here is a bug — the account disappears from the stateless witness read set and the generated proof is incomplete.
- **On a real-change path**, include every account and storage slot the helper touched, including slots read in preparation for the change. The witness recorder must see the complete set.

The returned `EvmState` serves two purposes, both load-bearing, and `db.commit(state)` is the single call that discharges both:

1. **Commit** — the writes are applied.
2. **Witness recording** — the state hook installed on the revm `State` database (`State::set_state_hook`) fires from inside `DatabaseCommit::commit` and feeds the stateless witness generator with the full read/write set for that outcome. Without this, a stateless client cannot verify the block against its pre-state.

There is no separate pre-commit notification, and nothing may reach the state without going through `commit`. The hook receives only the state diff, so the `source` label on `MegaSystemCallOutcome` no longer reaches it; the field is retained for in-crate use, such as attributing an outcome while debugging.

The counterpart block-executor side (collection and commit order) is documented in `crates/mega-executor/src/evm/AGENTS.md`.

## ANTI-PATTERNS
- Do not intercept unknown selectors with a synthetic revert unless spec requires it.
- Preserve on-chain-bytecode fallback for unknown calls.
- Do not accept value transfers for view/control interceptors unless explicitly specified and tested.
- Do not deploy system bytecode by raw literals in this crate.
- Reuse constants generated by `mega-system-contracts`.
- Do not call `db.commit(...)` inside a helper that participates in `pre_execution_changes`. Committing is the executor's job: it owns the ordering of the collected outcomes and is the single point where the witness-recording state hook fires.
- Do not return `None` from a helper on a "no change needed" path. Return `Some(EvmState)` with the account entries observed, even when nothing is written.

## WHERE TO LOOK
- Add a new flat (storage-less) system contract deployment: new `<name>.rs` with a `<name>_spec()` builder, registered in `deploy.rs::flat_system_contract_specs()`.
- Add a stateful system contract with bespoke deploy logic (seeded storage, migration guards): own `transact_deploy_*` helper called from `mega-executor`'s `evm/executor.rs::pre_execution_changes` — see `sequencer_registry.rs`.
- Add interceptor method behavior: `intercept.rs` for decode/dispatch and revert policy.
- Change access-control volatile disable semantics: `control.rs` + `intercept.rs` + `access/tracker.rs`.
- Change keyless deploy interception entrypoint: `intercept.rs` and `keyless_deploy.rs`.
- Update system contract address or code hash references: corresponding module constant definitions.
