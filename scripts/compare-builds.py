"""Compare two builds of Hayatty with `--measure-ui`, alternating between them.

The order is A B B A, then B A A B, so that a slow drift of the machine reaches both.
Invalid trials stay in the report with their reasons and are repeated a limited number
of times. Leave the desktop untouched while this runs.
"""

import argparse
import contextlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parent.parent
EXE = ".exe" if os.name == "nt" else ""
ORDERS = ("ABBA", "BAAB")
# A trial takes about a minute. HAYATTY_MEASURE_SETTLE can add another one.
TIMEOUT = 300

# Conditions of a trial and values that only explain it.
SKIPPED = {
    "budgets",
    "colors",
    "cols",
    "count",
    "events",
    "frames",
    "height",
    "initial_git_children",
    "keys",
    "lines",
    "other_cpu_percent",
    "producer_ms",
    "producer_sleep_ms",
    "rows",
    "schema",
    "settle_seconds",
    "tabs",
    "threads",
    "trials",
    "updates",
    "width",
}
# The idle sections always last as long.
FIXED = {"blink.seconds", "idle.seconds"}
# Always printed. The report has every metric.
HEADLINES = (
    "launch_to_first_paint_ms",
    "typing.echo_ms.p50",
    "typing.echo_ms.p99",
    "rapid_typing.echo_ms.p50",
    "rapid_typing.echo_ms.p99",
    "output.seconds",
    "output.draw_ms.p50",
    "output.draw_ms.p99",
    "blink.wakes_per_s",
    "idle.cpu_ms",
    "idle.wakes_per_s",
    "memory.rss_bytes",
    "memory.phys_footprint_bytes",
    "memory.working_set_bytes",
    "memory.private_bytes",
)


def order(rounds):
    """Give the version of every slot. Slots 0 and 1, 2 and 3 and so on form pairs."""
    return "".join(ORDERS[i % 2] for i in range(rounds))


def label(item, index):
    """Name an entry of a list by its scene and size, not by its position."""
    if not isinstance(item, dict):
        return str(index)
    parts = [str(item[key]) for key in ("scene", "colors") if key in item]
    if item.get("symbols") is True:
        parts.append("symbols")
    if "width" in item:
        parts.append(f"{item['width']}x{item['height']}")
    return ".".join(parts) or str(index)


def flatten(report, prefix=""):
    """Collect every measured number under a dotted name."""
    if isinstance(report, dict):
        children = [(k, v) for k, v in report.items() if k not in SKIPPED]
    elif isinstance(report, list):
        children = [(label(v, i), v) for i, v in enumerate(report)]
    elif isinstance(report, bool) or not isinstance(report, (int, float)):
        return {}
    else:
        return {} if prefix in FIXED else {prefix: report}
    metrics = {}
    for name, value in children:
        metrics.update(flatten(value, f"{prefix}.{name}" if prefix else name))
    return metrics


def reasons(report):
    """Combine the reasons of the trial and its clips, which run as separate apps."""
    found = []
    parts = [("", report)]
    parts += [(k + ": ", v) for k, v in report.items() if isinstance(v, dict)]
    for name, part in parts:
        if part.get("valid", True):
            continue
        found += [name + reason for reason in part.get("reasons") or ["unknown"]]
    return found


def collect(versions, run, retries, trials):
    """Fill every slot, repeating an invalid trial before the next slot starts.

    Append to `trials` right away, so that a failure keeps what was measured.
    """
    for slot, version in enumerate(versions):
        for attempt in range(retries + 1):
            trial = {"slot": slot, "version": version, "attempt": attempt}
            trial.update(run(version))
            trials.append(trial)
            state = "valid" if trial["valid"] else ", ".join(trial["reasons"])
            print(f"[{slot + 1}/{len(versions)}] {version}: {state}", flush=True)
            if trial["valid"]:
                break
        if not any(t["report"] for t in trials if t["version"] == version):
            raise RuntimeError(
                f"{version} never left a report. Build it with --features measure-ui"
            )


def spread(values):
    """Summarize the values of one version."""
    return {
        "median": median(values),
        "min": min(values),
        "max": max(values),
        "count": len(values),
    }


def summarize(trials):
    """Compare every metric that both versions reported in a valid trial."""
    slots = {t["slot"]: flatten(t["report"]) for t in trials if t["valid"]}
    versions = {t["slot"]: t["version"] for t in trials}
    summary = {}
    for name in dict.fromkeys(name for values in slots.values() for name in values):
        sides = {"A": [], "B": []}
        for slot, values in slots.items():
            if name in values:
                sides[versions[slot]].append(values[name])
        if not all(sides.values()):
            continue
        deltas = []
        for first in range(0, len(versions), 2):
            pair = {
                versions[slot]: slots[slot][name]
                for slot in (first, first + 1)
                if name in slots.get(slot, {})
            }
            if len(pair) == 2:
                deltas.append(pair["B"] - pair["A"])
        a, b = spread(sides["A"]), spread(sides["B"])
        summary[name] = {
            "A": a,
            "B": b,
            "pairs": len(deltas),
            "pair_delta_median": median(deltas) if deltas else None,
            "overlap": a["min"] <= b["max"] and b["min"] <= a["max"],
        }
    return summary


def unmatched(trials):
    """Name the metrics that only one version reported, such as those of a failed scene."""
    names = {"A": {}, "B": {}}
    for trial in trials:
        if trial["valid"]:
            names[trial["version"]].update(flatten(trial["report"]))
    if not all(names.values()):
        return {"A": [], "B": []}  # A version without valid trials misses everything.
    return {
        "A": [name for name in names["A"] if name not in names["B"]],
        "B": [name for name in names["B"] if name not in names["A"]],
    }


def number(value):
    """Keep small times readable without giving large counts a fraction."""
    return f"{value:,.0f}" if abs(value) >= 1000 else f"{value:.4g}"


def table(summary):
    """List the headlines and every other metric whose ranges do not overlap."""
    rows = [
        "| Metric | A | B | Median of pair deltas (B - A) | Ranges |",
        "|---|---:|---:|---:|---|",
    ]
    names = [name for name in HEADLINES if name in summary]
    names += [n for n, m in summary.items() if n not in names and not m["overlap"]]
    for name in names:
        metric = summary[name]
        cells = [name]
        for side in (metric["A"], metric["B"]):
            low, high = number(side["min"]), number(side["max"])
            cells.append(f"{number(side['median'])} ({low} to {high})")
        delta = metric["pair_delta_median"]
        cells.append("no pair" if delta is None else number(delta))
        cells.append("overlap" if metric["overlap"] else "**apart**")
        rows.append("| " + " | ".join(cells) + " |")
    apart = sum(not metric["overlap"] for metric in summary.values())
    rows.append(f"\n{apart} of {len(summary)} metrics have ranges that do not overlap.")
    return "\n".join(rows)


def stop(process):
    """End the process and the app that it started."""
    if process.poll() == 0:
        return  # It has waited for the app.
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/T", "/F", "/PID", str(process.pid)],
            check=False,
            capture_output=True,
        )
    else:
        # The app stays in the group even if the process that started it has crashed.
        with contextlib.suppress(ProcessLookupError, PermissionError):
            os.killpg(process.pid, signal.SIGKILL)
    if process.poll() is None:
        process.kill()
    process.wait()


def run_trial(command, timeout=TIMEOUT):
    """Run one measurement. `command` gets the directory of the report as an argument."""
    with tempfile.TemporaryDirectory(prefix="hayatty-compare-") as folder:
        # Outside of the repository, whose HEAD is not the version under test.
        process = subprocess.Popen(
            [*command, folder],
            cwd=folder,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            start_new_session=os.name != "nt",
        )
        late = False
        try:
            process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            late = True
        finally:
            stop(process)
            # What an interrupted measurement could not remove itself.
            for left in Path(tempfile.gettempdir()).glob(f"hayatty-ui-*-{process.pid}"):
                shutil.rmtree(left, ignore_errors=True)
        if late:
            return {"valid": False, "reasons": ["timeout"], "report": None}
        paths = list(Path(folder).glob("hayatty-ui-*.json"))
        if len(paths) != 1:
            return {"valid": False, "reasons": ["no_report"], "report": None}
        report = json.loads(paths[0].read_text(encoding="utf-8"))
    found = reasons(report)
    if process.returncode and not found:
        found = [f"exit code {process.returncode}"]
    return {"valid": not found, "reasons": found, "report": report}


def git(*args):
    """Run git in this repository and return its output."""
    return subprocess.check_output(["git", "-C", str(ROOT), *args], text=True).strip()


def build(commit, folder):
    """Build a commit in a worktree of its own and keep only the executable.

    A shared target directory could hand one version the objects of the other.
    """
    tree = folder / f"tree-{commit[:12]}"
    executable = folder / f"hayatty-{commit[:12]}{EXE}"
    try:
        git("worktree", "add", "--detach", str(tree), commit)
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--release",
                "--manifest-path",
                str(tree / "spike/Cargo.toml"),
                "--package",
                "hayatty",
                "--features",
                "measure-ui",
                "--target-dir",
                str(tree / "spike/target"),
            ],
            check=True,
            cwd=tree,
        )
        shutil.copy2(tree / f"spike/target/release/hayatty{EXE}", executable)
    finally:
        if tree.exists():
            git("worktree", "remove", "--force", str(tree))
    return executable


def resolve(version, folder, built):
    """Accept an executable or anything that git can turn into a commit."""
    path = Path(version)
    if path.is_file():
        return {"name": version}, path.resolve()
    try:
        commit = git("rev-parse", "--verify", "--quiet", version + "^{commit}")
    except subprocess.CalledProcessError:
        raise SystemExit(f"{version} is neither an executable nor a commit") from None
    if commit not in built:
        built[commit] = build(commit, folder)
    return {"name": version, "commit": commit}, built[commit]


def positive(text):
    """Accept a count of at least one."""
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return value


def main():
    """Build first, measure afterwards and save the trials even after a failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("a", help="executable or commit to compare with")
    parser.add_argument("b", help="executable or commit under test")
    parser.add_argument(
        "--target",
        type=Path,
        default=ROOT / "spike/target",
        help="directory for the report",
    )
    parser.add_argument(
        "--rounds",
        type=positive,
        default=2,
        help="groups of four trials (default: 2, which gives four per version)",
    )
    parser.add_argument(
        "--retries",
        type=int,
        choices=range(6),
        default=2,
        help="times to repeat an invalid trial (default: 2)",
    )
    args = parser.parse_args()
    args.target.mkdir(parents=True, exist_ok=True)
    output = args.target.resolve() / f"hayatty-compare-{time.time_ns()}.json"
    trials = []
    with tempfile.TemporaryDirectory(prefix="hayatty-builds-") as folder:
        built, names, paths = {}, {}, {}
        for side, version in (("A", args.a), ("B", args.b)):
            names[side], paths[side] = resolve(version, Path(folder), built)
        try:
            collect(
                order(args.rounds),
                lambda side: run_trial([str(paths[side]), "--measure-ui"]),
                args.retries,
                trials,
            )
        finally:
            if trials:
                summary = summarize(trials)
                result = {
                    "schema": 1,
                    "versions": names,
                    "order": order(args.rounds),
                    "metrics": summary,
                    "only_in": unmatched(trials),
                    "trials": trials,
                }
                text = json.dumps(result, ensure_ascii=False, indent=2)
                output.write_text(text + "\n", encoding="utf-8")
                print(output)
    if not summary:
        raise SystemExit("No metric has a valid trial of both versions")
    print(table(summary))
    for side, names in result["only_in"].items():
        if names:
            print(f"Only {side} has {len(names)} more, such as {names[0]}.")
    missing = args.rounds * 4 - sum(trial["valid"] for trial in trials)
    if missing:
        raise SystemExit(f"{missing} trials stayed invalid. See {output}")


if __name__ == "__main__":
    # End the running app when a CI job or a terminal asks this process to stop.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    main()
