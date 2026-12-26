# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# ======================================================================
# Imports
# ======================================================================

import argparse
import base64
import csv
import datetime
import io
import itertools
import json
import math
import os
import pathlib
import platform
import random
import re
import signal
import statistics
import subprocess
import sys
import time
from typing import Optional

# ======================================================================
# Constants
# ======================================================================

MICROVM_MACHINE_TYPE = "microvm"
IS_WINDOWS = platform.system() == "Windows"
DEFAULT_RUNNER_LABEL = "windows-baremetal" if IS_WINDOWS else "linux-baremetal"
NANVIX_BENCH_BINARY = "nanvix-bench.exe" if IS_WINDOWS else "nanvix-bench.elf"
PERCENTILES = ["p50", "p95", "p99"]
PERF_TIMINGS_MARKER = "PERF_TIMINGS:"
WARM_START_VMM_SIZES = ["32B", "1KiB", "4KiB", "8KiB", "16KiB", "32KiB", "64KiB"]
WARM_START_SOCKET_SIZES = ["32B", "1KiB", "4KiB", "8KiB", "16KiB"]
WARM_START_GATEWAY_SIZES = ["32B", "64B", "128B", "256B", "512B", "1KiB", "4KiB"]
WARM_START_VMM_MIN_PAYLOAD_SIZE = 4
X86_64_ARCH = "X64"

# ======================================================================
# Benchmark Names
# ======================================================================

BOOT_TIME_BENCH = "boot-time"
COLD_START_BENCH = "cold-start"
COLD_START_UVM_BENCH = "cold-start-uvm"
DENSITY_BENCH = "density"
SNAPSHOT_RESTORE_BENCH = "snapshot-restore"
SYSCALL_BENCH = "syscall-bench"
VFS_BENCH = "vfs-bench"
WARM_START_GATEWAY_BENCH = "warm-start-gateway"
WARM_START_VMM_BENCH = "warm-start-vmm"
WARM_START_SOCKET_BENCH = "warm-start-socket"
PAYLOAD_SIZE_BENCHMARKS = [
    WARM_START_GATEWAY_BENCH,
    WARM_START_VMM_BENCH,
    WARM_START_SOCKET_BENCH,
]
SIZE_SWEEP_BENCHMARKS = {
    WARM_START_GATEWAY_BENCH: WARM_START_GATEWAY_SIZES,
    WARM_START_VMM_BENCH: WARM_START_VMM_SIZES,
    WARM_START_SOCKET_BENCH: WARM_START_SOCKET_SIZES,
}
SIZE_AWARE_BENCHMARKS = SIZE_SWEEP_BENCHMARKS

# Start distinct histories for the standalone implementations while preserving the public
# benchmark names used by the command-line interface.
RESULT_FILE_BENCHMARK_SUFFIX = "-standalone"

# ======================================================================
# Benchmark Constants
# ======================================================================

# Per-benchmark timeout in seconds. Long-running benchmarks (e.g. size sweeps)
# can take many minutes on resource-constrained GitHub runners. A 45-minute
# timeout provides headroom while preventing indefinite hangs.
BENCHMARK_TIMEOUT_SECS = 45 * 60

# Timeout, in seconds, of `nanvix-bench -help`, whose output tells whether nanvix-bench accepts
# -bin-dir.
NANVIX_BENCH_HELP_TIMEOUT_SECS = 60

# Benchmarks that report simple p50/p95/p99 percentile values.
PERCENTILE_BENCHMARKS = [
    BOOT_TIME_BENCH,
    COLD_START_BENCH,
    COLD_START_UVM_BENCH,
    SNAPSHOT_RESTORE_BENCH,
]

# Benchmarks that report per-operation percentile tables, one table per section.
OPERATION_BENCHMARKS = [
    SYSCALL_BENCH,
    VFS_BENCH,
]

# Benchmarks that report percentile tables, one table per section: the operation benchmarks, and
# density, which reports the host memory of User VMs (in KiB) and the time that they take to start
# (in us), in one table each. The standard suite does not run density.
TABLE_BENCHMARKS = OPERATION_BENCHMARKS + [DENSITY_BENCH]

# Every benchmark the standard suite runs, in display order. Used as the
# default --benchmarks value for ci-url.
ALL_BENCHMARKS: list[str] = (
    PERCENTILE_BENCHMARKS + OPERATION_BENCHMARKS + list(SIZE_SWEEP_BENCHMARKS)
)

# Metric that ab-gate checks for each benchmark of PERCENTILE_BENCHMARKS.
GATED_METRIC = "p50"

# ======================================================================
# A/B Comparison Constants
# ======================================================================

# Sides of an A/B comparison: the build under test (head) and the build that it is compared with
# (base).
AB_BASE = "base"
AB_HEAD = "head"

# By default, the ab command runs 10 rounds of 20 iterations per benchmark and side, which measures
# as many iterations per side as two runs of the run command with its default iterations.
AB_DEFAULT_ROUNDS = 10
AB_DEFAULT_ITERATIONS = 20

# Confidence level, in percent, of the bootstrap intervals that the ab command reports.
AB_CONFIDENCE_PCT = 95

# Defaults of the bootstrap. The seed is fixed, so that the intervals are reproducible.
AB_DEFAULT_RESAMPLES = 10000
AB_DEFAULT_SEED = 0

# Files that the ab command writes to its output directory, and their columns.
AB_ROUNDS_FILENAME = "nanvix_bench_ab_rounds.csv"
AB_ROUNDS_COLUMNS = ["benchmark", "round", "side"] + PERCENTILES
AB_SUMMARY_FILENAME = "nanvix_bench_ab_summary.csv"
AB_SUMMARY_COLUMNS = [
    "benchmark",
    "metric",
    "rounds",
    "iterations",
    "base_median",
    "head_median",
    "ratio",
    "ci_low",
    "ci_high",
    "confidence",
    "resamples",
    "seed",
]

# History of the ratios of a runner's A/B comparisons with the anchor of the hosted trends (see the
# ab-persist command), per machine type and architecture.
AB_TREND_FILENAME_PREFIX = "nanvix_bench_ab_trend"
AB_TREND_COLUMNS = [
    "date",
    "commit",
    "anchor",
    "benchmark",
    "anchor_median",
    "head_median",
    "ratio",
    "ci_low",
    "ci_high",
]

# ======================================================================
# Performance Counters Constants
# ======================================================================

# With -counters, nanvix-bench reports how each performance counter counts, or why it is
# unavailable, in a table whose header starts with these fields, before the benchmark. After the
# results, it prints a table of the statistics of the counters of each group of samples, titled
# "Counters of <table> (<mode>)": the table names the counted process, the span of a sample, and
# the group, if any, and the mode tells how the counters count (see the Performance Counters section
# of doc/benchmark.md). An empty line ends the report and each table.
COUNTERS_REPORT_HEADER = ["Counter", "Status"]
COUNTERS_TITLE_PREFIX = "Counters of "
COUNTERS_TITLE_RE = re.compile(r"(?P<table>.+?)(?: \((?P<mode>[^()]*)\))?")

# Row of a table of counters: the name of a counter, which may contain spaces, its number of
# samples, and its p50, p95, and p99 ("-" without samples).
COUNTERS_ROW_RE = re.compile(
    r"(?P<counter>\S.*?)\s+(?P<samples>\d+)\s+(?P<p50>-|[\d.]+)\s+(?P<p95>-|[\d.]+)"
    r"\s+(?P<p99>-|[\d.]+)"
)
COUNTERS_COLUMNS = ["table", "mode", "counter", "samples"] + PERCENTILES

# Files that the run command writes next to the results with --counters: the rows of the tables of
# counters (a "commit" column, then COUNTERS_COLUMNS), and the report and tables as nanvix-bench
# printed them.
RUN_COUNTERS_SUFFIX = "-counters.csv"
RUN_COUNTERS_REPORT_SUFFIX = "-counters.txt"

# Files that the ab command writes to its output directory with --counters: the rows of the tables
# of counters of each benchmark and side, the report and tables as nanvix-bench printed them, and a
# Markdown table that compares the p50 of each counter of both sides, for the job summary.
AB_COUNTERS_FILENAME = "nanvix_bench_ab_counters.csv"
AB_COUNTERS_COLUMNS = ["benchmark", "side"] + COUNTERS_COLUMNS
AB_COUNTERS_REPORT_FILENAME = "nanvix_bench_ab_counters.txt"
AB_COUNTERS_SUMMARY_FILENAME = "nanvix_bench_ab_counters.md"

# Minimum time that the counting pass of the ab command may take, in seconds. It may take as long
# as the rounds took, which, with the default 10 rounds, is ten times what it needs, as it runs
# each benchmark once on each build. Its runs time out within this budget, and it stops when the
# budget runs out, so that a stalled run cannot keep a CI job from reporting the comparison in time.
AB_COUNTERS_MIN_BUDGET_SECS = 5 * 60

# History of the counters of the head of a runner's A/B comparisons with the anchor of the hosted
# trends (see the ab-persist command), per machine type and architecture.
AB_COUNTERS_HISTORY_FILENAME_PREFIX = "nanvix_bench_ab_counters"
AB_COUNTERS_HISTORY_COLUMNS = ["date", "commit", "benchmark"] + COUNTERS_COLUMNS

# ======================================================================
# Helper Functions
# ======================================================================


def _positive_int(value: str) -> int:
    """Argparse type: require a positive integer (> 0)."""
    try:
        ivalue = int(value)
    except ValueError:
        raise argparse.ArgumentTypeError(f"invalid int value: '{value}'")
    if ivalue <= 0:
        raise argparse.ArgumentTypeError(f"must be a positive integer, got {ivalue}")
    return ivalue


def _positive_even_int(value: str) -> int:
    """Argparse type: require a positive even integer."""
    ivalue = _positive_int(value)
    if ivalue % 2 != 0:
        raise argparse.ArgumentTypeError(f"must be an even integer, got {ivalue}")
    return ivalue


def _non_negative_float(value: str) -> float:
    """Argparse type: require a finite, non-negative float (>= 0)."""
    try:
        fvalue = float(value)
    except ValueError:
        raise argparse.ArgumentTypeError(f"invalid float value: '{value}'")
    if math.isnan(fvalue) or math.isinf(fvalue) or fvalue < 0:
        raise argparse.ArgumentTypeError(
            f"must be a finite non-negative float, got {value}"
        )
    return fvalue


def _split_csv_arg(value: str) -> list[str]:
    """Split a comma-separated string, stripping whitespace and dropping empties."""
    return [item.strip() for item in value.split(",") if item.strip()]


def gen_filename_for_benchmark(benchmark: str, machine_type: str, arch: str) -> str:
    """Generate the CSV filename for a given benchmark, machine type, and architecture."""
    benchmark = f"{benchmark}{RESULT_FILE_BENCHMARK_SUFFIX}"
    benchmark = benchmark.replace("-", "_")
    return f"nanvix_bench_{benchmark}_{machine_type}_{arch}.csv"


def _format_size_key(size_bytes: int) -> str:
    """Format a byte size like nanvix-bench size-sweep output after normalization."""
    if size_bytes >= 1024 and size_bytes % 1024 == 0:
        return f"{size_bytes // 1024}KiB"
    return f"{size_bytes}B"


def _parse_percentile_values(benchmark: str, raw_stdout: str) -> dict[str, int]:
    """Extract p50/p95/p99 values from scalar percentile benchmark output."""
    # The snapshot-restore benchmark prints multiple percentile blocks
    # (Cold-start, Snapshot restore, Post-restore execution). Restrict
    # parsing to the headline "Snapshot restore (...)" section so the
    # CSV continues to track the same metric across releases. For all
    # other percentile benchmarks the full stdout is scanned.
    if benchmark == SNAPSHOT_RESTORE_BENCH:
        section_match = re.search(
            r"^Snapshot restore \(.*?\):\s*\n(?P<body>(?:[ \t]+.*\n?)+)",
            raw_stdout,
            re.MULTILINE,
        )
        if section_match is None:
            print(
                "ERROR: missing 'Snapshot restore (...)' section in "
                f"benchmark '{benchmark}' output"
            )
            raise ValueError("Missing 'Snapshot restore' section")
        search_scope = section_match.group("body")
    else:
        search_scope = raw_stdout

    pattern = re.compile(
        r"^\s*(p50|p95|p99)\s*:\s*([0-9]+)\s*us\b", re.IGNORECASE | re.MULTILINE
    )
    values: dict[str, int] = {}
    for k, v in pattern.findall(search_scope):
        values[k.lower()] = int(v)

    # Ensure all three percentiles are present.
    missing = [p for p in PERCENTILES if p not in values]
    if missing:
        print(
            f"ERROR: missing percentile values for benchmark '{benchmark}': {missing}"
        )
        raise ValueError("Missing percentile values in benchmark results")

    return values


def filter_benchmark_stdout(
    benchmark: str,
    raw_stdout: str,
    commit: str,
    expected_sizes: Optional[list[str]] = None,
) -> str:
    """
    Convert a benchmark's raw stdout into a formatted CSV string.

    Every CSV includes a ``commit`` column as the first field so that results
    can be accumulated over time in a single history file.

    # Parameters

    - ``benchmark``: Name of the benchmark.
    - ``raw_stdout``: Raw stdout captured from the benchmark binary.
    - ``commit``: Commit SHA to tag this result with.

    # Returns

    A CSV string (header + data rows) with the benchmark metrics.
    """
    if benchmark in PERCENTILE_BENCHMARKS:
        values = _parse_percentile_values(benchmark, raw_stdout)
        header = "commit," + ",".join(PERCENTILES)
        data = commit + "," + ",".join(str(values[p]) for p in PERCENTILES)
        filtered_stdout = header + "\n" + data

    elif benchmark in SIZE_SWEEP_BENCHMARKS:
        header = "commit,size," + ",".join(PERCENTILES)
        data_lines = []
        actual_sizes = []
        if expected_sizes is None:
            expected_sizes = SIZE_SWEEP_BENCHMARKS[benchmark]
        for line in raw_stdout.splitlines():
            if not line.strip():
                continue

            # Skip header lines.
            if line.lstrip().lower().startswith("size"):
                continue

            # Split line on tabs (one or more).
            parts = re.split(r"\t+", line.strip())
            if len(parts) < 4:
                print(f"ERROR: malformatted output from '{benchmark}' benchmark")
                raise ValueError("Malformed output")

            size = parts[0].rstrip(":").replace(" ", "")
            actual_sizes.append(size)
            p50, p95, p99 = parts[1:4]
            data_lines.append(",".join([commit, size, p50, p95, p99]))

        # Sanity check we have a value for each size.
        if actual_sizes != expected_sizes:
            print(f"ERROR: did not collect expected sizes in '{benchmark}'")
            print(f"ERROR: expected: {expected_sizes} - got: {actual_sizes}")
            raise ValueError("Not expected values.")

        filtered_stdout = header + "\n" + "\n".join(data_lines)

    elif benchmark in TABLE_BENCHMARKS:
        # Operation benchmarks print one table per section (e.g. mount mode
        # or serving component), and density one table per kind of metric
        # (memory or spin-up time). Each table has a header line followed by a
        # dash separator and then data rows.  Format per data row (Rust
        # `println!("{:<22} {:>8} {:>10} {:>10} {:>10}", ...)`):
        #   <operation>  <samples>  <p50>  <p95>  <p99>
        columns = ["commit", "section", "operation", "samples", "p50", "p95", "p99"]
        buf = io.StringIO()
        writer = csv.writer(buf, lineterminator="\n")
        writer.writerow(columns)

        current_section = ""
        row_count = 0
        for line in raw_stdout.splitlines():
            stripped = line.strip()
            if not stripped:
                continue

            # Detect section header (the header row starts with a
            # left-aligned section name followed by "Samples").
            if "Samples" in stripped and "p50" in stripped:
                # The section name is everything before the first column
                # header keyword.
                current_section = stripped.split("Samples")[0].strip()
                continue

            # Skip separator lines.
            if stripped.startswith("-"):
                continue

            # Parse data rows: operation (22 chars) then numeric columns.
            # Only accept rows after a section header has been detected to
            # avoid capturing preamble lines (e.g. FAT image statistics or
            # batch sizes).
            parts = stripped.split()
            if current_section and len(parts) >= 4:
                operation = parts[0]
                samples = parts[1]
                p50 = parts[2]
                p95 = parts[3]
                p99 = parts[4] if len(parts) > 4 else parts[3]
                writer.writerow(
                    [commit, current_section, operation, samples, p50, p95, p99]
                )
                row_count += 1

        if row_count == 0:
            print(f"ERROR: no data parsed from {benchmark} output")
            raise ValueError(f"No data in {benchmark} output")

        filtered_stdout = buf.getvalue().rstrip("\r\n")

    else:
        print(f"ERROR: unrecognized benchmark '{benchmark}'")
        raise ValueError("Unrecognized benchmark")

    return filtered_stdout


def _parse_counters(raw_stderr: str) -> tuple[list[dict[str, str]], str]:
    """
    Parse the performance counters that nanvix-bench prints to stderr with -counters.

    # Parameters

    - ``raw_stderr``: stderr of nanvix-bench.

    # Returns

    The rows of its tables of counters (see COUNTERS_COLUMNS), and its report on the counters and
    its tables, as it printed them (empty if it printed neither).
    """
    rows: list[dict[str, str]] = []
    lines: list[str] = []
    in_report = False
    title: Optional[re.Match] = None
    for line in raw_stderr.splitlines():
        fields = line.split()
        if not fields:
            in_report = False
            title = None
            continue
        if fields[:2] == COUNTERS_REPORT_HEADER:
            in_report = True
        elif line.startswith(COUNTERS_TITLE_PREFIX):
            title = COUNTERS_TITLE_RE.fullmatch(
                line[len(COUNTERS_TITLE_PREFIX) :].strip()
            )
            if lines:
                lines.append("")
        elif title is not None:
            # The header, the rule, and the reason why some iterations have no counts are not rows.
            row = COUNTERS_ROW_RE.fullmatch(line.strip())
            if row:
                rows.append({**title.groupdict(""), **row.groupdict()})
        elif not in_report:
            continue
        lines.append(line)
    return rows, "".join(f"{line}\n" for line in lines)


# ======================================================================
# Entrypoint Functions
# ======================================================================


def _kill_process_tree(proc: subprocess.Popen) -> None:
    """Forcefully terminate a process and all its descendants.

    On Unix, benchmarks run in their own session (``start_new_session=True``),
    so killing the process group (PGID == PID) reaps all grandchildren.

    On Windows, ``taskkill /F /T`` is used to terminate the entire process
    tree rooted at the child PID.
    """
    try:
        if IS_WINDOWS:
            subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        else:
            os.killpg(proc.pid, signal.SIGKILL)
    except OSError:
        pass  # Process (group) may already be gone.


def _run_with_timeout(
    cmd: str,
    *,
    timeout: int,
    capture_output: bool = False,
    check: bool = False,
) -> subprocess.CompletedProcess:
    """Run *cmd* in a new session, killing the entire process tree on timeout."""
    kwargs: dict = {
        "shell": True,
    }
    if IS_WINDOWS:
        kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
    else:
        kwargs["start_new_session"] = True
    if capture_output:
        kwargs["stdout"] = subprocess.PIPE
        kwargs["stderr"] = subprocess.PIPE

    proc = subprocess.Popen(cmd, **kwargs)
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        _kill_process_tree(proc)
        stdout, stderr = proc.communicate()
        raise subprocess.TimeoutExpired(
            proc.args, timeout, output=stdout, stderr=stderr
        )

    result = subprocess.CompletedProcess(proc.args, proc.returncode, stdout, stderr)
    if check and proc.returncode != 0:
        raise subprocess.CalledProcessError(proc.returncode, proc.args, stdout, stderr)
    return result


def _nanvix_bench_help_lists(bin_dir: str, option: str) -> bool:
    """
    Tell whether the help of the nanvix-bench binary of a build lists an option.

    # Parameters

    - ``bin_dir``: Directory of the build.
    - ``option``: Option of nanvix-bench (e.g., -bin-dir).

    # Returns

    False if the help of nanvix-bench does not list ``option``, as for builds that predate the
    option, which reject it. True otherwise, including if nanvix-bench prints no help, so that the
    benchmark run reports why nanvix-bench fails.
    """
    try:
        result = subprocess.run(
            [os.path.join(bin_dir, NANVIX_BENCH_BINARY), "-help"],
            capture_output=True,
            timeout=NANVIX_BENCH_HELP_TIMEOUT_SECS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return True
    # Match whole words only: the help also shows the path of nanvix-bench, which may contain the
    # option.
    return result.returncode != 0 or option.encode() in result.stdout.split()


def _nanvix_bench_accepts_bin_dir(bin_dir: str) -> bool:
    """
    Tell whether the nanvix-bench binary of a build accepts -bin-dir, from its help (see
    ``_nanvix_bench_help_lists()``).
    """
    return _nanvix_bench_help_lists(bin_dir, "-bin-dir")


def _nanvix_bench_accepts_counters(bin_dir: str) -> bool:
    """
    Tell whether the nanvix-bench binary of a build accepts -counters, from its help (see
    ``_nanvix_bench_help_lists()``).
    """
    return _nanvix_bench_help_lists(bin_dir, "-counters")


def _should_pass_bin_dir(bin_dir: str) -> bool:
    """
    Tell whether to pass -bin-dir to the nanvix-bench binary of a build.

    nanvix-bench runs the kernel, the guest programs, and nanvixd of the directory given with
    -bin-dir. A nanvix-bench that predates the option rejects it, and runs those of the checkout in
    which it was built instead: as before the option, its directory must then be the bin directory
    of a checkout, which is assumed to be that one.

    # Parameters

    - ``bin_dir``: Directory of the build.

    # Returns

    Whether nanvix-bench accepts -bin-dir.

    # Raises

    ``ValueError`` if nanvix-bench predates -bin-dir and ``bin_dir`` is not the bin directory of a
    checkout, since nanvix-bench would then run the binaries of another build.
    """
    if _nanvix_bench_accepts_bin_dir(bin_dir):
        return True

    checkout = os.path.dirname(os.path.abspath(bin_dir))
    if os.path.basename(os.path.abspath(bin_dir)) != "bin" or not os.path.isfile(
        os.path.join(checkout, "Cargo.toml")
    ):
        print(
            f"ERROR: nanvix-bench in {bin_dir} predates -bin-dir, so it runs the binaries of the "
            f"checkout in which it was built, but {bin_dir} is not the bin directory of a checkout."
        )
        raise ValueError("Relocated nanvix-bench without -bin-dir")
    print(
        f"[BENCHMARK] WARNING: nanvix-bench in {bin_dir} predates -bin-dir: it runs the binaries "
        f"of the checkout in which it was built, which must be {checkout}."
    )
    return False


def _nanvix_bench_command(
    bin_dir: str,
    benchmark: str,
    hwloc: Optional[str],
    iterations: int,
    payload_size: Optional[int],
    strict: bool,
    pass_bin_dir: bool,
    vms: Optional[int] = None,
    counters: bool = False,
) -> str:
    """
    Build the command line that runs a benchmark with nanvix-bench.

    The command passes ``bin_dir`` to ``-bin-dir``, if ``pass_bin_dir`` is set, so that nanvix-bench
    runs the kernel, the guest programs, and nanvixd of ``bin_dir``, and never those of another
    build (such as a later build at the path where nanvix-bench was built).

    # Parameters

    - ``bin_dir``: Directory of the build to run: its nanvix-bench binary and the Nanvix binaries
      that nanvix-bench runs.
    - ``benchmark``: Name of the benchmark.
    - ``hwloc``: Path to the hardware locality file, if any.
    - ``iterations``: Number of iterations.
    - ``payload_size``: Echo payload size in bytes, if any (payload-size benchmarks only).
    - ``strict``: Whether a warning of an environment check fails nanvix-bench.
    - ``pass_bin_dir``: Whether to pass ``-bin-dir`` (see ``_should_pass_bin_dir()``).
    - ``vms``: Number of User VMs that each iteration starts at once, if any (density only).
    - ``counters``: Whether nanvix-bench collects performance counters (``-counters``).

    # Returns

    The command line, to run in a shell.
    """
    nanvix_bench_cmd = [
        os.path.join(bin_dir, NANVIX_BENCH_BINARY),
        f"-benchmark {benchmark}",
        f"-bin-dir {bin_dir}" if pass_bin_dir else "",
        f"-hwloc {hwloc}" if hwloc else "",
        f"-iterations {iterations}",
        (
            f"-payload-size {payload_size}"
            if payload_size is not None and benchmark in PAYLOAD_SIZE_BENCHMARKS
            else ""
        ),
        f"-vms {vms}" if vms is not None and benchmark == DENSITY_BENCH else "",
        "-strict" if strict else "",
        "-counters" if counters else "",
    ]
    return " ".join(nanvix_bench_cmd)


def _run_nanvix_bench(
    benchmark: str, nanvix_bench_cmd: str, timeout: float = BENCHMARK_TIMEOUT_SECS
) -> tuple[bytes, str]:
    """
    Run nanvix-bench, capturing its output.

    Prints the environment report that nanvix-bench writes to stderr before the benchmark, and any
    other diagnostics, but not the PERF_TIMINGS records (one per iteration).

    # Parameters

    - ``benchmark``: Name of the benchmark.
    - ``nanvix_bench_cmd``: Command line that runs nanvix-bench (see ``_nanvix_bench_command()``).
    - ``timeout``: Time after which to kill nanvix-bench, in seconds.

    # Returns

    The raw stdout of nanvix-bench, and its stderr decoded as text.

    # Raises

    ``RuntimeError`` if nanvix-bench times out or fails.
    """
    print("[BENCHMARK] Starting benchmark execution...")
    try:
        result = _run_with_timeout(
            nanvix_bench_cmd,
            timeout=timeout,
            capture_output=True,
        )
    except subprocess.TimeoutExpired as e:
        print(
            f"[BENCHMARK] ERROR: benchmark '{benchmark}' timed out "
            f"after {timeout:.0f}s"
        )
        if e.stdout:
            print("[BENCHMARK] Partial STDOUT:")
            print(e.stdout.decode("utf-8", errors="replace"))
        if e.stderr:
            print("[BENCHMARK] Partial STDERR:")
            print(e.stderr.decode("utf-8", errors="replace"))
        raise RuntimeError(f"Benchmark '{benchmark}' timed out after {timeout:.0f}s")
    print(f"[BENCHMARK] Benchmark completed with exit code: {result.returncode}")
    if result.returncode != 0:
        print(
            f"[BENCHMARK] ERROR: benchmark '{benchmark}' failed "
            f"with exit code {result.returncode}"
        )
        print("[BENCHMARK] STDOUT:")
        print(result.stdout.decode("utf-8"))
        print("[BENCHMARK] STDERR:")
        print(result.stderr.decode("utf-8"))

        raise RuntimeError(
            f"Benchmark '{benchmark}' failed with exit code {result.returncode}"
        )

    raw_stderr: str = result.stderr.decode("utf-8", errors="replace")
    diagnostics: str = "\n".join(
        line for line in raw_stderr.splitlines() if PERF_TIMINGS_MARKER not in line
    ).strip("\n")
    if diagnostics:
        print("[BENCHMARK] STDERR (without PERF_TIMINGS records):")
        print(diagnostics)

    return result.stdout, raw_stderr


def _save_run_counters(output_file: str, raw_stderr: str, commit: str) -> None:
    """
    Save the performance counters that nanvix-bench printed to stderr with -counters next to the
    results of a run: the rows of their tables, tagged with the commit (RUN_COUNTERS_SUFFIX), and
    the report and tables as nanvix-bench printed them (RUN_COUNTERS_REPORT_SUFFIX).

    # Parameters

    - ``output_file``: Path of the results of the run (a CSV file).
    - ``raw_stderr``: stderr of nanvix-bench.
    - ``commit``: Commit of the results.
    """
    rows, report = _parse_counters(raw_stderr)
    stem = os.path.splitext(output_file)[0]
    counters_file = stem + RUN_COUNTERS_SUFFIX
    with open(counters_file, "w", newline="") as fh:
        writer = csv.DictWriter(
            fh, fieldnames=["commit"] + COUNTERS_COLUMNS, lineterminator="\n"
        )
        writer.writeheader()
        writer.writerows({"commit": commit, **row} for row in rows)
    report_file = stem + RUN_COUNTERS_REPORT_SUFFIX
    with open(report_file, "w", newline="") as fh:
        fh.write(report)
    print(
        f"[BENCHMARK] Saved {len(rows)} rows of counters to {counters_file}, and the report and "
        f"tables of nanvix-bench to {report_file}"
    )


def run_benchmark(args):
    """
    Run a single benchmark using nanvix-bench
    """
    print(
        f"[BENCHMARK] Running '{args.benchmark}' benchmark "
        f"(machine={args.machine_type}, arch={X86_64_ARCH})"
    )
    # Normalize paths so that Unix-style "./" prefixes are converted to
    # platform-native form (cmd.exe does not understand "./").
    args.bin_dir = os.path.normpath(args.bin_dir)

    print(f"[BENCHMARK] Paths: bin_dir={args.bin_dir}")

    # Resolve the commit SHA used to tag this benchmark result.
    commit: str = args.commit
    if commit is None:
        git_result: subprocess.CompletedProcess = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            check=False,
        )
        if git_result.returncode != 0:
            print("ERROR: --commit not provided and 'git rev-parse HEAD' failed.")
            raise RuntimeError(
                "Cannot determine commit SHA. Pass --commit explicitly "
                "or run from inside a git repository."
            )
        commit = git_result.stdout.strip()
    print(f"[BENCHMARK] Commit: {commit}")

    payload_size = args.payload_size
    # Unlike the run command, other callers may build a namespace without --vms and --counters.
    vms: Optional[int] = getattr(args, "vms", None)
    counters: bool = getattr(args, "counters", False)
    print(
        f"[BENCHMARK] Configuration: iterations={args.iterations}, "
        f"hwloc={args.hwloc}, payload_size={payload_size}, vms={vms}, strict={args.strict}, "
        f"counters={counters}"
    )
    if payload_size is not None and args.benchmark not in PAYLOAD_SIZE_BENCHMARKS:
        print(
            f"ERROR: --payload-size is not supported for benchmark '{args.benchmark}'."
        )
        raise ValueError("Unsupported payload-size benchmark")
    if (
        payload_size is not None
        and args.benchmark == WARM_START_VMM_BENCH
        and payload_size < WARM_START_VMM_MIN_PAYLOAD_SIZE
    ):
        print(
            "ERROR: --payload-size for warm-start-vmm must be at least "
            f"{WARM_START_VMM_MIN_PAYLOAD_SIZE} bytes because it includes the "
            "length prefix."
        )
        raise ValueError("Invalid warm-start-vmm payload size")
    if vms is not None and args.benchmark != DENSITY_BENCH:
        print(f"ERROR: --vms is not supported for benchmark '{args.benchmark}'.")
        raise ValueError("Unsupported vms benchmark")

    nanvix_bench_cmd = _nanvix_bench_command(
        args.bin_dir,
        args.benchmark,
        args.hwloc,
        args.iterations,
        payload_size,
        args.strict,
        _should_pass_bin_dir(args.bin_dir),
        vms,
        counters,
    )
    print(f"[BENCHMARK] Executing command: {nanvix_bench_cmd}")

    if args.output_dir is not None:
        print(f"[BENCHMARK] Output will be saved to: {args.output_dir}")
        output_dir = pathlib.Path(args.output_dir)
        output_dir.mkdir(parents=True, exist_ok=True)
        output_file = os.path.join(
            output_dir,
            gen_filename_for_benchmark(args.benchmark, args.machine_type, X86_64_ARCH),
        )

        # Run benchmark and capture raw stdout/stderr. The PERF_TIMINGS records in stderr are
        # saved to a file below.
        stdout, raw_stderr = _run_nanvix_bench(args.benchmark, nanvix_bench_cmd)

        print("[BENCHMARK] Processing benchmark output...")
        raw_stdout = stdout.decode("utf-8")
        print(f"[BENCHMARK] Raw stdout length: {len(raw_stdout)} bytes")
        expected_sizes = None
        if args.benchmark in SIZE_AWARE_BENCHMARKS and payload_size is not None:
            expected_sizes = [_format_size_key(payload_size)]
        filtered_stdout = filter_benchmark_stdout(
            args.benchmark, raw_stdout, commit, expected_sizes
        )
        print(f"[BENCHMARK] Filtered stdout length: {len(filtered_stdout)} bytes")
        print(f"[BENCHMARK] Writing results to: {output_file}")
        with open(output_file, "w") as fh:
            fh.write(filtered_stdout)
        print("[BENCHMARK] Results written successfully.")

        # Save stderr alongside stdout for PERF_TIMINGS analysis.
        # When the binary is built with PROFILER=yes (profile-time feature),
        # stderr contains one PERF_TIMINGS:{json} line per iteration with
        # per-phase microsecond timings. This data enables distribution
        # analysis and regression detection via analyze-results.py.
        stderr_file = os.path.splitext(output_file)[0] + "-stderr.txt"
        if raw_stderr:
            perf_lines = []
            for line in raw_stderr.splitlines():
                stripped = line.lstrip()
                if stripped.startswith(PERF_TIMINGS_MARKER):
                    perf_lines.append(stripped)
                    continue
                # Handle lines where PERF_TIMINGS is embedded after other output.
                marker_index = line.find(PERF_TIMINGS_MARKER)
                if marker_index != -1:
                    perf_lines.append(line[marker_index:])
            if perf_lines:
                with open(stderr_file, "w") as fh:
                    fh.write("\n".join(perf_lines) + "\n")
                print(
                    f"[BENCHMARK] Saved {len(perf_lines)} PERF_TIMINGS records "
                    f"to {stderr_file}"
                )
        if counters:
            _save_run_counters(output_file, raw_stderr, commit)
    else:
        print("[BENCHMARK] Running benchmark without capturing output...")
        try:
            _run_with_timeout(
                nanvix_bench_cmd,
                timeout=BENCHMARK_TIMEOUT_SECS,
                check=True,
            )
        except subprocess.TimeoutExpired:
            print(
                f"[BENCHMARK] ERROR: benchmark '{args.benchmark}' timed out "
                f"after {BENCHMARK_TIMEOUT_SECS}s"
            )
            raise RuntimeError(
                f"Benchmark '{args.benchmark}' timed out after "
                f"{BENCHMARK_TIMEOUT_SECS}s"
            )

    print(f"[BENCHMARK] Benchmark '{args.benchmark}' completed successfully.")


def _ab_schedule(rounds: int) -> list[tuple[str, str]]:
    """
    Return the order in which the sides of an A/B comparison run in each round.

    The order alternates from one round to the next (ABBA): base runs first in odd rounds, and head
    in even rounds. With an even number of rounds, each side runs first in half of them, so that
    drift during the comparison (e.g., a host that warms up or gets busier) affects both alike.

    # Parameters

    - ``rounds``: Number of rounds.

    # Returns

    The sides of each round, in the order in which they run.
    """
    return [
        (AB_BASE, AB_HEAD) if index % 2 == 0 else (AB_HEAD, AB_BASE)
        for index in range(rounds)
    ]


def _quantile(sorted_values: list[float], fraction: float) -> float:
    """
    Return a quantile of sorted values, interpolating linearly between the closest ranks.

    # Parameters

    - ``sorted_values``: Values, sorted in ascending order.
    - ``fraction``: Quantile to return, between 0 and 1 (e.g., 0.5 for the median).
    """
    position = (len(sorted_values) - 1) * fraction
    lower = math.floor(position)
    upper = min(lower + 1, len(sorted_values) - 1)
    return sorted_values[lower] + (sorted_values[upper] - sorted_values[lower]) * (
        position - lower
    )


def _bootstrap_ratio_ci(
    base: list[int], head: list[int], resamples: int, seed: int
) -> tuple[float, float]:
    """
    Compute a bootstrap confidence interval of the ratio of the medians of two paired samples.

    Each resample draws as many rounds as there are, with replacement, and keeps the base and head
    values of a drawn round together: the ABBA order pairs them, so noise that slows down both
    sides of a round cancels out in the ratio. The interval spans the central AB_CONFIDENCE_PCT
    percent of the ratios of the resamples (percentile interval).

    # Parameters

    - ``base``: Values of the base side, one per round.
    - ``head``: Values of the head side, in the same rounds.
    - ``resamples``: Number of resamples.
    - ``seed``: Seed of the pseudo-random number generator, which makes the interval reproducible.

    # Returns

    The lower and upper bounds of the interval of the ratio of the medians (head over base).
    """
    rng = random.Random(seed)
    count = len(base)
    ratios = []
    for _ in range(resamples):
        # Python guarantees the sequence of random() for a given seed across versions, but not
        # those of its other sampling methods, so the interval does not depend on its version.
        rounds = [int(rng.random() * count) for _ in range(count)]
        base_median = statistics.median(base[i] for i in rounds)
        head_median = statistics.median(head[i] for i in rounds)
        ratios.append(head_median / base_median)
    ratios.sort()
    tail = (100 - AB_CONFIDENCE_PCT) / 200
    return _quantile(ratios, tail), _quantile(ratios, 1 - tail)


def _ab_summary_row(
    benchmark: str,
    samples: dict[str, list[int]],
    iterations: int,
    resamples: int,
    seed: int,
) -> dict[str, object]:
    """
    Summarize the comparison of the gated metric of a benchmark.

    # Parameters

    - ``benchmark``: Name of the benchmark.
    - ``samples``: Values of the gated metric in each round, for each side.
    - ``iterations``: Number of iterations of each run.
    - ``resamples``: Number of bootstrap resamples.
    - ``seed``: Seed of the bootstrap.

    # Returns

    A row of the summary CSV (see AB_SUMMARY_COLUMNS). Its values are not rounded, so that
    ab-gate checks the exact interval.
    """
    base = samples[AB_BASE]
    head = samples[AB_HEAD]
    if min(base) <= 0:
        print(
            f"ERROR: benchmark '{benchmark}' reported a {GATED_METRIC} of 0 us on base, "
            "so the ratio of medians is undefined."
        )
        raise ValueError("Zero base value")
    base_median = statistics.median(base)
    head_median = statistics.median(head)
    ci_low, ci_high = _bootstrap_ratio_ci(base, head, resamples, seed)
    return {
        "benchmark": benchmark,
        "metric": GATED_METRIC,
        "rounds": len(base),
        "iterations": iterations,
        "base_median": base_median,
        "head_median": head_median,
        "ratio": head_median / base_median,
        "ci_low": ci_low,
        "ci_high": ci_high,
        "confidence": AB_CONFIDENCE_PCT,
        "resamples": resamples,
        "seed": seed,
    }


def _describe_ab_comparison(row: dict) -> str:
    """Describe a row of the summary of the ab command, rounding its values for display."""
    return (
        f"{row['benchmark']} {row['metric']}: base {float(row['base_median']):.1f} us, "
        f"head {float(row['head_median']):.1f} us, ratio {float(row['ratio']):.4f} "
        f"({row['confidence']}% CI {float(row['ci_low']):.4f}-{float(row['ci_high']):.4f})"
    )


def _ab_counters_summary(
    rows: list[dict[str, str]], iterations: int, notes: list[str]
) -> str:
    """
    Describe the performance counters of both builds of an A/B comparison in Markdown, for the job
    summary: the p50 of each counter on each build, and their ratio (head over base).

    # Parameters

    - ``rows``: Rows of the tables of counters (see AB_COUNTERS_COLUMNS).
    - ``iterations``: Number of iterations of each run that counted.
    - ``notes``: Why a build or a run has no counters, if any, as Markdown paragraphs.

    # Returns

    The description, in Markdown.
    """
    lines = [
        f"Performance counters, from a run of {iterations} iterations of each benchmark on each "
        "build with `-counters`, after the rounds, which `ab-gate` does not check: the p50 of "
        "each counter over its samples, and their ratio (head over base).",
        "",
    ]
    p50s: dict[tuple[str, str, str], dict[str, str]] = {}
    for row in rows:
        table = f"{row['table']} ({row['mode']})" if row["mode"] else row["table"]
        key = (row["benchmark"], table, row["counter"])
        p50s.setdefault(key, {})[row["side"]] = row["p50"]
    if p50s:
        lines += [
            "| Benchmark | Counters of | Counter | Base p50 | Head p50 | Ratio |",
            "| --- | --- | --- | ---: | ---: | ---: |",
        ]
    for (name, table, counter), sides in p50s.items():
        base = sides.get(AB_BASE, "-")
        head = sides.get(AB_HEAD, "-")
        try:
            ratio = f"{float(head) / float(base):.4f}"
        except (ValueError, ZeroDivisionError):
            ratio = "-"
        lines.append(f"| {name} | {table} | {counter} | {base} | {head} | {ratio} |")
    if not p50s:
        lines.append("No build has counters.")
    for note in notes:
        lines += ["", note]
    return "\n".join(lines) + "\n"


def _ab_count(
    args: argparse.Namespace,
    benchmarks: list[str],
    bin_dirs: dict[str, str],
    pass_bin_dir: dict[str, bool],
    output_dir: pathlib.Path,
    budget: float,
) -> None:
    """
    Collect the performance counters of both builds of an A/B comparison, in a pass of their own
    after the rounds, since counting perturbs the latencies that ab-gate checks.

    Runs each benchmark once on each build, base first, with -counters, and writes the rows of the
    tables of counters (AB_COUNTERS_FILENAME), the report and tables as nanvix-bench printed them
    (AB_COUNTERS_REPORT_FILENAME), and their summary (AB_COUNTERS_SUMMARY_FILENAME, see
    ``_ab_counters_summary()``). A build whose nanvix-bench predates -counters, or a run that
    fails, gets no counters, and the comparison goes on, as the counters do not affect its verdict.

    # Parameters

    - ``args``: Parsed command-line arguments of the ab command.
    - ``benchmarks``: Benchmarks to count.
    - ``bin_dirs``: Directory of each build.
    - ``pass_bin_dir``: Whether to pass -bin-dir to the nanvix-bench of each build.
    - ``output_dir``: Directory where to write the counters.
    - ``budget``: Time that the pass may take, in seconds: its runs time out within it, and the
      runs left when it runs out do not run.
    """
    rows: list[dict[str, str]] = []
    reports: list[str] = []
    notes: list[str] = []
    sides = []
    for side in (AB_BASE, AB_HEAD):
        if _nanvix_bench_accepts_counters(bin_dirs[side]):
            sides.append(side)
        else:
            print(f"[AB] WARNING: the nanvix-bench of {side} predates -counters")
            notes.append(f"The `nanvix-bench` of {side} predates `-counters`.")
    runs = [(benchmark, side) for benchmark in benchmarks for side in sides]
    deadline = time.monotonic() + budget
    for index, (benchmark, side) in enumerate(runs):
        timeout = deadline - time.monotonic()
        if timeout <= 0:
            print(f"[AB] WARNING: the counting pass ran out of time ({budget:.0f}s)")
            notes.append(
                f"The counting pass ran out of time ({budget:.0f} s): "
                f"{len(runs) - index} run(s) did not count."
            )
            break
        print(f"[AB] Counting '{benchmark}' on {side}")
        nanvix_bench_cmd = _nanvix_bench_command(
            bin_dirs[side],
            benchmark,
            args.hwloc,
            args.iterations,
            None,
            args.strict,
            pass_bin_dir[side],
            counters=True,
        )
        print(f"[BENCHMARK] Executing command: {nanvix_bench_cmd}")
        try:
            _, raw_stderr = _run_nanvix_bench(benchmark, nanvix_bench_cmd, timeout)
        except RuntimeError as error:
            print(f"[AB] WARNING: no counters of '{benchmark}' on {side}: {error}")
            notes.append(f"No counters of `{benchmark}` on {side}: {error}.")
            continue
        side_rows, report = _parse_counters(raw_stderr)
        rows += [{"benchmark": benchmark, "side": side, **row} for row in side_rows]
        reports.append(f"=== {benchmark} on {side} ===\n{report}")

    counters_file = output_dir / AB_COUNTERS_FILENAME
    with open(counters_file, "w", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=AB_COUNTERS_COLUMNS, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    with open(output_dir / AB_COUNTERS_REPORT_FILENAME, "w", newline="") as fh:
        fh.write("\n".join(reports))
    with open(output_dir / AB_COUNTERS_SUMMARY_FILENAME, "w", newline="") as fh:
        fh.write(_ab_counters_summary(rows, args.iterations, notes))
    print(f"[AB] Counters written to: {counters_file}")


def ab_benchmark(args: argparse.Namespace) -> None:
    """
    Compare two builds, base and head, by running benchmarks on both side by side (A/B).

    On a shared host, results vary much more from one run to the next than within a run. So this
    command runs each benchmark on both builds in turn: ``args.rounds`` rounds, each running
    ``args.iterations`` iterations on each build, in ABBA order (see ``_ab_schedule()``). It writes
    the p50, p95 and p99 of each run to the rounds CSV as soon as the run completes. Then, for the
    gated metric (p50), it writes a summary with the median over the rounds of each build, the
    ratio of these medians (head over base), and a bootstrap confidence interval of that ratio (see
    ``_bootstrap_ratio_ci()``). The ab-gate command checks this summary. With ``args.counters``, it
    then collects the performance counters of both builds in a pass of their own (see
    ``_ab_count()``).

    # Parameters

    - ``args``: Parsed command-line arguments with base_bin_dir, head_bin_dir, benchmarks, rounds,
      iterations, hwloc, strict, resamples, seed, output_dir, and optionally counters.
    """
    benchmarks = _split_csv_arg(args.benchmarks)
    unsupported = [b for b in benchmarks if b not in PERCENTILE_BENCHMARKS]
    if not benchmarks or unsupported:
        print(
            "ERROR: ab compares the regression-gated benchmarks "
            f"({', '.join(PERCENTILE_BENCHMARKS)}), got: {', '.join(benchmarks)}"
        )
        raise ValueError("Unsupported benchmarks")

    # Normalize paths so that Unix-style "./" prefixes are converted to
    # platform-native form (cmd.exe does not understand "./").
    bin_dirs = {
        AB_BASE: os.path.normpath(args.base_bin_dir),
        AB_HEAD: os.path.normpath(args.head_bin_dir),
    }
    print(
        f"[AB] Paths: base_bin_dir={bin_dirs[AB_BASE]}, head_bin_dir={bin_dirs[AB_HEAD]}"
    )
    print(
        f"[AB] Configuration: benchmarks={','.join(benchmarks)}, rounds={args.rounds}, "
        f"iterations={args.iterations}, hwloc={args.hwloc}, strict={args.strict}, "
        f"resamples={args.resamples}, seed={args.seed}"
    )
    # Check both builds before running either.
    pass_bin_dir = {side: _should_pass_bin_dir(bin_dirs[side]) for side in bin_dirs}

    output_dir = pathlib.Path(args.output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    rounds_file = output_dir / AB_ROUNDS_FILENAME
    summary_file = output_dir / AB_SUMMARY_FILENAME

    summary = []
    rounds_start = time.monotonic()
    with open(rounds_file, "w", newline="") as fh:
        writer = csv.writer(fh, lineterminator="\n")
        writer.writerow(AB_ROUNDS_COLUMNS)
        for benchmark in benchmarks:
            samples: dict[str, list[int]] = {AB_BASE: [], AB_HEAD: []}
            for round_number, sides in enumerate(_ab_schedule(args.rounds), start=1):
                for side in sides:
                    print(
                        f"[AB] Running '{benchmark}' on {side}, "
                        f"round {round_number}/{args.rounds}"
                    )
                    nanvix_bench_cmd = _nanvix_bench_command(
                        bin_dirs[side],
                        benchmark,
                        args.hwloc,
                        args.iterations,
                        None,
                        args.strict,
                        pass_bin_dir[side],
                    )
                    print(f"[BENCHMARK] Executing command: {nanvix_bench_cmd}")
                    stdout, _ = _run_nanvix_bench(benchmark, nanvix_bench_cmd)
                    values = _parse_percentile_values(benchmark, stdout.decode("utf-8"))
                    print(f"[AB] {side} {GATED_METRIC}: {values[GATED_METRIC]} us")
                    writer.writerow(
                        [benchmark, round_number, side]
                        + [values[p] for p in PERCENTILES]
                    )
                    # Keep the results of completed runs if a later run fails.
                    fh.flush()
                    samples[side].append(values[GATED_METRIC])
            summary.append(
                _ab_summary_row(
                    benchmark, samples, args.iterations, args.resamples, args.seed
                )
            )
    print(f"[AB] Per-round results written to: {rounds_file}")

    with open(summary_file, "w", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=AB_SUMMARY_COLUMNS, lineterminator="\n")
        writer.writeheader()
        writer.writerows(summary)
    print(f"[AB] Summary written to: {summary_file}")

    for row in summary:
        print(
            f"[AB] {_describe_ab_comparison(row)}, "
            f"{row['resamples']} resamples, seed {row['seed']}"
        )

    if getattr(args, "counters", False):
        budget = max(AB_COUNTERS_MIN_BUDGET_SECS, time.monotonic() - rounds_start)
        _ab_count(args, benchmarks, bin_dirs, pass_bin_dir, output_dir, budget)


def ab_gate(args: argparse.Namespace) -> int:
    """
    Check the summary of an A/B comparison for performance regressions.

    Checks the gated metric, the p50, of the scalar percentile benchmarks. A metric
    regresses if the lower bound of the confidence interval of its ratio (head over base) exceeds
    1 + threshold / 100, i.e. if the whole interval lies above the threshold. A ratio above the
    threshold with an interval that reaches below it does not fail the check: the comparison was
    too noisy to tell.

    # Parameters

    - ``args``: Parsed command-line arguments with summary and regression_threshold.

    # Returns

    0 if no metric regressed, 1 otherwise, or if the summary has no metric to check.
    """
    threshold = args.regression_threshold
    limit = 1 + threshold / 100

    with open(args.summary, "r", newline="") as fh:
        rows = list(csv.DictReader(fh))

    regressions = 0
    checked = 0
    for row in rows:
        benchmark = row["benchmark"]
        metric = row["metric"]
        if benchmark not in PERCENTILE_BENCHMARKS or metric != GATED_METRIC:
            print(f"SKIP: '{benchmark}' {metric} is not a regression-gated metric")
            continue

        checked += 1
        comparison = _describe_ab_comparison(row)
        if float(row["ci_low"]) > limit:
            regressions += 1
            print(
                f"REGRESSION: {comparison}: lower bound exceeds {limit:g} "
                f"(threshold: {threshold}%)"
            )
        else:
            print(f"OK: {comparison}")

    print(
        f"\nChecked {checked} benchmark(s), found {regressions} regression(s) "
        f"(threshold: >{threshold}% at the lower bound of the confidence interval)."
    )

    if checked == 0:
        print(f"\nFAILED: no regression-gated metric in {args.summary}.")
        return 1

    if regressions:
        print(
            f"\nFAILED: {regressions} benchmark(s) exceeded "
            f"the {threshold}% regression threshold."
        )
        return 1

    print("PASSED: No regressions detected.")
    return 0


def _append_history_rows(
    path: pathlib.Path, columns: list[str], rows: list[list[str]], key: list[int]
) -> int:
    """
    Append rows to a history CSV, creating it with its header if needed.

    A row is not appended if the history already has a row with the same values in the ``key``
    columns (indices), so that appending the results of a run again (for example, when its job is
    re-run) changes nothing.

    # Returns

    The number of rows appended.
    """
    keys = set()
    if path.exists():
        with open(path, "r", newline="") as fh:
            reader = csv.reader(fh)
            header = next(reader, None)
            if header != columns:
                raise ValueError(f"Unexpected header in {path}: {header}")
            keys = {tuple(row[i] for i in key) for row in reader if row}
    new_rows = [row for row in rows if tuple(row[i] for i in key) not in keys]
    if new_rows:
        is_new = not path.exists()
        path.parent.mkdir(parents=True, exist_ok=True)
        with open(path, "a", newline="") as fh:
            writer = csv.writer(fh, lineterminator="\n")
            if is_new:
                writer.writerow(columns)
            writer.writerows(new_rows)
    return len(new_rows)


def ab_persist(args: argparse.Namespace) -> None:
    """
    Append an A/B comparison of a commit (head) with the anchor of the hosted trends (base) to the
    histories of a runner.

    For each benchmark of the summary, it appends to the history of the benchmark the medians over
    the rounds of the p50, p95, and p99 of the head (a ``commit,p50,p95,p99`` row, the format of
    the bare-metal histories), and to the trend history of the runner the ratio of the p50 medians
    (head over anchor), with its confidence interval. With ``args.counters``, it appends the
    statistics of the performance counters of the head to the counter history of the runner (see
    AB_COUNTERS_HISTORY_COLUMNS). A commit already in a history is not appended to it again.

    # Parameters

    - ``args``: Parsed command-line arguments with summary, rounds, commit, anchor, date,
      target_dir, machine_type, arch, and optionally counters.
    """
    with open(args.summary, "r", newline="") as fh:
        summary = [row for row in csv.DictReader(fh) if row["metric"] == GATED_METRIC]
    if not summary:
        print(f"ERROR: no {GATED_METRIC} comparison in {args.summary}")
        raise ValueError("Empty summary")

    head_values: dict[str, dict[str, list[float]]] = {}
    with open(args.rounds, "r", newline="") as fh:
        for row in csv.DictReader(fh):
            if row["side"] == AB_HEAD:
                values = head_values.setdefault(
                    row["benchmark"], {p: [] for p in PERCENTILES}
                )
                for p in PERCENTILES:
                    values[p].append(float(row[p]))

    date = args.date or datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    target_dir = pathlib.Path(args.target_dir)
    trend_rows = []
    for row in summary:
        benchmark = row["benchmark"]
        if benchmark not in head_values:
            print(f"ERROR: no round of the head for '{benchmark}' in {args.rounds}")
            raise ValueError("Missing rounds")
        medians = [
            round(statistics.median(head_values[benchmark][p])) for p in PERCENTILES
        ]
        history = target_dir / gen_filename_for_benchmark(
            benchmark, args.machine_type, args.arch
        )
        appended = _append_history_rows(
            history,
            ["commit"] + PERCENTILES,
            [[args.commit] + [str(m) for m in medians]],
            [0],
        )
        print(f"[AB] {benchmark}: appended {appended} row(s) to {history}")
        trend_rows.append(
            [date, args.commit, args.anchor, benchmark]
            + [f"{float(row[c]):.1f}" for c in ("base_median", "head_median")]
            + [f"{float(row[c]):.4f}" for c in ("ratio", "ci_low", "ci_high")]
        )

    trend = (
        target_dir / f"{AB_TREND_FILENAME_PREFIX}_{args.machine_type}_{args.arch}.csv"
    )
    # A row of the trend is identified by its commit and benchmark, whatever its date.
    appended = _append_history_rows(trend, AB_TREND_COLUMNS, trend_rows, [1, 3])
    print(f"[AB] Appended {appended} row(s) to {trend}")

    counters = getattr(args, "counters", None)
    if counters:
        with open(counters, "r", newline="") as fh:
            counter_rows = [
                [date, args.commit, row["benchmark"]]
                + [row[c] for c in COUNTERS_COLUMNS]
                for row in csv.DictReader(fh)
                if row["side"] == AB_HEAD
            ]
        history = (
            target_dir
            / f"{AB_COUNTERS_HISTORY_FILENAME_PREFIX}_{args.machine_type}_{args.arch}.csv"
        )
        # A row of the counters is identified by its commit, benchmark, table, and counter.
        appended = _append_history_rows(
            history, AB_COUNTERS_HISTORY_COLUMNS, counter_rows, [1, 2, 3, 5]
        )
        print(f"[AB] Appended {appended} row(s) to {history}")


def persist_results(args: argparse.Namespace) -> None:
    """
    Append current run results to history CSVs in the target directory.

    Each history CSV accumulates rows over time. New data rows from the
    source file are appended to the target file, preserving the header.
    If the target file does not yet exist it is created with the header
    from the source file.  Rows whose commit hash already exists in the
    target are skipped to prevent duplicates from CI retries.

    # Parameters

    - ``args``: Parsed command-line arguments with benchmarks, machine_types,
      archs, source_dir, target_dir, and max_history.
    """
    max_history: int = getattr(args, "max_history", 0)
    benchmarks = _split_csv_arg(args.benchmarks)
    machines = _split_csv_arg(args.machine_types)
    archs = _split_csv_arg(args.archs)
    groups = list(itertools.product(benchmarks, machines, archs))

    for benchmark, machine, arch in groups:
        filename = gen_filename_for_benchmark(benchmark, machine, arch)
        source_path = os.path.join(args.source_dir, filename)
        target_path = os.path.join(args.target_dir, filename)

        if not os.path.exists(source_path):
            print(f"WARNING: source file not found: {source_path}, skipping.")
            continue

        with open(source_path, "r") as f:
            source_lines = [line.strip() for line in f.readlines() if line.strip()]

        if len(source_lines) < 2:
            print(f"WARNING: source file has no data: {source_path}, skipping.")
            continue

        header = source_lines[0]
        data_rows = source_lines[1:]

        if os.path.exists(target_path):
            # Read the target file once for header validation and
            # duplicate-commit detection.
            with open(target_path, "r") as f:
                existing_content: str = f.read()
            existing_lines: list[str] = [
                line.strip() for line in existing_content.splitlines() if line.strip()
            ]

            existing_header: str = existing_lines[0] if existing_lines else ""
            if existing_header != header:
                if benchmark in SIZE_AWARE_BENCHMARKS:
                    print(
                        f"WARNING: resetting history for {filename}: "
                        f"source='{header}' vs target='{existing_header}'."
                    )
                    new_rows = data_rows
                    with open(target_path, "w") as f:
                        f.write(header + "\n")
                        for row in new_rows:
                            f.write(row + "\n")
                    if max_history > 0:
                        _prune_history(target_path, header, max_history)
                    print(f"Persisted {len(new_rows)} row(s) to {target_path}")
                    continue
                else:
                    print(
                        f"WARNING: header mismatch for {filename}: "
                        f"source='{header}' vs target='{existing_header}'. "
                        f"Skipping."
                    )
                    continue

            # Collect commit hashes already present in the target file to
            # prevent duplicate rows from CI retries.
            existing_commits: set[str] = set()
            for existing_line in existing_lines[1:]:
                parts: list[str] = existing_line.split(",")
                if parts:
                    existing_commits.add(parts[0])

            # Filter out rows whose commit is already persisted.
            new_rows: list[str] = [
                row for row in data_rows if row.split(",")[0] not in existing_commits
            ]

            if not new_rows:
                print(f"No new rows to persist for {filename} (commit already exists).")
                continue

            # Ensure the existing file ends with a newline before appending.
            needs_newline: bool = bool(
                existing_content
            ) and not existing_content.endswith("\n")
            with open(target_path, "a") as f:
                if needs_newline:
                    f.write("\n")
                for row in new_rows:
                    f.write(row + "\n")

            # Prune old rows if max_history is set.
            if max_history > 0:
                _prune_history(target_path, header, max_history)
        else:
            new_rows = data_rows
            with open(target_path, "w") as f:
                f.write(header + "\n")
                for row in new_rows:
                    f.write(row + "\n")

        print(f"Persisted {len(new_rows)} row(s) to {target_path}")


def _prune_history(file_path: str, header: str, max_commits: int) -> None:
    """
    Keep only the last ``max_commits`` unique commits in a history CSV.

    # Parameters

    - ``file_path``: Path to the history CSV file.
    - ``header``: The CSV header line.
    - ``max_commits``: Maximum number of unique commits to retain.
    """
    with open(file_path, "r") as f:
        lines: list[str] = [line.strip() for line in f.readlines() if line.strip()]

    if len(lines) < 2:
        return

    data_lines: list[str] = lines[1:]

    # Collect unique commits in order of appearance.
    seen: set[str] = set()
    ordered_commits: list[str] = []
    for line in data_lines:
        commit: str = line.split(",")[0]
        if commit not in seen:
            seen.add(commit)
            ordered_commits.append(commit)

    if len(ordered_commits) <= max_commits:
        return

    # Keep only rows belonging to the last max_commits commits.
    keep_commits: set[str] = set(ordered_commits[-max_commits:])
    kept_lines: list[str] = [
        row for row in data_lines if row.split(",")[0] in keep_commits
    ]

    with open(file_path, "w") as f:
        f.write(header + "\n")
        for row in kept_lines:
            f.write(row + "\n")

    pruned: int = len(data_lines) - len(kept_lines)
    print(
        f"Pruned {pruned} old row(s) from {file_path} (kept last {max_commits} commits)."
    )


def _target_dir_and_runner_label(target_dir: Optional[str]) -> tuple[str, str]:
    """Resolve --target-dir for ci-url, and derive its runner label.

    The runner label is always the target dir's own basename -- there is no
    separate --runner-label flag to keep in sync, so the two can never drift.
    Defaults to www/bench/data/<current-platform-runner-label> when omitted.
    """
    if target_dir is None:
        target_dir = os.path.join("www", "bench", "data", DEFAULT_RUNNER_LABEL)
    runner_label = os.path.basename(os.path.normpath(target_dir))
    return target_dir, runner_label


def ci_url(args: argparse.Namespace) -> None:
    """Generate a benchmark visualization URL.

    With --commit given, reads per-benchmark result CSVs from the target
    directory, filters them down to that commit, and embeds them as base64
    blobs alongside the commit SHA -- the site then overlays this single
    commit's results on top of the runner label's persisted history.

    With --commit omitted, no CSVs are read at all: the payload just lists
    the benchmarks and the runner label, and the site renders that runner
    label's persisted history as-is, with no highlighted commit.
    """
    benchmarks: list[str] = _split_csv_arg(args.benchmarks)
    machines: list[str] = _split_csv_arg(args.machine_types)
    archs: list[str] = _split_csv_arg(args.archs)

    # Validate single machine/arch — payload is keyed by bench name only,
    # so multiple combinations would silently overwrite each other.
    if len(machines) != 1:
        raise ValueError(f"ci-url supports exactly one machine type, got: {machines}")
    if len(archs) != 1:
        raise ValueError(f"ci-url supports exactly one arch, got: {archs}")

    machine: str = machines[0]
    arch: str = archs[0]

    target_dir, runner_label = _target_dir_and_runner_label(args.target_dir)

    payload: dict
    if args.commit is None:
        payload = {
            "r": runner_label,
            "m": machine,
            "a": arch,
            "h": True,
            "b": {bench: True for bench in benchmarks},
        }
    else:
        commit: str = args.commit
        b: dict[str, str] = {}
        for bench in benchmarks:
            filename: str = gen_filename_for_benchmark(bench, machine, arch)
            filepath: str = os.path.join(target_dir, filename)
            if not os.path.exists(filepath):
                continue
            with open(filepath, "r") as f:
                csv_text: str = f.read().strip()
            # Filter to only rows matching this commit
            lines: list[str] = csv_text.split("\n")
            header: str = lines[0]
            matching: list[str] = [ln for ln in lines[1:] if ln.split(",")[0] == commit]
            if not matching:
                continue
            blob: str = header + "\n" + "\n".join(matching)
            b[bench] = base64.b64encode(blob.encode()).decode()

        payload = {
            "c": commit,
            "r": runner_label,
            "m": machine,
            "a": arch,
            "b": b,
        }

    json_str: str = json.dumps(payload, separators=(",", ":"))
    encoded: str = base64.urlsafe_b64encode(json_str.encode()).decode()

    url: str = f"{args.base_url}?d={encoded}"

    if args.output_file:
        with open(args.output_file, "w") as f:
            f.write(url)
    else:
        print(url)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Run the Nanvix performance benchmarks and report results"
    )
    # Initialize sub-parsers.
    sub_parser = parser.add_subparsers(dest="cmd", required=True)
    run_parser = sub_parser.add_parser("run", help="Run a performance benchmark")
    persist_parser = sub_parser.add_parser(
        "persist", help="Append benchmark results to history CSVs"
    )

    # Command-line arguments for the run command.
    run_parser.add_argument(
        "--benchmark",
        required=True,
        help="Name of the benchmark to run",
    )
    # Eventually make the machine type something we can pass to nanvix-bench
    # too.
    run_parser.add_argument(
        "--machine-type",
        required=True,
        choices=[MICROVM_MACHINE_TYPE],
        help="Type of machine to run the benchmarks on",
    )
    run_parser.add_argument(
        "--hwloc",
        required=False,
        default=None,
        help="Path to file with the hardware locality information",
    )
    run_parser.add_argument(
        "--bin-dir",
        help=(
            "Directory of the build to run: its nanvix-bench binary, and the kernel, guest "
            "programs, and nanvixd that nanvix-bench runs"
        ),
        default="./bin",
    )
    run_parser.add_argument(
        "--iterations",
        type=int,
        default=100,
        help="Path to file with the hardware locality information",
    )
    run_parser.add_argument(
        "--payload-size",
        type=_positive_int,
        default=None,
        help=(
            "Echo payload size in bytes for warm-start-vmm and warm-start-socket benchmarks. "
            "For warm-start-vmm, the size includes "
            "the 4-byte length prefix. Defaults to nanvix-bench's built-in value."
        ),
    )
    run_parser.add_argument(
        "--vms",
        type=_positive_int,
        default=None,
        help=(
            "Number of User VMs that each iteration of the density benchmark starts at once. "
            "Defaults to nanvix-bench's built-in value."
        ),
    )
    run_parser.add_argument(
        "--output-dir",
        help="Directory where to store the benchmark results. If not set prints to stdout",
    )
    run_parser.add_argument(
        "--commit",
        default=None,
        help="Commit SHA to tag this benchmark result. Defaults to HEAD.",
    )
    run_parser.add_argument(
        "--strict",
        action="store_true",
        help=(
            "Pass -strict to nanvix-bench, which then fails before the benchmark "
            "if an environment check reports a warning"
        ),
    )
    run_parser.add_argument(
        "--counters",
        action="store_true",
        help=(
            "Pass -counters to nanvix-bench, which then collects performance counters, and save "
            f"their statistics (*{RUN_COUNTERS_SUFFIX}) and the report and tables of nanvix-bench "
            f"on them (*{RUN_COUNTERS_REPORT_SUFFIX}) next to the results (with --output-dir)"
        ),
    )
    run_parser.set_defaults(func=run_benchmark)

    # Command-line arguments for the ab command.
    ab_parser = sub_parser.add_parser(
        "ab", help="Compare two builds by running benchmarks on both side by side (A/B)"
    )
    ab_parser.add_argument(
        "--base-bin-dir",
        required=True,
        help=(
            "Directory of the base build: its nanvix-bench binary, and the kernel, guest "
            "programs, and nanvixd that nanvix-bench runs"
        ),
    )
    ab_parser.add_argument(
        "--head-bin-dir",
        required=True,
        help=(
            "Directory of the head build: its nanvix-bench binary, and the kernel, guest "
            "programs, and nanvixd that nanvix-bench runs"
        ),
    )
    ab_parser.add_argument(
        "--benchmarks",
        required=True,
        help=(
            "Comma-separated list of benchmarks to compare, among the regression-gated ones: "
            f"{', '.join(PERCENTILE_BENCHMARKS)}"
        ),
    )
    ab_parser.add_argument(
        "--rounds",
        type=_positive_even_int,
        default=AB_DEFAULT_ROUNDS,
        help=(
            "Number of rounds per benchmark, each running it once on each build, base first "
            f"in odd rounds and head first in even rounds (even, default: {AB_DEFAULT_ROUNDS})"
        ),
    )
    ab_parser.add_argument(
        "--iterations",
        type=_positive_int,
        default=AB_DEFAULT_ITERATIONS,
        help=f"Number of iterations of each run (default: {AB_DEFAULT_ITERATIONS})",
    )
    ab_parser.add_argument(
        "--hwloc",
        required=False,
        default=None,
        help="Path to file with the hardware locality information",
    )
    ab_parser.add_argument(
        "--strict",
        action="store_true",
        help=(
            "Pass -strict to nanvix-bench, which then fails before each run "
            "if an environment check reports a warning"
        ),
    )
    ab_parser.add_argument(
        "--resamples",
        type=_positive_int,
        default=AB_DEFAULT_RESAMPLES,
        help=f"Number of bootstrap resamples (default: {AB_DEFAULT_RESAMPLES})",
    )
    ab_parser.add_argument(
        "--seed",
        type=int,
        default=AB_DEFAULT_SEED,
        help=f"Seed of the bootstrap, reported in the summary (default: {AB_DEFAULT_SEED})",
    )
    ab_parser.add_argument(
        "--output-dir",
        required=True,
        help=(
            f"Directory where to write the per-round results ({AB_ROUNDS_FILENAME}) "
            f"and the summary ({AB_SUMMARY_FILENAME})"
        ),
    )
    ab_parser.add_argument(
        "--counters",
        action="store_true",
        help=(
            "After the rounds, run each benchmark once more on each build with -counters, which "
            "ab-gate does not check, and write the statistics of the performance counters "
            f"({AB_COUNTERS_FILENAME}), the report and tables of nanvix-bench on them "
            f"({AB_COUNTERS_REPORT_FILENAME}), and a summary ({AB_COUNTERS_SUMMARY_FILENAME})"
        ),
    )
    ab_parser.set_defaults(func=ab_benchmark)

    # Command-line arguments for the ab-gate command.
    ab_gate_parser = sub_parser.add_parser(
        "ab-gate",
        help="Check the summary of an A/B comparison for performance regressions",
    )
    ab_gate_parser.add_argument(
        "--summary",
        required=True,
        help=f"Summary written by the ab command ({AB_SUMMARY_FILENAME})",
    )
    ab_gate_parser.add_argument(
        "--regression-threshold",
        type=_non_negative_float,
        default=40,
        help=(
            "Fail if the lower bound of the confidence interval of a p50 ratio (head over base) "
            "exceeds 1 + this percentage / 100 (default: 40)"
        ),
    )
    ab_gate_parser.set_defaults(func=ab_gate)

    # Command-line arguments for the ab-persist command.
    ab_persist_parser = sub_parser.add_parser(
        "ab-persist",
        help=(
            "Append an A/B comparison of a commit with the anchor of the hosted trends to the "
            "histories of a runner"
        ),
    )
    ab_persist_parser.add_argument(
        "--summary",
        required=True,
        help=f"Summary written by the ab command ({AB_SUMMARY_FILENAME})",
    )
    ab_persist_parser.add_argument(
        "--rounds",
        required=True,
        help=f"Results of the rounds written by the ab command ({AB_ROUNDS_FILENAME})",
    )
    ab_persist_parser.add_argument(
        "--commit", required=True, help="Commit of the head of the comparison"
    )
    ab_persist_parser.add_argument(
        "--anchor",
        required=True,
        help="Commit of the base of the comparison (the anchor)",
    )
    ab_persist_parser.add_argument(
        "--date",
        default=None,
        help="Date of the comparison, as YYYY-MM-DD (default: today, in UTC)",
    )
    ab_persist_parser.add_argument(
        "--target-dir",
        required=True,
        help="Directory with the histories of the runner (e.g. linux-hosted)",
    )
    ab_persist_parser.add_argument(
        "--machine-type", default=MICROVM_MACHINE_TYPE, help="Machine type benchmarked"
    )
    ab_persist_parser.add_argument(
        "--arch", default=X86_64_ARCH, help="Architecture of the host benchmarked"
    )
    ab_persist_parser.add_argument(
        "--counters",
        default=None,
        help=(
            f"Performance counters written by the ab command with --counters "
            f"({AB_COUNTERS_FILENAME}), whose rows of the head to append to the counter history "
            "of the runner"
        ),
    )
    ab_persist_parser.set_defaults(func=ab_persist)

    # Command-line arguments for the persist command.
    persist_parser.add_argument(
        "--source-dir", required=True, help="Directory with single-run result files"
    )
    persist_parser.add_argument(
        "--target-dir", required=True, help="Target directory with history CSVs"
    )
    persist_parser.add_argument(
        "--benchmarks",
        required=True,
        help="Comma-separated list of benchmarks to persist",
    )
    persist_parser.add_argument(
        "--machine-types",
        required=True,
        help="Comma-separated list of machine types benchmarked",
    )
    persist_parser.add_argument(
        "--archs",
        required=True,
        help="Comma-separated list of architectures benchmarked",
    )
    persist_parser.add_argument(
        "--max-history",
        type=int,
        default=0,
        help="Maximum number of unique commits to keep in history files. 0 means unlimited.",
    )
    persist_parser.set_defaults(func=persist_results)

    # Command-line arguments for the ci-url command.
    ci_url_parser = sub_parser.add_parser(
        "ci-url", help="Generate a benchmark visualization URL"
    )
    ci_url_parser.add_argument(
        "--target-dir",
        default=None,
        help=(
            "Directory with current benchmark result CSVs. Its basename IS the "
            "runner label (e.g. linux-baremetal, windows-baremetal) shown by the "
            "site and used to fetch that runner's persisted history -- there is no "
            "separate runner-label flag, so the two can never drift apart. Defaults "
            f"to www/bench/data/{DEFAULT_RUNNER_LABEL} on this platform."
        ),
    )
    ci_url_parser.add_argument(
        "--benchmarks",
        default=",".join(ALL_BENCHMARKS),
        help="Comma-separated list of benchmarks. Defaults to all benchmarks.",
    )
    ci_url_parser.add_argument(
        "--machine-types",
        default=MICROVM_MACHINE_TYPE,
        help="Comma-separated list of machine types",
    )
    ci_url_parser.add_argument(
        "--archs",
        default=X86_64_ARCH,
        help="Comma-separated list of architectures",
    )
    ci_url_parser.add_argument(
        "--commit",
        default=None,
        help=(
            "Commit SHA for this benchmark run. If omitted, only the runner "
            "label's persisted history is shown, with no highlighted commit."
        ),
    )
    ci_url_parser.add_argument(
        "--base-url",
        default="http://localhost:8000/",
        help="Base URL of the benchmark static site",
    )
    ci_url_parser.add_argument(
        "--output-file",
        default=None,
        help="Write URL to file instead of stdout",
    )
    ci_url_parser.set_defaults(func=ci_url)

    args = parser.parse_args()
    # Dispatch the arguments to the selected top-level command.
    result = args.func(args)
    if isinstance(result, int) and result != 0:
        sys.exit(result)
