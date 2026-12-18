# AGENTS.md

This file provides guidance to AI agents (e.g., claude code, codex, cursor, etc.) when working with code in this repository.

## Project Overview

MegaEVM (mega-evm) — a specialized EVM implementation for MegaETH, built on **revm** and **op-revm** by customizing several hooks exposed by trait of revm.

## Build & Development Commands

```bash
# Build
cargo build
cargo build --release -p mega-evme       # CLI tool

# Test
cargo test --workspace                    # all tests
cargo test -p mega-evm                    # core crate only
cargo test -p mega-executor               # block execution crate only
cargo test -p mega-executor --no-default-features  # engine-neutral core only, without revm
cargo test -p mega-evm -- test_name       # single test

# Check compiler errors (preferred over clippy for quick checks)
cargo check
cargo check -p mega-evm

# Lint (CI runs all of these)
cargo fmt --all --check
cargo clippy --workspace --lib --examples --tests --benches --all-features --locked
cargo sort --check --workspace --grouped --order package,workspace,lints,profile,bin,benches,dependencies,dev-dependencies,features

# Benchmarks
cargo bench -p mega-evm --bench transact                                  # wall-clock + HTML report
cargo bench -p mega-executor --bench block_bench                          # block-level benches
cargo codspeed build -p mega-evm --bench <target> && cargo codspeed run   # instruction counts (Linux only)

# no_std check (run against riscv target)
cargo check -p mega-hardforks --target riscv64imac-unknown-none-elf --no-default-features
cargo check -p mega-evm --target riscv64imac-unknown-none-elf --no-default-features
cargo check -p mega-executor --target riscv64imac-unknown-none-elf --no-default-features
cargo check -p mega-executor --target riscv64imac-unknown-none-elf --no-default-features --features evm
cargo check -p mega-executor --target riscv64imac-unknown-none-elf --no-default-features --features genesis

# System contracts
mise run system-contracts:attest          # attest Solidity bytecode (requires Foundry)
mise run system-contracts:generate        # regenerate Rust constants from checked-in artifacts
(cd crates/system-contracts && forge test) # run Solidity tests (requires Foundry)
```

Initialize git submodules for the Foundry commands with `git submodule update --init --recursive`, or clone with `--recursive`.

## Workspace Structure

| Crate                       | Path                      | Purpose                                                                                     |
| --------------------------- | ------------------------- | ------------------------------------------------------------------------------------------- |
| `mega-evm`                  | `crates/mega-evm`         | Core EVM implementation                                                                     |
| `mega-hardforks`            | `crates/mega-hardforks`   | Hardfork identities, fork-order schedule trait, per-fork params, canonical chain schedules  |
| `mega-executor`             | `crates/mega-executor`    | Block execution: fork→spec mapping, block executor, block-level limits                      |
| `mega-system-contracts`     | `crates/system-contracts` | Versioned system-contract bytecode and Rust ABI bindings                                    |
| `system-contract-artifacts` | `tools/system-contracts`  | Attests Solidity deployments and regenerates the checked-in Rust bytecode constants         |
| `mega-state-test`           | `crates/mega-state-test`  | State-test fixtures + runner library (EEST-compatible, published; imported as `state_test`) |
| `state-test`                | `crates/state-test`       | Thin CLI front-end over `mega-state-test` (not published)                                   |
| `mega-evme`                 | `bin/mega-evme`           | CLI tool for EVM execution (`run`, `tx`, `replay`, `cache`)                                 |
| `mega-t8n`                  | `bin/mega-t8n`            | Standalone state transition (t8n) tool                                                      |

## Architecture

### Spec System (`MegaSpecId`)

Progression: `EQUIVALENCE` → `MINI_REX` → `MINI_REX_1` → `MINI_REX_2` → `REX` → `REX1` → `REX2` → `REX3` → `REX4` → `REX5` → `REX6` (`MINI_REX_1`/`MINI_REX_2` are alias rungs executing `EQUIVALENCE` and `MINI_REX` behavior respectively)

- **Spec** defines EVM behavior (what the EVM does).
  Defined in `crates/mega-evm/src/evm/spec.rs`.
  The code base **MUST** maintain **backward-compatibility**, which means the semantics (i.e., EVM behaviors) must remain the same for existing specs.
  The only exception for this is the **unstable** spec that is under active development (if exists, must be the latest one).
  - _There is currently no unstable spec: every spec, through `REX6`, is frozen._
    New EVM behavior requires introducing a new spec.
    When a new spec is introduced, this line should be updated to indicate the unstable spec.
  - Frozen and activated are separate properties.
    `REX6` is frozen and activated on both networks (see `crates/mega-hardforks/src/chain.rs`).
    Freezing forbids further semantic change; scheduling is a later, separate decision made in the node chainspecs and mirrored here in `crates/mega-hardforks/src/chain.rs` for replay tooling.
  - Specifications of each behavior-introducing spec can be found in the upgrade pages under `docs/spec/upgrades/`; alias rungs have no page of their own and are recorded in the upgrade overview and `docs/spec/hardfork-spec.md`.
- **Hardfork** (`MegaHardfork`) defines network upgrade events (when specs activate).
  Every hardfork schedules a spec rung of its own — the fork→spec mapping is 1:1.
  `MiniRex1` and `MiniRex2` schedule the alias specs `MINI_REX_1` and `MINI_REX_2`, whose `behavior()` projects to `EQUIVALENCE` and `MINI_REX` respectively.
  Defined in `crates/mega-hardforks/src/hardfork.rs`; the fork→spec mapping (`hardfork_to_spec_id`, `spec_id_at`) lives in `crates/mega-executor/src/evm/spec.rs`.
- All specs use `OpSpecId::ISTHMUS` as the Optimism base layer.
  But this is subject to change in the future.

### Core Source Layout (`crates/mega-evm/src/`)

For the cross-cutting structure and taste conventions — where logic belongs, file-role conventions, when to add a new file vs. extend an existing one, composition idioms, smells to avoid, and the known-deviations backlog — see [`CONVENTIONS.md`](CONVENTIONS.md).

- **`evm/`** — Core mega-evm logic: spec definitions, context, factory, execution pipeline, modified opcodes (LOG, SELFDESTRUCT), host hooks, precompiles.
  This module collects all our modifications and customizations of EVM's behavior for mega-evm based on the revm.
- **`limit/`** — Resource limit tracking: compute gas, data size, KV updates, state growth (each in its own module).
  MegaETH introduces additional resource metering mechanism and this module implements their logic as utility structs to be used by mega-evm.
- **`access/`** — Block env access tracking and volatile data detection for parallel execution.
  MegaETH incorporates parallel EVM, so it is essential to reduce the conflicts between transactions by restricting the access to some "hot" resources.
  This module collects the logic of tracking the access to such hot resources during transaction execution.
- **`external/`** — External environmental context depended by mega-evm.
  The execution of mega-evm relies on some external environment information, in addition to revm's normal BlockEnv and CfgEnv.
- **`system/`** — System contract integration.
  MegaETH provides several system contracts that are predeployed on the chain.
  Any modification of such system contract must induce a new Spec to ensure backward compatibility.
- **`sandbox/`** — Isolated EVM execution
- **`constants.rs`** — All numeric constants organized by spec
- **`types.rs`** — Shared type definitions

### Hardforks and Block Execution (`crates/mega-hardforks/`, `crates/mega-executor/`)

- **`mega-hardforks`** — Hardfork identities and schedules, with no EVM dependency.
  `MegaHardfork`, the fork-order `MegaHardforks` trait (`has_reached`, the `is_<fork>_active_at_timestamp` predicates, `validate_schedule`), `MegaHardforkConfig`, and the per-fork params (`SequencerRegistryConfig`, `SequencerRegistryRex6Config`), validated by their constructors and read through typed `MegaHardforks` methods.
  `chain.rs` is the single source of truth for the mainnet/testnet chain IDs and activation-timestamp schedules (`MAINNET_CHAIN_ID`, `TESTNET_CHAIN_ID`, `mainnet_hardforks()`, `testnet_hardforks()`, `known_hardfork_schedule(chain_id)`, and `hardfork_schedule(chain_id)`, which falls back to `all_activated_hardforks()` for unknown chains); look there to find or change when a fork activates on a given chain.
- **`mega-executor`** — How a `MegaETH` block is executed.
  Its engine-neutral modules (`config`, `env`, `roots`, `header`, `commitment`) build without an EVM; the `evm` feature (on by default) adds `evm/`: the block executor, its factory, block-level limit enforcement, the fork→spec mapping in `evm/spec.rs` (`hardfork_to_spec_id`, `spec_id_at`), and the block-level entry points in `evm/run.rs` (`build_evm_env`, `build_block_on_state` and `replay_block_on_state` over a caller-owned `State`, their owned-database wrappers `build_block` and `replay_block`, and `execute_single_tx`), thin wrappers over the stepwise executor.
  The unknown-chain fallback pins a named fork (currently `Rex6`) rather than following the latest one, so introducing a spec does not move chains that run from genesis; advancing that pin is a deliberate edit made when a spec is sealed.
  Forks map 1:1 onto an ascending spec ladder (pinned at compile time by `climbs_the_spec_ladder` and `alias_set_matches_specs`), so the resolved spec is monotone; rollbacks are alias specs (`MINI_REX_1`, `MINI_REX_2`) whose `behavior()` projects to an earlier spec.
  One value, two projections that must not be confused: `is_enabled` compares behavior and gates EVM semantics (rolls back in alias windows); `reaches` compares ladder position and gates one-way chain setup such as predeploys and pre-block rules (never rolls back).
  The `is_<fork>_active_at_timestamp` predicates are fork-order projections for behavior-introducing forks and raw event queries for alias forks, and `MegaHardforks::validate_schedule` is the load-time check that a published schedule climbs the ladder without gaps.
- `mega-evm` depends on neither crate; `mega-executor` depends on both.

### Key Concepts

#### Backward Compatibility of Specs

The spec system (`MegaSpecId`) forms a linear progression where each newer behavior-introducing spec includes all previous behaviors; the alias rungs are the exception, re-executing an earlier spec's behavior instead.
The codebase **MUST** maintain backward-compatibility: EVM semantics must never change for existing (stable) specs.
The only exception is the latest spec if explicitly marked as **unstable**.
Consequently:

- Adding/modifying a system contract requires introducing a new spec.
- Changing gas costs, opcode behavior, or resource limits requires a new spec.
- Code should use `spec.is_enabled(MegaSpecId::X)` to gate spec-specific behavior.
- Modified opcodes (e.g., SELFDESTRUCT behavior varies by spec) are wired per-spec in the instruction table (`evm/instructions.rs`).

#### Dual Gas Model (Compute Gas vs Storage Gas)

MegaETH separates EVM gas into two independent dimensions tracked during execution:

- **Compute gas**: Measures pure computational cost.
  Every opcode's gas consumption is recorded via wrapped instructions in `evm/instructions.rs` after the opcode body completes: `compute_gas_ext::*` for plain opcodes records via `compute_gas!` (through `wrap_op_compute_gas!`), and `storage_gas_ext::*` for storage-affecting opcodes (SSTORE, LOG, CALL-family, CREATE/CREATE2, SELFDESTRUCT) records via `record_storage_compute_gas!`.
  Subject to a per-spec compute gas limit and further restricted by gas detention (see below).
- **Storage gas**: Charges for persistent state modifications (SSTORE, account creation, contract deployment).
  These costs scale dynamically with SALT bucket capacity (see External Environment Dependencies below).
  LOG opcodes are charged in both dimensions: standard compute gas rates plus a storage gas multiplier on topic and data costs.

Both dimensions are enforced independently.
A transaction can be halted by exceeding either limit.

#### Multidimensional Resource Limits

Beyond the dual gas model, mega-evm enforces **four independent per-transaction resource limits** via `AdditionalLimit` (`limit/limit.rs`):

- **Compute gas** — Computational opcode cost
- **Data size** — Calldata + logs + storage writes + code deploy + account updates
- **KV updates** — Storage writes + account modifications (net, with refunds)
- **State growth** — Net new accounts + net new storage slots (not all specs enable this)

Each dimension has its own per-spec limit defined in `constants.rs`.
All trackers are **frame-aware**: reverted inner calls discard their tracked usage, successful calls merge into the parent frame.
When any limit is exceeded, execution halts with `OutOfGas` and remaining gas is preserved for refund.

#### Gas Detention (Volatile Data Access Restriction)

MegaETH's parallel EVM needs to minimize conflicts between concurrent transactions.
"Volatile" data — block environment fields (NUMBER, TIMESTAMP, COINBASE, etc.), the beneficiary's account state, and the oracle contract — is frequently read by many transactions and thus a major source of conflicts.

**Gas detention** restricts computation after volatile data is accessed by capping the remaining compute gas:

- Different volatile data categories (block env/beneficiary, oracle) have different cap levels defined in `constants.rs`.
- The **most restrictive cap wins** when multiple volatile sources are accessed.
- Caps are applied via host hooks (`evm/host.rs`) that mark access in a `VolatileDataAccessTracker` (`access/tracker.rs`), then enforced after each volatile opcode via `wrap_op_detain_gas_{unconditional,conditional}!` in `evm/instructions.rs`.

This forces transactions that touch volatile data to terminate quickly, reducing parallel execution conflicts without banning the access outright.
Detained gas is effectively refunded — users only pay for actual computation performed.

#### Storage Gas Stipend (Rex4+)

MegaETH's 10× storage gas multiplier on LOG opcodes causes even `LOG1` to cost 4,500 gas, exceeding the EVM's `CALL_STIPEND` of 2,300.
Rex4 introduced `STORAGE_CALL_STIPEND` (23,000 gas) for internal (`depth > 0`) value-transferring `CALL`/`CALLCODE`; Rex5 reworked it into a separated allowance, so the tracker is dual-mode.
Under Rex5 the stipend is a per-frame allowance that does NOT inflate the child's `gas_limit`: it is drawn only at MegaETH's storage-gas surcharge sites (LOG topic/data, new-account materialization, first-time-write SSTORE, contract-creation storage, SELFDESTRUCT beneficiary creation), is structurally unspendable on compute, and is neither returned to the caller nor rescued for the sender — nothing is burned because nothing ever enters the frame's gas limit.
Under Rex4 (legacy mode) the stipend instead inflates the child's `gas_limit`, a per-frame compute gas cap keeps the extra gas usable only for storage-gas-heavy operations, and unused stipend is burned on return.

The stipend lifecycle is managed by `StorageCallStipendTracker` (`limit/storage_call_stipend.rs`), which maintains a per-frame stack aligned with the EVM call stack.
The tracker's `before_frame_init` method is called inside `AdditionalLimit::before_frame_init`, after all four sub-trackers push their frames (so the compute gas frame exists for the Rex4 legacy-mode per-frame cap).

The storage gas stipend is subject to the general gas leakage pitfalls described below.

#### System Contracts

MegaETH pre-deploys system contracts at well-known addresses (`0x634200...0001`, `0002`, `0003`, etc.).
They are deployed idempotently during `pre_execution_changes()` in `crates/mega-executor/src/evm/executor.rs`, gated by hardfork activation:

| Contract                 | Address suffix | Purpose                                             |
| ------------------------ | -------------- | --------------------------------------------------- |
| Oracle                   | `...0001`      | External key-value storage with hint support        |
| High-Precision Timestamp | `...0002`      | Sub-second block timestamp                          |
| Keyless Deploy           | `...0003`      | Deterministic contract deployment via Nick's Method |
| MegaAccessControl        | `...0004`      | Access control (disableVolatileDataAccess)          |
| MegaLimitControl         | `...0005`      | Limit query/control (currently remainingComputeGas) |
| SequencerRegistry        | `...0006`      | System address and sequencer role registry          |

Key design aspects:

- Solidity sources live in `crates/system-contracts/contracts/`, with Rust ABI bindings generated via `alloy-sol-types`.
- Cargo builds use the checked-in Rust constants and check them against the versioned artifacts when present, without writing to the source tree or invoking Foundry.
- The required `lint` CI job uses `cargo run --locked -p system-contract-artifacts -- attest` to check the contract inventory, reproduce the latest bytecode for the pinned Osaka EVM target, and compare the SequencerRegistry storage layout with the Rust slot constants.
- The job also checks the generated Rust constants and requires attestation to reject a changed Solidity version in a temporary copy.
- Rust tests pin the code hashes and latest versions in a literal table.
- Run `mise run system-contracts:generate` after updating the artifacts to regenerate the Rust constants.
- The **MEGA_SYSTEM_ADDRESS** can call whitelisted system contracts as deposit-like transactions — no signature or fee required.
  This is how the sequencer updates oracle storage.
- **Any system contract modification requires a new spec** to preserve backward compatibility.

#### External Environment Dependencies

mega-evm requires external context beyond revm's standard `BlockEnv`/`CfgEnv`, provided via the `ExternalEnvFactory` trait (`external/factory.rs`):

- **SALT environment** (`external/salt.rs`): Provides bucket capacity data for dynamic gas pricing.
  Each account and storage slot maps to a SALT bucket; gas cost = base cost × (bucket_capacity / MIN_BUCKET_SIZE).
  This makes storage operations more expensive in crowded state regions, preventing state bloat.
  Implementation: `DynamicGasCost` struct (`external/gas.rs`) lazily caches bucket multipliers.
- **Oracle environment** (`external/oracle.rs`): Supplies storage values for the oracle contract via `get_oracle_storage(slot)`.
  Oracle reads in `sload` are **always forced cold** for deterministic replay.
  The `on_hint(from, topic, data)` callback enables synchronous oracle hints during execution.
- An `EmptyExternalEnv` implementation disables both features (returns minimum bucket size, no oracle data) for testing or standalone use.

### Gas Leakage Pitfalls

Any mechanism that grants, inflates, or adjusts gas on a per-frame basis (e.g., `STORAGE_CALL_STIPEND`, and any future per-frame gas adjustment) must account for all frame termination paths.
Failing to do so can cause system-granted gas to leak back to the parent call frame or the transaction sender.
The following paths are common sources of leakage:

1. **System contract interception** (`system/intercept.rs`): Interceptors short-circuit `frame_init` before `AdditionalLimit::before_frame_init` runs, producing a synthetic `FrameResult` without a real child EVM frame.
   Any per-frame gas adjustment applied in `before_frame_init` is skipped on this path.
   The `push_empty_frame()` call maintains stack alignment but does not apply adjustments.
   Synthetic results must not assume any per-frame gas mechanism was applied.
2. **Gas rescue on TX-level limit exceed** (`limit/limit.rs`): When a transaction-level resource limit is exceeded, `rescue_gas` captures remaining gas for sender refund.
   If a frame's gas was inflated by a per-frame mechanism, the rescued amount must exclude the inflated portion — otherwise the sender recovers system-granted gas that should have been burned.
3. **Frame return** (`limit/limit.rs`): `before_frame_return_result` is the final hook before gas is returned to the parent.
   Any per-frame gas adjustment must be unwound here (e.g., burning unused granted gas).
   The unwinding must apply identically on success and revert — conditional unwinding can leak gas on one path.

When adding a new per-frame gas mechanism, verify that all three paths handle it correctly and add tests for each.

### Resource-Limit Check Protocol

The per-opcode hot path records and checks only the compute-gas dimension (`AdditionalLimit::record_compute_gas`).
Correctness of the other three dimensions (data size, KV updates, state growth) rests on a protocol instead of a per-opcode fan-out across all four trackers:

1. **Every non-compute mutation site must latch.**
   Any code that records data-size/KV/state-growth usage during execution (`on_sstore`, `on_log`, `record_oracle_hint_bytes`, the frame-lifecycle hooks) must run `check_limit()` itself, latching any exceed into `has_exceeded_limit`.
   The latch is surfaced by the leading short-circuit of the next `record_compute_gas` call, so the halt lands on the same opcode as the pre-protocol fan-out did.
2. **Pre-inner recorders must NOT latch.**
   A site that records usage _before_ its inner instruction executes (currently SELFDESTRUCT's two beneficiary recorders: empty-beneficiary creation and the REX6+ existing-beneficiary credit) must record without latching: the inner instruction can still fail, the frame then discards the usage, and an early latch would stick and rewrite the frame's real result.
   Such opcodes use a trailing all-dimension check (`record_compute_gas_all_dims`) that runs only after the inner instruction succeeds.
3. **Compute gas is always recorded.**
   `record_compute_gas` must record before surfacing any latched exceed — the recorded total feeds the transaction outcome and block-level compute accounting even for transactions halted on another dimension.

The protocol governs mutation sites that run during execution; the REX6+ post-execution fee-reward accounting is deliberately outside it.
That accounting merges usage into the transaction's reported totals and the block-level cumulative counters after the execution result is final, without latching, and never retroactively fails the transaction.

Rule 1 is backed by a `debug_assert!` in `record_compute_gas`: if a non-compute dimension is over its limit but not yet latched, the assert trips at the exact opcode whose mutation site forgot to call `check_limit()`.
The sub-tracker checks are non-mutating, so the guard compiles out of release builds.

When adding an opcode or mutation site that touches a non-compute dimension, decide whether it records after or before its inner instruction, follow the matching case above, and add a test asserting the exceed halts at that opcode.

## Test Organization (`crates/mega-evm/tests/`, `crates/mega-executor/tests/`)

Tests are organized by spec: `equivalence/`, `mini_rex/`, `rex/`, `rex2/`, `rex3/`, `rex4/`, `rex5/`, `rex6/`, plus `compute_gas/` (cross-spec compute-gas snapshot harness) and `mutation/` (mutation-killing system tests).
Each spec module tests specific features of that spec.
Tests that drive the block executor or a hardfork schedule live under `crates/mega-executor/tests/`, in the same spec modules plus `block_executor/`; transaction-level tests stay in `crates/mega-evm/tests/`.
`mega-executor`'s integration tests and benches require its `evm` feature; the engine-neutral core's tests (`crates/mega-executor/src/tests/`) also run without it, and CI runs them under `--no-default-features`.

## Version Control

The main branch is `main`, but it's protected.
All change should be made via PRs on GitHub.

### Branch naming convention

The naming convension for git branches is `[DEVELOPER NAME]/[CHANGE CATEGORY]/[SHORT DESCRIPTION]`, where:

- `[DEVELOPER NAME]` is the (nick)name of the developer.
- `[CHANGE CATEGORY]` should indicate what type of modifications this PR is making, e.g., feat, fix, doc, ci, refactor, etc.
- `[SHORT DESCRIPTION]` is a short (a few words) description of the detailed changes in this branch.

## Workflows

### Committing changes

When requested to commit changes, the agent should first review the current all changes in the working tree, regardless of whether they are staged or not.
There may be other changes in the worktree in addition to those made by the agent, which may also need to be included.
If the agent is not sure whether some changes should be included in the commit, ask the user.
The commit message should reflect the overall changes of the commit, which may beyond the existing context of the agent.

The commit message should be short and exclude any information of the agent itself.

### Creating PR

When a PR creation is requested, the agent should:

1. Check if the repo is current on a different branch other than `main`.
   If not, create and checkout to a new branch.
   Make sure to inform the user about this branch creation.
2. Commit the changes in the worktree before fix linting issues.
3. Run lint check, and fix any lint warnings, and then commit if there are any changes.
4. Format the code and commit if there are any changes.
5. Push to the remote.
6. Use `gh` CLI tool to create a PR.
   When generating the PR title and description, consider the overall changes in this branch across commits.
   In the PR description, make sure a `Summary` section is put on the top.
   The PR will be merged with `Squash and Merge` operation, whose commit description should include the summary.

### Implementing features or bug fixes

When the agent is requested to implement a new feature or bug fix, it should consider the following additional aspects in addition to the feature/fix itself and the other requirements by the user.

1. Should the documentation need to be updated (or added)?
2. Is there sufficient tests for this feature?

## Caveats for Agents

- **Always test logic changes.**
  Any logic change or modification to mega-evm should be equipped with tests if there is no specific reason of not adding tests.
  The agent should always consider accompanying tests or suggest to add additional tests.
- **Add benchmarks for performance-sensitive changes.**
  Changes on the EVM execution hot path must be accompanied by benchmarks.
  This includes new or modified opcode behavior, gas mechanics, system contract interception, resource limit tracking, and block executor pipeline changes.
  Per-PR instruction-count reports for these benchmarks are produced automatically by the CodSpeed CI workflow.
- **Always run benchmarks locally before committing.**
  New or modified benchmarks must be executed locally (`cargo bench -p mega-evm --bench <name>`) to verify they pass before committing.
  Benchmarks may compile but panic at runtime due to missing setup (e.g., required block fields), so compilation alone is not sufficient.
  For instruction-count deltas across a PR, use the CodSpeed report posted on the PR rather than local wall-clock numbers.
- **Use `test_` prefix for Rust test function names.**
  New `#[test]` functions should be named with a `test_` prefix for consistency with this repository and upstream revm style.
  If editing nearby tests in the same module, align names to the same `test_` style when reasonable.
- **Do NOT modify behavior for existing stable specs.**
  There is currently no unstable spec: every spec, through `REX6`, is frozen.
  A spec being frozen is independent of whether any network has scheduled it — a frozen spec is off-limits to behavior changes whether or not a timestamp has been published.
  New EVM behavior, gas cost changes, or opcode modifications for stable specs **must** introduce a new spec and be gated with `spec.is_enabled(MegaSpecId::NEW_SPEC)`.
  Never change what an existing stable spec does.
- **System contract changes require a new spec.**
  Do not modify system contract Solidity sources or their Rust integration without also introducing a new spec for backward compatibility.
- **Validate every new params type in its constructor.**
  Give it a `new` returning `Result<_, ParamsError>` with field-level invariant checks (e.g., non-zero addresses), and use non-zero types where possible, so an invalid value fails at chain-config load time rather than at the first block where the fork activates.
  Read it through a typed accessor on `MegaHardforks`.
  Also register the fork-requires-params rule in `MegaHardforks::validate_schedule` so a schedule that activates the fork without its params fails validation, not the fork's first block.
- **Reset new per-transaction state in `MegaContext::discard_tx`.**
  An embedder that catches a panic out of transaction execution calls `MegaBlockExecutor::discard_transaction` (which forwards to `MegaEvm::discard_tx`) before the next transaction, because the unwind skips the handler's own cleanup.
  A new per-transaction field on `MegaContext` must be reset there as well, unless every transaction overwrites it before reading it, and the case belongs in `crates/mega-executor/tests/block_executor/discard_transaction.rs`.
  State the next transaction inherits from the previous one (the pre-REX1 detained compute gas limit) is recorded in `MegaContext::on_tx_end` at the end of every run, not snapshotted at `on_new_tx`: the panic can land before `on_new_tx` runs, as in the block executor's deposit sender read.
- **Pre-block helpers must return state, not commit directly.**
  Any helper participating in `pre_execution_changes` (system contract deploys, pre-block system calls, etc.) MUST return `Option<EvmState>` and never call `db.commit(...)` directly.
  Full convention: `crates/mega-evm/src/system/AGENTS.md` → `PRE-BLOCK STATE CHANGE CONTRACT`.
- **Define value-transfer policy explicitly for system contract interceptors.**
  For read-only or control methods, reject calls with non-zero `transfer_value` in the interceptor.
  If a method intentionally accepts value, document the reason in spec and code comments and add dedicated tests.
- **Do not intercept unknown selectors for system contracts.**
  Unknown selectors should fall through to on-chain bytecode and revert with a stable custom error such as `NotIntercepted()`.
- **Only `CALL` and `STATICCALL` reach interceptor dispatch.**
  `CALLCODE` and `DELEGATECALL` are rejected by the call-scheme guard in `frame_init` before any interceptor is consulted.
  Do not expect these schemes to trigger system contract interception.
- **System contract interceptor tests must cover boundary behaviors.**
  Include tests for normal intercepted path, non-zero value behavior, unknown selector fallback, and CALL vs DELEGATECALL/CALLCODE interception boundaries.
- **Respect `no_std` in `mega-evm` crate.**
  Do not use `std::` directly.
  Follow the existing pattern: `#[cfg(not(feature = "std"))] use alloc as std;` then `use std::{vec::Vec, ...};`.
  Use `core::` for items like `fmt`, `cell`, `convert`.
- **All execution logic must be deterministic and architecture-independent.**
  Code that affects EVM execution results, gas computation, state transitions, or consensus-critical hashing must produce identical output regardless of target architecture, endianness, or pointer width.
  Never use `mem::transmute`, native-endian byte conversions, or platform-dependent operations in consensus paths.
  Use explicit little-endian (`from_le_bytes`/`to_le_bytes`) or big-endian conversions instead.
  When vendoring external code, audit for hidden platform dependencies (e.g., `zerocopy::transmute!` is native-endian).
- **`cargo sort` is enforced in CI.**
  Dependencies in `Cargo.toml` must follow the grouped-by-family convention with comment headers (`# alloy`, `# revm`, `# megaeth`, `# misc`) and be sorted alphabetically within each group.
- **Use `default-features = false` for new workspace dependencies.**
  This is the standard convention — features are opted-in explicitly.
- **Use `cargo check` (not `cargo clippy`) for compiler error checking.**
  Use `cargo clippy` only when specifically checking lint warnings.
- **Before finishing a change, always run full lint and format checks.**
  Run `cargo clippy --workspace --lib --examples --tests --benches --all-features --locked` before completion.
  Run `cargo fmt --all --check` before completion.
- **Keep documentation up to date.**
  When making changes, always check whether related documentation needs updating.
  The primary documentation is in `docs/`.
  The spec documentation is under `docs/spec/`, and the mega-evme documentation is under `docs/mega-evme/`.
  Also update this `AGENTS.md` when relevant (e.g., unstable spec marker, spec progression list, system contract table).
- **One sentence, one line.**
  When writing markdown or similar format files, put each sentence in a separate line.
- **Run Prettier on docs before committing.**
  `docs/` markdown files are checked by Prettier in CI (`prettier --check 'docs/**/*.md'`).
  After editing any `docs/` file, run `npx prettier --write 'docs/**/*.md'` to fix formatting.

## Documentation Conventions (`docs/`)

The `docs/` directory is organized into two GitBook sections:

- **`docs/spec/`** — The public-facing specification for the MegaETH blockchain's execution layer — covering MegaEVM, system contracts, oracle services, resource metering, and the upgrade history.
  It is framed as a protocol specification, not as documentation for a specific crate.
- **`docs/mega-evme/`** — Documentation for the `mega-evme` CLI tool.

All conventions for writing and editing the spec documentation (audience, content rules, upgrade page format, writing style) are defined in [`docs/spec/AGENTS.md`](docs/spec/AGENTS.md).
