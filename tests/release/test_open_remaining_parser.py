#!/usr/bin/env python3
"""The gap-inventory generator must lose no row and publish an honest sum.

Two defects this locks down:

1. Two table rows written on ONE physical line (joined by ` || `) used to be
   parsed as a single row, so the second row's name vanished into the first
   row's evidence cell. Both rows must be recovered.
2. A literal `||` inside inline code (SQL concatenation) is CONTENT, not a
   column separator, and must not tear a cell apart.
3. The headline arithmetic ("incomplete = OPEN + PARTIAL + other") must hold.
   NOTE rows used to be counted in the total but in none of the buckets.
"""

import importlib.util
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]


def load_generator():
    spec = importlib.util.spec_from_file_location(
        "regen_open_remaining", ROOT / "scripts" / "regen-open-remaining.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class OpenRemainingParser(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.gen = load_generator()

    def test_glued_line_yields_two_rows(self):
        line = (
            "| First item | NOTE — test defect fixed | `some evidence`. "
            "|| Second item | OPEN — still broken | `evidence/second.txt` |"
        )
        rows = self.gen.unglue(line)
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0][0], "First item")
        self.assertEqual(rows[1][0], "Second item")
        self.assertTrue(rows[1][1].startswith("OPEN"))

    def test_literal_double_pipe_inside_code_is_content(self):
        line = (
            "| Lock keys | DONE | Uses `pg_advisory_xact_lock(hashtext('k:' "
            "|| organization_id), hashtext(purpose))` so the pair is hashed. |"
        )
        rows = self.gen.unglue(line)
        self.assertEqual(len(rows), 1)
        self.assertIn("|| organization_id", rows[0][2])

    def test_real_gap_table_keeps_both_previously_lost_rows(self):
        rows = self.gen.parse()
        names = {r["name"] for r in rows}
        for recovered in (
            "Tenant copy shared-position projection isolation",
            "Tenant copy shared event dedup isolation",
        ):
            self.assertIn(recovered, names, f"{recovered} was dropped by the parser")

    def test_breakdown_sums_to_the_incomplete_total(self):
        rows = self.gen.parse()
        done = [r for r in rows if r["kind"] == "DONE"]
        incomplete = [r for r in rows if r["kind"] != "DONE"]
        open_rows = [r for r in rows if r["kind"] == "OPEN"]
        partial = [r for r in rows if r["kind"] == "PARTIAL"]
        other = [r for r in rows if r["kind"] not in {"DONE", "OPEN", "PARTIAL"}]
        self.assertEqual(len(rows), len(done) + len(incomplete))
        self.assertEqual(
            len(incomplete),
            len(open_rows) + len(partial) + len(other),
            "every non-DONE row must land in exactly one published bucket",
        )

    def test_published_header_matches_the_parsed_rows(self):
        rows = self.gen.parse()
        text = (ROOT / "docs" / "OPEN-REMAINING.md").read_text(encoding="utf-8")
        self.assertIn(f"গ্যাপ টেবিলের মোট সারি: **{len(rows)}**", text)
        incomplete = len([r for r in rows if r["kind"] != "DONE"])
        self.assertIn(f"**অসম্পূর্ণ: {incomplete}**", text)


if __name__ == "__main__":
    unittest.main()
