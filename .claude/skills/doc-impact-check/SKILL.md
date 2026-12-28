---
name: doc-impact-check
description: Analyzes a PR diff to determine if local documentation under docs/mega-evme/ or agent files need updating. Use when a PR modifies mega-evme CLI behavior, EVM specs, gas constants, system contracts, resource limits, or crate structure in mega-evm source code.
---

# PR Documentation Impact Check

Analyze the current PR diff to determine whether local documentation under `docs/mega-evme/` or agent files need updating.

## Context

This skill runs in CI on pull requests that modify source code under `crates/mega-evm/src/`, `crates/mega-hardforks/src/`, `crates/mega-executor/src/`, `crates/system-contracts/`, or `bin/mega-evme/src/`.
It checks whether the code changes affect documented `mega-evme` behavior or repository agent guidance, and whether the PR already includes corresponding updates.

Local documentation in `docs/mega-evme/` covers the `mega-evme` CLI tool.
The canonical protocol specification lives in the separate repository `megaeth-labs/specification` (published at [docs.megaeth.com/spec](https://docs.megaeth.com/spec/)); when a PR changes protocol-level EVM behavior, note that a follow-up update in `megaeth-labs/specification` may also be needed.

## Code-to-Doc Mapping

Use this mapping to identify which local `docs/mega-evme/` pages are potentially affected by code changes.

| Code path                                                               | What changes here                                   | Affected doc pages                                                                                        |
| ----------------------------------------------------------------------- | --------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| `bin/mega-evme/src/cmd.rs`                                              | CLI command dispatch, top-level commands            | `docs/mega-evme/overview.md`                                                                              |
| `bin/mega-evme/src/run/`                                                | Bytecode execution command                          | `docs/mega-evme/commands/run.md`                                                                          |
| `bin/mega-evme/src/tx/`                                                 | Transaction execution command                       | `docs/mega-evme/commands/tx.md`, `docs/mega-evme/transaction-types.md`                                    |
| `bin/mega-evme/src/replay/`                                             | Historical transaction replay                       | `docs/mega-evme/commands/replay.md`                                                                       |
| `bin/mega-evme/src/cache/`                                              | Offline RPC cache utilities                         | `docs/mega-evme/commands/cache.md`                                                                        |
| `bin/mega-evme/src/common/`                                             | Shared CLI args, state loading, tracing, tx parsing | `docs/mega-evme/configuration/*.md`, `docs/mega-evme/tracing/*.md`, `docs/mega-evme/transaction-types.md` |
| `crates/mega-evm/src/evm/spec.rs`, `crates/mega-hardforks/src/chain.rs` | Spec definitions, hardfork schedules exposed in CLI | `docs/mega-evme/configuration/chain-and-spec.md`                                                          |
| `crates/mega-evm/src/external/salt.rs`                                  | SALT bucket parameters exposed in CLI               | `docs/mega-evme/configuration/salt-buckets.md`                                                            |

Protocol-level behavioral changes in `crates/mega-evm/src/`, `crates/mega-hardforks/src/`, `crates/mega-executor/src/`, and `crates/system-contracts/contracts/` are specified in `megaeth-labs/specification` rather than in this repository.
When a PR changes protocol semantics, constants, system contracts, or introduces a new spec, flag any needed external spec follow-up separately in the report.

### Agent and Skill Files

Code changes can also make agent instruction files stale.
These files contain code paths, constant names, system contract tables, and spec references that must stay in sync with the implementation.

| Code path                                                                       | Affected agent files                                                                                                                                        |
| ------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/mega-evm/src/evm/spec.rs`                                               | `AGENTS.md` (spec progression list, unstable spec marker), `CLAUDE.md` (same content)                                                                       |
| `crates/mega-hardforks/src/hardfork.rs`, `crates/mega-executor/src/evm/spec.rs` | `AGENTS.md` (hardfork-to-spec mapping)                                                                                                                      |
| `crates/mega-evm/src/` (new/renamed modules)                                    | `AGENTS.md` (Core Source Layout section)                                                                                                                    |
| `crates/system-contracts/contracts/` (new contract)                             | `AGENTS.md` (System Contracts table)                                                                                                                        |
| `crates/mega-evm/src/constants.rs`                                              | `AGENTS.md` (Key Concepts sections referencing constant names)                                                                                              |
| `crates/mega-evm/src/system/`                                                   | `AGENTS.md` (System Contracts section), `.claude/skills/doc-impact-check/SKILL.md` and `.claude/skills/doc-freshness/SKILL.md` (code-to-doc mapping tables) |
| `crates/mega-evm/src/limit/` (new tracker)                                      | `AGENTS.md` (Multidimensional Resource Limits section)                                                                                                      |
| `bin/mega-evme/src/` (new/renamed modules)                                      | `bin/mega-evme/AGENTS.md` (STRUCTURE section)                                                                                                               |
| `docs/mega-evme/` (new pages added to `docs/mega-evme/SUMMARY.md`)              | `.claude/skills/doc-impact-check/SKILL.md` and `.claude/skills/doc-freshness/SKILL.md` (code-to-doc mapping tables need new entries)                        |

## Workflow

### Phase 1: Read the Diff

```bash
gh pr diff $PR_NUMBER
```

Identify all changed files and classify each as:

- **Behavioral code change**: Modifies EVM semantics, gas costs, resource limits, system contract logic, spec definitions.
- **Test-only change**: Only adds/modifies tests. No doc impact.
- **Refactoring**: Restructures code without changing behavior. No doc impact.
- **Doc change**: Already modifies files under `docs/`. Note which pages are updated.

Focus on behavioral code changes only.

### Phase 2: Map Changes to Doc Pages

For each behavioral code change:

1. Use the code-to-doc mapping table above to identify potentially affected pages.
2. Also check the agent file mapping table — code changes may affect `AGENTS.md`, `CLAUDE.md`, or skill files.
3. Read the affected source code to understand _what_ changed (new constant value? new spec gate? new opcode behavior?).
4. Read the potentially affected doc and agent files to check if the current content matches the new behavior.

### Phase 3: Check for Existing Doc Updates

Check if the PR already includes changes to the affected doc pages:

- If the PR updates the relevant doc pages, verify the updates are consistent with the code changes.
- If the PR does NOT update the relevant doc pages, flag them.

### Phase 4: Report

Post a single PR comment with findings.

**If doc or agent file updates are needed:**

```markdown
## Documentation Impact

This PR modifies behavior that is documented in `docs/mega-evme/` or referenced in agent files. The following files may need updating:

### Local Documentation (`docs/mega-evme/`)

| Doc page                                         | Reason                                      |
| ------------------------------------------------ | ------------------------------------------- |
| `docs/mega-evme/commands/run.md`                 | {what changed and why the page is affected} |
| `docs/mega-evme/configuration/chain-and-spec.md` | {what changed and why the page is affected} |

### Agent / Skill Files

| File        | Reason                                                                              |
| ----------- | ----------------------------------------------------------------------------------- |
| `AGENTS.md` | {e.g., spec progression list needs new spec, system contract table needs new entry} |

{If the PR changes protocol-level EVM behavior or introduces a new spec}:

### External Specification Follow-up

This PR also changes protocol-level behavior documented in `megaeth-labs/specification` (published at [docs.megaeth.com/spec](https://docs.megaeth.com/spec/)): {specific spec area or new upgrade page needed under `specs/upgrades/`}.

These updates can be included in this PR (for local files) or in a follow-up.
```

**If no doc updates are needed:**

Do NOT post a comment.
Only comment when there is an actionable finding.

**If the PR already includes correct doc updates:**

Do NOT post a comment.
The PR review job handles general review.

## Rules

- Only flag genuine behavioral changes that affect documented behavior.
  Do NOT flag refactorings, test additions, or internal restructuring.
- Be specific about _what_ in the docs needs updating.
  "This page may need updating" is not actionable.
  "`--spec` now accepts `REX7`: update the spec table in `docs/mega-evme/configuration/chain-and-spec.md` and the spec progression list in `AGENTS.md`" is actionable.
- Respect the spec's backward compatibility rule: if the change introduces a new spec, note that `AGENTS.md` and `docs/mega-evme/configuration/chain-and-spec.md` need local updates and that a new upgrade page is needed in `megaeth-labs/specification`.
- Do NOT edit documentation yourself. This skill produces a comment, not edits.
- Do NOT duplicate the work of the `pr-review` job. Focus exclusively on doc impact.
- If uncertain whether a change is behavioral, err on the side of flagging it — a false positive is better than a missed doc gap.
