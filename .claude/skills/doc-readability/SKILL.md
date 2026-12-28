---
name: doc-readability
description: Evaluates documentation readability, structure, and formatting in docs/mega-evme/. Use when reviewing doc quality, auditing formatting compliance, checking a page before publishing, or running a readability audit across local mega-evme documentation.
---

# Documentation Readability Evaluation

Evaluate readability and reference-doc compliance for: $ARGUMENTS

Parse the arguments to determine scope.
Accepted inputs:

- A single page path (e.g., `docs/mega-evme/commands/run.md`): evaluate that page.
- A directory (e.g., `docs/mega-evme/commands/`): evaluate all pages in that directory.
- `all`: evaluate every page listed in `docs/mega-evme/SUMMARY.md`.

Default (no arguments): evaluate all pages.

Note: The canonical protocol specification lives in the separate repository `megaeth-labs/specification` (published at [docs.megaeth.com/spec](https://docs.megaeth.com/spec/)).
This skill evaluates the local `docs/mega-evme/` reference documentation in this repository.

## Setup

Before evaluating any page:

1. Read `AGENTS.md` (Documentation Conventions and Markdown formatting rules, including one sentence per line and Prettier formatting).
2. Read `docs/mega-evme/SUMMARY.md` for the local `mega-evme` page inventory.

Pages under `docs/mega-evme/` follow CLI reference-doc conventions rather than formal protocol-specification conventions.
They do not require `spec` frontmatter fields, RFC 2119 normative keywords, or Specification/Constants/Spec History sections.

## Evaluation Checklist

### 1. Structural Lint

- [ ] **Frontmatter**: YAML frontmatter present with a `description` field.
- [ ] **Heading hierarchy**: Exactly one H1 (`#`). Sections use H2 (`##`), subsections H3 (`###`). No heading level skips.
- [ ] **One sentence per line**: Each sentence on its own line for diff readability. Flag paragraphs where multiple sentences share a line.
- [ ] **Page in SUMMARY.md**: The page appears in `docs/mega-evme/SUMMARY.md`. Flag orphaned pages.

### 2. Reference-Doc Structure

- [ ] **Clear opening summary**: The page opens with a concise summary of what the command, configuration area, or tracer does.
- [ ] **Command pages (`commands/*.md`)**: Cover usage/syntax, flags and options, defaults, and runnable examples.
- [ ] **Configuration and tracing pages (`configuration/*.md`, `tracing/*.md`)**: Explain available options, defaults, output formats, and practical examples.

### 3. Clarity and Tone

- [ ] **Direct technical prose**: Explanations are concise, unambiguous, and suited to CLI reference documentation.
- [ ] **Consistent terminology**: MegaETH terms (spec names, SALT buckets, compute gas, storage gas, gas detention) are used consistently across pages.
- [ ] **No unexplained jargon or stale framing**: Options and behaviors are explained clearly without assuming knowledge of removed local spec pages.

### 4. Examples and Options

- [ ] **Valid CLI examples**: Code examples use real `mega-evme` subcommands, flags, and realistic arguments.
- [ ] **Complete option tables**: Flag and option rows include name, description, and default value (or explicit "None" / "N/A") where applicable.
- [ ] **Fenced code block languages**: Code blocks specify a language tag (e.g., `bash`, `json`, `text`).

### 5. Cross-Linking

- [ ] **Valid internal links**: Relative links resolve to existing files under `docs/mega-evme/`.
- [ ] **Anchor targets are headings**: Any `#fragment` link target is a markdown heading, not bold text.
- [ ] **External spec links**: References to the MegaETH protocol specification point to `https://docs.megaeth.com/spec/` (not removed local spec paths).

### 6. Formatting

- [ ] **Tables for structured data**: Commands, flags, options, and output fields use markdown tables.
- [ ] **Unambiguous table values**: Use "Unlimited", "None", or "N/A" instead of bare dashes.
- [ ] **Hint blocks**: GitBook hint blocks (`{% hint style="info" %}`, `{% hint style="warning" %}`) are used sparingly and appropriately.
- [ ] **Prettier-compatible formatting**: Markdown formatting conforms to the repository's Prettier checks.

## Output Format

```markdown
## Readability

**Scope**: {what was evaluated}
**Pages evaluated**: {count}

### Summary

| Result         | Count |
| -------------- | ----- |
| Pass           | N     |
| Fail           | N     |
| Total findings | N     |

### Per-Category Results

For each page, report pass/fail per checklist category.
Categories with no findings still appear as "Pass": do not silently omit them.

| Category                | Result      | Findings |
| ----------------------- | ----------- | -------- |
| Structural Lint         | Pass / Fail | N        |
| Reference-Doc Structure | Pass / Fail | N        |
| Clarity and Tone        | Pass / Fail | N        |
| Examples and Options    | Pass / Fail | N        |
| Cross-Linking           | Pass / Fail | N        |
| Formatting              | Pass / Fail | N        |

### Findings

#### R-001: {short description}

- **Severity**: Blocker | Major | Minor
- **Page**: {path}
- **Rule**: {which check failed}
- **Evidence**: {excerpt or description}
- **Suggested fix**: {concrete edit}

#### R-002: ...
```

**Severity definitions**:

- **Blocker**: Broken internal links, links to removed local spec paths, or contradictory/unusable CLI examples.
- **Major**: Missing frontmatter, heading hierarchy violations, orphaned page missing from `docs/mega-evme/SUMMARY.md`, or missing required sections on command/configuration pages.
- **Minor**: Multi-sentence lines, missing code block language tags, bare dashes in tables, or minor formatting drift.

## Rules

- Evaluate against `docs/mega-evme/` reference-doc conventions and `AGENTS.md` formatting rules. Do not invent arbitrary style rules.
- When a page has zero findings, still count it as "Pass" in the summary.
- Sort findings by severity (Blocker first), then by page.
- Do NOT fix the issues yourself unless the user explicitly asks. This skill produces a report, not edits.
- If a finding is ambiguous (could be intentional), note it as Minor with "Review: may be intentional".
