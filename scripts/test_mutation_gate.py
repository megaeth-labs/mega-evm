#!/usr/bin/env python3
"""Tests for scripts/mutation_gate.py, run through its command line (and its
`verdict` helper directly).

    python3 scripts/test_mutation_gate.py
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

GATE = Path(__file__).resolve().with_name("mutation_gate.py")
_spec = importlib.util.spec_from_file_location("mutation_gate", GATE)
mutation_gate = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mutation_gate)

CAUGHT = "crates/mega-evm/src/a.rs:1:1: replace f -> bool with true"
MISSED = "crates/mega-evm/src/a.rs:2:1: replace g -> bool with false"
UNVIABLE = "crates/mega-evm/src/a.rs:3:1: replace h -> Foo with Default::default()"


def gate(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, str(GATE), *args], capture_output=True, text=True)


def line_entry(file: str, line: int | None, column: int | None, mutant: str) -> str:
    """One `kind = "line"` suppression; None leaves the anchor field out."""
    out = f'[[suppress]]\nkind = "line"\nfile = "{file}"\n'
    out += f"line = {line}\n" if line is not None else ""
    out += f"column = {column}\n" if column is not None else ""
    return out + f'mutant = "{mutant}"\n'


A_RS = "crates/mega-evm/src/a.rs"
MISSED_TEXT = "replace g -> bool with false"


class GateTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.results = self.tmp / "mutants.out"
        self.status = self.tmp / "status"
        self.comment = self.tmp / "comment.md"

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write_run(self, planned: int, **lists: list[str]) -> None:
        """Lay out a cargo-mutants output directory with `planned` mutants in its plan."""
        self.results.mkdir()
        (self.results / "mutants.json").write_text(json.dumps([{"name": i} for i in range(planned)]))
        for name in ("caught", "missed", "timeout", "unviable"):
            lines = lists.get(name, [])
            (self.results / f"{name}.txt").write_text("".join(f"{m}\n" for m in lines))

    def write_status(self, status: str, expected: str, outcomes: str) -> None:
        self.status.write_text(
            f"MUTANTS-STATUS status={status} expected={expected} outcomes={outcomes}\n")

    def report(self, *extra: str) -> subprocess.CompletedProcess:
        return gate("report", "--results", str(self.results), "--comment", str(self.comment), *extra)

    # ---- progress ----

    def test_progress_before_any_output(self) -> None:
        out = gate("progress", "--results", str(self.results))
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(out.stdout.strip(), "expected=unknown outcomes=0")

    def test_progress_counts_plan_and_outcomes(self) -> None:
        self.write_run(5, caught=[CAUGHT], missed=[MISSED], unviable=[UNVIABLE])
        out = gate("progress", "--results", str(self.results))
        self.assertEqual(out.stdout.strip(), "expected=5 outcomes=3")

    # ---- report without --status (unchanged behaviour) ----

    def test_absent_results_pass_without_status(self) -> None:
        out = self.report()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("nothing was mutated", out.stdout)

    def test_survivor_fails(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        self.assertEqual(self.report().returncode, 1)

    def suppressions(self, *entries: str) -> str:
        supp = self.tmp / "suppressions.toml"
        supp.write_text("\n".join(entries))
        return str(supp)

    def test_suppressed_survivor_passes(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        supp = self.suppressions(line_entry(A_RS, 2, 1, MISSED_TEXT))
        out = self.report("--suppressions", supp)
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("suppressed (equivalent/dead-code): 1", out.stdout)

    # ---- line suppressions are anchored to file:line:col and text ----

    def test_anchored_suppression_leaves_the_same_text_elsewhere_gated(self) -> None:
        # A new `&&` added to a function with a suppressed `&&` mutant: same text,
        # another column. Only the reviewed mutant is suppressed.
        added = f"{A_RS}:7:30: {MISSED_TEXT}"
        self.write_run(3, caught=[CAUGHT], missed=[MISSED, added])
        out = self.report("--suppressions", self.suppressions(line_entry(A_RS, 2, 1, MISSED_TEXT)))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("survived (real gaps): **1**", out.stdout)
        self.assertIn(f"`{added}`", out.stdout)
        self.assertNotIn(f"`{MISSED}`", out.stdout)

    def test_moved_line_is_gated_again(self) -> None:
        # The code above the reviewed mutant moved it to line 3: fail closed.
        moved = f"{A_RS}:3:1: {MISSED_TEXT}"
        self.write_run(2, caught=[CAUGHT], missed=[moved])
        out = self.report("--suppressions", self.suppressions(line_entry(A_RS, 2, 1, MISSED_TEXT)))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn(f"`{moved}`", out.stdout)

    def test_anchor_needs_the_same_text_and_file(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        for entry in (line_entry(A_RS, 2, 1, "replace g -> bool with true"),
                      line_entry("crates/mega-evm/src/b.rs", 2, 1, MISSED_TEXT)):
            out = self.report("--suppressions", self.suppressions(entry))
            self.assertEqual(out.returncode, 1, (entry, out.stdout))

    def test_anchored_timeout_is_suppressed(self) -> None:
        self.write_run(2, caught=[CAUGHT], timeout=[MISSED])
        out = self.report("--suppressions", self.suppressions(line_entry(A_RS, 2, 1, MISSED_TEXT)))
        self.assertEqual(out.returncode, 0, out.stdout)

    def test_unanchored_line_suppressions_are_refused(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        for entry, why in ((line_entry(A_RS, None, None, MISSED_TEXT), "`line` and `column`"),
                           (line_entry(A_RS, 2, None, MISSED_TEXT), "`line` and `column`"),
                           (line_entry(A_RS, 0, 1, MISSED_TEXT), "`line` and `column`"),
                           (line_entry(A_RS, 2, 1, MISSED), "`file:line:col:` prefix")):
            out = self.report("--suppressions", self.suppressions(entry))
            self.assertEqual(out.returncode, 2, (entry, out.stdout))
            self.assertIn(why, out.stderr)

    # ---- report with --status ----

    def test_complete_run_passes(self) -> None:
        self.write_run(2, caught=[CAUGHT], unviable=[UNVIABLE])
        self.write_status("complete", "2", "2")
        out = self.report("--status", str(self.status))
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertNotIn("Incomplete", out.stdout)

    def test_full_scope_report_is_titled_as_a_full_run(self) -> None:
        self.write_run(2, caught=[CAUGHT], unviable=[UNVIABLE])
        self.write_status("complete", "2", "2")
        full = self.report("--status", str(self.status), "--scope", "full")
        self.assertEqual(full.returncode, 0, full.stdout)
        self.assertIn("## 🧬 Mutation testing (full run) — ✅ PASS", full.stdout)
        self.assertIn("**Full-run mutation score: 100.0%** (1/1", full.stdout)
        self.assertNotIn("Diff", full.stdout)
        self.assertNotIn("this change", full.stdout)
        diff = self.report("--status", str(self.status))
        self.assertIn("**Diff mutation score: 100.0%**", diff.stdout)

    # ---- report --title / --informational (the spec-gate reports) ----

    def test_title_names_a_diff_report_and_keeps_its_gate(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        out = self.report("--title", "Spec-gate mutation")
        self.assertEqual(out.returncode, 1, out.stdout)
        heading = "## 🧬 Spec-gate mutation — ❌ FAIL\n"
        self.assertTrue(out.stdout.startswith(heading), out.stdout)
        self.assertIn("**Diff mutation score: 50.0%** (1/2", out.stdout)
        self.assertNotIn("Mutation testing", out.stdout)
        self.assertTrue(self.comment.read_text().startswith(heading))

    def test_title_names_a_report_with_no_results(self) -> None:
        out = self.report("--title", "Spec-gate mutation")
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertTrue(out.stdout.startswith("## 🧬 Spec-gate mutation\n\nNo results at "),
                        out.stdout)

    def test_titled_full_scope_report_is_not_called_the_full_run(self) -> None:
        self.write_run(2, caught=[CAUGHT], unviable=[UNVIABLE])
        out = self.report("--scope", "full", "--title", "Spec-gate sweep (evm)")
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("## 🧬 Spec-gate sweep (evm) — ✅ PASS", out.stdout)
        self.assertIn("**Mutation score: 100.0%** (1/1", out.stdout)
        self.assertNotIn("Full-run", out.stdout)
        self.assertNotIn("full run", out.stdout)

    def informational(self, *extra: str) -> subprocess.CompletedProcess:
        return self.report("--scope", "full", "--title", "Spec-gate sweep (evm)",
                           "--informational", *extra)

    def test_informational_survivors_are_reported_without_failing(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        out = self.informational()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertTrue(out.stdout.startswith("## 🧬 Spec-gate sweep (evm) — ⚠️ 1 survivor "
                                              "(informational; does not fail the run)\n"),
                        out.stdout)
        self.assertNotIn("FAIL", out.stdout)
        self.assertNotIn("PASS", out.stdout)
        self.assertIn("survived (real gaps): **1**", out.stdout)
        self.assertIn(f"`{MISSED}`", out.stdout)

    def test_informational_counts_survivors_and_timeouts(self) -> None:
        other = f"{A_RS}:9:1: replace k -> bool with true"
        hang = f"{A_RS}:8:1: replace j -> bool with true"
        self.write_run(4, caught=[CAUGHT], missed=[MISSED, other], timeout=[hang])
        out = self.informational()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("— ⚠️ 2 survivors, 1 timed out (informational; does not fail the run)",
                      out.stdout)

    def test_informational_clean_and_empty_runs_say_no_survivors(self) -> None:
        self.write_run(2, caught=[CAUGHT], unviable=[UNVIABLE])
        clean = self.informational()
        self.assertEqual(clean.returncode, 0, clean.stdout)
        self.assertIn("## 🧬 Spec-gate sweep (evm) — ✅ no survivors\n", clean.stdout)
        self.assertIn("Every viable mutant was caught or suppressed.", clean.stdout)
        for name in ("caught", "unviable"):
            (self.results / f"{name}.txt").write_text("")
        empty = self.informational()
        self.assertEqual(empty.returncode, 0, empty.stdout)
        self.assertEqual(empty.stdout, "## 🧬 Spec-gate sweep (evm) — ✅ no survivors\n\n"
                                       "**Nothing to test** — no mutants were generated.\n\n")

    def assert_incomplete(self, found: str, note: str) -> None:
        """The informational report opens with `found` and `note`, and its note does
        not say the run fails; the same run as a gate still never passes."""
        out = self.informational("--status", str(self.status))
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertTrue(out.stdout.startswith(
            f"## 🧬 Spec-gate sweep (evm) — ⚠️ {found} (informational; does not fail the run)"
            f"\n\n{note}\n"), out.stdout)
        self.assertNotIn("never passes", out.stdout)
        gated = self.report("--status", str(self.status))
        self.assertEqual(gated.returncode, 1, gated.stdout)
        self.assertIn("never passes", gated.stdout)

    def test_informational_incomplete_run_is_reported_without_failing(self) -> None:
        # not-started, before the run wrote anything
        self.write_status("not-started", "unknown", "0")
        self.assert_incomplete(
            "incomplete run",
            "**Incomplete run** — the time budget ran out before any mutant was tested "
            "(unknown planned). Nothing below is a result.")
        # not-started, with a plan but no outcome
        self.write_run(3)
        self.write_status("not-started", "3", "0")
        self.assert_incomplete(
            "incomplete run",
            "**Incomplete run** — the time budget ran out before any mutant was tested "
            "(3 planned). Nothing below is a result.")
        # partial
        for name, items in (("caught", [CAUGHT]), ("missed", [MISSED])):
            (self.results / f"{name}.txt").write_text("".join(f"{m}\n" for m in items))
        self.write_status("partial", "3", "2")
        self.assert_incomplete(
            "1 survivor, incomplete run",
            "**Incomplete run** — the time budget ran out after 2 of 3 planned mutants; the "
            "rest were not tested. The results below cover only the tested mutants.")
        # mismatch: the merged shards and the inventory disagree
        self.status.write_text("MUTANTS-STATUS status=mismatch expected=3 outcomes=2 "
                               "unplanned=1 duplicated=0 shards-planned=3 "
                               "shards=complete,complete\n")
        self.assert_incomplete(
            "1 survivor, incomplete run",
            "**Shards and inventory disagree** — the inventory lists 3 mutants, 2 of them "
            "have an outcome, and 1 shard outcome(s) are for mutants the inventory does not "
            "list. The shards did not test the inventory's mutant set. Every shard outcome is "
            "still reported below; `unplanned.txt` in the run artifacts lists the outcomes "
            "that do not fit the inventory.")

    def test_empty_title_is_refused(self) -> None:
        # An empty name would fall back to a cargo-mutants heading.
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        for title in ("", "  "):
            out = self.report("--scope", "full", "--title", title, "--informational")
            self.assertEqual(out.returncode, 2, out.stdout)
            self.assertIn("argument --title: must not be empty", out.stderr)
            self.assertEqual(out.stdout, "")
            self.assertFalse(self.comment.exists())

    def test_verdict_follows_what_the_run_found(self) -> None:
        # The verdict comes from the counts alone, so it cannot disagree with them:
        # nothing found is a pass, or "no survivors" for an informational run.
        gate, info = (argparse.Namespace(informational=i) for i in (False, True))
        tail = " (informational; does not fail the run)"
        cases = [
            ({}, "✅ PASS", "✅ no survivors"),
            ({"survivors": 0, "timeouts": 0, "incomplete": False}, "✅ PASS", "✅ no survivors"),
            ({"survivors": 1}, "❌ FAIL", f"⚠️ 1 survivor{tail}"),
            ({"survivors": 2}, "❌ FAIL", f"⚠️ 2 survivors{tail}"),
            ({"timeouts": 1}, "❌ FAIL", f"⚠️ 1 timed out{tail}"),
            ({"incomplete": True}, "❌ FAIL", f"⚠️ incomplete run{tail}"),
            ({"survivors": 1, "timeouts": 3, "incomplete": True}, "❌ FAIL",
             f"⚠️ 1 survivor, 3 timed out, incomplete run{tail}"),
        ]
        for found, gated, informational in cases:
            with self.subTest(**found):
                self.assertEqual(mutation_gate.verdict(gate, **found), gated)
                self.assertEqual(mutation_gate.verdict(info, **found), informational)

    def test_informational_still_refuses_unreadable_results(self) -> None:
        self.results.mkdir()
        out = self.informational()
        self.assertEqual(out.returncode, 2, out.stderr)
        self.assertIn("caught.txt is missing", out.stderr)
        (self.results / "caught.txt").write_text(f"{CAUGHT}\n")
        (self.results / "missed.txt").write_text(f"{MISSED}\n")
        bad = self.suppressions(line_entry(A_RS, None, None, MISSED_TEXT))
        out = self.informational("--suppressions", bad)
        self.assertEqual(out.returncode, 2, out.stderr)
        self.assertIn("cannot be applied", out.stderr)

    def test_complete_run_still_gates_survivors(self) -> None:
        self.write_run(2, caught=[CAUGHT], missed=[MISSED])
        self.write_status("complete", "2", "2")
        self.assertEqual(self.report("--status", str(self.status)).returncode, 1)

    def test_partial_run_fails_even_when_all_tested_were_caught(self) -> None:
        self.write_run(3, caught=[CAUGHT], unviable=[UNVIABLE])
        self.write_status("partial", "3", "2")
        out = self.report("--status", str(self.status))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("Incomplete run", out.stdout)
        self.assertIn("2 of 3", out.stdout)
        self.assertIn("caught: 1", out.stdout)  # what it tested is still reported
        self.assertIn("Incomplete run", self.comment.read_text())

    def test_not_started_without_results_fails(self) -> None:
        self.write_status("not-started", "unknown", "0")
        out = self.report("--status", str(self.status))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("before any mutant was tested", out.stdout)

    def test_not_started_with_plan_fails(self) -> None:
        self.write_run(4)
        self.write_status("not-started", "4", "0")
        out = self.report("--status", str(self.status))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("4 planned", out.stdout)
        self.assertNotIn("PASS", out.stdout)

    def test_empty_diff_status_passes(self) -> None:
        self.write_status("complete", "0", "0")
        self.assertEqual(self.report("--status", str(self.status)).returncode, 0)

    def test_missing_status_file_refuses(self) -> None:
        self.write_run(1, caught=[CAUGHT])
        out = self.report("--status", str(self.status))
        self.assertEqual(out.returncode, 2)
        self.assertIn("MUTANTS-STATUS", out.stderr)

    # ---- merge (sharded full runs) ----

    def write_shard(self, name: str, status: str | None, **lists: list[str]) -> Path:
        """Lay out one shard's artifact; `status=None` leaves no status file."""
        shard = self.tmp / name
        (shard / "mutants.out").mkdir(parents=True)
        for kind in ("caught", "missed", "timeout", "unviable"):
            lines = lists.get(kind, [])
            (shard / "mutants.out" / f"{kind}.txt").write_text("".join(f"{m}\n" for m in lines))
        if status is not None:
            (shard / "status").write_text(f"MUTANTS-STATUS {status}\n")
        return shard

    def merge(self, *shards: Path) -> subprocess.CompletedProcess:
        inventory = self.tmp / "inventory.txt"
        # `cargo mutants --list` output, with the colour codes CI can leave in it.
        inventory.write_text(f"\x1b[33m{CAUGHT}\x1b[0m\n{MISSED}\n{UNVIABLE}\n")
        return gate("merge", "--inventory", str(inventory), "--out", str(self.tmp / "merged"),
                    *map(str, shards))

    def merged_report(self) -> subprocess.CompletedProcess:
        merged = self.tmp / "merged"
        return gate("report", "--results", str(merged / "mutants.out"),
                    "--status", str(merged / "status"))

    def test_merge_of_all_shards_is_complete(self) -> None:
        a = self.write_shard("a", "status=complete expected=2 outcomes=2",
                             caught=[CAUGHT], unviable=[UNVIABLE])
        b = self.write_shard("b", "status=complete expected=1 outcomes=1", caught=[MISSED])
        out = self.merge(a, b)
        self.assertEqual(out.returncode, 0, out.stderr)
        merged = self.tmp / "merged"
        self.assertEqual((merged / "status").read_text().strip(),
                         "MUTANTS-STATUS status=complete expected=3 outcomes=3 "
                         "unplanned=0 duplicated=0 shards-planned=3 shards=complete,complete")
        self.assertEqual((merged / "mutants.out" / "caught.txt").read_text().splitlines(),
                         [CAUGHT, MISSED])
        self.assertEqual(self.merged_report().returncode, 0)

    def test_shard_without_artifact_is_named(self) -> None:
        a = self.write_shard("a", "status=complete expected=2 outcomes=2",
                             caught=[CAUGHT], unviable=[UNVIABLE])
        self.merge(a, self.tmp / "never-uploaded")
        status = (self.tmp / "merged" / "status").read_text().strip()
        self.assertIn("status=error expected=3 outcomes=2 ", status)
        self.assertIn("shards=complete,no-artifact", status)
        out = self.merged_report()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("2 of 3", out.stdout)
        self.assertIn("shard 1: `no-artifact` — it uploaded no results", out.stdout)
        self.assertNotIn("time budget", out.stdout)

    def test_baseline_failed_shard_is_named_not_blamed_on_the_budget(self) -> None:
        a = self.write_shard("a", "status=complete expected=2 outcomes=2",
                             caught=[CAUGHT], unviable=[UNVIABLE])
        b = self.write_shard("b", "status=baseline-failed expected=unknown outcomes=0")
        self.merge(a, b)
        status = (self.tmp / "merged" / "status").read_text()
        self.assertIn("status=baseline-failed expected=3 outcomes=2 ", status)
        out = self.merged_report()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("shard 1: `baseline-failed` — the unmutated tree failed", out.stdout)
        self.assertNotIn("time budget", out.stdout)

    def test_shard_failures_outrank_a_budget_stop(self) -> None:
        a = self.write_shard("a", "status=error expected=2 outcomes=1", caught=[CAUGHT])
        b = self.write_shard("b", "status=partial expected=1 outcomes=0")
        c = self.write_shard("c", None)
        self.merge(a, b, c)
        status = (self.tmp / "merged" / "status").read_text()
        self.assertIn("status=error ", status)
        self.assertIn("shards=error,partial,no-status", status)
        out = self.merged_report()
        self.assertIn("shard 0: `error` — the run itself failed", out.stdout)
        self.assertIn("shard 1: `partial` — its time budget ran out", out.stdout)
        self.assertIn("shard 2: `no-status` — it ended without a status line", out.stdout)

    def test_budget_stopped_shard_still_blames_the_budget(self) -> None:
        a = self.write_shard("a", "status=complete expected=2 outcomes=2",
                             caught=[CAUGHT], unviable=[UNVIABLE])
        b = self.write_shard("b", "status=not-started expected=1 outcomes=0")
        self.merge(a, b)
        self.assertIn("status=partial expected=3 outcomes=2 ",
                      (self.tmp / "merged" / "status").read_text())
        out = self.merged_report()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("the time budget ran out after 2 of 3", out.stdout)
        self.assertIn("shard 1: `not-started`", out.stdout)

    def test_merge_of_no_shards_is_not_started(self) -> None:
        self.merge()
        self.assertIn("status=not-started expected=3 outcomes=0",
                      (self.tmp / "merged" / "status").read_text())
        out = self.merged_report()
        self.assertEqual(out.returncode, 1)
        self.assertIn("no shard results were found", out.stdout)

    def test_merge_reports_an_unplanned_survivor(self) -> None:
        unplanned = "crates/mega-evm/src/z.rs:9:9: replace z -> bool with true"
        a = self.write_shard("a", "status=complete expected=2 outcomes=2",
                             caught=[CAUGHT], unviable=[UNVIABLE])
        b = self.write_shard("b", "status=complete expected=2 outcomes=2",
                             caught=[MISSED], missed=[unplanned])
        out = self.merge(a, b)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn(unplanned, out.stdout)
        merged = self.tmp / "merged"
        self.assertIn("status=mismatch expected=3 outcomes=3 unplanned=1 duplicated=0",
                      (merged / "status").read_text())
        # The unplanned survivor is kept, listed, and fails the report.
        self.assertEqual((merged / "mutants.out" / "missed.txt").read_text(), f"{unplanned}\n")
        self.assertEqual((merged / "unplanned.txt").read_text(), f"{unplanned}\n")
        report = self.merged_report()
        self.assertEqual(report.returncode, 1, report.stdout)
        self.assertIn("1 shard outcome(s) are for mutants the inventory does not list",
                      report.stdout)
        self.assertIn(f"`{unplanned}`", report.stdout)

    def test_merge_keeps_both_outcomes_of_a_mutant_tested_twice(self) -> None:
        a = self.write_shard("a", "status=complete expected=2 outcomes=2",
                             caught=[CAUGHT, MISSED])
        b = self.write_shard("b", "status=complete expected=2 outcomes=2",
                             missed=[MISSED], unviable=[UNVIABLE])
        self.merge(a, b)
        merged = self.tmp / "merged"
        self.assertIn("status=mismatch expected=3 outcomes=3 unplanned=0 duplicated=1",
                      (merged / "status").read_text())
        self.assertEqual((merged / "mutants.out" / "missed.txt").read_text(), f"{MISSED}\n")
        report = self.merged_report()
        self.assertEqual(report.returncode, 1, report.stdout)
        self.assertIn("1 mutant(s) have more than one outcome", report.stdout)

    def test_merge_flags_shard_plans_that_miss_inventory_mutants(self) -> None:
        # Both shards finished their own plans, but those plans left out a mutant
        # the inventory lists: the run is not partial for lack of time.
        a = self.write_shard("a", "status=complete expected=1 outcomes=1", caught=[CAUGHT])
        b = self.write_shard("b", "status=complete expected=1 outcomes=1", missed=[MISSED])
        self.merge(a, b)
        self.assertIn("status=mismatch expected=3 outcomes=2 unplanned=0 duplicated=0 "
                      "shards-planned=2", (self.tmp / "merged" / "status").read_text())
        report = self.merged_report()
        self.assertEqual(report.returncode, 1, report.stdout)
        self.assertIn("the shards planned 2 mutants", report.stdout)
        self.assertNotIn("time budget", report.stdout)

    def test_merge_refuses_an_empty_inventory(self) -> None:
        (self.tmp / "inventory.txt").write_text("")
        out = gate("merge", "--inventory", str(self.tmp / "inventory.txt"),
                   "--out", str(self.tmp / "merged"))
        self.assertEqual(out.returncode, 2)

    # ---- exclude-re ----

    def test_exclude_re_emits_one_pair_per_function_suppression(self) -> None:
        supp = self.suppressions('[[suppress]]\nkind = "function"\npattern = "foo"\n',
                                 line_entry(A_RS, 2, 1, "x"))
        out = gate("exclude-re", "--suppressions", supp)
        self.assertEqual(out.stdout.splitlines(), ["--exclude-re", "foo"])

    # ---- orphans (suppression hygiene) ----

    def orphans(self, *entries: str) -> subprocess.CompletedProcess:
        universe = self.tmp / "universe.txt"
        universe.write_text(f"{CAUGHT}\n{A_RS}:3:1: {MISSED_TEXT}\n{UNVIABLE}\n")
        return gate("orphans", "--suppressions", self.suppressions(*entries),
                    "--universe", str(universe))

    def test_orphans_accepts_an_entry_at_its_anchor(self) -> None:
        out = self.orphans(line_entry(A_RS, 3, 1, MISSED_TEXT))
        self.assertEqual(out.returncode, 0, out.stdout)

    def test_orphans_reports_a_moved_entry_and_where_its_text_went(self) -> None:
        out = self.orphans(line_entry(A_RS, 2, 1, MISSED_TEXT))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn(f"{A_RS}:2:1", out.stdout)
        self.assertIn("the text is now at 3:1", out.stdout)

    def test_orphans_reports_an_anchor_whose_text_changed(self) -> None:
        out = self.orphans(line_entry(A_RS, 3, 1, "replace g -> bool with true"))
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertNotIn("now at", out.stdout)

    def test_orphans_refuses_an_unanchored_entry(self) -> None:
        out = self.orphans(line_entry(A_RS, None, None, MISSED_TEXT))
        self.assertEqual(out.returncode, 2, out.stdout)


A = "src/a.rs:10:5: replace foo -> bool with true"
B = "src/a.rs:20:9: replace + with - in bar"
C = "src/b.rs:3:1: replace baz with ()"
U = "src/b.rs:9:5: replace qux -> u8 with 0"


def run(*args: str) -> tuple[int, str, str]:
    p = subprocess.run([sys.executable, "-I", str(GATE), *args], capture_output=True, text=True)
    return p.returncode, p.stdout, p.stderr


class Results:
    """A mutants.out directory in a temporary directory."""

    def __init__(self, tmp: Path, lists: bool = True, **files) -> None:
        self.dir = tmp / "mutants.out"
        self.dir.mkdir()
        for name in ("caught", "missed", "timeout", "unviable"):
            files.setdefault(name, [] if lists else None)
        for name, lines in files.items():
            if lines is None:
                continue
            if name == "mutants":
                (self.dir / "mutants.json").write_text(json.dumps([{"name": n} for n in lines]))
            elif name == "status":
                (self.dir / "status.json").write_text(json.dumps(lines))
            else:
                (self.dir / f"{name}.txt").write_text("".join(f"{x}\n" for x in lines))

    def report(self, *extra: str) -> tuple[int, str, str]:
        return run("report", "--results", str(self.dir), *extra)


class ReportTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def suppressions(self, body: str) -> str:
        p = self.tmp / "suppressions.toml"
        p.write_text(body)
        return str(p)

    def test_absent_results_pass_as_nothing_mutated(self) -> None:
        rc, out, _ = run("report", "--results", str(self.tmp / "none"))
        self.assertEqual(rc, 0)
        self.assertIn("nothing was mutated", out)

    def test_results_without_the_lists_fail_closed(self) -> None:
        (self.tmp / "mutants.out").mkdir()
        rc, _, err = run("report", "--results", str(self.tmp / "mutants.out"))
        self.assertEqual(rc, 2)
        self.assertIn("refusing", err)

    def test_all_caught_passes(self) -> None:
        rc, out, _ = Results(self.tmp, caught=[A, B]).report()
        self.assertEqual(rc, 0)
        self.assertIn("**Diff mutation score: 100.0%** (2/2 viable mutants killed)", out)

    def test_a_survivor_fails(self) -> None:
        rc, out, _ = Results(self.tmp, caught=[A], missed=[B]).report()
        self.assertEqual(rc, 1)
        self.assertIn(f"- `{B}`", out)

    def test_a_line_suppressed_survivor_passes(self) -> None:
        supp = self.suppressions(
            f'[[suppress]]\nkind = "line"\nfile = "src/a.rs"\nline = 20\ncolumn = 9\n'
            f'mutant = "{B.split(": ", 1)[1]}"\n'
        )
        rc, out, _ = Results(self.tmp, caught=[A], missed=[B]).report("--suppressions", supp)
        self.assertEqual(rc, 0)
        self.assertIn("(1/1 viable mutants killed)", out)

    def test_a_timeout_fails(self) -> None:
        rc, out, _ = Results(self.tmp, caught=[A], timeout=[B]).report()
        self.assertEqual(rc, 1)
        self.assertIn("Timed-out mutants", out)

    def test_nothing_viable_says_nothing_to_test(self) -> None:
        rc, out, _ = Results(self.tmp, unviable=[U]).report()
        self.assertEqual(rc, 0)
        self.assertIn("Nothing to test", out)

    def test_unreached_mutants_are_reported_and_gate_only_when_required(self) -> None:
        r = Results(self.tmp, caught=[A], mutants=[A, B, C])
        rc, out, _ = r.report()
        self.assertEqual(rc, 0)
        self.assertIn("- without an outcome: **2**", out)
        rc, out, err = r.report("--require-complete")
        self.assertEqual(rc, 2)
        self.assertIn("INCOMPLETE", out)
        self.assertIn("never tested", err)

    def test_a_run_stopped_before_any_outcome_is_not_nothing_to_test(self) -> None:
        rc, out, _ = Results(self.tmp, mutants=[A, B]).report("--require-complete")
        self.assertEqual(rc, 2)
        self.assertNotIn("Nothing to test", out)
        self.assertIn("- without an outcome: **2**", out)

    def test_absent_results_fail_when_completeness_is_required(self) -> None:
        rc, _, err = run("report", "--results", str(self.tmp / "none"), "--require-complete")
        self.assertEqual(rc, 2)
        self.assertIn("refusing", err)

    def test_a_status_without_lists_is_not_refused(self) -> None:
        # The run stopped at its deadline before cargo-mutants wrote anything.
        r = Results(self.tmp, lists=False, status={"status": "not-started", "expected": None,
                                                   "outcomes": 0})
        rc, out, _ = r.report()
        self.assertEqual(rc, 0)
        self.assertIn("- run status: **not-started**", out)
        self.assertNotIn("Nothing to test", out)
        rc, out, err = r.report("--require-complete")
        self.assertEqual(rc, 2)
        self.assertIn("INCOMPLETE", out)
        self.assertIn("not-started", err)

    def test_an_empty_selection_is_complete(self) -> None:
        r = Results(self.tmp, lists=False, status={"status": "complete", "expected": 0,
                                                   "outcomes": 0})
        rc, out, _ = r.report("--require-complete")
        self.assertEqual(rc, 0)
        self.assertIn("Nothing to test", out)

    def test_a_partial_status_counts_the_mutants_without_an_outcome(self) -> None:
        r = Results(self.tmp, caught=[A], missed=[], status={"status": "partial", "expected": 4,
                                                             "outcomes": 1})
        rc, out, _ = r.report()
        self.assertEqual(rc, 0)
        self.assertIn("- run status: **partial** (1 of 4 mutants have an outcome)", out)
        self.assertIn("- without an outcome: **3**", out)
        self.assertIn("not every mutant was tested", out)
        rc, _, _ = r.report("--require-complete")
        self.assertEqual(rc, 2)

    def test_the_status_decides_completeness_not_the_plan(self) -> None:
        # Every planned mutant has an outcome, but the status is not complete (a baseline that
        # failed): completeness comes from the status.
        r = Results(self.tmp, caught=[A], mutants=[A],
                    status={"status": "baseline-failed", "expected": 1, "outcomes": 1})
        rc, out, _ = r.report("--require-complete")
        self.assertEqual(rc, 2)
        self.assertIn("baseline-failed", out)

    def test_a_complete_status_passes_with_its_outcomes(self) -> None:
        r = Results(self.tmp, caught=[A], unviable=[U],
                    status={"status": "complete", "expected": 2, "outcomes": 2})
        rc, out, _ = r.report("--require-complete")
        self.assertEqual(rc, 0)
        self.assertIn("- run status: **complete** (2 of 2 mutants have an outcome)", out)
        self.assertNotIn("without an outcome", out)

    def test_a_complete_plan_adds_no_line(self) -> None:
        rc, out, _ = Results(self.tmp, caught=[A], unviable=[U], mutants=[A, U]).report(
            "--require-complete")
        self.assertEqual(rc, 0)
        self.assertNotIn("not reached", out)

    def test_scope_labels_the_score(self) -> None:
        _, out, _ = Results(self.tmp, caught=[A]).report("--scope", "Full-engine")
        self.assertIn("**Full-engine mutation score: 100.0%**", out)

    def test_summary_is_appended(self) -> None:
        summary = self.tmp / "summary.md"
        summary.write_text("before\n")
        Results(self.tmp, caught=[A]).report("--summary", str(summary))
        text = summary.read_text()
        self.assertTrue(text.startswith("before\n## 🧬 Mutation testing"))


class SuppressionTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_exclude_re_prints_one_pair_per_function_suppression(self) -> None:
        p = self.tmp / "s.toml"
        p.write_text('[[suppress]]\nkind = "function"\nfile = "a"\npattern = "a\\\\.rs:1:"\n'
                     '[[suppress]]\nkind = "line"\nfile = "b"\nline = 1\ncolumn = 1\n'
                     'mutant = "x"\n')
        rc, out, _ = run("exclude-re", "--suppressions", str(p))
        self.assertEqual(rc, 0)
        self.assertEqual(out.splitlines(), ["--exclude-re", "a\\.rs:1:"])

    def test_orphans_flags_a_suppression_matching_nothing(self) -> None:
        p = self.tmp / "s.toml"
        p.write_text('[[suppress]]\nkind = "function"\nfile = "a"\npattern = "nowhere"\n')
        u = self.tmp / "universe.txt"
        u.write_text(f"{A}\n")
        rc, out, _ = run("orphans", "--suppressions", str(p), "--universe", str(u))
        self.assertEqual(rc, 1)
        self.assertIn("stale", out)


if __name__ == "__main__":
    unittest.main()
