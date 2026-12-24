"""Compare throughput and resource use in separate runs on an idle Mac."""

import json
import os
import re
import select
import shlex
import subprocess
import sys
import tempfile
import termios
import time
import tty
from pathlib import Path
from statistics import median

INPUTS = ("ascii", "japanese", "sgr", "gauge")
REPEATS = 3
GHOSTTY = Path("/Applications/Ghostty.app")
WINDOW = Path(__file__).with_name("measurement-window.json")
CONFIG = """\
single-window = false
confirm-workspace-close = false
show-sidebar = false
show-git-diff = false
restore-workspaces = false
terminal-font-size = 13
terminal-font-latin = "Menlo"

[scrollback]
limit-per-terminal = "16MiB"
"""


def output(*args):
    """Read one short response from a system command."""
    return subprocess.check_output(args, text=True, timeout=5).strip()


def terminal_pid(executable):
    """Walk past login helpers to find the terminal that owns this shell."""
    pid = os.getppid()
    while pid > 1:
        parent, command = output("/bin/ps", "-p", str(pid), "-o", "ppid=,comm=").split(
            maxsplit=1
        )
        if command == executable:
            return pid
        pid = int(parent)
    raise RuntimeError("Could not identify the benchmark terminal")


def foreground(pid):
    """Check the exact process, since another copy may already be open."""
    app = output("/usr/bin/lsappinfo", "front")
    info = output("/usr/bin/lsappinfo", "info", "-only", "pid", app)
    return bool(re.search(rf"\bpid\s*=\s*{pid}\b", info))


def expect_cursor(row, col):
    """Wait for a cursor position report, which can arrive in fragments."""
    os.write(1, b"\x1b[6n")
    deadline = time.monotonic() + 8
    buf = b""
    while len(buf) < 4096:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([0], [], [], remaining)[0]:
            break
        part = os.read(0, 1024)
        if not part:
            break
        buf += part
        match = re.search(rb"\x1b\[(\d+);(\d+)R", buf)
        if match:
            pos = tuple(map(int, match.groups()))
            if pos != (row, col):
                raise RuntimeError(f"Expected cursor at {(row, col)}, got {pos}")
            return
    raise TimeoutError("No cursor position report")


def reset_screen():
    """Start each output sequence at the top left."""
    os.write(1, b"\x1b[0m\x1b[2J\x1b[H")
    expect_cursor(1, 1)


def measure(path, pid):
    """Time cat and the final report, keeping focus checks outside the timer."""
    size = path.stat().st_size
    reset_screen()
    before = foreground(pid)
    start = time.perf_counter()
    subprocess.run(["/bin/cat", path], check=True)
    expect_cursor(40, 1)
    seconds = time.perf_counter() - start
    after = foreground(pid)
    if os.get_terminal_size(1) != (120, 40):
        raise RuntimeError("Terminal resized during benchmark")
    return {"bytes": size, "seconds": seconds, "foreground": [before, after]}


def resource_interval(probe, pid, paths=()):
    """Sample process counters around five idle seconds or one continuous stream."""
    reset_screen()
    if not paths:
        time.sleep(1)  # Let the window settle after clearing the screen.
    before = foreground(pid)
    start = probe()
    if paths:
        subprocess.run(["/bin/cat", *paths], check=True)
        expect_cursor(40, 1)
    else:
        time.sleep(5)
    end = probe()
    after = foreground(pid)
    if os.get_terminal_size(1) != (120, 40):
        raise RuntimeError("Terminal resized during benchmark")
    return {
        "foreground": [before, after],
        "bytes": sum(path.stat().st_size for path in paths),
        "wall_ns": end["wall_ns"] - start["wall_ns"],
        "cpu_ns": end["cpu_ns"] - start["cpu_ns"],
        "wakeups": end["wakeups"] - start["wakeups"],
        "footprint_bytes": end["footprint_bytes"],
    }


def measure_resources(data, pid, block):
    """Record idle use, memory after 100k lines and load from 12 mixed logs."""

    def probe():
        return json.loads(output(data.parent / "terminal-usage", str(pid)))

    def settled(run):
        time.sleep(2)
        run["settled_bytes"] = probe()["footprint_bytes"]
        run["settled_foreground"] = foreground(pid)

    idle = resource_interval(probe, pid)
    warm = measure(data / "ascii.warm", pid)
    settled(warm)
    paths = []
    for rep in range(REPEATS):
        i = (block + rep) % len(INPUTS)
        paths.extend(data / f"{name}.log" for name in INPUTS[i:] + INPUTS[:i])
    load = resource_interval(probe, pid, paths)
    settled(load)
    return {"idle": idle, "ascii_100k": warm, "load": load}


def run_in_terminal(case, executable, offset, mode="throughput"):
    """Warm up each workload, then rotate the input order on each pass."""
    pid = terminal_pid(executable)
    data = case.parent / "inputs"
    saved = termios.tcgetattr(0)
    try:
        tty.setraw(0)
        time.sleep(1.2)
        grid = os.get_terminal_size(1)
        if grid != (120, 40):
            raise RuntimeError(f"Expected 120 columns and 40 rows, got {grid}")
        os.write(1, b"\x1b[?25l\x1b[999;999H")
        expect_cursor(40, 120)
        if mode == "resources":
            return measure_resources(data, pid, offset)
        for name in INPUTS:
            measure(data / f"{name}.warm", pid)
        runs = []
        for rep in range(REPEATS):
            i = (rep + offset) % len(INPUTS)
            runs.append({})
            for name in INPUTS[i:] + INPUTS[:i]:
                time.sleep(0.23)
                runs[-1][name] = measure(data / f"{name}.log", pid)
        return runs
    finally:
        termios.tcsetattr(0, termios.TCSANOW, saved)
        os.write(1, b"\x1b[0m\x1b[?25h")


def launch(root, app, block, mode="throughput"):
    """Run one isolated app instance with this script as its test shell."""
    case = root / f"{app}-{block}"
    case.mkdir()
    bundle = root / "Hayatty.app" if app == "Hayatty" else GHOSTTY
    executable = bundle / "Contents/MacOS" / app.lower()
    driver = case / "driver"
    args = [
        "/usr/bin/python3",
        "-I",
        str(Path(__file__).resolve()),
        "--worker",
        str(case),
        str(executable),
        str(block if mode == "resources" else block * 2),
        mode,
    ]
    driver.write_text("#!/bin/sh\nexec " + shlex.join(args) + "\n")
    driver.chmod(0o700)
    print(f"Running {app} ({mode}, block {block + 1})", flush=True)
    if app == "Hayatty":
        config = case / "hayatty"
        config.mkdir()
        (config / "config.toml").write_text(CONFIG)
        # Content size in points for 120 x 40 at Menlo 13 with the sidebar hidden.
        size = json.loads(WINDOW.read_text())["macos_content"]
        (config / "window-size.json").write_text(json.dumps(size))
        env = dict(os.environ, SHELL=str(driver), XDG_CONFIG_HOME=str(case))
        proc = subprocess.Popen(
            [executable], cwd=case, env=env, stdin=subprocess.DEVNULL
        )
    else:
        proc = subprocess.Popen(
            [
                "/usr/bin/open",
                "-n",
                "-W",
                bundle,
                "--args",
                "--config-default-files=false",
                "--window-save-state=never",
                "--window-width=120",
                "--window-height=40",
                "--font-family=Menlo",
                "--font-size=13",
                "--cursor-style-blink=false",
                "--scrollback-limit-bytes=16777216",
                "--shell-integration=none",
                "--quit-after-last-window-closed=true",
                f"--working-directory={case}",
                "-e",
                str(driver),
            ]
        )

    result = case / "result.json"
    try:
        deadline = time.monotonic() + 150
        while (
            proc.poll() is None and not result.exists() and time.monotonic() < deadline
        ):
            time.sleep(0.2)
        if not result.exists():
            raise RuntimeError(f"{app} did not return measurements")
        rows = json.loads(result.read_text())
        if "error" in rows:
            raise RuntimeError(f"{app} failed: {rows['error']}")
        return rows["runs"]
    finally:
        # Only manage our child (Hayatty or the open helper), never an existing app.
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.terminate()
            proc.wait(timeout=5)


def report(blocks):
    """Compare medians using only matching foreground runs from both apps."""
    print("| Input | Pairs | Hayatty MB/s | Ghostty MB/s | Hayatty / Ghostty |")
    print("|---|---:|---:|---:|---:|")
    for name in INPUTS:
        rates = []
        for block in blocks:
            if len(block["Hayatty"]) != len(block["Ghostty"]):
                raise ValueError("Unpaired runs")
            for left, right in zip(block["Hayatty"], block["Ghostty"]):
                pair = left[name], right[name]
                if pair[0]["bytes"] != pair[1]["bytes"]:
                    raise ValueError(f"Different input sizes for {name}")
                if all(row["foreground"] == [True, True] for row in pair):
                    rates.append([row["bytes"] / 1e6 / row["seconds"] for row in pair])
        if not rates:
            raise RuntimeError(
                f"No foreground pairs for {name}. Leave the test windows in front."
            )
        h, g = zip(*rates)
        ratio = median(h) / median(g)
        print(f"| {name} | {len(rates)} | {spread(h)} | {spread(g)} | {ratio:.0%} |")


def spread(rates, digits=1):
    """Format the median and the observed range."""
    return (
        f"{median(rates):.{digits}f} ({min(rates):.{digits}f}–{max(rates):.{digits}f})"
    )


def report_resources(blocks):
    """Use the same eligible pairs for all resource metrics in each session."""
    pairs = []
    for block in blocks:
        pair = block["Hayatty"], block["Ghostty"]
        for stage in ("ascii_100k", "load"):
            if pair[0][stage]["bytes"] != pair[1][stage]["bytes"]:
                raise ValueError(f"Different input sizes for {stage}")
        if all(
            app[stage]["foreground"] == [True, True]
            and (stage == "idle" or app[stage]["settled_foreground"])
            for app in pair
            for stage in ("idle", "ascii_100k", "load")
        ):
            pairs.append(pair)
    if not pairs:
        raise RuntimeError("No foreground pairs. Leave the test windows in front.")

    def row(label, stage, value, digits=1):
        h, g = (
            spread([value(app[stage]) for app in group], digits)
            for group in zip(*pairs)
        )
        print(f"| {label} | {h} | {g} |")

    def cpu(run):
        return 100 * run["cpu_ns"] / run["wall_ns"]

    print(f"Foreground pairs: {len(pairs)}/{len(blocks)}")
    print("| Metric | Hayatty | Ghostty |")
    print("|---|---:|---:|")
    row("Idle MiB", "idle", lambda r: r["footprint_bytes"] / 2**20)
    row("After 100k lines MiB", "ascii_100k", lambda r: r["settled_bytes"] / 2**20)
    row("After mixed logs MiB", "load", lambda r: r["settled_bytes"] / 2**20)
    row("Idle CPU %", "idle", cpu, 2)
    row("Idle interrupt wakeups/s", "idle", lambda r: r["wakeups"] * 1e9 / r["wall_ns"])
    row("Mixed logs CPU %", "load", cpu)
    row("Mixed logs CPU seconds", "load", lambda r: r["cpu_ns"] / 1e9, 2)
    row("Mixed logs elapsed seconds", "load", lambda r: r["wall_ns"] / 1e9, 2)


def print_report(data):
    """Replay both modes, including the original throughput-only files."""
    if data.get("mode", "throughput") == "resources":
        report_resources(data["blocks"])
    else:
        report(data["blocks"])


def compare(target, mode="throughput"):
    """Use a temporary release bundle and alternate launch order between blocks."""
    if not GHOSTTY.is_dir():
        sys.exit(f"Install Ghostty at {GHOSTTY} first.")
    release = target / "release"
    version = output(GHOSTTY / "Contents/MacOS/ghostty", "+version").splitlines()[0]
    info = {
        "mode": mode,
        "ghostty": version,
        "macos": output("/usr/bin/sw_vers", "-productVersion"),
        "cpu": output("/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"),
        "memory_bytes": int(output("/usr/sbin/sysctl", "-n", "hw.memsize")),
    }
    if Path(".git").exists():
        info["commit"] = output("git", "rev-parse", "HEAD")
    print(info, flush=True)
    with tempfile.TemporaryDirectory(prefix="hayatty-") as tmp:
        root = Path(tmp).resolve()
        orders = [("Hayatty", "Ghostty"), ("Ghostty", "Hayatty")]
        if mode == "resources":
            orders *= 2
            subprocess.run(
                [
                    "/usr/bin/clang",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    "scripts/terminal-usage.c",
                    "-o",
                    root / "terminal-usage",
                ],
                check=True,
            )
        subprocess.run(
            [
                "bash",
                "packaging/bundle-macos.sh",
                release / "hayatty",
                root / "Hayatty.app",
            ],
            check=True,
        )
        data = root / "inputs"
        subprocess.run([release / "examples/throughput-inputs", data], check=True)
        subprocess.run(
            ["/bin/cat", *data.glob("*.log")], check=True, stdout=subprocess.DEVNULL
        )
        blocks = []
        for i, order in enumerate(orders):
            blocks.append({app: launch(root, app, i, mode) for app in order})

    result = {**info, "blocks": blocks}
    path = target / time.strftime(f"{mode}-%Y%m%d-%H%M%S.json")
    with path.open("x") as f:
        json.dump(result, f, indent=2)
    print(f"Raw measurements saved to {path}")
    print_report(result)


if __name__ == "__main__":
    if len(sys.argv) in (5, 6) and sys.argv[1] == "--worker":
        case = Path(sys.argv[2])
        try:
            rows = {
                "runs": run_in_terminal(
                    case, sys.argv[3], int(sys.argv[4]), *sys.argv[5:]
                )
            }
        except (
            OSError,
            RuntimeError,
            ValueError,
            subprocess.SubprocessError,
            termios.error,
        ) as error:
            rows = {"error": str(error)}
        tmp = case / "partial.json"
        tmp.write_text(json.dumps(rows))
        tmp.rename(case / "result.json")
    elif len(sys.argv) == 3 and sys.argv[1] == "--report":
        print_report(json.loads(Path(sys.argv[2]).read_text()))
    elif (
        len(sys.argv) >= 2
        and sys.argv[2:] in ([], ["--resources"])
        and not sys.argv[1].startswith("-")
        and sys.platform == "darwin"
    ):
        compare(Path(sys.argv[1]), "resources" if sys.argv[2:] else "throughput")
    else:
        sys.exit("Run make compare-ghostty on macOS.")
