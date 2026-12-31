# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

"""Unit tests for the benchmark runner (scripts/benchmark.py)."""

from __future__ import annotations

import argparse
import contextlib
import csv
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

_REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_REPO_ROOT / "scripts"))

import benchmark  # noqa: E402

# Output of `nanvix-bench -benchmark syscall-bench`, trimmed to a few system calls.
SYSCALL_BENCH_STDOUT = """
Batch sizes (calls per sample):
  getppid                   32768
  getpgrp                    1024
  open+close                  256

Kernel                  Samples   p50 (ns)   p95 (ns)   p99 (ns)
--------------------------------------------------------------
getppid                      20        328        345        345

Daemons                 Samples   p50 (ns)   p95 (ns)   p99 (ns)
--------------------------------------------------------------
getpgrp                      20      14306      18498      18498
open+close                   20      96062     130889     130889
"""

# Output of `nanvix-bench -benchmark boot-time`.
BOOT_TIME_STDOUT = """
p50: 1500 us
p95: 1800 us
p99: 2100 us
"""

# Output of `nanvix-bench -benchmark density -vms 2 -iterations 2`.
DENSITY_STDOUT = """
VMs per iteration: 2
Mean RSS per VM: 40970 KiB
Mean total RSS: 81940 KiB

Memory                  Samples  p50 (KiB)  p95 (KiB)  p99 (KiB)
--------------------------------------------------------------
rss-per-vm                    4      40972      40980      40980
rss-total                     2      81940      81944      81944

Spin-up                 Samples   p50 (us)   p95 (us)   p99 (us)
--------------------------------------------------------------
vm-ready                      4     251000     262000     262000
batch-ready                   2     263000     264000     264000
"""

# Environment report that `nanvix-bench` prints to stderr before it runs a benchmark.
ENVIRONMENT_REPORT = """\
Environment check  Status   Details
--------------------------------------------------------------
cpu-frequency      ok       power plan keeps processors at 100%
background-load    warning  42.0% CPU utilization exceeds 10%
                            hint: stop other workloads before benchmarking
1 warning(s): benchmark results may be noisy
"""

# Timings of one iteration that `nanvix-bench` prints to stderr when built with PROFILER=yes.
PERF_TIMINGS_RECORD = 'PERF_TIMINGS:{"total_us":1500}'

# Report on the performance counters that `nanvix-bench -counters` prints to stderr on Linux before
# the benchmark, followed by an empty line.
COUNTERS_REPORT = """\
Counter            Status       Details
--------------------------------------------------------------
cycles             unavailable  No such file or directory (os error 2) (perf_event_paranoid=2)
                                hint: the CPU exposes no such event to this host
task-clock (ns)    ok           user mode only (perf_event_paranoid=2)

"""

# Tables of performance counters that `nanvix-bench -counters` prints to stderr after the results,
# one per group of samples.
COUNTERS_TABLES = """
Counters of nanvixd, per round trip, 32B (user mode only)
Counter                 Samples            p50            p95            p99
----------------------------------------------------------------------------
instructions                 20        1500000        1600000        1700000
ipc                          20           1.50           1.75           1.80
task-clock (ns)              18         250000         260000         270000
branch-misses                 0              -              -              -
some iterations have no counts: Bad file descriptor (os error 9)

Counters of nanvixd, per round trip, 1KiB (user mode only)
Counter                 Samples            p50            p95            p99
----------------------------------------------------------------------------
task-clock (ns)              20         300000         310000         320000
"""

# stderr of `nanvix-bench -counters`, with a PERF_TIMINGS record between the report and the tables.
COUNTERS_STDERR = (
    ENVIRONMENT_REPORT
    + "\n"
    + COUNTERS_REPORT
    + PERF_TIMINGS_RECORD
    + "\n"
    + COUNTERS_TABLES
)

# Rows of the tables of COUNTERS_STDERR, in CSV (see COUNTERS_COLUMNS).
COUNTERS_CSV_ROWS = [
    f'"nanvixd, per round trip, {size}",user mode only,{statistics}'
    for size, statistics in [
        ("32B", "instructions,20,1500000,1600000,1700000"),
        ("32B", "ipc,20,1.50,1.75,1.80"),
        ("32B", "task-clock (ns),18,250000,260000,270000"),
        ("32B", "branch-misses,0,-,-,-"),
        ("1KiB", "task-clock (ns),20,300000,310000,320000"),
    ]
]

# Order in which base and head run in two consecutive rounds of an A/B comparison.
ABBA = ["base", "head", "head", "base"]

# Check of the help of `nanvix-bench`, which `setUpModule()` stubs.
NANVIX_BENCH_ACCEPTS_BIN_DIR = benchmark._nanvix_bench_accepts_bin_dir

# Stub of that check that takes every `nanvix-bench` to accept `-bin-dir`, so that no test runs a
# binary, unless the test stubs the check otherwise.
ACCEPTS_BIN_DIR_STUB = mock.patch.object(
    benchmark, "_nanvix_bench_accepts_bin_dir", return_value=True
)


def setUpModule() -> None:
    """Stub the check of the help of `nanvix-bench` for every test."""
    ACCEPTS_BIN_DIR_STUB.start()


def tearDownModule() -> None:
    """Restore the check of the help of `nanvix-bench`."""
    ACCEPTS_BIN_DIR_STUB.stop()


def percentile_stdout(p50: int) -> bytes:
    """Return the output of `nanvix-bench` for a scalar percentile benchmark with this p50."""
    return f"p50: {p50} us\np95: {p50 + 10} us\np99: {p50 + 20} us\n".encode()


def bin_dir_option(command: str) -> str:
    """Return the value of the `-bin-dir` option in a command line of `nanvix-bench`."""
    tokens = command.split()
    return tokens[tokens.index("-bin-dir") + 1]


class FilterBenchmarkStdoutTest(unittest.TestCase):
    """Tests for the conversion of benchmark output into CSV results."""

    def test_syscall_bench_reports_one_row_per_system_call(self) -> None:
        csv_text = benchmark.filter_benchmark_stdout(
            "syscall-bench", SYSCALL_BENCH_STDOUT, "abc123"
        )

        self.assertEqual(
            csv_text.splitlines(),
            [
                "commit,section,operation,samples,p50,p95,p99",
                "abc123,Kernel,getppid,20,328,345,345",
                "abc123,Daemons,getpgrp,20,14306,18498,18498",
                "abc123,Daemons,open+close,20,96062,130889,130889",
            ],
        )

    def test_density_reports_one_row_per_metric(self) -> None:
        csv_text = benchmark.filter_benchmark_stdout(
            "density", DENSITY_STDOUT, "abc123"
        )

        self.assertEqual(
            csv_text.splitlines(),
            [
                "commit,section,operation,samples,p50,p95,p99",
                "abc123,Memory,rss-per-vm,4,40972,40980,40980",
                "abc123,Memory,rss-total,2,81940,81944,81944",
                "abc123,Spin-up,vm-ready,4,251000,262000,262000",
                "abc123,Spin-up,batch-ready,2,263000,264000,264000",
            ],
        )


class RunBenchmarkTest(unittest.TestCase):
    """Tests for running nanvix-bench and processing its output."""

    def run_boot_time(self, strict: bool, stderr: str) -> tuple[str, str, str]:
        """
        Run the boot-time benchmark with a fake nanvix-bench that succeeds.

        # Returns

        The command line of nanvix-bench, the output of the benchmark runner, and the
        PERF_TIMINGS records that the runner saved.
        """
        result = subprocess.CompletedProcess(
            args="",
            returncode=0,
            stdout=BOOT_TIME_STDOUT.encode(),
            stderr=stderr.encode(),
        )
        output = io.StringIO()
        with contextlib.ExitStack() as stack:
            output_dir = stack.enter_context(tempfile.TemporaryDirectory())
            run = stack.enter_context(
                mock.patch.object(benchmark, "_run_with_timeout", return_value=result)
            )
            stack.enter_context(contextlib.redirect_stdout(output))
            args = argparse.Namespace(
                benchmark="boot-time",
                machine_type="microvm",
                hwloc=None,
                bin_dir="bin",
                iterations=100,
                payload_size=None,
                output_dir=output_dir,
                commit="abc123",
                strict=strict,
            )
            benchmark.run_benchmark(args)
            records = "".join(
                path.read_text() for path in Path(output_dir).glob("*-stderr.txt")
            )
        return run.call_args.args[0], output.getvalue(), records

    def test_strict_is_forwarded_to_nanvix_bench(self) -> None:
        for strict in (False, True):
            with self.subTest(strict=strict):
                command, _, _ = self.run_boot_time(strict, ENVIRONMENT_REPORT)

                self.assertEqual("-strict" in command.split(), strict)

    def test_nanvix_bench_runs_the_binaries_of_its_bin_dir(self) -> None:
        command, _, _ = self.run_boot_time(False, ENVIRONMENT_REPORT)

        self.assertEqual(
            command.split()[0], os.path.join("bin", benchmark.NANVIX_BENCH_BINARY)
        )
        self.assertEqual(bin_dir_option(command), "bin")

    def test_environment_report_is_printed_without_perf_timings_records(self) -> None:
        stderr = ENVIRONMENT_REPORT + PERF_TIMINGS_RECORD + "\n"

        _, output, records = self.run_boot_time(False, stderr)

        self.assertIn(ENVIRONMENT_REPORT, output)
        self.assertNotIn(PERF_TIMINGS_RECORD, output)
        self.assertEqual(records, PERF_TIMINGS_RECORD + "\n")

    def test_vms_is_forwarded_to_density_only(self) -> None:
        result = subprocess.CompletedProcess(
            args="", returncode=0, stdout=DENSITY_STDOUT.encode(), stderr=b""
        )
        args = argparse.Namespace(
            benchmark="density",
            machine_type="microvm",
            hwloc=None,
            bin_dir="bin",
            iterations=2,
            payload_size=None,
            vms=2,
            output_dir=None,
            commit="abc123",
            strict=False,
        )
        with contextlib.ExitStack() as stack:
            run = stack.enter_context(
                mock.patch.object(benchmark, "_run_with_timeout", return_value=result)
            )
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            benchmark.run_benchmark(args)

            # Other benchmarks would ignore the VM count, so they reject it before running.
            args.benchmark = "boot-time"
            with self.assertRaises(ValueError):
                benchmark.run_benchmark(args)

        tokens = run.call_args.args[0].split()
        self.assertEqual(tokens[tokens.index("-vms") + 1], "2")
        self.assertEqual(run.call_count, 1)

    def test_counters_are_saved_next_to_the_results(self) -> None:
        result = subprocess.CompletedProcess(
            args="",
            returncode=0,
            stdout=BOOT_TIME_STDOUT.encode(),
            stderr=COUNTERS_STDERR.encode(),
        )
        with contextlib.ExitStack() as stack:
            # A directory whose name ends with the extension of the results.
            tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            output_dir = tmp / "results.csv"
            run = stack.enter_context(
                mock.patch.object(benchmark, "_run_with_timeout", return_value=result)
            )
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            args = argparse.Namespace(
                benchmark="boot-time",
                machine_type="microvm",
                hwloc=None,
                bin_dir="bin",
                iterations=20,
                payload_size=None,
                output_dir=str(output_dir),
                commit="abc123",
                strict=False,
                counters=True,
            )
            benchmark.run_benchmark(args)
            name = "nanvix_bench_boot_time_standalone_microvm_X64"
            results = (output_dir / f"{name}.csv").read_text()
            records = (output_dir / f"{name}-stderr.txt").read_text()
            counters = (output_dir / f"{name}-counters.csv").read_text()
            report = (output_dir / f"{name}-counters.txt").read_text()

        self.assertIn("-counters", run.call_args.args[0].split())
        self.assertEqual(
            results.splitlines(), ["commit,p50,p95,p99", "abc123,1500,1800,2100"]
        )
        self.assertEqual(records, PERF_TIMINGS_RECORD + "\n")
        self.assertEqual(
            counters.splitlines(),
            [f"commit,{','.join(benchmark.COUNTERS_COLUMNS)}"]
            + [f"abc123,{row}" for row in COUNTERS_CSV_ROWS],
        )
        self.assertEqual(report, COUNTERS_REPORT + COUNTERS_TABLES.lstrip("\n"))


class ParseCountersTest(unittest.TestCase):
    """Tests for the parsing of the performance counters that `nanvix-bench -counters` prints."""

    def test_rows_and_report_of_each_table(self) -> None:
        rows, report = benchmark._parse_counters(COUNTERS_STDERR)

        self.assertEqual(
            [list(row.items()) for row in rows],
            [
                list(zip(benchmark.COUNTERS_COLUMNS, fields))
                for fields in csv.reader(COUNTERS_CSV_ROWS)
            ],
        )
        # Without the environment report and the PERF_TIMINGS records.
        self.assertEqual(report, COUNTERS_REPORT + COUNTERS_TABLES.lstrip("\n"))

    def test_output_without_counters_has_none(self) -> None:
        stderr = ENVIRONMENT_REPORT + PERF_TIMINGS_RECORD + "\n"

        self.assertEqual(benchmark._parse_counters(stderr), ([], ""))


class BinDirSupportTest(unittest.TestCase):
    """Tests for the builds whose `nanvix-bench` predates `-bin-dir`."""

    def should_pass_bin_dir(self, bin_dir: str, accepts: bool) -> tuple[bool, str]:
        """
        Tell whether to pass `-bin-dir` to a `nanvix-bench` that accepts it or not.

        # Returns

        Whether to pass `-bin-dir`, and the output of the check.
        """
        output = io.StringIO()
        with contextlib.ExitStack() as stack:
            stack.enter_context(
                mock.patch.object(
                    benchmark, "_nanvix_bench_accepts_bin_dir", return_value=accepts
                )
            )
            stack.enter_context(contextlib.redirect_stdout(output))
            passes = benchmark._should_pass_bin_dir(bin_dir)
        return passes, output.getvalue()

    def test_help_tells_whether_nanvix_bench_accepts_bin_dir(self) -> None:
        cases = [
            ("help lists -bin-dir", b"  -bin-dir <dir>  Directory\n", True),
            ("help does not list -bin-dir", b"  -hwloc <hwloc.json>  File\n", False),
            (
                "only the path of nanvix-bench mentions -bin-dir",
                b"Usage:\n  /tmp/before-bin-dir/bin/nanvix-bench.elf -benchmark <name>\n",
                False,
            ),
        ]
        for name, help_text, accepts in cases:
            help_run = subprocess.CompletedProcess([], 0, help_text, b"")
            with self.subTest(name), mock.patch.object(
                benchmark.subprocess, "run", return_value=help_run
            ):
                self.assertEqual(NANVIX_BENCH_ACCEPTS_BIN_DIR("bin"), accepts)

        # Running the benchmark then reports why nanvix-bench does not run.
        with mock.patch.object(
            benchmark.subprocess, "run", side_effect=FileNotFoundError()
        ):
            self.assertTrue(NANVIX_BENCH_ACCEPTS_BIN_DIR("bin"))

    def test_old_nanvix_bench_runs_from_the_bin_directory_of_a_checkout(self) -> None:
        with tempfile.TemporaryDirectory() as checkout:
            Path(checkout, "Cargo.toml").write_text("[workspace]\n")

            passes, output = self.should_pass_bin_dir(
                os.path.join(checkout, "bin"), accepts=False
            )

        self.assertFalse(passes)
        self.assertIn("WARNING", output)

    def test_old_nanvix_bench_elsewhere_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as checkout:
            Path(checkout, "Cargo.toml").write_text("[workspace]\n")

            for bin_dir in ("base-bin", os.path.join("copy", "bin")):
                with self.subTest(bin_dir=bin_dir), self.assertRaises(ValueError):
                    self.should_pass_bin_dir(
                        os.path.join(checkout, bin_dir), accepts=False
                    )


class AbBenchmarkTest(unittest.TestCase):
    """Tests for the A/B comparison of two builds (ab command)."""

    def setUp(self) -> None:
        output_dir = tempfile.TemporaryDirectory()
        self.addCleanup(output_dir.cleanup)
        self.output_dir = Path(output_dir.name)

    def run_ab(
        self,
        p50s: dict[str, list[int]],
        rounds: int,
        benchmarks: str = "boot-time",
        seed: int = 0,
    ) -> list[str]:
        """
        Run the ab command with a fake nanvix-bench in the bin directories `base` and `head`.

        # Parameters

        - `p50s`: For each side, the p50 that the fake nanvix-bench reports, run after run.
        - `rounds`: Number of rounds.
        - `benchmarks`: Comma-separated list of benchmarks to compare.
        - `seed`: Seed of the bootstrap.

        # Returns

        The command lines of the runs of nanvix-bench, in the order in which they ran.
        """
        remaining = {side: iter(values) for side, values in p50s.items()}
        commands: list[str] = []

        def fake_run(command: str, **_: object) -> subprocess.CompletedProcess:
            commands.append(command)
            side = os.path.dirname(command.split()[0])
            stdout = percentile_stdout(next(remaining[side]))
            return subprocess.CompletedProcess(command, 0, stdout, b"")

        args = argparse.Namespace(
            base_bin_dir="base",
            head_bin_dir="head",
            benchmarks=benchmarks,
            rounds=rounds,
            iterations=3,
            hwloc=None,
            strict=False,
            resamples=1000,
            seed=seed,
            output_dir=str(self.output_dir),
        )
        with contextlib.ExitStack() as stack:
            stack.enter_context(
                mock.patch.object(benchmark, "_run_with_timeout", side_effect=fake_run)
            )
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            benchmark.ab_benchmark(args)
        return commands

    def test_builds_run_in_abba_order(self) -> None:
        commands = self.run_ab(
            {"base": [100] * 8, "head": [100] * 8},
            rounds=4,
            benchmarks="boot-time,cold-start",
        )

        self.assertEqual(
            [(os.path.dirname(c.split()[0]), c.split()[2]) for c in commands],
            [(side, "boot-time") for side in ABBA * 2]
            + [(side, "cold-start") for side in ABBA * 2],
        )
        for command in commands:
            self.assertIn("-iterations 3", command)

    def test_each_build_runs_its_own_binaries(self) -> None:
        commands = self.run_ab({"base": [100] * 2, "head": [100] * 2}, rounds=2)

        self.assertEqual(
            [(os.path.dirname(c.split()[0]), bin_dir_option(c)) for c in commands],
            [(side, side) for side in ABBA],
        )

    def test_bin_dir_is_not_passed_to_a_build_that_predates_it(self) -> None:
        with mock.patch.object(
            benchmark, "_should_pass_bin_dir", side_effect=lambda d: d == "head"
        ):
            commands = self.run_ab({"base": [100] * 2, "head": [100] * 2}, rounds=2)

        self.assertEqual(
            ["-bin-dir" in c.split() for c in commands],
            [side == "head" for side in ABBA],
        )

    def test_old_relocated_builds_are_rejected_before_any_run(self) -> None:
        # Base and head predate -bin-dir, and are not bin directories of checkouts.
        with mock.patch.object(
            benchmark, "_nanvix_bench_accepts_bin_dir", return_value=False
        ):
            with self.assertRaises(ValueError):
                self.run_ab({}, rounds=2)

        self.assertEqual(list(self.output_dir.iterdir()), [])

    def test_results_of_each_run_and_summary_are_written(self) -> None:
        # Head takes twice as long as base in every round, so the ratio of every resample is 2.
        base = [100, 104, 96, 102]

        self.run_ab({"base": base, "head": [2 * p50 for p50 in base]}, rounds=4, seed=7)

        rounds = self.output_dir / benchmark.AB_ROUNDS_FILENAME
        self.assertEqual(
            rounds.read_text().splitlines(),
            [
                "benchmark,round,side,p50,p95,p99",
                "boot-time,1,base,100,110,120",
                "boot-time,1,head,200,210,220",
                "boot-time,2,head,208,218,228",
                "boot-time,2,base,104,114,124",
                "boot-time,3,base,96,106,116",
                "boot-time,3,head,192,202,212",
                "boot-time,4,head,204,214,224",
                "boot-time,4,base,102,112,122",
            ],
        )
        summary = self.output_dir / benchmark.AB_SUMMARY_FILENAME
        self.assertEqual(
            summary.read_text().splitlines(),
            [
                "benchmark,metric,rounds,iterations,base_median,head_median,ratio,ci_low,"
                "ci_high,confidence,resamples,seed",
                "boot-time,p50,4,3,101.0,202.0,2.0,2.0,2.0,95,1000,7",
            ],
        )

    def test_ab_gate_checks_the_exact_interval_of_the_summary(self) -> None:
        # Head is 40.001% slower than base: a ratio rounded to 4 decimal places would hide it.
        self.run_ab({"base": [100000] * 4, "head": [140001] * 4}, rounds=4)
        summary = str(self.output_dir / benchmark.AB_SUMMARY_FILENAME)

        for threshold, verdict in ((40, 1), (40.002, 0)):
            args = argparse.Namespace(summary=summary, regression_threshold=threshold)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(benchmark.ab_gate(args), verdict, threshold)

    def test_benchmarks_that_ab_gate_does_not_check_are_rejected(self) -> None:
        with self.assertRaises(ValueError):
            self.run_ab({}, rounds=2, benchmarks="boot-time,syscall-bench")

        self.assertEqual(list(self.output_dir.iterdir()), [])

    def run_ab_counting(
        self,
        counting_sides: tuple[str, ...],
        counting_fails: bool = False,
        counting_secs: float = 10,
    ) -> list[str]:
        """
        Run the ab command with --counters on boot-time and cold-start, over 2 rounds, with a fake
        nanvix-bench whose runs print COUNTERS_STDERR with -counters, and a fake clock, on which
        each run of a round takes 100 s.

        # Parameters

        - `counting_sides`: Sides whose nanvix-bench accepts -counters.
        - `counting_fails`: Whether the runs with -counters fail.
        - `counting_secs`: Time that each run with -counters takes, unless it times out first.

        # Returns

        The command lines of the runs of nanvix-bench, in the order in which they ran.
        """
        commands: list[str] = []
        clock = [0.0]

        def fake_run(
            command: str, timeout: float, **_: object
        ) -> subprocess.CompletedProcess:
            commands.append(command)
            if "-counters" not in command.split():
                clock[0] += 100
                return subprocess.CompletedProcess(
                    command, 0, percentile_stdout(100), b""
                )
            if counting_secs > timeout:
                clock[0] += timeout
                raise subprocess.TimeoutExpired(command, timeout)
            clock[0] += counting_secs
            if counting_fails:
                return subprocess.CompletedProcess(
                    command, 1, b"", b"error: no counters"
                )
            stderr = COUNTERS_STDERR.encode()
            return subprocess.CompletedProcess(
                command, 0, percentile_stdout(150), stderr
            )

        args = argparse.Namespace(
            base_bin_dir="base",
            head_bin_dir="head",
            benchmarks="boot-time,cold-start",
            rounds=2,
            iterations=3,
            hwloc=None,
            strict=False,
            resamples=1000,
            seed=0,
            output_dir=str(self.output_dir),
            counters=True,
        )
        with contextlib.ExitStack() as stack:
            stack.enter_context(
                mock.patch.object(benchmark, "_run_with_timeout", side_effect=fake_run)
            )
            stack.enter_context(
                mock.patch.object(
                    benchmark,
                    "_nanvix_bench_accepts_counters",
                    side_effect=lambda bin_dir: bin_dir in counting_sides,
                )
            )
            stack.enter_context(
                mock.patch.object(
                    benchmark.time, "monotonic", side_effect=lambda: clock[0]
                )
            )
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            benchmark.ab_benchmark(args)
        return commands

    def test_counters_are_collected_after_the_rounds(self) -> None:
        commands = self.run_ab_counting(("base", "head"))

        self.assertEqual(
            [
                (os.path.dirname(c.split()[0]), c.split()[2], "-counters" in c.split())
                for c in commands
            ],
            [(side, "boot-time", False) for side in ABBA]
            + [(side, "cold-start", False) for side in ABBA]
            + [
                (side, name, True)
                for name in ("boot-time", "cold-start")
                for side in ("base", "head")
            ],
        )
        # The counting runs are not rounds.
        rounds = (
            (self.output_dir / benchmark.AB_ROUNDS_FILENAME).read_text().splitlines()
        )
        self.assertEqual([line.split(",")[3] for line in rounds[1:]], ["100"] * 8)
        counters = (self.output_dir / benchmark.AB_COUNTERS_FILENAME).read_text()
        self.assertEqual(
            counters.splitlines(),
            [",".join(benchmark.AB_COUNTERS_COLUMNS)]
            + [
                f"{name},{side},{row}"
                for name in ("boot-time", "cold-start")
                for side in ("base", "head")
                for row in COUNTERS_CSV_ROWS
            ],
        )
        summary = (self.output_dir / benchmark.AB_COUNTERS_SUMMARY_FILENAME).read_text()
        table = "nanvixd, per round trip, 32B (user mode only)"
        for row in (
            f"| boot-time | {table} | instructions | 1500000 | 1500000 | 1.0000 |",
            f"| cold-start | {table} | ipc | 1.50 | 1.50 | 1.0000 |",
            f"| cold-start | {table} | branch-misses | - | - | - |",
        ):
            self.assertIn(row, summary.splitlines())

    def test_builds_without_counters_do_not_stop_the_comparison(self) -> None:
        # The base predates -counters, and the runs of the head with -counters fail.
        commands = self.run_ab_counting(("head",), counting_fails=True)

        self.assertEqual(
            [
                (os.path.dirname(c.split()[0]), c.split()[2])
                for c in commands
                if "-counters" in c.split()
            ],
            [("head", "boot-time"), ("head", "cold-start")],
        )
        self.assertTrue((self.output_dir / benchmark.AB_SUMMARY_FILENAME).exists())
        counters = (self.output_dir / benchmark.AB_COUNTERS_FILENAME).read_text()
        self.assertEqual(
            counters.splitlines(), [",".join(benchmark.AB_COUNTERS_COLUMNS)]
        )
        summary = (self.output_dir / benchmark.AB_COUNTERS_SUMMARY_FILENAME).read_text()
        self.assertIn("No build has counters.", summary)
        self.assertIn("The `nanvix-bench` of base predates `-counters`.", summary)
        self.assertIn("No counters of `cold-start` on head", summary)

    def test_counting_stops_when_it_runs_out_of_time(self) -> None:
        # The 8 runs of the rounds take 800 s, which the counting pass may take too, and each of its
        # runs takes 500 s: the first one counts, the second one times out after the 300 s left,
        # and the other two do not run.
        commands = self.run_ab_counting(("base", "head"), counting_secs=500)

        self.assertEqual(
            [
                (os.path.dirname(c.split()[0]), c.split()[2])
                for c in commands
                if "-counters" in c.split()
            ],
            [("base", "boot-time"), ("head", "boot-time")],
        )
        counters = (self.output_dir / benchmark.AB_COUNTERS_FILENAME).read_text()
        self.assertEqual(len(counters.splitlines()), 1 + len(COUNTERS_CSV_ROWS))
        summary = (self.output_dir / benchmark.AB_COUNTERS_SUMMARY_FILENAME).read_text()
        self.assertIn(
            "No counters of `boot-time` on head: Benchmark 'boot-time' timed out after 300s.",
            summary,
        )
        self.assertIn(
            "The counting pass ran out of time (800 s): 2 run(s) did not count.",
            summary,
        )


class BootstrapRatioCiTest(unittest.TestCase):
    """Tests for the bootstrap confidence interval of the ratio of medians."""

    # p50 of 10 rounds of an A/A comparison (the same build on both sides).
    BASE = [1510, 1490, 1530, 1475, 1500, 1620, 1495, 1505, 1480, 1550]
    HEAD = [1500, 1520, 1485, 1510, 1700, 1495, 1515, 1490, 1525, 1505]

    def test_interval_is_reproducible_with_a_fixed_seed(self) -> None:
        interval = benchmark._bootstrap_ratio_ci(self.BASE, self.HEAD, 1000, seed=0)

        self.assertEqual(
            benchmark._bootstrap_ratio_ci(self.BASE, self.HEAD, 1000, seed=0), interval
        )
        self.assertNotEqual(
            benchmark._bootstrap_ratio_ci(self.BASE, self.HEAD, 1000, seed=1), interval
        )

    def test_interval_of_an_a_a_comparison_contains_one(self) -> None:
        low, high = benchmark._bootstrap_ratio_ci(self.BASE, self.HEAD, 10000, seed=0)

        self.assertLess(low, 1)
        self.assertGreater(high, 1)

    def test_interval_spans_the_medians_that_resamples_may_have(self) -> None:
        # Head takes 300 us in 6 rounds out of 10: the median of a resample is 100 us, 200 us or
        # 300 us, with probabilities of about 17%, 20% and 63%.
        interval = benchmark._bootstrap_ratio_ci(
            [100] * 10, [100] * 4 + [300] * 6, 10000, seed=0
        )

        self.assertEqual(interval, (1.0, 3.0))

    def test_noise_that_slows_down_both_sides_of_a_round_cancels_out(self) -> None:
        # The host is twice as slow in odd rounds, and head is 10% slower than base in every one.
        base = [200, 100] * 5
        head = [220, 110] * 5

        interval = benchmark._bootstrap_ratio_ci(base, head, 10000, seed=0)

        self.assertEqual(interval, (1.1, 1.1))


class AbGateTest(unittest.TestCase):
    """Tests for the regression check of A/B comparisons (ab-gate command)."""

    def gate(self, rows: list[tuple[str, str, float, float]], threshold: float) -> int:
        """
        Run the ab-gate command on a summary.

        # Parameters

        - `rows`: Benchmark, metric, ratio and lower bound of its confidence interval, per row.
        - `threshold`: Regression threshold, in percent.

        # Returns

        The exit code of the ab-gate command.
        """
        lines = [",".join(benchmark.AB_SUMMARY_COLUMNS)]
        lines += [
            f"{name},{metric},10,20,1000.0,{1000 * ratio},{ratio},{low},"
            f"{2 * ratio - low},95,10000,0"
            for name, metric, ratio, low in rows
        ]
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / benchmark.AB_SUMMARY_FILENAME
            summary.write_text("\n".join(lines) + "\n")
            args = argparse.Namespace(summary=summary, regression_threshold=threshold)
            with contextlib.redirect_stdout(io.StringIO()):
                return benchmark.ab_gate(args)

    def test_verdicts(self) -> None:
        regression = ("boot-time", "p50", 1.5, 1.45)
        borderline = ("boot-time", "p50", 1.4, 1.4)
        noisy = ("cold-start", "p50", 1.6, 1.3)
        same = ("cold-start", "p50", 1.0, 0.9)
        p95 = ("boot-time", "p95", 2.0, 1.9)
        syscall = ("syscall-bench", "p50", 2.0, 1.9)
        cases = [
            ("lower bound above the threshold", [regression], 40, 1),
            ("lower bound below the threshold", [regression], 50, 0),
            ("lower bound at the threshold", [borderline], 40, 0),
            ("ratio above the threshold, but too noisy", [noisy], 40, 0),
            ("regression in a metric that ab-gate does not check", [same, p95], 40, 0),
            ("no metric that ab-gate checks", [syscall], 40, 1),
            ("empty summary", [], 40, 1),
        ]
        for name, rows, threshold, verdict in cases:
            with self.subTest(name):
                self.assertEqual(self.gate(rows, threshold), verdict)


class AbPersistTest(unittest.TestCase):
    """Tests for the persistence of the hosted trends (ab-persist command)."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.summary = self.tmp / benchmark.AB_SUMMARY_FILENAME
        rows = [
            ["boot-time", "p50", 2, 20, 1000, 1100, 1.1, 1.05, 1.15, 95, 10000, 0],
            ["boot-time", "p95", 2, 20, 1500, 1500, 1.0, 0.9, 1.1, 95, 10000, 0],
        ]
        self.summary.write_text(
            "\n".join(
                ",".join(map(str, r)) for r in [benchmark.AB_SUMMARY_COLUMNS] + rows
            )
            + "\n"
        )
        # The medians of the head over its two rounds are 1100, 1300, and 1550.
        self.rounds = self.tmp / benchmark.AB_ROUNDS_FILENAME
        self.rounds.write_text(
            ",".join(benchmark.AB_ROUNDS_COLUMNS)
            + "\nboot-time,1,base,1000,1200,1500"
            + "\nboot-time,1,head,1000,1200,1500"
            + "\nboot-time,2,head,1200,1400,1600"
            + "\nboot-time,2,base,1000,1200,1500\n"
        )
        self.target = self.tmp / "linux-hosted"

    def persist(self, commit: str, date: str) -> None:
        args = argparse.Namespace(
            summary=self.summary,
            rounds=self.rounds,
            commit=commit,
            anchor="anchor",
            date=date,
            target_dir=self.target,
            machine_type="microvm",
            arch="X64",
        )
        with contextlib.redirect_stdout(io.StringIO()):
            benchmark.ab_persist(args)

    def test_head_medians_and_p50_ratio_are_appended_once_per_commit(self) -> None:
        self.persist("c1", "2026-12-21")
        self.persist("c1", "2026-12-22")
        self.persist("c2", "2026-12-22")

        history = self.target / "nanvix_bench_boot_time_standalone_microvm_X64.csv"
        self.assertEqual(
            history.read_text().splitlines(),
            ["commit,p50,p95,p99", "c1,1100,1300,1550", "c2,1100,1300,1550"],
        )
        trend = self.target / "nanvix_bench_ab_trend_microvm_X64.csv"
        self.assertEqual(
            trend.read_text().splitlines(),
            [
                ",".join(benchmark.AB_TREND_COLUMNS),
                "2026-12-21,c1,anchor,boot-time,1000.0,1100.0,1.1000,1.0500,1.1500",
                "2026-12-22,c2,anchor,boot-time,1000.0,1100.0,1.1000,1.0500,1.1500",
            ],
        )

    def test_history_with_another_format_is_rejected(self) -> None:
        self.target.mkdir()
        (self.target / "nanvix_bench_ab_trend_microvm_X64.csv").write_text(
            "date,ratio\n"
        )
        with self.assertRaises(ValueError):
            self.persist("c1", "2026-12-21")

    def test_counters_of_the_head_are_appended_once_per_commit(self) -> None:
        counters = self.tmp / benchmark.AB_COUNTERS_FILENAME
        base = '"nanvix-bench, per iteration",user mode only,task-clock (ns),20,1,2,3'
        rows = [f"boot-time,base,{base}"]
        rows += [f"boot-time,head,{row}" for row in COUNTERS_CSV_ROWS]
        counters.write_text(
            "\n".join([",".join(benchmark.AB_COUNTERS_COLUMNS)] + rows) + "\n"
        )

        for commit, date in (
            ("c1", "2026-12-21"),
            ("c1", "2026-12-22"),
            ("c2", "2026-12-22"),
        ):
            args = argparse.Namespace(
                summary=self.summary,
                rounds=self.rounds,
                commit=commit,
                anchor="anchor",
                date=date,
                target_dir=self.target,
                machine_type="microvm",
                arch="X64",
                counters=counters,
            )
            with contextlib.redirect_stdout(io.StringIO()):
                benchmark.ab_persist(args)

        history = self.target / "nanvix_bench_ab_counters_microvm_X64.csv"
        self.assertEqual(
            history.read_text().splitlines(),
            [",".join(benchmark.AB_COUNTERS_HISTORY_COLUMNS)]
            + [f"2026-12-21,c1,boot-time,{row}" for row in COUNTERS_CSV_ROWS]
            + [f"2026-12-22,c2,boot-time,{row}" for row in COUNTERS_CSV_ROWS],
        )


if __name__ == "__main__":
    unittest.main()
