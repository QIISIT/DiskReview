"""Compare the previous and proposed release executables on one read-only fixture."""
from pathlib import Path
import argparse
from collections import Counter
import json
import os
import platform
from statistics import median
import subprocess
import sys
import tempfile
import time

from review import set_windows_fixture_owner


def measure(binary, folder):
    start = time.perf_counter_ns()
    p = subprocess.run([str(binary), "--scan-json", "--folder", str(folder)],
                       capture_output=True, check=True, timeout=120)
    elapsed_ms = (time.perf_counter_ns() - start) / 1e6
    report = json.loads(p.stdout)
    if report["stopped"] or report["limited"] or report["notes"]:
        raise ValueError("incomplete benchmark scan")
    return elapsed_ms, Counter((r["status"], r["size"]) for r in report["rows"])


def compare(before, after, directory, count=2000):
    samples = {"before": [], "after": []}
    binaries = {"before": before, "after": after}
    for i in range(count):
        (directory / ("entry-%05d.tmp" % i)).write_bytes(b"\xff\xd8\xff" + bytes(1021))
    reference = None
    for n in range(8):
        for name in (("before", "after") if n % 2 == 0 else ("after", "before")):
            elapsed, categories = measure(binaries[name], directory)
            if sum(categories.values()) != count or (reference is not None and categories != reference):
                raise ValueError("executables produced different or incomplete rows")
            reference = categories
            if n:
                samples[name].append(elapsed)
    return {name: {"bytes": binary.stat().st_size, "median_ms": round(median(samples[name]), 3),
                   "samples_ms": [round(s, 3) for s in samples[name]]}
            for name, binary in binaries.items()}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("before", type=Path)
    p.add_argument("after", type=Path)
    args = p.parse_args()
    if sys.platform == "win32":
        set_windows_fixture_owner()
    with tempfile.TemporaryDirectory() as tmp:
        numbers = compare(args.before.resolve(), args.after.resolve(), Path(tmp))
    print("DISKREVIEW_BENCHMARK " + json.dumps(numbers), flush=True)
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf8") as report:
            report.write("### " + platform.system() + " x86-64\n\n"
                         "2,000 local 1-KiB files, one warmup, seven alternating timed runs. "
                         "Elapsed time includes process startup and JSON output.\n\n"
                         "| Release | Median scan (ms) | Executable (bytes) |\n|---|---:|---:|\n")
            for name, n in numbers.items():
                report.write("| {} | {:.3f} | {} |\n".format(name, n["median_ms"], n["bytes"]))


if __name__ == "__main__":
    main()
