# The thin evm2 fork

`next/` builds against a thin fork of [alloy-rs/evm2](https://github.com/alloy-rs/evm2): [`megaeth-labs/evm2`](https://github.com/megaeth-labs/evm2).
The engine pins `37ed33ef`, the merge commit of [#8](https://github.com/megaeth-labs/evm2/pull/8) on the fork's `main`, whose tree is the head of the fork's sync branch `cz/upgrade/evm2-dc3430ad`, `f6372eb2` ([Moving the pin](#moving-the-pin), step 6).
The fork's `main` held the previous pin `a782c390`, its repository commit `4faf5883`, the fork's own CI ([#6](https://github.com/megaeth-labs/evm2/pull/6), [The fork's CI](#the-forks-ci)) and three fixes of the series ([#3](https://github.com/megaeth-labs/evm2/pull/3), [#4](https://github.com/megaeth-labs/evm2/pull/4), [#5](https://github.com/megaeth-labs/evm2/pull/5)); the sync branch merged it with `-s ours`, so the branch's tree is the new series and `main`'s history, every earlier pin with it, is the branch's ancestor.
The series' branch is now `cz/upgrade/evm2-dc3430ad` on `megaeth-labs/evm2`; the earlier ones (below) stay on [`RealiCZ/evm2`](https://github.com/RealiCZ/evm2), the repository the earlier pins name and the one pull requests to upstream come from ([Moving the pin](#moving-the-pin)).
`evm2-fork.env` holds the pin (`EVM2_FORK_REPO`, `EVM2_FORK_REV`); it is the only place CI reads it from.
The series sits on upstream `dc3430ad`, upstream `main` on 2026-12-09: the repository commit `f1a4341b` (the code owners, upstream's CI and automation removed, the fork's own CI kept, the README notice and the sync issue template), a build commit for the engine's toolchain ([Build](#build)), twelve patches of evm2 (the table below), two of `evm2-inspectors`' step tracers ([Inspector patches](#inspector-patches)) and the three fixes of `main` on top.
Since the previous base, `39e30c25`, upstream has added 62 commits, release `v1.0.0` among them; the sync's tracking issue, [megaeth-labs/evm2#7](https://github.com/megaeth-labs/evm2/issues/7), gives each a verdict.
Those that reach the engine:

- a frame memory expansion past the limit is charged before the limit is checked ([#1131](https://github.com/alloy-rs/evm2/pull/1131)), so an unaffordable one halts `MemoryOOG` where the reference reports `MemoryLimitOOG`: the class `memory_limit_label` ([Frame memory limit](#frame-memory-limit));
- the opcode gas inspector adds a value call's stipend back ([#1139](https://github.com/alloy-rs/evm2/pull/1139)) and the JavaScript tracer leaves a create's forwarded gas out of its step cost ([#1140](https://github.com/alloy-rs/evm2/pull/1140)), both as go-ethereum does: seven of the engine's golden traces moved, and `ba1fb928` follows both;
- a database can opt in to storage of accounts it reports absent ([#1112](https://github.com/alloy-rs/evm2/pull/1112)), which replaces `5552e805` ([Dropped from the earlier series](#dropped-from-the-earlier-series));
- KZG point evaluation runs on blst whenever blst is built ([#1202](https://github.com/alloy-rs/evm2/pull/1202)), so the engine no longer enables c-kzg;
- the table backends' inspected path runs the plain handlers ([#1222](https://github.com/alloy-rs/evm2/pull/1222)), and transactions and system calls are not dispatched from a running transaction, hooks included ([#1220](https://github.com/alloy-rs/evm2/pull/1220), [#1243](https://github.com/alloy-rs/evm2/pull/1243)) ([Rules for the next rebase](#rules-for-the-next-rebase));
- warm account reads skip the journaled handle ([#1215](https://github.com/alloy-rs/evm2/pull/1215)), after the account-load hook, which the instructions call first;
- the crates are version 1.0.0, and the lockfile moves alloy to 2.8.

The rest moves no outcome of the engine: the JIT, precompile backends the engine does not build, node-facing tracer changes, performance, tests and CI.
At the rebase before, onto `39e30c25` from `e681662b`, upstream had added `Host::execute_call`, which runs a call message from outside an interpreter frame with the call opcodes' charges ([#1081](https://github.com/alloy-rs/evm2/pull/1081)).
It made `load_acc_and_calc_gas` take the host instead of the interpreter state, so the call opcodes now charge through a frame body of their own, `load_acc_and_calc_gas_in_frame`, where the type family's hooks apply, and `Host::execute_call` through upstream's host body, which consults none of them but follows the version's give-back rule and legacy share (`6506903a`, `7557dd78`, `70dc5b8a`).
It has lowered evm2's default frame memory limit from 2^32 − 1 bytes to 100 MiB ([#1126](https://github.com/alloy-rs/evm2/pull/1126)); Satin keeps 2^32 − 1, the reference's limit ([Frame memory limit](#frame-memory-limit)).
It has raised its minimum Rust version to 1.100 for `core::mem::DropGuard` ([#1120](https://github.com/alloy-rs/evm2/pull/1120)), which the build commit undoes for the engine's nightly.
Its inspector changes move what some step tracers show of Satin's frames, which the engine's inspector tests now expect: an empty state-gas reservoir is left out of the struct logs ([#1135](https://github.com/alloy-rs/evm2/pull/1135)), a step that halts exceptionally costs 0 in the struct logs and the JavaScript tracer ([#1111](https://github.com/alloy-rs/evm2/pull/1111)), a call or creation step's `stateGasCost` is the state gas it charged before its message ([#1136](https://github.com/alloy-rs/evm2/pull/1136)), and the JavaScript tracer reports a revert through `exit`, not `fault` ([#1141](https://github.com/alloy-rs/evm2/pull/1141)).
The others (the transaction-wide refund counter in struct logs and the JavaScript tracer, [#878](https://github.com/alloy-rs/evm2/pull/878); a raw struct log mode, [#1082](https://github.com/alloy-rs/evm2/pull/1082); smaller trace records, [#1083](https://github.com/alloy-rs/evm2/pull/1083); the JavaScript fault hook on an immediate's stack underflow and geth's builtin argument conversion, [#1110](https://github.com/alloy-rs/evm2/pull/1110), [#1142](https://github.com/alloy-rs/evm2/pull/1142)) move none of them.
Its other changes move no outcome of the engine: `SSTORE`'s skip-cold check reads the cold storage cost, which the EIP-2200 sentry keeps unreachable, and a nested creator is checked and bumped through one handle ([#1093](https://github.com/alloy-rs/evm2/pull/1093)); EIP-3607's designator exemption applies only from Prague ([#1107](https://github.com/alloy-rs/evm2/pull/1107)), and Satin's version has EIP-7702; system call inputs are required in `BlockExecutionContext` ([#1091](https://github.com/alloy-rs/evm2/pull/1091)), which the engine does not build; pooled frames keep at most 64 KiB of memory ([#1094](https://github.com/alloy-rs/evm2/pull/1094)); the inspector is restored when a system call unwinds and the process aborts when the EVM is moved out of `transact_with_inspector` ([#1119](https://github.com/alloy-rs/evm2/pull/1119), #1120); and the rest are performance, test, dependency, build and CI changes.
The series before this one sat on `39e30c25` (branch `cz/feat/thin-fork-v6` at `a782c390`, which the fork's `main` holds), the one before on `e681662b` (branch `cz/feat/thin-fork-v5` at `c0a91cbb`), the one before that on `66687c18` (branch `cz/feat/thin-fork-v4` at `390a3876`), the one before on `e0d398a6` (branch `cz/feat/thin-fork-v3` at `c58811c2`), and the ones before on `85395c54` (branches `cz/feat/thin-fork` at `91576d1e` and `cz/feat/thin-fork-v2` at `28e20011`); they are left as they were, so earlier pins still resolve.
`85395c54` is the evm2 revision reth's pull request #28276 moves reth to; until the node moves to the engine's base, the node and the engine run different evm2 revisions.

A patch exists only when the engine needs something evm2 cannot give it from outside: data from inside evm2's own flow, or a hook point.
Every patch keeps stock behavior as its default, and each says what upstream change would let it go.
One patch is a stock change instead, written to be proposed upstream as it is: `4bc0229d` pins `Gas`'s layout at compile time.
ModExp keeps upstream's order (its 500 minimum, its formula price, then EIP-7823's bound, upstream [#874](https://github.com/alloy-rs/evm2/pull/874)): the Satin specification follows upstream there, so the series carries no ModExp patch.
The engine also uses upstream changes that are already in the base: `call_with` / `create_with` ([#887](https://github.com/alloy-rs/evm2/pull/887)), reservoir-funded state gas in `system_call` totals ([#842](https://github.com/alloy-rs/evm2/pull/842)), and two of the merged patches (#1023, #1025).

| Patch | Adds | Size | Upstream | Drop when upstream |
| --- | --- | --- | --- | --- |
| `4bc0229d` pin `Gas`'s layout at compile time | none (a compile-time assertion) | +9 | not yet proposed | pins the layout compiled code reads |
| `86ed93fb` select consensus and observation message hooks statically | `MessageHooks`, a static per-message hook type | +860/−36 | none yet | has a static hook on every message, answers included, before the commit decision |
| `6506903a` price state charges by account and storage location | `EvmTypesHost::state_gas_price`, `StateGasSite` | +555/−44 | none yet | can price a state charge by its account or storage slot |
| `afbf0270` expose a code deposit admission hook | `MessageHooks::admit_code_deposit` | +83/−9 | none yet | has an admission hook whose revert restores the pre-charge gas |
| `007e747c` retain failed debit before normalization on every interpreter path | `GasTracker::failed_charge` | +160/−6 | none yet | keeps the failed execution-gas debit on both paths after `remaining` is normalized |
| `98db6acb` let a type family hold a frame's gas in reserve | `gas_reserve` / `draw_gas_reserve`, `BudgetUse`, `ReserveDraw` | +771/−28 | none yet | lets execution gas outside `remaining` reach budget decisions and non-execution deductions |
| `1d84b4dc` let a type family refuse an instruction's account load | `EvmTypesHost::before_account_load`, `AccountLoadSite` | +399/−8 | none yet | lets a type family stop an instruction at its own account load |
| `1f35eb52` let a type family act on the transaction before its first frame | `TxHandlerHooks::before_initial_frame` | +375/−45 | not yet proposed | has a handler hook before the first frame that can charge the transaction or settle it |
| `7557dd78` let a version credit state-gas give-backs to the reservoir only | `EvmFeatures::EIP8037_RESERVOIR_REFILLS`, `give_back_state_gas`, `merge_returned_gas` | +695/−19 | the rule is ethereum/EIPs [#12581](https://github.com/ethereum/EIPs/pull/12581), open; none in evm2 | has the reservoir-only give-back rule as a version option |
| `70dc5b8a` let a version take a legacy share of a state charge from execution gas | the four `GasId::*LegacyShare` parameters, `spend_state_with_share_reserve_first` | +263/−9 | the share is ethereum/EIPs [#12581](https://github.com/ethereum/EIPs/pull/12581), open; none in evm2 | has a legacy share of the new-state charges as gas parameters |
| `433f8237` pin the tracker's accessors and equality, and the handler's bounds and first-frame paths | tests only | +590 | none (tests of the series and of upstream paths) | tests |
| `1795549d` make the message hooks' copy-skipping constant the no-op hooks' own | none (`MessageHooks::RUNS_BEFORE` hidden; documentation and tests) | +164/−6 | none (goes with `86ed93fb`) | goes with `86ed93fb` |
| `c63b7dbf` show a child after any step that starts it in the step traces (`evm2-inspectors`) | none (the struct logger's and the Parity VM trace's builders, the raw struct logger) | +208/−37 | not yet proposed | enters a child after any step that starts it |
| `ba1fb928` leave spilled state gas out of the JavaScript and opcode gas step costs (`evm2-inspectors`) | none (`getCost` and `OpcodeGasInspector`'s gas) | +143/−9 | [#1084](https://github.com/alloy-rs/evm2/pull/1084), open | leaves the spill out of those two step costs |
| `e052a38a` credit no authorization refund on an early settlement ([#3](https://github.com/megaeth-labs/evm2/pull/3)) | none (a fix of `1f35eb52`'s early settlement) | +126/−26 | none (a fix of the series) | goes with `1f35eb52` |
| `983b31e5` refuse versions with reservoir refills or a legacy share in the JIT ([#4](https://github.com/megaeth-labs/evm2/pull/4)) | none (`evm2-jit-runtime` refuses such versions) | +179/−16 | none (a fix of the series) | goes with `7557dd78` and `70dc5b8a` |
| `b50c901d` state who returns a reserve draw of a refused code deposit ([#5](https://github.com/megaeth-labs/evm2/pull/5)) | none (documentation and a test) | +158/−4 | none (a fix of the series) | goes with `afbf0270` |

Size is the commit's own stat against its parent; most of the insertions of `86ed93fb`, `98db6acb`, `6506903a`, `1d84b4dc`, `1f35eb52`, `7557dd78`, `70dc5b8a`, `1795549d`, `c63b7dbf` and `ba1fb928` are tests, and all of `433f8237`'s.
The sync onto `dc3430ad` carried every patch but `5552e805`, which upstream's #1112 replaces; two changed size: `c63b7dbf`'s test passes #1176's `failed` argument of `geth_traces` (+201/−37 to +208/−37), and `ba1fb928` takes #1139's stipend and #1140's forwarded gas as #1084's head does (+142/−8 to +143/−9).
The fixes of `main` follow the series as their own commits; `983b31e5`'s test imports merge with #1196's, which already moved one of them, so it is two lines smaller than its squash commit on `main`.
The rebase before, onto `39e30c25`, carried every patch; six changed size.
`6506903a` gives the call opcodes their own frame body, since upstream's `load_acc_and_calc_gas` now serves `Host::execute_call` from outside a frame (#1081); `98db6acb` and `1d84b4dc` move their call sites into it and extend its documentation, and `98db6acb`'s `SSTORE` skip-cold check takes #1093's cold storage cost.
`7557dd78` and `70dc5b8a` make the host body follow the version's give-back rule and legacy share, with a test each, and `c63b7dbf` makes the raw struct logger (#1082) enter a child after any step.
The others keep their sizes, and `6506903a` keeps its signature on #898's shorter `AuthRefunds`, as at the rebase onto `e681662b`.
Upstream order, smallest and least contested first: `4bc0229d`, `1f35eb52`, `afbf0270`, `007e747c` with the halt record of `98db6acb`, `6506903a`, the rest of `98db6acb`, `1d84b4dc`, and `86ed93fb` last (with `1795549d`), because it runs on every message.
`7557dd78` and `70dc5b8a` follow ethereum/EIPs #12581: offered with it if Ethereum takes that rule into EIP-8037, kept as Satin's own departure if it does not.

## Build

### `ab1ca9da` the engine's nightly

- **API.** None: `#![feature(drop_guard)]` in `evm2`, `evm2-jit-llvm`, `evm2-jit-codegen` and, with its JavaScript tracer, `evm2-inspectors`, and the workspace's `rust-version` back to 1.96.
- **Why.** Upstream raised its minimum Rust version to 1.100 for `core::mem::DropGuard` (#1120); the engine builds on nightly-2026-04-23 (`rust-toolchain.toml`, 1.97), where `DropGuard` is the unstable library feature `drop_guard`, and no other API of the base needs a later compiler.
- **Drop** when the engine's toolchain is 1.100 or later: `drop_guard` is stable there, and a stable compiler rejects the attribute.

## The patches

Each engine rule a patch serves sits behind a named switch with a negative control in `diff/negative-controls.toml`; turning the switch off makes the control's case differ from the reference.
`4bc0229d` changes no behavior; `1f35eb52` carries the start-record charge, whose switches (`start_at_runtime`, `start_reads_no_target`, `tx_spill_unwind`) have their controls.

### `4bc0229d` `Gas`'s layout pinned

- **API.** None: a compile-time assertion beside `Gas` (`interpreter/gas.rs`) that `Gas` is 64 bytes, upstream's size, on 64-bit targets and that `tracker` is its first field.
  Compiled code loads the remaining gas as the first word of `Gas`, the first field of its `EvmContext`, and reads the context's later fields at offsets fixed when it was compiled; compiled artifacts are cached under `ABI_VERSION` (`evm2-jit-codegen`), so a layout change that does not move the version would load stale artifacts.
  The size is not pinned on 32-bit targets: `MemoryGas` holds a `usize`, and `Gas` is 60 bytes on i686.
  `007e747c` grows `Gas` and moves the pinned size to 80.
- **Why.** The series grows `Gas` (`007e747c`), and a later change of its layout that kept `ABI_VERSION` would compile and load stale artifacts; with the assertion it does not build until the version and the pinned size move.
  The engine does not need it; it keeps the series' own layout change honest.
- **Upstream.** Not yet proposed; written against upstream, where it holds as it is.
- **Drop** when upstream pins the layout compiled code reads.

### `86ed93fb` static message hooks

- **API.** `EvmTypesHost::MessageHooks` is an associated type; `()` is the no-op, which the stock families, `op-evm2` and the JIT host tests use.
  The `MessageHooks` trait runs on every message, on the plain and the inspected path: consensus methods `before` (may answer the message), `started` (after the checkpoint, value transfer and creation setup), `frame_built`, `before_commit` (may rewrite the stop before commit or rollback) and `after`; observers `enter`, `unsettled` and `exit`.
  Every built-in result decided after the message's checkpoint reaches `before_commit`: a frame's, a precompile's, an account without code's, a call's out-of-funds answer and a creation's failure to create its account (a collision, an endowment the creator cannot pay); a result decided before the checkpoint (a call or creation too deep, a creation's balance or nonce check) does not (`out_of_funds_call_reaches_before_commit_on_both_paths`, `create_collision_reaches_before_commit_on_both_paths`).
  A message that halts without executing (`Evm::execute_halted_message`) reaches none of them, on either path (`halted_messages_run_no_hooks_on_either_path`).
  The input of a call instruction's message is a range of the caller's memory on every path (upstream [#1046](https://github.com/alloy-rs/evm2/pull/1046)): `MessageInput` holds owned bytes or a range and the number of the frame that made it, never a pointer, so no hook can read freed or moved memory through it.
  Every hook runs while the caller is the running frame: before the callee's frame is entered (`enter`, `before`, `started`, `frame_built`) or after it returns (`before_commit`, `admit_code_deposit`, `unsettled`, `after`, `exit`), so `Evm::message_input` reads the input in any of them; `frame_built` runs before the frame resolves its input and becomes the running frame, so a message it sends gets the caller, never a frame whose input points into the caller's memory.
  A clone of a range is only the range, which reads whatever the caller holds there when it is read, so `before`, which gets the message by `&mut` and may keep its input, gets it as owned bytes: the message path copies a range before `before`, and `before`, every later hook and the callee see that copy (`kept_input::hooks_read_the_callers_bytes_and_before_keeps_them_past_an_overwrite_and_a_growth`, plain and inspected: `enter` reads the range, `before` the copy, which stays right after the caller overwrites its memory and grows it).
  The no-op `()`, which runs no `before`, skips both through `MessageHooks::RUNS_BEFORE = false`, so the stock families keep #1046's saving (`input_copy::the_no_op_hooks_leave_a_call_input_in_the_callers_memory`).
  The constant is `#[doc(hidden)]` and `()`'s alone (`1795549d`): a family that overrides `before` leaves it at `true`, because with `false` its `before` would never be called and nothing would catch it.
  `enter` runs before that copy, so it can see a range; a message it runs gets the inspector's hooks, which can change or grow the caller's memory, and the entered message then reads what they left (`nested_enter::entered_input_reads_what_a_nested_inspector_leaves_in_the_moved_caller_memory`).
- **Why.** Satin's frame-start rules stop a frame before its code runs, take back a success answer, and answer the system contracts before evm2 moves value.
  The engine's `StartHooks` implements them: `pre_frame_stop`, `tx_beneficiary`, `keyless`, `keyless_value_hold`, `access_control`, `oracle_hints`, `precompile_hold` and `top_precompile_hold` (`before`); `first_frame_hold` and `hold_start` (`started`); `hold` (`frame_built`); `classify`, `built_check`, `unbuilt_burn`, `deposit_loan_reset` and `first_frame_hold` (`before_commit`).
  Detention counts the whole forward of a message that halts without a built frame as burned in `before_commit` (`unbuilt_burn`), so a creation that collides after a volatile read is burned, not compute (the `bd` collision scenarios).
  The type is static so that a family without hooks compiles no hook calls on the message path.
  `StartHooks` has a `before`, so a call's input is copied before it, one copy per call with an input, as at the previous base (where `call_with` made it); its rules read the input through `Evm::message_input` and keep nothing of it (a hint's data is handed to the oracle service as a range of the input while the call is made, and a service that keeps it copies it), so they read it right as a range too (`mega-evm2/tests/oracle_hint_value.rs`, `test_a_hint_keeps_the_callers_bytes_after_the_caller_overwrites_and_grows_its_memory`, plain and inspected).
- **Upstream.** None filed.
- **Drop** when upstream offers a static per-message hook that runs for every message, including answers with no interpreter frame, before the commit decision.

### `6506903a` state-gas price by location

- **API.** `EvmTypesHost::state_gas_price(host, id, site) -> Result<u64, ExecutionError>` prices one schedule entry at the state it touches; `StateGasSite` is `Account(address)` or `Storage(address, key)`.
  The default returns `gas_params.get(id)`.
  The call, create, SSTORE, SELFDESTRUCT, code-deposit, first-frame and EIP-7702 charge sites call it; an error aborts the transaction, never a halt; a code deposit of empty code is not priced.
  The call opcodes charge through their own frame body, `load_acc_and_calc_gas_in_frame`; `Host::execute_call` (#1081), which runs outside a frame, charges through upstream's `load_acc_and_calc_gas`, at the schedule's price.
  Tests price every site at a multiple of the schedule and make the hook fail (`instruction_state_charges_take_the_family_price`, `initial_frame_state_charges_take_the_family_price`, `accepted_authorization_state_charges_take_the_family_price`, `a_failed_price_aborts_the_message`, `empty_code_deposit_is_not_priced`).
  The seam is interpreter-only: the JIT builtins price state gas from the schedule directly.
- **Why.** Satin's SALT price is the schedule entry times the bucket multiplier of that account or slot, stable for a location within a transaction (`MegaTypes::state_gas_price`, `reprice`).
  A bucket whose capacity is below the minimum fails the transaction through the hook's error (`salt_min_bucket`).
  Controls: `salt`, `deposit_caller`, `salt_min_bucket`.
- **Upstream.** None filed; the caller shape has to be agreed first, because every state-gas charge site calls it.
- **Drop** when upstream can price a state charge by account and storage location.

### `afbf0270` code-deposit admission

- **API.** `MessageHooks::admit_code_deposit` runs after the code-deposit checks and charges, before installation and `before_commit`.
  `None` accepts; `Some((stop, output))` rejects with a non-success stop.
  `Revert` restores `gas_before`, the frame's gas from before the deposit charges, except under the reservoir-only rule (`EvmFeatures::EIP8037_RESERVOIR_REFILLS`, `7557dd78`), where the charges stay and the revert's settlement gives the state charges into the reservoir while the hashing stays spent; other stops keep the charged gas until ordinary settlement.
- **Why.** Satin's admission charges the deposited bytes' history and refuses after the charges, restoring the pre-charge gas, which `before_commit` cannot see (`StartHooks::admit_code_deposit`).
  The deposit's state spill draws withheld gas through the gas reserve, and the admission settles that draw (`DepositLoan`), because `gas_before` does not hold it; under Satin's rule the drawn gas went into the reservoir with the spill, and the withheld gas does not get it back.
  Controls: `deposit_loan_back`, `deposit_site`, `keyless_empty_deposit`.
- **Upstream.** None filed.
- **Drop** when upstream offers an admission hook that can restore the pre-charge gas on revert.

### `007e747c` failed-charge record

- **API.** `GasTracker::failed_charge` returns the last failed execution-gas debit as `(remaining_before, cost)`; `record_failed_charge` and `clear_failed_charge` write and clear it.
  It is written on the failure side of `spend` and of the dispatcher's static gas, on both interpreter paths, before wrapping or inspector normalization zeroes `remaining`.
  `try_spend` and `try_spend_state` failures do not record; child records are not merged.
  The record is interpreter-only: the JIT builtins record no failed charge.
- **Layout.** Compiled code loads and debits the remaining gas as the first word of `Gas` (at the `EvmContext`'s `gas` field), so `GasTracker` is `#[repr(C)]` with `remaining` first; Rust's default layout put the new record ahead of it.
  The record grows `Gas` from 64 to 80 bytes, which moves every `EvmContext` field after it, so the commit moves the compiled-artifact ABI (`evm2-jit-codegen`'s `ABI_VERSION`) from upstream's 8 (#1046 moved it from 7) to 9, and artifacts persisted at 8 are not loaded.
  It moves `4bc0229d`'s compile-time assertion to 80 bytes on 64-bit targets (76 on i686, where the size is not pinned), so a layout change does not build until `ABI_VERSION` and the assertion move.
  Tests: `test_remaining_gas_is_the_first_word` (`interpreter/gas.rs`) and `compiled_charge_debits_the_remaining_gas` (`evm2-jit-context`), which charge through the context's gas field as compiled code does.
- **Why.** Detention classifies an out-of-gas halt by it: a debit that spendable plus withheld gas could pay is a crossing, anything else burns (`detention::before_commit`).
  Precompiles outside the engine's price table are priced by running them on a tracker with no gas and reading the record (`precompile_price_of`).
  Controls: `classify`, `precompile_catalog`.
- **Upstream.** None filed for this record.
  [#752](https://github.com/alloy-rs/evm2/pull/752), in the base, reports the inspector's out-of-gas step cost; this is a separate, consensus-side ask.
- **Drop** when upstream keeps the failed execution-gas debit, on both interpreter paths, after `remaining` is normalized.

### `98db6acb` gas reserve

- **API.** `EvmTypesHost::gas_reserve(host, BudgetUse) -> u64` reports execution gas the running frame holds outside `remaining`; `draw_gas_reserve(host, amount, ReserveDraw) -> u64` moves up to `amount` of it back and returns what it moved.
  Both default to no reserve and are `#[inline(always)]`.
  `BudgetUse` names the decision (`Gas`, `ColdAccount`, `ColdStorage`, `SstoreSentry`, `DelegationGuard`, `Forward`); `ReserveDraw` names the deduction (`Forward`, `StateSpill(GasId)`).
  Instructions reach it through `gas_budget`, `spend_reserve_first` and `spend_state_reserve_first`: 10 budget-reader sites (the CALL and CREATE forward bases are two), 5 state-spill sites and 2 forward draws.
  The call family's sites are in its frame body; `Host::execute_call` runs outside a frame and reads `remaining` alone.
  `GasTracker::record_no_debit_halt` records a halt that made no debit; `GasTracker::halt_remaining` returns what a halting frame had, from that record or the failed charge.
  The halt record is left out of `GasTracker`'s equality and hash: a stock family's plain and stepped results of a no-debit halt compare equal (`stock_no_debit_halt_settles_equal_on_both_paths`).
  The seam is interpreter-only: the JIT builtins read `remaining` alone.
- **Why.** Detention withholds part of a frame's regular gas outside `remaining`; budget decisions must see it, and deductions that are not the frame's own execution must draw it first (`MegaTypes::gas_reserve` and `draw_gas_reserve`, over `detention::reserve_for` and `detention::draw_reserve`).
  Each `BudgetUse` and each draw has its own control: `gas_total`, `cold_account`, `sload_copy`, `sstore_sentry`, `delegate_no_debit`, `forward`, `lend`, `create_lend`, `new_account_lend`, `deposit_site`; the halt record has `no_debit_record` and `hand_back`.
  With the defaults the helpers reduce to the stock code.
- **Upstream.** None filed; it needs a design issue first, since the JIT builtins would need the same helpers.
- **Drop** when upstream lets a type family keep execution gas outside `remaining` that budget decisions see and non-execution deductions draw first, with a halt record that survives the inspected path.

### `1d84b4dc` account-load hook

- **API.** `EvmTypesHost::before_account_load(state, address, AccountLoadSite) -> Result` runs where an instruction is about to load an account: after every charge the instruction makes before that load, before the load and its EIP-2929 skip-cold check.
  A stop it returns fails the instruction there, with nothing loaded; the default admits every load and is `#[inline(always)]`.
  `AccountLoadSite` names the load: `Balance`, `SelfBalance`, `ExtCodeSize`, `ExtCodeHash`, `ExtCodeCopy`, `CallTarget`, `CallDelegate` (after the delegation guard), `SelfDestructContract`, `SelfDestructTarget`, `CreateCaller` and `CreateDestination`.
  The hook gets the interpreter state, so it sees the loading frame's message; the plain and the inspected path run the same instruction bodies.
  Call sites: the account opcodes' load helper (BALANCE, EXTCODESIZE, EXTCODEHASH, EXTCODECOPY), SELFBALANCE, the call family's target and delegate (in its frame body), CREATE's and CREATE2's creator and created address, SELFDESTRUCT's account and beneficiary.
  `Host::execute_call` loads its target and delegate without the hook: it runs outside an instruction.
  Tests: `every_instruction_load_reaches_the_hook`, `a_refused_load_stops_the_instruction_before_the_load`, `the_hook_runs_after_the_charges_before_the_load`, `the_hook_sees_the_loading_frame`.
  The seam is interpreter-only: the JIT builtins load accounts without consulting it.
- **Why.** Satin refuses a read of the block beneficiary's account in a frame whose volatile access is off where the account is loaded, after the charges the instruction makes before that load.
  `MegaTypes::before_account_load` refuses the beneficiary's load at every site but a creation's, and the opcode's wrapper reverts the frame on the gas it had after its static gas (`settle_refusal`), so the engine does not restate evm2's charge order before a load.
  The engine's SELFBALANCE keeps a body of its own, because revm refuses before the push's stack check and evm2's body checks the stack first (`selfbalance_stack_order`); evm2's `SelfBalance` site is not reached.
  Controls: `refuse_at_load`, `refusal_gas`, `delegate_refusal`; the `bd` scenarios run every refusable instruction through the gas windows around each charge before its load.
- **Upstream.** None filed.
- **Drop** when upstream lets a type family stop an instruction at each of its account loads, after the instruction's charges before the load and before its skip-cold check.

### `1f35eb52` the first-frame hook

- **API.** `TxHandlerHooks::before_initial_frame(host, envelope, tx_gas) -> HandlerResult<Option<MessageResult<T>>>` runs in every standard `execute_prepared` (legacy, EIP-2930, EIP-1559, EIP-4844, EIP-7702) after the pre-execution changes and the transaction environment, immediately before `prepare_initial_frame`, on the transaction-level gas tracker; EIP-7702 runs it after its authorizations are applied, and not when their charges ran out of gas (that transaction settles as a halted first frame first).
  A family may charge `tx_gas` (the charge is the transaction's, kept whatever the first frame's execution does; its spill is unwound by a reservoir the first frame returns), or return a result that `settle_transaction` settles without a frame (an EIP-7702 transaction then keeps none of its delegations).
  The default returns `Ok(None)`, inlined and statically dispatched like the other hooks.
  Tests cover the default's placement (after the environment, the nonce bump and the delegations, once, on the gas the first frame starts from) and both non-default uses on every envelope (`tests::before_initial_frame`).
- **Why.** Satin validates a transaction's gas against the intrinsic gas and the body's history and charges the first frame's start record after validation, before the first frame; a transaction that cannot pay it is included as an out-of-gas that runs no frame.
  The engine charges it in `MegaHooks::before_initial_frame` and runs types 0, 1 and 2 through evm2's own `execute_prepared`, so a creation's address comes from the prepared state nonce, not the envelope, also with the nonce check off (`mega-evm2/tests/nonce_check_off.rs`).
  Charging on the transaction's tracker records the record's spill where evm2's merge unwinds it with a reservoir the first frame returns, under EIP-8037's give-back rule, so a creation destroyed in its constructor needs no case of its own (`tx_spill_unwind`); under Satin's rule (`7557dd78`) a returned reservoir unwinds nothing, and the switch shows in the rerun of the class `reservoir_give_back`, which runs EIP-8037's.
  Controls: `start_at_runtime`, `start_reads_no_target`, `tx_spill_unwind`.
- **Upstream.** Not yet proposed.
- **Drop** when upstream has a handler hook before the first frame that can charge the transaction's gas or settle it without a frame.

### `7557dd78` reservoir-only give-backs

- **API.** `EvmFeatures::EIP8037_RESERVOIR_REFILLS`, off by default, credits every give-back of EIP-8037 state gas to a reservoir and never to execution gas.
  `GasTracker::refill_reservoir_only` is the refill: the reservoir rises by the amount and `state_gas_spent` falls by it; `remaining` does not move.
  `GasTracker::settle_gas_into_reservoir(stop, received_reservoir)` settles a returning frame: a revert gives `state_gas_spent`, the charges the frame and its successful children made less the give-backs they received, into its own reservoir (`reservoir + state_gas_spent`) and returns `remaining` as it is; a halt restores the reservoir the frame received (the message's) and consumes `remaining`.
  `GasTracker::merge_child_gas_into_reservoir` makes the child's reservoir the caller's without unwinding the caller's spill, and merges the child's `state_gas_spilled` whatever the child ended with, so under the flag that counter is every state charge the frame and its returned children paid from execution gas, which nothing gives back.
  The frame exit (`execute_message_impl`) and the first frame's settlement (`settle_initial_frame_gas_into_reservoir`) choose by the flag; a halted first frame gets back only the part of its upfront account charge the reservoir paid (`InitialFrame::charged_state_gas_from_reservoir`), and the part execution gas paid is consumed as execution gas, off the state gas spent, as a halted frame's own charges are.
  The opcodes reach the rule through `give_back_state_gas` (SSTORE's 0 → x → 0, a failed call's or creation's upfront account charge) and `merge_returned_gas` (the call and creation bodies), which a type family's own opcodes use too.
  The call opcodes and `Host::execute_call` merge a child through one helper, `merge_call_gas`, which follows the flag (`host_execute_call_gives_state_gas_back_by_the_versions_rule`).
  A code deposit that `MessageHooks::admit_code_deposit` refuses with a revert keeps its charges under the flag: the frame's settlement gives its state charges into the reservoir, and its keccak word gas stays spent, instead of the gas from before the deposit being restored.
  Without the flag every path is EIP-8037's, the tracker's layout is unchanged, and the JIT builtins keep EIP-8037's rule whatever the flag says.
  Tests: `gas::tests` (`test_refill_reservoir_only_leaves_remaining_and_spill`, `test_settle_gas_into_reservoir_by_stop`, `test_merge_child_gas_into_reservoir_never_unwinds`), `tests::eip8037_reservoir_refills_*` (a sibling's refill, a reverted child, a halted first frame whose account charge the reservoir paid in part) and `message_hooks::code_admission_revert_under_the_reservoir_only_rule_gives_the_deposit_state_gas_to_the_reservoir`.
- **Why.** Satin's give-back rule (`SATIN-HIST-012`, `SATIN-POOL-014`): a frame's regular gas never rises within the frame but by the unused regular gas a child returns, so a lock cleared after a starved call or an intermediary's revert cannot hand spent gas back to `GAS`.
  `satin_version` sets the flag; the engine's own give-backs (a record's history, the destruction table, a start's charge, KeylessDeploy's) call `give_back_state_gas`, its keyless creation merges through `merge_returned_gas`, and gas detention reads the never-lowered `state_gas_spilled` (`SATIN-DET-009`).
  No switch: the change is one the reference has not made yet, so turned off the engine would match the reference; the class `reservoir_give_back` checks the difference by running the case again without the flag (`satin_version_under`).
- **Upstream.** The rule is ethereum/EIPs [#12581](https://github.com/ethereum/EIPs/pull/12581), open; nothing filed in evm2.
- **Drop** when evm2 carries the reservoir-only rule as a version option, or when EIP-8037 takes it and evm2 follows.

### `70dc5b8a` the legacy share

- **API.** Four gas parameters give a state charge an opcode makes for new state a legacy share, the part of the charge, at most all of it, that execution gas pays before the reservoir: `SstoreSetStateLegacyShare` (a fresh slot), `CallNewAccountStateLegacyShare` (a value call's new account, taken before the forward), `SelfdestructNewAccountStateLegacyShare` (a `SELFDESTRUCT`'s new beneficiary) and `CreateStateLegacyShare` (a creation's account, before the forward).
  They are zero in every Ethereum version.
  `GasTracker::spend_state_with_share(cost, share)` takes the share and the reservoir's shortfall as one execution-gas charge (a frame that cannot pay both runs out of gas whatever its reservoir holds) and counts both as state gas and as `state_gas_spilled`; `spend_state_with_share_reserve_first` draws the gas reserve first for that execution gas, so withheld gas pays a share as it pays a spill.
  The charges made before the first frame and the code deposit have no share; the JIT builtins take none.
  `Host::execute_call` takes the call's share from execution gas, as it has no gas reserve (`host_execute_call_takes_the_versions_legacy_share`).
  Tests: `test_spend_state_with_share_takes_the_share_first` and `tests::legacy_share_*` (each of the four sites, the call's and the creation's share before the forward, the `SELFDESTRUCT` entry kept apart from the call's).
- **Why.** `SATIN-STATE-012`: the share is the pre-Satin price less the regular cost the schedule gives the component, flat — 10,000, 25,000, 16,000 and 20,000 with Satin's prices — so a contract written for Rex keeps paying at least that in regular gas for new state with a reservoir.
  `satin_version_at` sets the four parameters from the schedule, and KeylessDeploy's steps 10 and 14 take the call's and the creation's share (`keyless.rs`).
  No switch, as for `7557dd78`; the class's rerun sets the shares to zero.
- **Upstream.** The share is ethereum/EIPs [#12581](https://github.com/ethereum/EIPs/pull/12581), open; nothing filed in evm2.
- **Drop** with `7557dd78`.

### `433f8237` tests

- **Adds** tests only: the tracker's equality and hash over every counted field and its accessors; every `Transaction` accessor of `TxEnvelope`; the validation bounds at the limit itself; EIP-3607 and the balance top-up; warming; the upfront state gas taken from the reservoir first; a delegated recipient's warm and cold delegate under EIP-2780; the message of a first frame that runs out of gas in the runtime gas phase; a creation transaction's account charge, under both give-back rules; the result's refund; and the account charges a failed call or creation gives back.
- **Why.** A mutation run over `interpreter/gas.rs`, `ethereum/mod.rs` and the lines `7557dd78` and `70dc5b8a` change found these paths unpinned by the crate's tests; with these tests every mutant there is caught except ones that cannot change a result (a `<` against `<=` where both arms give the same value, a field whose default is the value it is set to).
- **Upstream.** Those of upstream paths can be offered as they are.
- **Drop** with the patches they test, or once upstream has them.

### `1795549d` the copy-skipping constant is the no-op hooks' own

- **API.** `MessageHooks::RUNS_BEFORE` is `#[doc(hidden)]`, documented as set by `()` alone (to `false`), and `before`'s documentation says that a family overriding `before` leaves the constant at `true`.
  The message path is as `86ed93fb` has it; nothing behaves differently.
- **Why.** With `false`, an overridden `before` is never called and nothing catches it, so a rule written there would be silently off.
  The engine's `StartHooks` overrides `before` and keeps the default.
- **Tests.** `input_copy::the_no_op_hooks_leave_a_call_input_in_the_callers_memory` (under `()` the callee's input is the caller's memory) and `input_copy::a_family_that_keeps_the_defaults_has_a_call_input_copied`; `hooks_run_for_every_message_on_both_paths` already pins that a family with the default runs `before`.
  The `nested_enter` test's family no longer sets the constant: it overrides no `before`, and its result does not depend on it.
- **Upstream.** Goes with `86ed93fb`'s proposal.
- **Drop** with `86ed93fb`, or when `before` gets the message by shared reference and the constant goes.

## Inspector patches

What a tracer shows is outside the Satin specification (`SATIN-OUT-017`), which needs only the outcome, gas, state, logs and read set to agree; these two settle how the node's step tracers show Satin's frames.
The engine's inspector tests (`mega-evm2/tests/inspectors`) pin both through every tracer and inspector of the crate.

### `c63b7dbf` a child after any step

- **API.** None: the geth struct logger and the Parity VM trace enter a child recorded right after any step, not only after a call or create opcode; the VM trace keeps upstream's rules for a failed step (no sub) and for excluded precompiles, which only a call opcode is matched with.
  The raw struct logger (#1082) writes a step that starts a message before the message's steps whatever its opcode, as it writes a call step, so that its struct logs stay the typed ones' (`custom_call::raw_struct_logs_show_a_child_started_by_any_opcode`).
- **Why.** The frame of a native keyless deployment runs one instruction, the engine's dispatcher at an opcode no other code runs, which starts the creation; the step traces left the creation's steps out though the inspector recorded them and every frame tracer showed the creation (`inspector_keyless_step_traces_show_the_creation`).
  The dispatcher itself still shows as an undefined opcode, `opcode 0xc not defined` in the struct logs and `UNKNOWN(0x0C)` in the VM trace, whose `push` is empty since an undefined opcode has no stack outputs.
- **Tests.** `custom_call` (evm2's own `CALL` instruction installed at `0x0c`: both traces show the child as after a `CALL`).
- **Upstream.** Not yet proposed; it holds for any type family's instruction that runs a message.
- **Drop** when upstream enters a child after any step that starts it.

### `ba1fb928` every step cost leaves the spill out

- **API.** None: the JavaScript tracer's `getCost()` and `OpcodeGasInspector`'s gas per opcode leave out the state gas a step charges, the part that spills past the reservoir into the remaining gas included, as `CallTraceStep::gas_cost` (the struct logger's `gasCost`, the Parity VM trace's `cost`) already does after go-ethereum `a0cba163`.
  All four measure a step by the remaining gas plus the spilled state gas; the opcode gas inspector nets a call or a creation of its child's spent gas less the child's spill.
  The step's state gas stays beside the struct logger's cost as `stateGasCost`, whichever pool paid it, and a spill shows as the gas the next step starts with.
- **Why.** Upstream counted the spill in `getCost()` and the opcode gas and left it out of the other two, so the four step tracers disagreed on the same step whenever Satin's state or history gas spilled, which it does whenever the reservoir is short.
  The engine's tracers follow go-ethereum and upstream's struct logger; the reference counts the spill below the cap, a difference of presentation only (`inspector_spilled_sstore_costs_the_same_in_every_step_tracer`: a fresh slot costs 12,100 in all four, with its 101,440 of state and history gas beside it, below the cap and above it).
- **Tests.** `parity::state_gas_cost::step_tracers_agree_on_a_spilled_sstore` (an empty, a half and a full reservoir) and `opcode_gas_nets_a_call_of_its_child_without_the_child_spill`.
- **Upstream.** Proposed as [#1084](https://github.com/alloy-rs/evm2/pull/1084), open: its source change is this patch's; its head merges upstream's #1139 and #1140 as `ba1fb928` does, and the maintainers reworked its tests and added one for a creation whose child spills.
  #1136, which left a child's state gas out of a call step's `stateGasCost`, concerns another field and changes nothing here.
- **Drop** when upstream leaves the spill out of `getCost()` and the opcode gas.

## Frame memory limit

Upstream #1126 lowered `Version::memory_limit`'s default, a frame's memory, from 2^32 − 1 bytes to 100 MiB.
Satin's version sets it back, to `FRAME_MEMORY_LIMIT` (`mega-evm2/src/ledger.rs`), 2^32 − 1 bytes: the reference's limit, revm's `CfgEnv` default, which the reference leaves as it is.
Under the 200,000,000 execution cap a frame cannot pay for 100 MiB of memory (about 21 billion gas of expansion), so the two limits give the same outcomes; `test_a_frames_memory_limit_is_the_references` (`mega-evm2/tests/protocol_limits.rs`) pins the limit and runs a frame past 100 MiB on Satin's version.
The Satin specification states no frame memory limit (`SATIN-OUT-018`, `SATIN-LIM-009`): the gas a frame can pay bounds its memory, so the engine keeps the reference's limit only to report the same halt the reference reports for an expansion it can pay for.
Since [#1131](https://github.com/alloy-rs/evm2/pull/1131) evm2 charges an expansion before it checks the limit, so an expansion past 2^32 − 1 bytes, which no frame can pay for, halts `MemoryOOG` where the reference reports `MemoryLimitOOG`, with the same gas and state; the gate accepts that label as the class `memory_limit_label` (`diff/known-differences.toml`), and `test_an_unaffordable_expansion_past_the_frame_memory_limit_runs_out_of_gas` pins it.
`op-evm2`'s `op_version` takes upstream's default.

## Merged upstream

Upstream merged two patches of the earlier series on 2026-11-09 and one of the series on 2026-11-10; the base carries them, the series does not, and the engine uses upstream's API.

### [#1061](https://github.com/alloy-rs/evm2/pull/1061) `fn_align` on x86-64 only (was `b90eac57`)

- **API.** None: the crate enables the `fn_align` feature only for a tco build on x86-64, the one target whose tco handlers `rustc_align(64)` aligns (upstream [#1053](https://github.com/alloy-rs/evm2/pull/1053)).
- **Why.** On another 64-bit target with a nightly compiler, aarch64 among them, the feature was enabled but unused, so `cargo clippy -- -D warnings` failed on upstream's own code; the fork's checks need it, the engine does not.
- **Upstream.** PR [#1061](https://github.com/alloy-rs/evm2/pull/1061), merged on 2026-11-10 as `272e09fb`, the same one-line change.

### [#1025](https://github.com/alloy-rs/evm2/pull/1025) transaction-original account info (was `0f373350`)

- **API.** `AccountHandle::original` returns the account info at the transaction boundary (`None` for an account absent then); loading bytecode does not move it.
  Upstream merged `original` alone: the earlier patch's `AccountHandle::is_changed`, which the engine never called, is not public upstream, and its test went with it (upstream's `account_original_reports_transaction_baseline` covers `original`).
- **Why.** Write records and SELFDESTRUCT's absent-at-start refund compare an account with its start-of-transaction info; a snapshot at first observation is exact only when that observation precedes every change.
  The engine reads `original` in SELFDESTRUCT (the absent-at-start test and the beneficiary's record) and in the write-record helper `ledger::changed`; it does not call `is_changed`.
  Controls: `sd_existing_record`, `sd_records`, `sd_absent_leaf`.
- **Upstream.** Issue [#1024](https://github.com/alloy-rs/evm2/issues/1024), closed by PR [#1025](https://github.com/alloy-rs/evm2/pull/1025), merged on 2026-11-09 as `52c57092`.

### [#1023](https://github.com/alloy-rs/evm2/pull/1023) configurable total gas cap (was `28301ff3`)

- **API.** `Version::tx_total_gas_cap` bounds `tx.gas` when EIP-8037 is on; `u64::MAX` disables it.
  The default is `MAX_TX_TOTAL_GAS_LIMIT_AMSTERDAM` (2^32 − 1) in both base version tables, so an unmodified Ethereum version still rejects 2^32.
  `Version::tx_gas_caps` returns `(tx_total_gas_cap, tx_gas_limit_cap)` under EIP-8037; without it the field is unused.
- **Why.** Satin applies no total cap: the block's gas limit alone bounds `tx.gas`, while the execution cap of 200,000,000 bounds required execution gas and the rest funds the reservoir.
  `satin_version` sets `tx_total_gas_cap` to `u64::MAX`; a version constant, not a switch.
  Proof: `mega-evm2/tests/tx_gas_cap.rs` (gas limits of 2^32 and above for every transaction type and in a block) and the `cap_` scenarios of the main gate.
- **Upstream.** PR [#1023](https://github.com/alloy-rs/evm2/pull/1023), merged on 2026-11-09 as `71a736c9` with the field, its default and its `u64::MAX` meaning unchanged (the cap itself is issue #807 and PR #862 upstream); the earlier patch's three tests went with it, and upstream's `amsterdam_total_gas_cap_is_configurable` and `tx_total_gas_cap_is_configurable` cover the same cases.

## Dropped from the earlier series

- `5552e805`, which read uncached storage of an account the database reports absent from the database, as revm does, when the state's flag asked (`State::set_read_absent_storage`): upstream added a database-level opt-in for it, `DynDatabase::has_storage_for_absent_accounts` ([#1112](https://github.com/alloy-rs/evm2/pull/1112)), which also keeps a committed deletion's storage at zero.
  The engine's factory (`mega-evm2/src/factory.rs`) wraps the database every engine EVM is built on in `ReadsAbsentStorage`, which forwards the four reads and answers the opt-in, so the read set holds those reads as before; the negative control `absent_storage_read`, an engine control now, turns it off.
  The engine never removes an account's cached storage (`CacheDB::remove_account_storage`), the only way #1112's deletion record is set, so its reads are the flag's.
- `b9117de6`, which popped CREATE2's salt after the EIP-3860 init-code charge and the memory expansion, as revm's `create` does: upstream closed the proposal ([#1062](https://github.com/alloy-rs/evm2/pull/1062)), and the series no longer carries it, so `create_with` pops the salt first.
  Under Ethereum's rules both halts consume the frame's gas, so on a stock family only the halt's label differs.
  Satin's order is the reference's (`SATIN-SIZE-005`, `SATIN-SIZE-006`), and under gas detention it decides the outcome: a charge the frame cannot pay is a crossing, where the frame stops at the compute limit and keeps its gas, while a stack underflow halts and burns it.
  So the engine keeps the order itself: its CREATE2 on three stack items makes `create_with`'s own steps up to the salt (the static context, the operands and the size's range, the initcode size and cost, the memory) and then fails on the missing salt (`create2_short_of_salt` in `mega-evm2/src/lib.rs`, switch `create2_salt_order`, its control `edge_create2_missing_salt_detained`; `diff/tests/create2_salt_order.rs` holds the four `edge_create2_missing_salt_*` scenarios to the reference's figures).
- `0f50973c`, which checked ModExp's EIP-7823 bound before its formula price (revm's order): the Satin specification follows upstream's order, the formula price charged before the bound, so an over-bound input is priced, and decided under gas detention, by its formula ([#874](https://github.com/alloy-rs/evm2/pull/874)).
  The engine's two-step price probe (`precompile_price_of`) reads the minimum, then the rest of the formula price, for such an input too; the `edge_modexp_*` scenarios show the order.
- The rebase of open upstream PR [#523](https://github.com/alloy-rs/evm2/pull/523) (native precompile calls): the engine answers `MegaLimitControl` and `MegaAccessControl` from `MessageHooks::before`, which runs before dispatch.
- Input-only precompile gas quotes: the engine prices the fixed-formula entries itself (`precompile_price`) and probes the others (`precompile_price_of`).
- Formatting and call-site glue: folded into the commits it repaired.
- The pre-state-charge closures `call_with_state_charge` and `create_with_state_charge`: the state spills draw the gas reserve inside evm2's own bodies, and the engine calls `call_with` and `create_with`.
- The code-deposit funding hook `MessageHooks::before_code_deposit`: the deposit's state spill draws the gas reserve.

## Known follow-up

The engine's own EIP-7702 path (`mega-evm2/src/eip7702.rs`) settles a runtime-gas-phase out-of-gas without a frame, unlike upstream's `eip7702::execute_prepared`, which reports a halted first frame.
It is left as a follow-up; the reference opens no frame there either, so no gate shows it.
The first-frame hook does not let that path go: Satin decides the list rule before the list is applied (a list it skips is never applied), needs the accepted authorities for their records and growth, and detains a transaction whose applied authority is the beneficiary; evm2's `execute_prepared` applies the list with its own accounting and offers no seam for those three.
Its first frame takes no nonce from the envelope that matters: an EIP-7702 transaction cannot create.

## Rules for the next rebase

Rebase the series onto the upstream revision chosen for the engine (the node's pin, or upstream `main`), onto a new branch of `megaeth-labs/evm2` ([Moving the pin](#moving-the-pin)).
Textual conflicts are the easy part; these are the checks a clean merge does not make:

- **Budget readers and state spills go through the seam.**
  Read every new `remaining()`, `spend_state` and `try_spend_state` site under `crates/evm2/src/interpreter/instructions` and in `crates/evm2/src/evm/mod.rs`.
  A budget decision (a skip-cold check, a guard, a forward base, a value pushed to the stack) must read `gas_budget` with its `BudgetUse`; a state charge must call `spend_state_reserve_first`, and one an opcode makes for new state `spend_state_with_share_reserve_first` with its legacy-share parameter; a forward must call `spend_reserve_first`.
  A new reader that merges without a conflict still ignores the withheld gas.
  Recount the sites, update the count above, and give a new `BudgetUse` or draw its own engine switch and control.
- **Every give-back and child merge follows the version's rule.**
  Read every `refill_reservoir`, `merge_child_gas`, `rollback_state_gas` and `settle_gas` call under `crates/evm2/src`: an instruction must call `give_back_state_gas` or `merge_returned_gas`, the call opcodes' and `Host::execute_call`'s `merge_call_gas` branches on the flag itself, and the frame exit and the first frame's settlement must branch on `EIP8037_RESERVOIR_REFILLS`; a new call that merges without a conflict credits execution gas under Satin's rule.
- **The call opcodes charge through their own frame body.**
  `load_acc_and_calc_gas_in_frame` restates upstream's `load_acc_and_calc_gas`, which `Host::execute_call` charges through; an upstream change to the host body merges without a conflict and has to be carried into the frame body by hand, and a version rule the series adds to the frame body (a legacy share, a give-back) has to reach the host body too.
  Compare the two after a rebase: `host_execute_call_charges_as_call_opcode` compares them for a stock family only, the two `host_execute_call_` tests of the series under its version rules.
  The engine's own give-backs and its keyless merge go through the same helpers (`ledger::refill_history`, `mega_selfdestruct`, `keyless.rs`).
- **The no-debit halt record stays at the inspected zeroing point.**
  `inspect_step_end` in `crates/evm2/src/interpreter/runtime.rs` zeroes `remaining` at an out-of-gas instruction the inspector steps; the record must be written there, before the zeroing, and any upstream rework of that function has to keep it.
  The failed-charge record must cover every dispatch backend upstream adds.
  Since [#1222](https://github.com/alloy-rs/evm2/pull/1222) the table backends (`match`, `packed`, `unpacked`) run the plain handlers on the inspected path too, so the record their `pre_step` writes serves both paths; `tco` keeps its inspect handlers and its own record; and `inspect_step_end` returns a host a hook took from the frame after the hook ([#1243](https://github.com/alloy-rs/evm2/pull/1243)).
- **Hooks and inspectors that take the host from a frame send uninspected messages.**
  Since [#1243](https://github.com/alloy-rs/evm2/pull/1243) `Interpreter::host`, `memory_host` and `stack_memory_host` lend the host to the hook that calls them, and a message the hook sends through it runs without the inspector; they are no longer `const`.
  The instructions take the host through `InterpreterState::host`, which lends nothing, so an engine instruction must keep doing so.
  `prepare_initial_frame` and the transaction and system-call entry points panic while a frame or an inspector hook runs ([#1220](https://github.com/alloy-rs/evm2/pull/1220), #1243): the engine's system calls run between transactions, and a hook must not start one.
- **Fork tests of the inspected path need a stepping inspector.**
  An inspector chooses the opcodes it steps, and `NoopInspector` steps none: its frames run the plain loop and never reach the zeroing point.
  Use an inspector that steps every opcode, as the gates' frame recorder does.
- **Halted messages reach no hook.**
  A first frame whose runtime gas phase runs out of gas is reported through `Evm::execute_halted_message`, which runs no message hook on either path; keep `halted_messages_run_no_hooks_on_either_path` passing, and decide any new message path upstream adds against it.
- **Every result decided after a message's checkpoint reaches `before_commit`.**
  Read every early return of `execute_call_message`, `execute_create_message` and their helpers in `crates/evm2/src/evm/mod.rs`: one after `self.state.checkpoint()`, other than an answer of the `started` hook (the family's own), must run `hook_before_commit` before its commit or rollback, as the out-of-funds and collision answers do; detention counts a halting unbuilt message's forward as burned only there.
- **Instructions that run a child message are `hooked`.**
  The engine's CALL and CREATE family and its keyless dispatcher are declared with `hooked` in `#[instruction(...)]`; an inspected run panics at the first message otherwise.
- **Every account load of an instruction offers the account-load hook first.**
  Read every `load_account` and `selfdestruct` host call under `crates/evm2/src/interpreter/instructions`: each must call `before_account_load` with its site right before the load, after the instruction's charges before it and before its skip-cold check.
  A new load that merges without a conflict cannot be refused; a charge moved across a load moves the refusal with it, which the `bd` scenarios' gas windows show.
  Give a new site its engine decision in `refuses_load`; the controls `refuse_at_load`, `refusal_gas` and `delegate_refusal` show the rule.
- **Every `EvmTypesHost` impl sets `MessageHooks`**, including the JIT host tests in `crates/jit/runtime/src/evm2_evm.rs`.
  Build the JIT crate after the rebase: the interpreter can build while the runtime tests do not.
- **Every message hook runs while the caller is the running frame, and `before` sees an owned input.**
  A call's input is a range of the caller's memory (#1046), resolved against the running frame (`Evm::message_input`, which panics for a range of another frame's memory), and a kept range reads whatever the caller holds there when it is read.
  So every hook the series adds must run before the callee's frame resolves its input and becomes the running frame, or after it returns: `frame_built` runs before `run_interpreter` resolves the input, and a new hook placed after it would read the callee's memory or panic.
  A hook that gets a `Message` by `&mut` may keep its input, so the path must copy a range before it, as `execute_message_impl` does before `MessageHooks::before`; keep `kept_input::hooks_read_the_callers_bytes_and_before_keeps_them_past_an_overwrite_and_a_growth` passing.
  `RUNS_BEFORE` stays `()`'s alone; keep both `input_copy` tests passing.
  A precompile, and an engine rule that reads a message's input, reads it through `Evm::message_input` (or a running frame's own `input()`), never as owned bytes alone.
- **Compiled code's fixed offsets keep their fields.**
  The JIT addresses `EvmContext` fields by `offset_of!` and reads the remaining gas as the first word of its `gas` field; `GasTracker` and `Gas` are `#[repr(C)]` with `remaining` first.
  A field added to `GasTracker`, `Gas`, `EvmContext`, or to a struct `HostLayout` takes offsets in (`Interpreter`'s message, `Message`, `TxEnv`, `BlockEnv`) must keep those offsets right, and a change of their size or order bumps `ABI_VERSION`.
  `007e747c` must leave `ABI_VERSION` one above upstream's (9 against upstream's 8): when upstream bumps it to the value the series had, as #1030 and #1046 both did, the two bumps merge without a conflict and the series' layout change loses its bump; `4bc0229d`'s assertion does not catch that case, since the size it pins moves with the series.
  Run the JIT crates' tests and the EEST JIT suite with LLVM installed, against upstream's own failures: the interpreter suites cannot see a compiled-code regression.
- **Every `execute_prepared` calls the first-frame hook.**
  Read every `execute_prepared` upstream has (and any new one): each must call `before_initial_frame` after the transaction environment and the pre-execution changes, immediately before `prepare_initial_frame` (EIP-7702's only when its authorization charges were paid), settle the result it returns without a frame, and recompute nothing from the envelope that `PreparedTx` holds (the creation nonce is the prepared state nonce); keep `tests::before_initial_frame` covering every envelope.
  Types 0, 1 and 2 run evm2's `execute_prepared` with `MegaHooks`, so the start record moves with that call.
- **The engine restates EIP-7702's `execute_prepared`.**
  `mega-evm2/src/eip7702.rs` runs its own copy (see Known follow-up for why the hook does not replace it); compare it with upstream's `eip7702::execute_prepared` after a rebase, as a clean merge does not.
  It reads the intrinsic gas, the initial state gas and the floor from what `adjust_intrinsic_gas` recorded (`PreparedTx` cannot be read outside evm2) and the nonce from the envelope, which only a creation would use and an EIP-7702 transaction cannot make; check that both still hold.
  Upstream's copy records the authorization refund for inspectors' refund counter (#878, `set_pre_execution_refund`, crate-private); under EIP-2780 that refund is zero, so the engine's copy has none to record.
- **The engine restates op-evm2's deposit execution.**
  `execute_deposit_inner` (`mega-evm2/src/tx.rs`) is its own copy of op-evm2's `execute_deposit_tx` around evm2's `prepare_initial_frame` and `execute_initial_frame`, adding the created caller's state gas, the first frame's start, the creation from a sender whose nonce cannot be bumped and the out-of-funds failure; it runs no `execute_prepared`, so the first-frame hook does not reach it.
  After a rebase, compare it with those functions and with `execute_deposit_tx`, and check that the creation nonce still comes from `PreparedDeposit` (the state nonce).
- **The engine restates `create_with`'s steps for a CREATE2 short of its salt.**
  `create2_short_of_salt` (`mega-evm2/src/lib.rs`) makes the steps evm2's `create_with` makes before it pops the salt, in Satin's order (`SATIN-SIZE-005`); compare it with `create_with` after a rebase, as a clean merge does not, and keep `diff/tests/create2_salt_order.rs` and the `fxk` fuzz batch passing.
  If upstream ever pops the salt after the charges, the engine's copy can go.
- **Every precompile provider that wraps another delegates `warm_addresses`.**
  A moved precompile's address stays warm (upstream #1068), and a wrapper that falls back to the trait's default warms the moved addresses instead; `OpPrecompiles` delegates it (`moved_precompiles_keep_their_warm_addresses`).
- **Every step tracer enters a child after any step that starts it.**
  A new step tracer that matches a child only after a call or create opcode leaves out the steps of the engine's keyless creation; extend `c63b7dbf` to it, as to the raw struct logger.
- **Upstream defaults reach Satin's version without a conflict.**
  `satin_version` starts from `Version::new`; compare `Version`'s defaults after a rebase, and set any the Satin specification fixes, as the frame memory limit ([Frame memory limit](#frame-memory-limit)).
- **The build commit follows the toolchain.**
  `ab1ca9da` lowers `rust-version` and enables `drop_guard`; a new upstream use of an API stabilized after the engine's nightly needs its feature there, and the commit goes when the engine's toolchain reaches 1.100.
- **Every step cost leaves the spilled state gas out.**
  The tracing inspector, the JavaScript tracer and the opcode gas inspector measure a step by `remaining_excluding_state_spill()`, and the opcode gas inspector nets a child of its spent gas less its spill (`ba1fb928`); a new step-cost reading of `remaining()` or `spent()` that merges without a conflict counts the spill again on that path.
  Keep `parity::state_gas_cost`, `custom_call` and the engine's inspector tests passing, and re-bless the engine's golden traces only for a reviewed change.
- **The fork's own tests need a larger stack in a debug build.**
  Upstream's `parity::failed_frames_use_parity_labels` overflows the default 2 MiB test thread on aarch64, at upstream's base as on the series; run the fork's tests with `RUST_MIN_STACK=16777216`, on a toolchain the workspace's `rust-version` accepts.
- **Run the negative controls, not only the gates.**
  A fix the new upstream code no longer reaches shows up as a missed control while every gate still passes; `diff/scripts/ci-local.sh` runs the sample controls, `controls.sh full` the rest.

## Moving the pin

CI checks the pin out from `EVM2_FORK_REPO` by hash (`scripts/fetch-evm2-fork.sh`), without credentials.
Keep the fork repository public.
Never force-push: every earlier pin must stay fetchable.
`megaeth-labs/evm2` refuses force pushes, and its `main` takes changes only through a reviewed pull request.
Each sync with upstream gets one tracking issue, opened from the [upstream-sync template](https://github.com/megaeth-labs/evm2/blob/main/.github/ISSUE_TEMPLATE/upstream-sync.md), which has the full checklist.
The steps are:

1. Create a new branch of `megaeth-labs/evm2` at the target upstream commit.
   Do not build it on `RealiCZ/evm2`.
2. Regenerate the repository commit on that base: it sets the code owners, removes upstream's CI and automation (including any workflow upstream added since), keeps the fork's own workflow and its scripts (`.github/workflows/fork.yml`, `.github/fork/`), and adds the README notice and the issue template.
3. Re-apply the series on top.
4. Merge `main` into the branch with `-s ours`.
5. Open a reviewed pull request into `main`, with its fork CI green ([The fork's CI](#the-forks-ci)), and merge it with a merge commit.
   Never squash or rebase it: that would leave the new pin outside `main`.
6. Set `EVM2_FORK_REV` to a commit reachable from `main`.
   Branches other than `main` can be deleted, so a pin that only a branch contains can stop being fetchable.

Push the new commit to `megaeth-labs/evm2` before setting `EVM2_FORK_REV`; a pin that was never pushed fails the step "Check out the evm2 fork at its pin".
Pull requests to upstream still come from [`RealiCZ/evm2`](https://github.com/RealiCZ/evm2), a GitHub fork of alloy-rs/evm2; `megaeth-labs/evm2` is not a GitHub fork, so it cannot open one.
That repository also keeps this series' branch and the earlier series' branches, which earlier pins of this repository name.
Local builds use the checkout next to this repository (`../evm2` from the repository root).

## The fork's CI

`megaeth-labs/evm2` runs one workflow of its own, [`.github/workflows/fork.yml`](https://github.com/megaeth-labs/evm2/blob/main/.github/workflows/fork.yml), on every pull request, on pushes to `main` and by hand.
Upstream's workflows are not carried: they need upstream's runners and vendored actions.
Its jobs run on GitHub-hosted `ubuntu-24.04` runners:

- **fork / fmt, clippy, docs** and **fork / nextest** are the fork's own checks (`.github/fork/checks.sh`), on this workspace's toolchain and with LLVM 23 for the JIT crates.
  They run fmt, clippy on every crate, feature and target with warnings denied, the docs with rustdoc warnings denied except `redundant_explicit_links`, and nextest on every crate with every feature on a 16 MiB test stack.
- **engine / ci-local** and **engine / Mega EEST** run this workspace's `diff/scripts/ci-local.sh` and `scripts/mega-eest-gate.sh` against the pull request's fork code (`.github/fork/engine.sh`).
  They check out this repository's engine branch of the day next to the fork, where `../../evm2` finds it: the `engine-ref` input of a manual run, else the fork's repository variable `ENGINE_REF`, else `cz/feat/satin-evm2`.
  Setting that variable (repository admin) moves every run to another engine branch without a pull request.
  So a fork change that alters Satin fails its own pull request, before it merges, instead of the next pin move.
- **fork CI** passes when the four jobs pass: the one check to require on the fork's `main`, if it requires one.

The engine jobs build with `--locked`.
When `Cargo.lock` here does not match the fork's crates, as on a sync that moves their versions, they fail at once and name the cause instead of relocking.
A sync's pull request runs them by hand with `engine-ref` set to the engine branch that moves the pin.
Keep `FORK_TOOLCHAIN` in `fork.yml` equal to `rust-toolchain.toml`'s channel here, and change the names or arguments of `ci-local.sh` and `mega-eest-gate.sh` together with the fork's workflow.
