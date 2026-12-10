# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

"""Unit tests for the benchmark runner (scripts/benchmark.py)."""

from __future__ import annotations

import argparse
import contextlib
import io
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

    def test_environment_report_is_printed_without_perf_timings_records(self) -> None:
        stderr = ENVIRONMENT_REPORT + PERF_TIMINGS_RECORD + "\n"

        _, output, records = self.run_boot_time(False, stderr)

        self.assertIn(ENVIRONMENT_REPORT, output)
        self.assertNotIn(PERF_TIMINGS_RECORD, output)
        self.assertEqual(records, PERF_TIMINGS_RECORD + "\n")


class ReadBaselineMovingMedianTest(unittest.TestCase):
    """Tests for the moving median of the baseline p50 values."""

    def test_lines_without_p50_do_not_shrink_the_window(self) -> None:
        # The last two rows sit in a conflict block. The window must hold the last 20 values
        # (6 to 25), not the 17 values of the last 20 lines.
        lines = ["commit,p50,p95,p99"]
        lines += [f"c{n},{n},{n},{n}" for n in range(1, 24)]
        lines += [
            "<<<<<<< Updated upstream",
            "c24,24,24,24",
            "=======",
            "c25,25,25,25",
            ">>>>>>> Stashed changes",
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "baseline.csv"
            path.write_text("\n".join(lines) + "\n")

            median = benchmark._read_baseline_moving_median(
                "boot-time", str(path), window=20
            )

        self.assertEqual(median, 15.5)


if __name__ == "__main__":
    unittest.main()
