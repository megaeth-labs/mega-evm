# AGENTS.md (next/)

Rules for agents working in the `next/` workspace.
They live here: the repository-root agent files cover the frozen main line and are not edited for `next/`.

## Architecture lints

`deslop-please` checks the workspace for module cycles, tangles, field leaks, shallow modules, wide directories and long files.

- **Scope.** The lints run on the `next/` workspace only.
  They never run on the evm2 fork or on the repository's `crates/`; do not add a baseline or a gate there.
- **Baseline.** `next/.deslop-please.allow` lists every finding accepted so far.
  CI fails on a finding it does not list; a listed finding that no longer occurs only prints a note.

## The baseline is adjudicated

Entries in `.deslop-please.allow` are adjudicated design decisions, not debt to "fix" to shrink the file.
The tool's own header calls them debt; in this workspace each was reviewed against the source and accepted.
Do not restructure code to remove an entry unless that change is the task.
The main ones:

- **`Lite`'s all-pub ledger.**
  `Lite` (`mega-evm2/src/ledger.rs`) is the engine state in `Evm::ext_mut`, one value per EVM, cleared per transaction.
  The mechanism modules (`tx`, `block`, `detention`, `intercept`, `eip7702`, `keyless`, `satin_ext`, ...) read and write its fields directly.
  Its field-leak entries are that design, not missing encapsulation.
- **The flat module star around the ledger.**
  The module cycle across `mega_evm2`'s flat modules mirrors the engine's layout.
  Its edges are often a single item: `block` uses `tx` only for `ORACLE`.
- **The evm2 type-selector tangle.**
  `MegaTypes`, `MegaConfig`, `MegaSelector`, the opcode tables and the instructions and hooks they install know each other, as evm2's type-family wiring requires.
- **Wide directories** (`mega-evm2/src/`, `mega-evm2/tests/`, `diff/shared/src/`) are the layout convention.

A few entries are small fixable moves (one accessor or one moved item each).
They stay listed until a change fixes them; that change then tightens the file.

## Delivery self-check

Before delivering a change to `next/`, run `bash next/scripts/deslop-check.sh` from the repository root.
It must pass with no new finding.
A new finding is either fixed, or added to the baseline only with the maintainer's sign-off in review.
Never add an entry just to make the check pass.

When reading a new finding:

- Entries are a lint plus symbol paths, with no file names or line numbers: moving code does not change them, a rename does.
- The diagnostic shows the first sites or cycle edges with `file:line`, then counts the rest.
- A field leak also counts a read through a getter that returns the field itself (`&self.field`).

## Re-baselining

Re-baseline from `next/` with `deslop-please --update-allow .deslop-please.allow`:

- after structural merges (moved or renamed modules, a fork move), so the file matches the merged tree;
- when an entry is fixed, to tighten the file.

Commit the file exactly as the tool writes it: no hand edits, no reordering, no comments.
Review its diff: a removed entry is a fix, an added entry needs the sign-off above.

## Tool pin and configuration

- The tool is pinned at 0.1.6.
  Another version may change the finding set; an upgrade is a change of its own, with a re-baseline.
- Run it with the same invocation as CI: through `next/scripts/deslop-check.sh`, which holds it, on the default workspace configuration.
  Pass no `--features`, `--all-features`, `--no-default-features` or `--target`: feature unification changes the finding set.
  By default the `diff` member turns on `mega-evm2`'s `compare` feature, whose code has entries of its own.
- The tool reads the index that `rust-analyzer scip` writes, so `rust-analyzer` must be on `PATH`: the rustup component of the toolchain `next/rust-toolchain.toml` pins.
- Indexing also needs the evm2 fork checked out where `next/Cargo.toml` expects it, at the revision `next/evm2-fork.env` pins.
