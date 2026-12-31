# Nanvix Benchmarks

Nanvix ships with `nanvix-bench` for measuring baseline system performance.

For stable results, pin the benchmark client to an isolated CPU set:

```json
{
    "client_core_str": "0-9"
}
```

You will need to save this JSON file.

`nanvix-bench` currently supports the following benchmarks:

- `boot-time`: measure a user VM's complete boot, noop execution, and teardown (excluding `nanvixd`).
- `cold-start`: spawn `nanvixd` and a user VM, then complete the first echo round trip.
- `cold-start-uvm`: start a user VM and complete its first standalone gateway echo.
- `density`: start a batch of user VMs at once, and measure the steady-state host memory (RSS) of
  each one once it is idle (see [Density](#density)).
- `snapshot-restore`: compare snapshot restore latency with cold boot.
- `syscall-bench`: measure system call latencies inside the guest VM, both for calls that the kernel serves alone (`getppid`, `clock_gettime`, `sched_yield`) and for calls that system daemons serve (`getpgrp`, `fstat`, `stat`, `read`, `write`, `open`/`close`). Latencies are reported in nanoseconds per call.
- `vfs-bench`: measure the latencies of file system operations (stat, open/close, read, write, readdir, create/unlink, mkdir/rmdir, rename) as a guest process sees them. Every operation goes through the kernel and `vfsd`, which mounts a FAT32 image as the root file system. Results are reported separately for a writable and a read-only mount.
- `warm-start-gateway`: measure steady-state round-trip latency through the standalone gateway.
- `warm-start-socket`: measure TCP echo latency through guest networking.
- `warm-start-vmm`: measure raw round-trip latency inside the user VM.

you may see all the optional flags with:

```bash
./bin/nanvix-bench.elf -help
```

most importantly, if you are pinning cores, make sure to also pass the path to your JSON config file:

```bash
./bin/nanvix-bench.elf -benchmark <benchmark> -hwloc <path_to_file.json>
```

`nanvix-bench` pins itself to the CPUs that `client_core_str` lists before it starts other threads,
so all of its threads run on these CPUs, including those that run User VMs in-process (e.g., in
`boot-time` and `warm-start-vmm`). CPU pinning is only supported on Linux: on Windows, `-hwloc`
validates the file but does not pin `nanvix-bench`.

> ℹ️ **Note:** All benchmarks require compiling Nanvix with `RELEASE=yes` and `LOG_LEVEL=panic`.
> ℹ️ **Note:** If you are running the benchmarks with a high number of iterations, consider setting high system limits in the process spawning `nanvix-bench.elf` (i.e. `ulimit -u` and `ulimit -n`).

## Nanvix Binaries

`nanvix-bench` runs the kernel, the guest programs, and `nanvixd` of one directory of Nanvix
binaries, which it chooses when it starts, and prints to stderr (`Nanvix binaries: <dir>`):

1. the directory given with `-bin-dir <dir>`, which must hold `kernel.elf`;
2. otherwise, the directory of the `nanvix-bench` binary, if it holds `kernel.elf`, as the `bin`
   directory of a build does;
3. otherwise, the `bin` directory of the checkout in which `nanvix-bench` was built (e.g., when it
   runs from the `target` directory of Cargo).

So the `bin` directory of a build runs its own binaries, even if it was copied elsewhere, or if
another build took place at the same path since. `nanvixd` runs in the parent of that directory,
and writes its logs to the `logs` subdirectory there. `scripts/benchmark.py` passes the directory
of the `nanvix-bench` binary that it runs to `-bin-dir`: `--bin-dir` for `run`, and
`--base-bin-dir` and `--head-bin-dir` for `ab` (see [A/B Comparisons](#ab-comparisons)).

A `nanvix-bench` built before `-bin-dir` existed rejects it, and runs the binaries of the checkout
in which it was built. `scripts/benchmark.py` finds out from its `-help`. It then leaves `-bin-dir`
out and warns, if the directory is the `bin` directory of a checkout, which it assumes to be that
checkout. Otherwise, it fails before running anything, because that `nanvix-bench` would run the
binaries of another build.

## Environment Checks

Before it runs a benchmark, `nanvix-bench` checks whether the host is configured for stable
results, and prints a report to stderr (stdout carries only the results that
`scripts/benchmark.py` parses). The checks need no administrator or root rights, and take about
250 ms. Each check reports `ok`, `warning` (with a hint on how to fix the host), or `unknown`
(the check could not read the configuration). A check warns when:

- `cpu-frequency`: a CPU does not use the `performance` cpufreq governor (Linux), or the active
  power plan lets the minimum processor state drop below 100% (Windows).
- `timer-resolution` (Windows only): the system timer cannot provide the 1 ms resolution that the
  WHP backend requests.
- `cpu-affinity`: a thread of `nanvix-bench` may run on every online CPU or, if the kernel isolates
  CPUs (`isolcpus=`), on CPUs that are not isolated. To pin every thread, pass `-hwloc` (Linux
  only), or launch `nanvix-bench` with a CPU affinity (e.g., `taskset -c` on Linux, or
  `start /affinity` in `cmd` on Windows).
- `hypervisor`: `/dev/kvm` is missing or not readable and writable (Linux), or the Windows
  Hypervisor Platform is unavailable (Windows).
- `background-load`: more than 10% of the CPU time of the host is busy during a 250 ms sample.

Warnings are advisory: `nanvix-bench` reports them and runs the benchmark. With `-strict`, it stops
with an error before the benchmark instead when any check warns (`unknown` never stops it).

### Strict Checks

`scripts/benchmark.py run` prints the report even when it captures the output of `nanvix-bench` to
save the results (`--output-dir`): after a successful benchmark, it prints the stderr of
`nanvix-bench` without the `PERF_TIMINGS` records (one per iteration in `PROFILER=yes` builds),
which it saves to a file. With `--strict`, it passes `-strict` to `nanvix-bench`.

CI never passes `--strict`: its benchmarks run on GitHub-hosted runners, shared virtual machines on
which the checks cannot pass (see [Hosted Benchmarks in CI](#hosted-benchmarks-in-ci)). Before you
pass it on a dedicated machine, configure the machine as follows, or the benchmarks fail:

- Linux: select the `performance` cpufreq governor on every CPU (e.g., with
  `cpupower frequency-set -g performance`), and pin `nanvix-bench` with `client_core_str` in a
  hardware locality file that you pass with `--hwloc`. If the kernel isolates CPUs (`isolcpus=`),
  list only isolated CPUs, because the check warns if `nanvix-bench` may run on a CPU that is not
  isolated; otherwise, list a proper subset of the online CPUs.
- Windows: select the High performance power plan with a minimum processor state of 100% (running
  `scripts\bench\bench-setup.ps1` as administrator does both), and start the benchmarks with a CPU
  affinity mask that excludes some CPUs (e.g., from `start /affinity <mask> cmd`). `-hwloc` does not
  pin `nanvix-bench` on Windows, so `nanvix-bench` inherits the CPU affinity of the process that
  starts it.
- Both: keep other workloads off the machine while the benchmarks run, so that the background load
  stays below 10%.

## Performance Counters

With `-counters`, `nanvix-bench` collects the performance counters of the processes that host the
user VMs, with all their threads (the vCPU threads that run the guest included), and the threads
and processes that they start. Counting adds work to the counted threads, so compare the latencies
of a run with `-counters` only with those of other runs with it. Every benchmark accepts it, and
counts one process over the span of each sample:

| Benchmark            | Counted process      | Sample                                     |
| -------------------- | -------------------- | ------------------------------------------ |
| `boot-time`          | `nanvix-bench`       | From the start of the VM to its teardown   |
| `cold-start`         | Each `nanvixd`       | Its whole life                             |
| `cold-start-uvm`     | Persistent `nanvixd` | From the NEW request to the KILL reply     |
| `density`            | Each `nanvixd`       | From its start to its first echo           |
| `snapshot-restore`   | `nanvix-bench`       | A cold start or a restore, to the teardown |
| `syscall-bench`      | `nanvixd`            | A batch and the empty request next to it   |
| `vfs-bench`          | Each `nanvixd`       | A request of the operation (see below)     |
| `warm-start-gateway` | Persistent `nanvixd` | A round trip                               |
| `warm-start-socket`  | `nanvixd`            | A round trip                               |
| `warm-start-vmm`     | `nanvix-bench`       | A round trip                               |

The benchmarks that measure several payload sizes, system calls, or operations print one table per
size, call (with its batch size), or operation. `vfs-bench` counts only the requests of the
measured operation of each pair, console round trip included: unlike its latencies, its counts are
not differences, and its `protocol` tables count empty requests.

- Linux: `perf_event_open()` in counting mode, with `cycles`, `instructions` (and their ratio,
  `ipc`), `cache-misses`, `branch-misses`, and `task-clock`, the CPU time in nanoseconds, which
  works even where the CPU exposes no hardware event. The counters of a `nanvixd` are opened on a
  thread that spawns it and exits at once, disabled until `nanvixd` calls `exec()`, so they count
  none of the work of `nanvix-bench`, nor any other process. Those of `nanvix-bench` are opened
  before it starts its other threads, which inherit them. They count user and kernel mode if
  `kernel.perf_event_paranoid` is at most 1, and else user mode only, without the host kernel (KVM
  included) and the guest kernel. Counts that the kernel multiplexed are scaled by the time enabled
  over the time counted.
- Windows: `cycle-time`, the cycles that `QueryProcessCycleTime()` charges to the threads of the
  process, guest included, in user and kernel mode. It counts at the rate of the time-stamp counter
  (TSC), whatever the frequency of the core. The hardware counters of Windows (PMCs), which need an
  elevated ETW session and a CPU that exposes them, are not supported yet.

After the environment report, `nanvix-bench` reports how each counter counts, or why it is
unavailable (the error, `perf_event_paranoid`, and a hint), e.g., under the seccomp profile of a
container, at `perf_event_paranoid` 3 or above, or in a VM without PMU passthrough, and runs the
benchmark anyway, even with `-strict`. After the results, it prints to stderr the number of samples
and the p50, p95, and p99 of each counter over the samples. stdout does not change.

With `--counters`, `scripts/benchmark.py run` passes `-counters`, and saves next to the results
(with `--output-dir`) the statistics of the counters in `<results>-counters.csv`
(`commit,table,mode,counter,samples,p50,p95,p99`, where `table` and `mode` come from the title of
each table, `Counters of <table> (<mode>)`), and the report and tables of `nanvix-bench` in
`<results>-counters.txt`. `ab --counters` collects the counters of both builds after its rounds
(see [A/B Comparisons](#ab-comparisons)).

## A/B Comparisons

On a shared host, such as a GitHub-hosted runner, results vary much more from one run to the next
than within a run. To compare two builds on such a host, `scripts/benchmark.py ab` runs each
benchmark on both builds in turn, and `ab-gate` checks the result:

```bash
python3 scripts/benchmark.py ab \
    --base-bin-dir ../nanvix-base/bin \
    --head-bin-dir bin \
    --benchmarks boot-time,cold-start,cold-start-uvm,snapshot-restore \
    --output-dir ab-results
python3 scripts/benchmark.py ab-gate \
    --summary ab-results/nanvix_bench_ab_summary.csv \
    --regression-threshold 40
```

- `ab` runs each benchmark for `--rounds` rounds (10 by default, an even number). Each round runs
  `--iterations` iterations (20 by default) on each build: base first in odd rounds, and head first
  in even rounds (ABBA order), so that a drift of the host during the comparison affects both
  builds alike. `--hwloc` and `--strict` apply to every run, as with `run`.
- `nanvix_bench_ab_rounds.csv` has the p50, p95, and p99 of each run, written as soon as the run
  completes.
- `nanvix_bench_ab_summary.csv` has, for the p50 of each benchmark: the median over the rounds of
  each build (`base_median` and `head_median`), their ratio (`ratio`, head over base), and the
  bounds of a 95% bootstrap confidence interval of that ratio (`ci_low` and `ci_high`). The
  bootstrap draws rounds with replacement, keeping the results of both builds in a round together,
  `--resamples` times (10000 by default), with a pseudo-random number generator seeded with
  `--seed` (0 by default). The summary reports both, and the same results always give the same
  interval.
- `ab-gate` fails if the lower bound of the interval of a ratio exceeds 1 + threshold / 100
  (`--regression-threshold`, 40 by default), that is, if the whole interval lies above the
  threshold. It checks the p50 of `boot-time`, `cold-start`, `cold-start-uvm`, and
  `snapshot-restore`, which are the benchmarks that `ab` accepts, and fails if the summary has
  none.
- With `--counters`, once the summary is written, `ab` runs each benchmark once more on each build,
  base first, with `-counters` (see [Performance Counters](#performance-counters)): counting
  perturbs the latencies, so `ab-gate` checks only the rounds. `nanvix_bench_ab_counters.csv` has
  the statistics of the counters of each benchmark and build
  (`benchmark,side,table,mode,counter,samples,p50,p95,p99`), `nanvix_bench_ab_counters.txt` the
  report and tables of `nanvix-bench`, and `nanvix_bench_ab_counters.md` the p50 of each counter on
  each build and their ratio (head over base), in Markdown. A build whose `nanvix-bench` predates
  `-counters`, or a run that fails, has no counters, which does not fail `ab`. The pass may take as
  long as the rounds took, or 5 minutes if they took less: its runs time out within that time, and
  it stops when the time runs out, so that a stalled run cannot delay the verdict of `ab-gate`.

`ab` passes each binary directory to `-bin-dir` (see [Nanvix Binaries](#nanvix-binaries)), so each
build runs its own kernel, guest programs, and `nanvixd`, wherever it was built. To compare two
builds made at the same path (e.g., so that the second one reuses the compilations of the first
one), copy the `bin` directory of the first build elsewhere before you make the second one, and
pass the copy as its binary directory. A build from before `-bin-dir` must still be compared from
the `bin` directory of the checkout in which it was built. To measure the noise of a host, compare
a build with itself (A/A): pass the same directory as base and head. The ratios should be close to
1, with intervals that contain 1.

## Hosted Benchmarks in CI

The `Hosted Benchmarks` workflow (`.github/workflows/benchmark-hosted.yml`) compares two builds with
`ab` on GitHub-hosted runners, and fails if `ab-gate` finds a regression. It has two jobs:
`benchmark-hosted` runs on `ubuntu-24.04` under KVM, in the CI container, and
`windows-benchmark-hosted` runs on a pinned `windows-2025` image under WHP, after the WHP probe of
the Windows integration tests.

`ci.yml` runs this workflow, as its `Hosted Benchmarks` job, on pushes to `dev`, nightly, and on
manual runs of `ci.yml`, but neither on pull requests nor in the merge queue, so
`Required status check` does not need that job: a regression does not keep a pull request from
merging. On the push of a release commit, the job starts at once: the pushes of the merge commits
of the merge queue and of the release commits that follow them skip the source checks, builds, and
tests, which the merge queue ran. Otherwise, it starts once the source checks, lint, and verify
jobs pass. Pull requests compare only on demand, with the `benchmark` label, which runs the
workflow directly; its verdict does not affect `Required status check` either.

| Event                               | Base                         | Head                     |
| ----------------------------------- | ---------------------------- | ------------------------ |
| Push to `dev` (`ci.yml`)            | The head (A/A)               | Pushed commit            |
| Nightly, at midnight UTC (`ci.yml`) | Anchor of the hosted trends  | Tip of `dev`             |
| Manual run of `ci.yml`              | The head (A/A)               | Selected commit          |
| Manual run of this workflow         | Merge base with `base` input | Selected commit          |
| Pull request labeled `benchmark`    | Merge base with `dev`        | Head of the pull request |

Pushes of merge commits to `dev` are not compared: the release commit that follows each of them is,
so `dev` is compared once per merge. A build cannot regress against itself: on `dev`, the A/A
comparisons watch the noise of the runners. One that fails means that the runners became too noisy
for the threshold, so that the comparisons of pull requests would fail changes that do not regress:
it fails the run, and `Notify Release Failure` opens an issue. The nightly comparison is a point of
the [hosted trends](#hosted-trends), and does not fail on a regression.

A manual run of this workflow with an empty `base` input compares the selected commit with itself
(A/A). Pull requests are compared on demand: when the `benchmark` label is added, and on every push
while they have it, drafts included. A push cancels the comparison of the previous head. Changes to
documentation only are not compared (as in `ci.yml`, the root `README.md` is not documentation).
Neither are commits from before the `-bin-dir` option of `nanvix-bench`: the jobs set each build
aside, out of its checkout, so they skip a comparison whose base or head predates it. Rebase such a
pull request onto `dev` to compare it. To compare a branch without a pull request, run the workflow
on it:

```bash
gh workflow run benchmark-hosted.yml --ref <branch> -f base=dev
```

Each job builds the base, and then the head, in release mode (`RELEASE=yes LOG_LEVEL=panic`), each
from a clean tree but at the same path, so that sccache reuses the compilations of the base for the
head. It sets the `bin` directory of each build aside (see [Nanvix Binaries](#nanvix-binaries)),
and an A/A comparison builds only once and passes the same directory as base and head. Then it runs
`ab` with 10 rounds of 20 iterations of `boot-time`, `cold-start`, and `cold-start-uvm`, and
`ab-gate` with a 10% threshold (see [Regression Threshold](#regression-threshold)). With
`--counters`, `ab` then counts each benchmark on each build in a run of its own (see
[Performance Counters](#performance-counters)), which takes about 5 seconds. On Linux, the CI
container is privileged: it has no seccomp filter, and its root user may call `perf_event_open()`
whatever `kernel.perf_event_paranoid` is (4 on these runners). The runners expose no PMU, so only
`task-clock` counts there, in user mode, as `perf_event_paranoid` is above 1; on Windows,
`cycle-time` counts. The comparison takes about a minute, and the builds the rest: an A/B
comparison took 14 minutes on Linux and 28 on Windows, and an A/A one 7 to 18. `snapshot-restore`
alone takes 5 to 10 times as long as the three benchmarks together, and `ab` compares neither size
sweeps, such as `warm-start-vmm`, nor the benchmarks that report tables, such as `syscall-bench`,
`vfs-bench`, and [`density`](#density). The jobs never pass `--strict`: the environment checks
cannot pass on a shared virtual machine.

To read the results, open the run of the workflow, or the `Hosted Benchmarks` jobs of a `ci.yml`
run:

- The summary of each job tells which commits it compared, and shows the output of `ab-gate`: for
  each benchmark, the median p50 of base and head over the rounds, their ratio (head over base,
  above 1 if the head is slower), and the 95% confidence interval of the ratio, then the verdict.
  In an A/A comparison, the ratios measure the noise of the runner: they should be close to 1, and
  their intervals should contain 1. Below, it shows the p50 of each performance counter of both
  builds, and their ratio, which `ab-gate` does not check.
- A job fails if `ab-gate` fails, that is, if the lower bound of the interval of a ratio exceeds
  1.1. The merge queue does not compare: to find out whether a pull request regresses before it
  merges, add the `benchmark` label to it.
- The `benchmark-hosted-linux` and `benchmark-hosted-windows` artifacts hold the rounds and summary
  CSVs of `ab`, its counters, the output of `ab-gate`, and the job summary. From the `ci_low`
  column of a summary, `ab-gate` would have failed at any threshold below `(ci_low - 1) * 100`
  percent.

### Hosted Trends

The absolute numbers of hosted runners vary with the hosts that GitHub assigns to them, so the
trends of the hosted benchmarks are ratios: every night, the `Hosted Benchmarks` job of `ci.yml`
compares the tip of `dev` with a fixed anchor, in the same job, as above. The anchor is the commit
of `dev` that `TREND_ANCHOR` in `benchmark-hosted.yml` names, at first the release commit of
Nanvix 0.24.394: a commit rather than a tag, because `prune-releases.yml` deletes old patch
releases with their tags. Only a pull request moves it, for example at a minor release, or once it
no longer builds. The nightly comparison does not fail on a regression: its verdict shows in the
job summary, and its ratios on the benchmark site. Each push to `dev` keeps its A/A comparison.

After the comparison, the `Persist Trends` job appends it to the histories of each runner,
`linux-hosted` and `windows-hosted`, on the `bench-data` branch, with
`scripts/benchmark.py ab-persist`, and starts `deploy-bench.yml`, which publishes the benchmark
site. No workflow runs on the pushes to `bench-data`, so they move neither `dev` nor the merge
queue. Each runner directory holds:

- `nanvix_bench_<benchmark>_standalone_microvm_X64.csv`: the medians over the rounds of the p50,
  p95, and p99 of the tip of `dev`, one row per night (`commit,p50,p95,p99`, the format of the
  bare-metal histories);
- `nanvix_bench_ab_trend_microvm_X64.csv`: per night and benchmark, the date, the commit, the
  anchor, the median p50 of the anchor and of the commit, their ratio (commit over anchor), and its
  95% confidence interval. A ratio above 1 means that the commit is slower than the anchor. Every
  row records its anchor, so a move of the anchor starts a new series.
- `nanvix_bench_ab_counters_microvm_X64.csv`: per night, benchmark, table, and counter, the date,
  the commit, and the statistics of the performance counter of the commit
  (`date,commit,benchmark,table,mode,counter,samples,p50,p95,p99`, see
  [A/B Comparisons](#ab-comparisons)). Like the absolute numbers, they vary with the hosts.

The benchmark site (`www/bench`, published at <https://nanvix.github.io/nanvix/>) shows the hosted
runners first, with the ratios and the performance counters below the absolute numbers. The
bare-metal histories under `www/bench/data/*-baremetal/` are frozen archives: they end on
2026-12-10, when the bare-metal runners were retired. To browse the hosted trends locally, extract
them next to the archives first:

```bash
git fetch origin bench-data
git archive FETCH_HEAD | tar -x -C www/bench/data
python3 -m http.server -d www/bench 8000
```

### Regression Threshold

The 10% threshold of `ab-gate` comes from the A/A comparisons of 44 runs of these jobs, from
2026-12-11 to 2026-12-15, with the same benchmarks, rounds, and iterations (264 comparisons: 3
benchmarks on 2 runners per run):

- The median half-width of the 95% intervals was 4.2% for `boot-time` on Linux, whose boot times
  come in steps of about 1 ms, and 1.2% to 1.9% for the other benchmarks.
- No lower bound exceeded 1.005, so no comparison would have failed at a threshold of 1% or more.
  Swapping base and head within rounds in every possible way (1024 relabelings of each comparison)
  gives lower bounds of at most 1.044.
- Fitting a normal distribution to the lower bounds of each benchmark, on each kind of host, a
  change that does not affect performance would fail a 10% threshold in about 2 of a million runs
  on the noisiest hosts, and in fewer than 1 of 1000 if their noise doubled. A 5% threshold would
  fail about 1 run in 1500, and 1 in 130 if the noise doubled.
- With a 10% threshold, a regression fails half of the comparisons from 11% to 15%, and 95% of
  them from 13% to 22%, depending on the benchmark (`boot-time` on Linux needs the most).

Changing the rounds, the iterations, or the runner images changes the noise: measure it again with
A/A comparisons (manual runs with an empty `base` input) before changing the threshold. Another
benchmark joins the gate the same way: once `ab` compares it, A/A comparisons must show that its
noise stays far below the threshold before the gate checks it.

## Density

`density` measures how much host memory an idle user VM takes, which bounds how many VMs fit on a
host. The standalone deployment hosts each user VM in a `nanvixd` process of its own: `nanvixd`
runs one VM in interactive mode and serves one VM at a time in HTTP mode, and the containerd shim
starts one `nanvixd` per task. So the host memory of a VM is the resident set size (RSS) of its
`nanvixd` process, which counts the guest memory that the VM touched as well as `nanvixd` itself:

- Linux: the `VmRSS` field of `/proc/<pid>/status`.
- Windows: the working set of the process, as `GetProcessMemoryInfo()` reports it.

Each iteration starts a batch of `-vms` user VMs at once (4 by default), each in a `nanvixd`
process of its own that runs the echo program, as `cold-start` does. A VM is ready once it echoes
a first request, and it then stays idle: its input stays open, so the echo program waits for more
input. Once every VM of the batch is ready and has stayed idle for 1 s, `nanvix-bench` samples the
RSS of every `nanvixd` process every 250 ms, until the RSS of no VM changes by more than 1% from
one sample to the next. This last sample is the steady-state RSS of each VM. The benchmark fails
if the RSS does not settle within 30 s. Closing the input of every VM then shuts the batch down,
and every `nanvixd` process must exit cleanly.

```bash
# Run 10 iterations of 8 user VMs each.
./bin/nanvix-bench.elf -benchmark density -vms 8 -iterations 10
```

`nanvix-bench` prints the number of VMs in each iteration, the mean RSS of a VM, and the mean RSS
of all the VMs of an iteration, followed by two tables of percentiles:

- `Memory`, in KiB:
  - `rss-per-vm`: the steady-state RSS of each VM (`-vms` samples per iteration);
  - `rss-total`: the sum of the steady-state RSS of the VMs of an iteration.
- `Spin-up`, in microseconds:
  - `vm-ready`: the time from the start of a VM to the echo of its first request;
  - `batch-ready`: the time from the start of an iteration to the echo of its last VM.

`scripts/benchmark.py run --benchmark density` passes `--vms` to `-vms`, and saves the tables in
the CSV schema of `syscall-bench` (`commit,section,operation,samples,p50,p95,p99`). Results of
different VM counts do not compare: the VM count is the ratio of the samples of `rss-per-vm` to
those of `rss-total`. The standard suite of CI does not run `density`.

Keep in mind that:

- RSS counts the pages that the `nanvixd` processes share, such as their code, in every VM, so
  `rss-total` overestimates the host memory that a batch takes.
- On Windows, `nanvixd` commits the whole guest memory of a VM when it starts (`MEMORY_SIZE`,
  256 MiB by default), although only the memory that the guest touches counts in its RSS. A batch
  of N VMs thus needs N times the guest memory in commit charge (RAM plus page file).
- Each VM is a `nanvixd` process, with its own threads. Keep the VM count small on shared hosts,
  and measure large batches, such as the 100 VMs of `-vms 100 -iterations 5`, on dedicated
  machines. On Linux, first raise the limits on processes and open files (`ulimit -u` and
  `ulimit -n`). On Windows, 100 VMs of 256 MiB commit 25 GiB.

## Known KVM Teardown Cost (Linux)

`boot-time` stops its clock after the user VM task completes and its output and control channels
are drained. It therefore includes worker shutdown and destruction of the VMM, not just guest
startup. The inter-iteration cleanup sleep is outside the measurement. The `PerfTimings.total_us`
counter is recorded before the remaining VM handles are dropped, so it is not a substitute for
this end-to-end measurement.

Dropping the last reference to a KVM VM can take tens of milliseconds even without guest RAM.
This is synchronous host-kernel work, not simply Rust heap deallocation: closing the last VM or
vCPU handle can trigger KVM destruction. Nanvix also duplicates the VM descriptor for its IKC
notifier, so the expensive close need not occur when the main `VmFd` field is dropped.
The Linux [KVM destruction path](https://github.com/torvalds/linux/blob/v6.18/virt/kvm/kvm_main.c)
releases interrupt routing, devices, MMU notifiers, and memory slots, and drains SRCU callbacks.
The exact cost depends on the host kernel, scheduling, and resources attached to the VM.

### Investigation Results

A Linux KVM control experiment on WSL2 (`6.18.58.1-microsoft-standard-WSL2`, x86-64) created an
IRQ chip and one vCPU, optionally added a PIT and 256 MiB memory slot, then separately timed
vCPU close, memory unmapping, and VM close. No guest code ran. Twenty iterations per case on a
non-isolated host produced these medians:

| PIT | Guest RAM | vCPU close | Memory unmap | Final VM close |
| --- | --- | --- | --- | --- |
| No | None | 1.6 us | N/A | 31.1 ms |
| Yes | None | 1.8 us | N/A | 35.3 ms |
| Yes | 256 MiB, untouched | 10.2 us | 14.3 us | 36.3 ms |
| Yes | 256 MiB, written throughout | 12.7 us | 5.0 ms | 31.5 ms |

Sampling the reproducer's kernel wait channel also observed `rcu_barrier` and
`__synchronize_srcu.part.0`. These controls reproduce the long close without a guest allocation
or PIT, while showing that freeing populated RAM can add a separate cost. They are diagnostic
observations, not portable performance thresholds or bare-metal benchmark results.

### Reproducing the No-Memory Control

On an x86 Linux host with read/write access to `/dev/kvm`, this Python standard-library example
creates an IRQ chip and vCPU but no PIT or guest memory. It times only the final VM close, after
closing the vCPU. The ioctl constants are from Linux's KVM userspace API.

```bash
python3 - <<'PY'
import fcntl
import os
import time

KVM_CREATE_VM = 0xAE01
KVM_CREATE_VCPU = 0xAE41
KVM_CREATE_IRQCHIP = 0xAE60

samples = []
for _ in range(20):
    with open("/dev/kvm", "rb+", buffering=0) as kvm:
        vm_fd = fcntl.ioctl(kvm, KVM_CREATE_VM, 0)
        with os.fdopen(vm_fd, "rb+", buffering=0) as vm:
            fcntl.ioctl(vm, KVM_CREATE_IRQCHIP, 0)
            os.close(fcntl.ioctl(vm, KVM_CREATE_VCPU, 0))
            start = time.perf_counter_ns()
        samples.append((time.perf_counter_ns() - start) / 1_000_000)

samples.sort()
print(f"VM close: p50={samples[10]:.3f} ms, p95={samples[19]:.3f} ms")
PY
```

### Decision

Keep synchronous, ownership-based teardown and treat this as a known Linux KVM limitation.
Reordering Rust fields or changing the guest allocator cannot remove the delay demonstrated by
the no-memory control. Deferring destruction to a background task would move the cost outside
the benchmark while retaining host resources; it would not eliminate the work. Any future
VM-reuse or asynchronous-reclamation design needs separate lifecycle and resource-bound analysis.
Use `warm-start-vmm` for steady-state execution measurements that intentionally reuse a VM.
Do not apply the KVM diagnosis to Windows: its WHP backend has a different destruction path.

## Profiling and Performance Analysis

For detailed profiling infrastructure on Windows -- including system tuning,
WPR/ETW tracing, flamegraph generation, and A/B regression detection -- see the
**[Profiling Guide (Windows)](profiling-windows.md)**.

## Benchmarking on Windows

On Windows, the cold-start benchmark spawns a fresh `nanvixd` process per iteration and measures
the time from process spawn to the first echo response.

### Windows Defender Exclusion

Windows Defender may quarantine unsigned executables in `bin/`. To prevent this,
run the following in an **elevated** (Administrator) PowerShell:

```powershell
Add-MpPreference -ExclusionPath "C:\path\to\nanvix\bin"
```

This exclusion is recursive and covers all files and subdirectories under `bin/`.

### Building for Benchmarks on Windows

```powershell
.\z.ps1 build -- all RELEASE=yes LOG_LEVEL=panic
```

This builds all components including `nanvix-bench.exe` with the WHP backend.

### Available Benchmarks on Windows

| Benchmark            | Description                                            |
| -------------------- | ------------------------------------------------------ |
| `boot-time`          | Start a user VM (no nanvixd)                           |
| `cold-start`         | Spawn nanvixd + VM + echo round-trip                   |
| `cold-start-uvm`     | Start a user VM + first gateway echo                   |
| `density`            | Steady-state host memory (RSS) of idle user VMs        |
| `syscall-bench`      | System call latencies (kernel and system daemons)      |
| `vfs-bench`          | VFS operation latencies through vfsd (FAT32 image)     |
| `warm-start-gateway` | Round-trip latency through the standalone gateway      |
| `warm-start-socket`  | TCP echo latency through guest networking              |
| `warm-start-vmm`     | Raw round-trip latency inside the user VM              |

### Running Benchmarks on Windows

```powershell
# Using z.ps1.
.\z.ps1 bench -- -benchmark cold-start -iterations 10

# Or directly.
.\bin\nanvix-bench.exe -benchmark cold-start -iterations 10
.\bin\nanvix-bench.exe -benchmark boot-time -iterations 100
.\bin\nanvix-bench.exe -help
```

Use `-help` to list all benchmark options supported by the current build.
