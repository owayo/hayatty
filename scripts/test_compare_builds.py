"""Exercise the comparison of two builds without starting Hayatty."""

import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

PATH = Path(__file__).with_name("compare-builds.py")
SPEC = importlib.util.spec_from_file_location("compare_builds", PATH)
compare = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(compare)

# Stands in for the executable. It gets the directory of the report as an argument.
FAKE = """\
import json, pathlib, subprocess, sys
target = pathlib.Path(sys.argv[-1])
if "hang" in sys.argv:
    # The app is a child of the process that measures.
    app = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    pathlib.Path(sys.argv[1]).write_text(str(app.pid))
    app.wait()
if "nothing" not in sys.argv:
    report = {"valid": True, "reasons": [], "typing": {"echo_ms": {"p50": 0.5}}}
    (target / "hayatty-ui-1-2.json").write_text(json.dumps(report))
sys.exit("fail" in sys.argv)
"""


def report(value, **extra):
    """Give the smallest report that has a metric."""
    return {"typing": {"echo_ms": {"p50": value}}, **extra}


def trials(values, versions="ABBA"):
    """Fill the slots in order. `None` stands for a slot without a valid trial."""
    return [
        {
            "slot": slot,
            "version": version,
            "attempt": 0,
            "valid": value is not None,
            "reasons": [] if value is not None else ["busy"],
            "report": report(value if value is not None else 1000),
        }
        for slot, (version, value) in enumerate(zip(versions, values))
    ]


def alive(pid):
    """Tell whether a process still exists."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


class CompareTest(unittest.TestCase):
    """Check the order, the retries, the statistics and the end of the processes."""

    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        quiet = contextlib.redirect_stdout(io.StringIO())
        quiet.__enter__()
        self.addCleanup(quiet.__exit__, None, None, None)

    def test_the_order_is_balanced_and_every_pair_has_both_versions(self):
        self.assertEqual(compare.order(2), "ABBABAAB")
        order = compare.order(3)
        self.assertEqual(order.count("A"), order.count("B"))
        for first in range(0, len(order), 2):
            self.assertEqual(set(order[first : first + 2]), {"A", "B"})

    def test_an_invalid_trial_stays_and_is_repeated_in_its_slot(self):
        results = iter([False, True, True])
        done = []

        def run(_):
            valid = next(results)
            reasons = [] if valid else ["focus_lost"]
            return {"valid": valid, "reasons": reasons, "report": report(1)}

        compare.collect("AB", run, 2, done)
        self.assertEqual(
            [(t["slot"], t["version"], t["attempt"], t["reasons"]) for t in done],
            [(0, "A", 0, ["focus_lost"]), (0, "A", 1, []), (1, "B", 0, [])],
        )

    def test_the_retries_end(self):
        busy = {"valid": False, "reasons": ["busy"], "report": report(1)}
        done = []
        compare.collect("ABBA", lambda _: dict(busy), 2, done)
        self.assertEqual(len(done), 4 * 3)
        self.assertEqual(compare.summarize(done), {})

    def test_a_build_that_never_reports_ends_the_comparison(self):
        failed = {"valid": False, "reasons": ["no_report"], "report": None}
        done = []
        with self.assertRaisesRegex(RuntimeError, "measure-ui"):
            compare.collect("ABBA", lambda _: dict(failed), 1, done)
        self.assertEqual(len(done), 2)
        # A single failure is no reason to throw the others away.
        results = iter([report(1), None, report(2)])

        def run(_):
            data = next(results)
            return {"valid": data is not None, "reasons": [], "report": data}

        done = []
        compare.collect("AB", run, 1, done)
        self.assertEqual(len(done), 3)

    def test_the_median_of_the_pairs_cancels_a_drift(self):
        # The machine gets slower by one for each trial, and B costs 0.5 more.
        metric = compare.summarize(trials([10, 11.5, 12.5, 13]))["typing.echo_ms.p50"]
        self.assertEqual(
            metric["A"], {"median": 11.5, "min": 10, "max": 13, "count": 2}
        )
        self.assertEqual(metric["B"]["median"], 12)
        self.assertEqual((metric["pairs"], metric["pair_delta_median"]), (2, 0.5))
        self.assertTrue(metric["overlap"])

    def test_ranges_apart_are_reported_in_either_direction(self):
        for values in ([1, 3, 4, 2], [3, 1, 2, 4]):
            summary = compare.summarize(trials(values))
            self.assertFalse(summary["typing.echo_ms.p50"]["overlap"])
            self.assertIn("apart", compare.table(summary))
        # Touching ranges still have a value in common.
        summary = compare.summarize(trials([1, 2, 3, 2]))
        self.assertTrue(summary["typing.echo_ms.p50"]["overlap"])

    def test_an_invalid_trial_and_its_pair_do_not_count(self):
        metric = compare.summarize(trials([1, None, 5, 2]))["typing.echo_ms.p50"]
        self.assertEqual((metric["A"]["count"], metric["B"]["count"]), (2, 1))
        self.assertEqual((metric["pairs"], metric["pair_delta_median"]), (1, 3))
        # Without any pair the ranges are still known.
        metric = compare.summarize(trials([1, None, None, 2, 5], "ABBAB"))
        self.assertIsNone(metric["typing.echo_ms.p50"]["pair_delta_median"])
        self.assertIn("no pair", compare.table(metric))

    def test_a_scene_that_fails_in_one_version_is_not_dropped_silently(self):
        done = trials([1, 2])[:2]
        times = {"first": {"total_ms": 2}, "repeated": {"total_ms": {"max": 3}}}
        scene = {"scene": "tab-create", "width": 8, "height": 4, "trials": 21}
        done[0]["report"]["operations"] = [{**scene, "full_paints": 21, **times}]
        done[1]["report"]["operations"] = [{**scene, "failed": "tabs"}]
        name = "operations.tab-create.8x4."
        expected = ["full_paints", "first.total_ms", "repeated.total_ms.max"]
        expected = {"A": [name + metric for metric in expected], "B": []}
        self.assertEqual(compare.unmatched(done), expected)
        self.assertEqual(list(compare.summarize(done)), ["typing.echo_ms.p50"])
        done[1]["valid"] = False
        self.assertEqual(compare.unmatched(done), {"A": [], "B": []})

    def test_metrics_are_named_by_scene_and_leave_out_the_conditions(self):
        scene = {"scene": "ascii", "width": 8, "height": 4, "draw_ms": {"p50": 2}}
        data = report(
            1,
            valid=True,
            schema=1,
            version="1.2",
            budgets={"first_ms": 60},
            offscreen=[scene, dict(scene, scene="rain", first_draw_ms=3)],
            idle={"seconds": 10, "cpu_ms": 4, "other_cpu_percent": 1, "cycles": None},
            output={"seconds": 2, "producer_ms": 9, "events": {"paints": 5}},
            fixed_log=[
                {"colors": 1, "symbols": True, "typing": {"count": 40, "p50": 6}}
            ],
        )
        self.assertEqual(
            compare.flatten(data),
            {
                "typing.echo_ms.p50": 1,
                "offscreen.ascii.8x4.draw_ms.p50": 2,
                "offscreen.rain.8x4.draw_ms.p50": 2,
                "offscreen.rain.8x4.first_draw_ms": 3,
                "idle.cpu_ms": 4,
                "output.seconds": 2,
                "fixed_log.1.symbols.typing.p50": 6,
            },
        )

    def test_a_clip_without_the_focus_makes_the_trial_invalid(self):
        clip = {"valid": False, "reasons": ["focus_lost"]}
        data = report(
            1, valid=False, reasons=["busy"], video=clip, rain={"valid": True}
        )
        self.assertEqual(compare.reasons(data), ["busy", "video: focus_lost"])
        # Older versions do not judge their trials.
        self.assertEqual(compare.reasons(report(1)), [])

    def fake(self, *args, timeout=30):
        """Run the stand-in with the arguments that select its behavior."""
        script = self.root / "fake.py"
        script.write_text(FAKE, encoding="utf-8")
        return compare.run_trial([sys.executable, str(script), *args], timeout)

    def test_a_trial_returns_the_report_or_why_there_is_none(self):
        done = self.fake()
        self.assertTrue(done["valid"])
        self.assertEqual(done["report"]["typing"], report(0.5)["typing"])
        self.assertEqual(self.fake("fail")["reasons"], ["exit code 1"])
        self.assertEqual(self.fake("nothing", "fail")["reasons"], ["no_report"])

    @unittest.skipIf(os.name == "nt", "os.kill cannot probe a process on Windows")
    def test_a_trial_that_hangs_ends_with_the_app_it_started(self):
        pid = self.root / "pid"
        done = self.fake(str(pid), "hang", timeout=3)
        self.assertEqual(done["reasons"], ["timeout"])
        app = int(pid.read_text())
        # The system reaps the orphan a moment after the signal.
        deadline = time.monotonic() + 10
        while alive(app) and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertFalse(alive(app))

    def test_a_build_that_fails_leaves_no_worktree(self):
        calls = []

        def git(*args):
            calls.append(args[:2])
            tree = Path(args[-2] if args[1] == "add" else args[-1])
            tree.mkdir() if args[1] == "add" else tree.rmdir()

        failure = subprocess.CalledProcessError(101, "cargo")
        with (
            patch.object(compare, "git", git),
            patch.object(compare.subprocess, "run", side_effect=failure),
            self.assertRaises(subprocess.CalledProcessError),
        ):
            compare.build("0123456789abcdef", self.root)
        self.assertEqual(calls, [("worktree", "add"), ("worktree", "remove")])
        self.assertEqual(list(self.root.iterdir()), [])

    def test_the_result_is_plain_json(self):
        summary = compare.summarize(trials([1, 2, 3, 4]))
        self.assertEqual(json.loads(json.dumps(summary)), summary)


if __name__ == "__main__":
    unittest.main()
