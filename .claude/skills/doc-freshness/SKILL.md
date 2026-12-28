---
name: doc-freshness
description: Detects recent code changes in mega-evm that are not yet reflected in docs/mega-evme/ or agent files. Use when checking for documentation gaps, auditing doc coverage after a release, looking for undocumented changes, or running a periodic doc sweep.
---

# Documentation Freshness Check

Check for undocumented code changes in this repository: $ARGUMENTS

Parse the arguments to determine the time window.
Accepted inputs:

- A duration (e.g., `7d`, `14d`, `30d`) — check merged PRs in that window.
- A date (e.g., `2025-03-01`) — check merged PRs since that date.
- A git ref or tag (e.g., `v0.5.0`) — check merged PRs since that ref.

Default (no arguments): last 14 days.

## What Is Doc-Worthy

A change is doc-worthy if it affects behavior documented in local `docs/mega-evme/` pages or described in repository agent files (`AGENTS.md`, `CLAUDE.md`, `bin/mega-evme/AGENTS.md`, `REVIEW.md`, `.claude/skills/*/SKILL.md`).
The canonical protocol specification lives in the separate repository `megaeth-labs/specification` (published at [docs.megaeth.com/spec](https://docs.megaeth.com/spec/)); protocol-level changes should also be flagged for external spec follow-up when applicable.

**Always doc-worthy** (auto-include):

- New or modified gas constants or limits
- New or modified system contract (address, interface, behavior)
- New spec or hardfork introduction
- Opcode behavior changes
- Resource limit changes (compute gas, data size, KV updates, state growth)
- Gas detention rule changes
- Precompile behavior changes
- SELFDESTRUCT semantics changes
- New or modified mega-evme CLI commands, subcommands, or flags
- Changes to mega-evme tracing, state management, or replay behavior

**Usually doc-worthy** (include if impact is significant):

- New external environment dependencies
- Changes to block execution logic
- Changes to gas forwarding or call frame semantics

**Internal-only** (exclude):

- Pure refactoring with no behavioral change
- Test-only changes
- CI/CD pipeline changes
- Dependency bumps (unless they change behavior)
- Build system changes
- Benchmark changes

When uncertain, include the PR as "Possibly doc-worthy" with a note on why it's ambiguous.

## Code-to-Doc Mapping

| Code path                                                               | Affected doc pages                                                                                        |
| ----------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| `bin/mega-evme/src/cmd.rs`                                              | `docs/mega-evme/overview.md`                                                                              |
| `bin/mega-evme/src/run/`                                                | `docs/mega-evme/commands/run.md`                                                                          |
| `bin/mega-evme/src/tx/`                                                 | `docs/mega-evme/commands/tx.md`, `docs/mega-evme/transaction-types.md`                                    |
| `bin/mega-evme/src/replay/`                                             | `docs/mega-evme/commands/replay.md`                                                                       |
| `bin/mega-evme/src/cache/`                                              | `docs/mega-evme/commands/cache.md`                                                                        |
| `bin/mega-evme/src/common/`                                             | `docs/mega-evme/configuration/*.md`, `docs/mega-evme/tracing/*.md`, `docs/mega-evme/transaction-types.md` |
| `crates/mega-evm/src/evm/spec.rs`, `crates/mega-hardforks/src/chain.rs` | `docs/mega-evme/configuration/chain-and-spec.md`                                                          |
| `crates/mega-evm/src/external/salt.rs`                                  | `docs/mega-evme/configuration/salt-buckets.md`                                                            |

Protocol-level changes in `crates/mega-evm/src/`, `crates/mega-hardforks/src/`, `crates/mega-executor/src/`, and `crates/system-contracts/contracts/` are specified in `megaeth-labs/specification` rather than in this repository.
For those changes, check the Agent and Skill Files table below for local impact and note any external spec follow-up in the report.

### Agent and Skill Files

Code changes can also make agent instruction files stale.
These files contain code paths, constant names, system contract tables, and spec references that must stay in sync with the implementation.

| Code path                                                                       | Affected agent files                                                                                                          |
| ------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| `crates/mega-evm/src/evm/spec.rs`                                               | `AGENTS.md` (spec progression list, unstable spec marker), `CLAUDE.md`                                                        |
| `crates/mega-hardforks/src/hardfork.rs`, `crates/mega-executor/src/evm/spec.rs` | `AGENTS.md` (hardfork-to-spec mapping)                                                                                        |
| `crates/mega-evm/src/` (new/renamed modules)                                    | `AGENTS.md` (Core Source Layout section)                                                                                      |
| `crates/system-contracts/contracts/` (new contract)                             | `AGENTS.md` (System Contracts table)                                                                                          |
| `crates/mega-evm/src/constants.rs`                                              | `AGENTS.md` (Key Concepts sections referencing constant names)                                                                |
| `crates/mega-evm/src/system/`                                                   | `AGENTS.md`, `.claude/skills/doc-impact-check/SKILL.md`, `.claude/skills/doc-freshness/SKILL.md` (code-to-doc mapping tables) |
| `crates/mega-evm/src/limit/` (new tracker)                                      | `AGENTS.md` (Multidimensional Resource Limits section)                                                                        |
| `bin/mega-evme/src/` (new/renamed modules)                                      | `bin/mega-evme/AGENTS.md` (STRUCTURE section)                                                                                 |
| `docs/mega-evme/` (new pages added to `docs/mega-evme/SUMMARY.md`)              | `.claude/skills/doc-impact-check/SKILL.md`, `.claude/skills/doc-freshness/SKILL.md` (mapping tables need new entries)         |

## Workflow

### Phase 1: Collect Recent Changes

Collect merged PRs in the time window:

```bash
gh pr list --repo megaeth-labs/mega-evm --state merged --search "merged:>={since_date}" --json number,title,url,mergedAt,labels,body --limit 100
```

If `gh` is not available, fall back to local git log:

```bash
git log --oneline --since="{since_date}" --merges -- .
```

For each PR, record:

- PR number and title
- Merge date
- Labels (if any)
- A one-line summary of what changed

### Phase 2: Triage

Classify each PR as **doc-worthy** or **internal-only** using the criteria above.
Check PR titles AND bodies — some PRs have uninformative titles but detailed bodies.
When a PR touches both doc-worthy and internal code, classify based on the doc-worthy parts.

### Phase 3: Coverage Search

For each doc-worthy change:

1. Use the code-to-doc mapping to identify target pages, including agent/skill files.
2. Search `docs/mega-evme/` and agent files (`AGENTS.md`, `CLAUDE.md`, `bin/mega-evme/AGENTS.md`, `REVIEW.md`, `.claude/skills/`) for existing coverage of the feature/constant/behavior.
3. Read the target page(s) and agent file(s) to check if the change is reflected.

Classify coverage:

- **Covered**: The change is already documented accurately.
- **Partially covered**: The feature is mentioned but the specific change is not reflected (e.g., old values, missing new parameters).
- **Not covered**: No mention found in any documentation page.

For each gap, also check whether agent files (`AGENTS.md`, `CLAUDE.md`, `.claude/skills/*/SKILL.md`) reference the affected area and need updating.
Record this in the "Agent file impact" field of the gap finding.

### Phase 4: Prioritize Gaps

| Priority | Criteria                                                                                                                           |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| **P0**   | Incorrect values live in local docs or agent files, security-relevant gaps, or a new spec missing from `AGENTS.md` / CLI spec docs |
| **P1**   | New behavioral change that implementers need to know about                                                                         |
| **P2**   | Minor parameter change, non-breaking addition, or enhancement to existing feature                                                  |

### Phase 5: Report

```markdown
## Freshness

**Time window**: {since} to {now}
**PRs reviewed**: {total count}
**Doc-worthy changes**: {count}
**Coverage gaps found**: {count}

### Gaps (ordered by priority)

#### F-001: {short description}

- **Priority**: P0 | P1 | P2
- **Source**: PR #{number} — {title} ({url})
- **Merged**: {date}
- **What changed**: {description of the behavioral change}
- **Coverage**: Not covered | Partially covered
- **Target page**: {doc page path that needs updating}
- **Agent file impact**: {agent files affected, e.g., "AGENTS.md (system contract table)" or "None"}
- **What needs updating**: {specific content that needs to change}

#### F-002: ...

### Covered Changes

<details>
<summary>N changes already documented</summary>

| #   | PR        | Change    | Documented in |
| --- | --------- | --------- | ------------- |
| 1   | #{number} | {summary} | `{doc page}`  |

</details>

### Internal-Only Changes

<details>
<summary>N internal changes excluded</summary>

| #   | PR                  | Why excluded |
| --- | ------------------- | ------------ |
| 1   | #{number} — {title} | {reason}     |

</details>
```

## Rules

- Always check PR titles AND bodies when triaging.
- If the time window returns more than 100 PRs, note this and suggest narrowing the window.
- Do NOT create or edit documentation pages. This skill produces a gap report only.
- When suggesting target pages, prefer updating existing pages over creating new ones.
- Include the PR URL for every finding so the reader can review the actual change.
