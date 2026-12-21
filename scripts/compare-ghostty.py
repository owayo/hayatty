"""Measure macOS terminal throughput with make compare-ghostty on an idle desktop."""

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
    return subprocess.check_output(args, text=True, timeout=5).strip()


def terminal_pid(executable):
    # A login helper can sit between the terminal and the test shell.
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
    app = output("/usr/bin/lsappinfo", "front")
    info = output("/usr/bin/lsappinfo", "info", "-only", "pid", app)
    return bool(re.search(rf"\bpid\s*=\s*{pid}\b", info))


def expect_cursor(row, col):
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


def measure(path, pid):
    size = path.stat().st_size
    os.write(1, b"\x1b[0m\x1b[2J\x1b[H")
    expect_cursor(1, 1)
    before = foreground(pid)
    start = time.perf_counter()
    subprocess.run(["/bin/cat", path], check=True)
    expect_cursor(40, 1)
    seconds = time.perf_counter() - start
    after = foreground(pid)
    if os.get_terminal_size(1) != (120, 40):
        raise RuntimeError("Terminal resized during benchmark")
    return {"bytes": size, "seconds": seconds, "foreground": [before, after]}


def run_in_terminal(case, executable, offset):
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


def launch(root, app, block):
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
        str(block * 2),
    ]
    driver.write_text("#!/bin/sh\nexec " + shlex.join(args) + "\n")
    driver.chmod(0o700)
    print(f"Running {app} (block {block + 1}/2)", flush=True)
    if app == "Hayatty":
        config = case / "hayatty"
        config.mkdir()
        (config / "config.toml").write_text(CONFIG)
        # Content size in points for 120 x 40 at Menlo 13 with the sidebar hidden.
        (config / "window-size.json").write_text("[996,765]")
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
    print("| Input | Pairs | Hayatty MB/s | Ghostty MB/s | Hayatty / Ghostty |")
    print("|---|---:|---:|---:|---:|")
    for name in INPUTS:
        rates = []
        for block in blocks:
            for i in range(REPEATS):
                pair = [block[app][i][name] for app in ("Hayatty", "Ghostty")]
                if all(row["foreground"] == [True, True] for row in pair):
                    rates.append([row["bytes"] / 1e6 / row["seconds"] for row in pair])
        if not rates:
            raise RuntimeError(
                f"No foreground pairs for {name}. Leave the test windows in front."
            )
        h, g = map(median, zip(*rates))
        print(f"| {name} | {len(rates)} | {h:.1f} | {g:.1f} | {h / g:.0%} |")


def compare(target):
    if not GHOSTTY.is_dir():
        sys.exit(f"Install Ghostty at {GHOSTTY} first.")
    release = target / "release"
    version = output(GHOSTTY / "Contents/MacOS/ghostty", "+version").splitlines()[0]
    info = {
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
        for i, order in enumerate([("Hayatty", "Ghostty"), ("Ghostty", "Hayatty")]):
            blocks.append({app: launch(root, app, i) for app in order})

    path = target / time.strftime("throughput-%Y%m%d-%H%M%S.json")
    with path.open("x") as f:
        json.dump({**info, "blocks": blocks}, f, indent=2)
    print(f"Raw measurements saved to {path}")
    report(blocks)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--worker"]:
        case = Path(sys.argv[2])
        try:
            rows = {"runs": run_in_terminal(case, sys.argv[3], int(sys.argv[4]))}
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
    elif len(sys.argv) == 2 and sys.platform == "darwin":
        compare(Path(sys.argv[1]))
    else:
        sys.exit("Run make compare-ghostty on macOS.")
