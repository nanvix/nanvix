---
name: benchmarking
description: Guide for building, running, and analyzing Nanvix performance benchmarks. Use this when asked about benchmark setup, execution, or interpretation.
---

# Benchmarking Nanvix

Use this skill when the user asks about running, creating, or analyzing performance benchmarks in
Nanvix.

## Benchmark Tool

Nanvix includes `nanvix-bench` (`src/utils/nanvix-bench/`) for measuring system performance.
Benchmarks require a release build with panic-level logging.

## Building for Benchmarks

```bash
./z build -- all RELEASE=yes LOG_LEVEL=panic
```

## Available Benchmarks

| Benchmark           | Description                                  |
|---------------------|----------------------------------------------|
| `boot-time`         | Start a user VM without nanvixd              |
| `cold-start`        | Spawn nanvixd + VM + first echo round trip   |
| `cold-start-uvm`    | Start a user VM + first gateway echo         |
| `density`           | Steady-state host memory (RSS) of idle VMs   |
| `snapshot-restore`  | Compare snapshot restore with cold boot      |
| `syscall-bench`     | Measure guest system call latency            |
| `vfs-bench`         | Measure guest VFS operation latency          |
| `warm-start-gateway` | Round-trip latency through the VM gateway    |
| `warm-start-vmm`    | Raw round-trip latency inside the user VM    |
| `warm-start-socket` | TCP echo latency through guest networking    |


## Running Benchmarks

```bash
# Basic usage.
./bin/nanvix-bench.elf -benchmark cold-start
./bin/nanvix-bench.elf -benchmark cold-start-uvm
./bin/nanvix-bench.elf -benchmark warm-start-gateway
./bin/nanvix-bench.elf -benchmark warm-start-vmm
./bin/nanvix-bench.elf -benchmark warm-start-socket

# Start 8 user VMs at once, 10 times, and measure the RSS of each idle VM.
./bin/nanvix-bench.elf -benchmark density -vms 8 -iterations 10

# See all options.
./bin/nanvix-bench.elf -help
```

`density` hosts each VM in a `nanvixd` process of its own, as the standalone deployment does, and
reports the steady-state RSS of each process (`VmRSS` on Linux, the working set on Windows). Keep
`-vms` small on shared hosts; batches of 100 VMs need a dedicated machine. See the Density section
of `doc/benchmark.md`.

## Environment Checks

Before each benchmark, `nanvix-bench` prints an environment report to stderr; `-strict` makes its
warnings fatal. `scripts/benchmark.py run` prints the report and forwards `--strict`, which CI never
passes, as its checks cannot pass on GitHub-hosted runners. See the Environment Checks section of
`doc/benchmark.md`.

## Performance Counters

`-counters` makes `nanvix-bench` collect the performance counters of the processes that host the
user VMs (`perf_event_open()` on Linux, `cycle-time` on Windows), and print their statistics to
stderr after the results. `scripts/benchmark.py run --counters` saves them next to the results, and
`ab --counters` collects those of both builds after its rounds, which `ab-gate` does not check. The
hosted A/B jobs pass it, and the nightly trends persist the counters of the tip of `dev`. See the
Performance Counters section of `doc/benchmark.md`.

## Nanvix Binaries

`nanvix-bench` runs the kernel, guest programs, and `nanvixd` of the directory given with
`-bin-dir`, or else of its own directory if it holds `kernel.elf`, or else of the `bin` directory
of the checkout in which it was built, and prints its choice to stderr. `scripts/benchmark.py`
passes the binary directories of `run` and `ab` to `-bin-dir`, except to a `nanvix-bench` from
before the option, which must then run from the `bin` directory of its checkout. See the Nanvix
Binaries section of `doc/benchmark.md`.

## Core Pinning (Recommended)

For best performance, pin components to different CPU dies.  Create a JSON config:

```json
{
    "client_core_str": "0-9"
}
```

Then pass it to the benchmark:

```bash
./bin/nanvix-bench.elf \
    -benchmark <benchmark> \
    -hwloc <path_to_config.json>
```

## High-Iteration Runs

For benchmarks with many iterations, increase system limits:

```bash
ulimit -u 65536    # Max user processes.
ulimit -n 65536    # Max open files.
```

## Benchmark Applications

Source code for benchmark programs:

| Benchmark App     | Path                                | Lang |
|-------------------|-------------------------------------|------|
| `echo-rust-nostd` | `src/benchmarks/echo-rust-nostd/`   | Rust |
| `noop-rust-nostd` | `src/benchmarks/noop-rust-nostd/`   | Rust |

## Analyzing Results

Benchmark results are visualized via the static site at `www/bench/`, published at
<https://nanvix.github.io/nanvix/>. It shows the hosted trends first (see Hosted A/B Benchmarks in
CI), then the frozen bare-metal archives under `www/bench/data/*-baremetal`. The hosted trends live
on the `bench-data` branch: to serve them locally, extract them next to the archives first:

```bash
git fetch origin bench-data
git archive FETCH_HEAD | tar -x -C www/bench/data
python3 -m http.server -d www/bench 8000
```

To generate a configurable URL for an archive:

```bash
python3 scripts/benchmark.py ci-url

# Browse another platform's persisted history.
python3 scripts/benchmark.py ci-url --target-dir www/bench/data/windows-baremetal
```

## A/B Comparisons

On noisy hosts, compare two builds side by side rather than against history: `ab` runs each
benchmark on both in ABBA-ordered rounds and summarizes the ratio of their p50s (head over base)
with a bootstrap 95% confidence interval; `ab-gate` fails if its lower bound exceeds the threshold.
Each build runs its own binaries, since `ab` passes each binary directory to `-bin-dir`: to compare
two builds made at the same path, copy the `bin` directory of the first one before making the
second (pass the same directory twice for an A/A run). See the A/B Comparisons section of
`doc/benchmark.md`.

```bash
python3 scripts/benchmark.py ab --base-bin-dir ../nanvix-base/bin --head-bin-dir bin \
    --benchmarks boot-time,cold-start --output-dir ab-results
python3 scripts/benchmark.py ab-gate --summary ab-results/nanvix_bench_ab_summary.csv
```

## Hosted A/B Benchmarks in CI

The `Hosted Benchmarks` workflow (`.github/workflows/benchmark-hosted.yml`) runs `ab` and `ab-gate`
on GitHub-hosted runners, under KVM on Linux and WHP on Windows, for `boot-time`, `cold-start`, and
`cold-start-uvm` (`ab` does not compare `density`, nor the other benchmarks that report tables),
and fails if `ab-gate` finds a regression above 10%. `ci.yml` runs it as its `Hosted Benchmarks`
job on every push to `dev` (once per merge: the release commit that follows each merge commit) and
on manual runs, where it compares a build with itself (A/A), which fails only if the runners are
too noisy for the threshold. Nightly, it compares the tip of `dev` with the anchor of the hosted
trends (`TREND_ANCHOR` in `benchmark-hosted.yml`) without failing on a regression, and its
`Persist Trends` job appends the comparison to the histories on the `bench-data` branch
(`scripts/benchmark.py ab-persist`), which the benchmark site shows. It runs neither in the merge
queue nor on pull requests, and `Required status check` does not need it. Pull requests run it
only on demand, with the `benchmark` label (A/B against the merge base with `dev`): add the label
to check a change that may slow down the boot or the cold start before it merges. Each job summary
shows, per benchmark, the ratio of the medians of head over base with its 95% confidence interval,
and the verdict of `ab-gate`; in an A/A comparison, the ratios measure the noise of the runner. The
`benchmark-hosted-linux` and `benchmark-hosted-windows` artifacts hold the CSVs. See the Hosted
Benchmarks in CI section of `doc/benchmark.md`, which also explains how the threshold was chosen,
and its Hosted Trends section.

```bash
# Compare a branch with its merge base with dev, without a pull request.
gh workflow run benchmark-hosted.yml --ref <branch> -f base=dev
```

## Benchmarking on Windows

On Windows, the cold-start benchmark spawns a fresh `nanvixd` process per iteration and measures
the time from process spawn to the first echo round trip.

### Building

```powershell
.\z.ps1 build -- all RELEASE=yes LOG_LEVEL=panic
```

### Available Benchmarks

| Benchmark          | Description                                             |
|--------------------|---------------------------------------------------------|
| `boot-time`        | Start a user VM (no nanvixd)                            |
| `cold-start`       | Spawn nanvixd + VM + echo round-trip                    |
| `cold-start-uvm`   | Start a user VM + first gateway echo                    |
| `density`          | Steady-state host memory (RSS) of idle user VMs         |
| `snapshot-restore` | Measure snapshot restore latency vs boot-time           |
| `syscall-bench`    | Measure guest system call latency                       |
| `warm-start-gateway` | Round-trip latency through the VM gateway              |
| `warm-start-vmm`   | Raw round-trip latency inside the user VM               |

### Running

```powershell
# Using z.ps1.
.\z.ps1 bench -- -benchmark cold-start -iterations 10

# Or directly.
.\bin\nanvix-bench.exe -benchmark cold-start -iterations 10
.\bin\nanvix-bench.exe -benchmark boot-time -iterations 100
.\bin\nanvix-bench.exe -help
```

Use `-help` to list all benchmark options supported by the current build.
