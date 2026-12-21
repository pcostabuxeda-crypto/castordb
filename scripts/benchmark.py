"""Measure how fast a database app starts and how much memory it uses (Windows only).

Usage:
    python scripts/benchmark.py [--name N] [--version V] [--size PATH] [--out FILE]
                                [--runs 5] [--rows 1000000] [--settle 5] [-- COMMAND ...]

COMMAND defaults to `target/release/castordb.exe {db}`. `{db}` is replaced with the
path of a generated SQLite file holding one `orders` table with --rows rows, so the
same script can measure other apps, for example:

    python scripts/benchmark.py --name "DB Browser for SQLite" --version 3.13.1 \
        --size "C:/Program Files/DB Browser for SQLite" --out docs/benchmarks/db4s.json \
        -- "C:/Program Files/DB Browser for SQLite/DB Browser for SQLite.exe" {db}

--size is the file or install folder whose disk size is reported (default: the
executable). --out also writes the JSON summary to a file, which
scripts/benchmark_cards.py turns into the README cards.

Each run starts the command, records the time until a visible titled window appears,
waits --settle seconds, adds up the memory of the whole process tree (Electron and
Java apps run several processes) and kills the tree. The first run is reported on its
own because the OS file cache is cold then.
"""

import argparse
import ctypes
import ctypes.wintypes as wt
import json
import sqlite3
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
user32 = ctypes.WinDLL("user32", use_last_error=True)
psapi = ctypes.WinDLL("psapi", use_last_error=True)

TH32CS_SNAPPROCESS = 0x2
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000


class ProcessEntry(ctypes.Structure):
    _fields_ = [
        ("dwSize", wt.DWORD),
        ("cntUsage", wt.DWORD),
        ("th32ProcessID", wt.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t),
        ("th32ModuleID", wt.DWORD),
        ("cntThreads", wt.DWORD),
        ("th32ParentProcessID", wt.DWORD),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", wt.DWORD),
        ("szExeFile", ctypes.c_char * 260),
    ]


class MemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD),
        ("PageFaultCount", wt.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
    ]


kernel32.CreateToolhelp32Snapshot.restype = wt.HANDLE
kernel32.OpenProcess.restype = wt.HANDLE
WNDENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)


def process_tree(root_pid):
    """PIDs of `root_pid` and all its descendants."""
    snapshot = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    parents = {}
    entry = ProcessEntry(dwSize=ctypes.sizeof(ProcessEntry))
    ok = kernel32.Process32First(snapshot, ctypes.byref(entry))
    while ok:
        parents[entry.th32ProcessID] = entry.th32ParentProcessID
        ok = kernel32.Process32Next(snapshot, ctypes.byref(entry))
    kernel32.CloseHandle(snapshot)
    tree = {root_pid}
    grew = True
    while grew:
        children = {pid for pid, parent in parents.items() if parent in tree and pid != parent}
        grew = not children <= tree
        tree |= children
    return tree


def visible_window(pids):
    """True when one of `pids` owns a visible top-level window with a title."""
    found = []

    def check(hwnd, _):
        pid = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value in pids and user32.IsWindowVisible(hwnd) and user32.GetWindowTextLengthW(hwnd):
            found.append(hwnd)
            return False
        return True

    user32.EnumWindows(WNDENUMPROC(check), 0)
    return bool(found)


def memory(pids):
    """(private bytes, working set) summed over `pids`, in MiB."""
    private = working = 0
    for pid in pids:
        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            continue
        counters = MemoryCounters(cb=ctypes.sizeof(MemoryCounters))
        if psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
            private += counters.PrivateUsage
            working += counters.WorkingSetSize
        kernel32.CloseHandle(handle)
    return private / 2**20, working / 2**20


def disk_size(path):
    if path.is_file():
        return path.stat().st_size
    return sum(f.stat().st_size for f in path.rglob("*") if f.is_file())


def make_database(path, rows):
    if path.exists():
        with sqlite3.connect(path) as db:
            if db.execute("SELECT count(*) FROM orders").fetchone()[0] == rows:
                return
        path.unlink()
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as db:
        db.execute(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer TEXT, amount REAL,"
            " created TEXT, note TEXT)"
        )
        db.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?)"
            " INSERT INTO orders SELECT i, 'customer ' || (i % 5000), (i % 100000) / 100.0,"
            " date('2020-01-01', '+' || (i % 2000) || ' days'), hex(randomblob(16)) FROM n",
            (rows,),
        )


def run_once(command, settle, timeout=60):
    start = time.perf_counter()
    process = subprocess.Popen(command)
    try:
        while not visible_window(process_tree(process.pid)):
            if process.poll() is not None:
                raise RuntimeError(f"{command[0]} exited with status {process.returncode}")
            if time.perf_counter() - start > timeout:
                raise RuntimeError(f"no window after {timeout} s")
            time.sleep(0.01)
        startup = time.perf_counter() - start
        time.sleep(settle)
        private, working = memory(process_tree(process.pid))
    finally:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(process.pid)], capture_output=True)
        process.wait()
    return {"startup_s": startup, "private_mib": private, "working_set_mib": working}


def main():
    if sys.platform != "win32":
        sys.exit("benchmark.py measures Windows processes only")
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--rows", type=int, default=1_000_000)
    parser.add_argument("--name", default="CastorDB")
    parser.add_argument("--version", default="")
    parser.add_argument("--size", type=Path, help="file or folder whose disk size is reported")
    parser.add_argument("--out", type=Path, help="also write the JSON summary here")
    parser.add_argument("--settle", type=float, default=5.0, help="seconds to wait before reading memory")
    parser.add_argument("command", nargs="*", default=[str(ROOT / "target/release/castordb.exe"), "{db}"])
    args = parser.parse_args()

    db = ROOT / f"target/benchmark/orders-{args.rows}.db"
    make_database(db, args.rows)
    command = [part.replace("{db}", str(db)) for part in args.command]
    sized = args.size or Path(command[0])

    runs = []
    for index in range(args.runs + 1):
        result = run_once(command, args.settle)
        runs.append(result)
        print(f"run {index}: " + ", ".join(f"{k} {v:.2f}" for k, v in result.items()), flush=True)
        time.sleep(1)

    warm = runs[1:] or runs
    summary = {
        "name": args.name,
        "version": args.version,
        "executable": Path(command[0]).name,  # no local paths in published results
        "size_mib": disk_size(sized) / 2**20,
        "database_rows": args.rows,
        "first_run": runs[0],
        "median": {key: statistics.median(run[key] for run in warm) for key in runs[0]},
        "runs": runs,
    }
    text = json.dumps(summary, indent=2)
    print(text)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
