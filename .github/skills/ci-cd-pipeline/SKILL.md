---
name: ci-cd-pipeline
description: Guide for Nanvix CI and GitHub Actions workflow behavior, including local pipeline execution and matrix coverage. Use this when asked about CI checks, workflow failures, or release flow.
---

# CI/CD Pipeline

Use this skill when the user asks about the continuous integration and deployment pipeline, GitHub
Actions workflows, or automated quality checks.

## Running the Full Pipeline Locally

```bash
./scripts/pipeline.sh
```

The pipeline runs all quality checks and tests across the supported configuration matrix.

## Pipeline Steps

The pipeline runs these steps in order:

1. **Spell Check** — Checks spelling in source code.
2. **Test Layout Check** — Verifies that tests live in their own files (`test-layout-check`).
3. **Format Check** — Verifies code formatting.
4. **Lint Check** — Runs Clippy and other linters.
5. **Verify** — Runs Verus formal verification on annotated crates.
6. **Build** — Compiles all targets.
7. **Test** — Runs unit and system integration tests.

## Configuration Matrix

### Machine-Independent Steps

- `spellcheck`, `test-layout` and `format` run once (not per-machine).

### Machine-Dependent Steps

`scripts/pipeline.sh` executes machine-dependent
steps for `microvm`.

| Machine       | Build Types    |
|---------------|----------------|
| `microvm`     | debug, release |

## Individual Quality Checks

```bash
# Spell check.
./z build -- spellcheck

# Test layout check (tests must live in their own files, see doc/test.md).
./z build -- test-layout-check

# Format check.
./z build -- format-check

# Lint check.
./z build -- lint-check

# Formal verification.
./z build -- verify

# Unit tests.
./z build -- run-unit-tests
```

## GitHub Actions Workflows

Workflows are defined in `.github/workflows/`. They follow the same quality gates as the local
pipeline, but matrix coverage is split across multiple jobs and run on pull requests and pushes to
`dev`.

Matrix coverage in GitHub Actions:

- `checks`: format + spellcheck + test layout (single run).
- `lint`, `verify`, `ci-build`: `microvm`. `ci-build` builds debug on pull requests, release in the
  merge queue, on pushes to `dev`, and nightly, and both on manual runs (`workflow_dispatch`), so a
  failure specific to release builds, such as one of the integration tests restricted to them
  (`build_modes = ["release"]`), surfaces in the merge queue.
- `ci-test`: same matrix.
- `ci-test-extras`: same matrix. Its test steps time out before the job does, so that a hung step
  still uploads the logs. It also runs the unit tests of the User VM (`test-uservm`) once
  (x86, release, so not on pull requests), as the tests of its KVM backend need `/dev/kvm`, which
  only the privileged test jobs have; the Build jobs run the other unit tests (`run-unit-tests`). On
  `schedule` and `workflow_dispatch` events only, it also runs the Docker smoke test
  (`scripts/docker-smoke-test.sh`) once (x86, release).

The test steps of `ci-test` and `windows-integration-test` have their own `timeout-minutes`, below
the timeout of their job, so that a hung test fails its step and `Upload logs in case of failures`
still uploads the logs (a job that reaches its own timeout is cancelled, and its upload step may not
run). The comments next to these timeouts give the step durations that they were sized from: update
them when a shard gets slower. Keep each step timeout above the slowest run of the step plus one
retry of a wedged terminal test (the harness retries after its stream collection timeout, 5 minutes
on Linux and 10 on Windows), and, added to the slowest durations of the steps before it, below the
job timeout. Steps inside a composite action cannot have a timeout of their own: the timeout of the
step that uses the action bounds them all.

Pull requests land on `dev` through a merge queue, which runs `ci.yml` again on `merge_group`
events. The `dev` ruleset requires one check, `Required status check` (the `required-status-check`
job), on pull requests and in the merge queue. It fails if any job that it needs fails or is
cancelled, and in the merge queue the source check, lint, verify, build, and test jobs must also
succeed. Add every new validation job to its `needs`, or the merge queue will not wait for it.

Pushes to `dev` of the merge commits that the merge queue pushes, and of the release commits that
`Create Release` pushes right after them (see Release Process), skip the source check, lint,
verify, build, and test jobs: the merge queue validated their code, and a release commit only bumps
the version. `ci.yml` recognizes a release commit by its subject (`Nanvix <version>`), its
`Release-For:` trailer, and its committer (`github-actions[bot]`); other pushes to `dev` run the
whole pipeline. The push of a release commit runs the hosted benchmarks, and the nightly run builds
and tests the tip of `dev` in release mode before it publishes the release.

The separate `Test Change Review` workflow (`test-change-review.yml`) runs on `pull_request` for
pull requests to `dev` (GitHub blocks `pull_request_target` on public repositories by default). It
runs `scripts/flag-test-changes.py`, which labels the pull request `review::tests-modified` and
keeps one sticky comment when an existing test is modified, removed or renamed, or when the test
layout allowlist grows. It is advisory (it never fails the pull request). The workflow and the
script run from the merge commit of the pull request with a token that can label and comment, so
the job skips pull requests from forks (their token is read-only) and from Dependabot; keep that
guard when editing it, and pass event values through `env`, not `${{ }}` in scripts. Changes to it
take effect on the pull request that makes them.

The `Hosted Benchmarks` workflow (`benchmark-hosted.yml`) runs A/B benchmarks on GitHub-hosted
runners: `benchmark-hosted` on `ubuntu-24.04`, in the CI container with KVM, and
`windows-benchmark-hosted` on a pinned `windows-2025` image, after the WHP probe of the Windows
integration tests. Each job builds a base and a head in release mode, at the same path so that
sccache reuses compilations, compares them with `scripts/benchmark.py ab`, and fails if `ab-gate`
finds a regression above 10%. `ci.yml` calls it as a reusable workflow (`workflow_call`) in its
`benchmark-hosted` job (`Hosted Benchmarks`) on pushes to `dev`, nightly, and on manual runs of
`ci.yml`, but neither on pull requests nor in the merge queue. Of the pushes to `dev`, it compares
the release commit that follows each merge commit, so once per merge, as soon as it is pushed (its
push skips the source checks); other events wait for the source checks, lint, and verify to pass.
It compares a build with itself (A/A), which fails only if the runners become too noisy for the
threshold (`Notify Release Failure` then opens an issue), except nightly: it then compares the tip
of `dev` with the anchor of the hosted trends (`TREND_ANCHOR`, a commit of `dev`) without failing
on a regression, and its `Persist Trends` job appends the comparison to the histories on the
`bench-data` branch (no workflow runs on its pushes) and starts `deploy-bench.yml`, which adds them
to the benchmark site. So the `benchmark-hosted` job of `ci.yml` grants `contents: write`, which
only `Persist Trends` uses. `Required status check` does not need that job. Pull requests to `dev`
run the workflow directly, only with the `benchmark` label (A/B against the merge base with `dev`;
drafts included, documentation-only changes skipped), and so does a manual dispatch (A/B against
the merge base with an optional `base` input): the label must trigger it, which in `ci.yml` would
restart the whole pipeline, and its verdict does not affect `Required status check`. A called
workflow sees the `github` context of its caller, so its concurrency group must differ from that of
`ci.yml`. The job summaries show the ratios with their confidence intervals and the verdict, and
the `benchmark-hosted-linux` and `benchmark-hosted-windows` artifacts hold the CSVs (see the Hosted
Benchmarks in CI and Hosted Trends sections of `doc/benchmark.md`; the first also explains how the
threshold was chosen).

The `Coverage` workflow (`coverage.yml`) runs `./z build -- coverage` (see the Measuring Coverage
section of `doc/test.md`) nightly and on manual dispatch only, never on pull requests nor in the
merge queue: it builds the unit tests again, with coverage instrumentation, which the other builds
cannot reuse. Its single job runs in the CI container, installs the version of `cargo-llvm-cov`
that it pins with `taiki-e/install-action` (keep `doc/test.md` in sync when bumping it), shows the
line and function coverage in its job summary, and uploads the HTML report and the lcov file as the
`coverage-report` artifact (kept for 30 days). `Required status check` does not need it. To try a
change to it before it merges, dispatch it on the branch (`gh workflow run coverage.yml --ref
<branch>`): GitHub dispatches only the workflows of the default branch, so this works once
`coverage.yml` is on `dev`, and runs the version of the branch.

Pull requests that only change documentation (Markdown files other than the root `README.md`, or
files under `doc/`) skip the build, test, and benchmark jobs; source checks, lint, and verify still
run. The root `README.md` does not count as documentation because it is copied into the guest root
file system images that the integration tests read.

Every crate inherits the workspace version, which every merge to `dev` bumps (see Release Process),
so a pull request that adds a crate leaves a stale `Cargo.lock` entry once `dev` moves past its
base, and every `--locked` command fails. `ci.yml` sets `NANVIX_REFRESH_WORKSPACE_LOCK=1`, which
makes `z.py` run `cargo update --workspace` before invoking Make. It refreshes only the versions
of workspace members: if anything else in `Cargo.lock` would change (for example, a dependency
missing from it), `z.py` restores the file and fails. Local builds do not refresh `Cargo.lock`;
after rebasing a new crate across a release bump, run `cargo update --workspace` (or set the same
variable).

CI bounds the build steps and the downloads of Cargo, so that a stall fails its step and the job
ends normally, with its log (a job that reaches its own timeout is cancelled, and its log may be
lost). The `Build & Unit Test` steps of `ci-build` and `windows-ci-build` time out after 45
minutes, before their jobs do (after 120 and 60 minutes); the comments next to these timeouts give
the step durations that they were sized from, so update them when the builds get slower. `ci.yml`
and `benchmark-hosted.yml` set `CARGO_HTTP_TIMEOUT` and `CARGO_HTTP_LOW_SPEED_LIMIT` to the
defaults of Cargo (30 seconds, 10 bytes per second) and `CARGO_NET_RETRY` to 10: Cargo retries a
download that stalls, and gives up within about 7 minutes if it keeps stalling. Setting them also
makes Cargo fetch git dependencies through curl, which applies them, instead of the HTTP transport
of libgit2, which has no read timeout. Keep `CARGO_NET_GIT_FETCH_WITH_CLI` unset: Cargo does not
retry the fetches of git 2.54 or later. When the refresh of `Cargo.lock` needs the network, `z.py`
says so and shows the output of Cargo, so that the log shows a fetch that stalls or fails.

The Linux source check, lint, verify, build, and test jobs of `ci.yml` run in the CI container
image `ghcr.io/nanvix/ci:ubuntu-24.04`, built from `docker/ci/Dockerfile`. It preinstalls the
system packages, the Python requirements, and the Rust toolchain that `rust-toolchain` pins, with
every component and target that it lists plus `rustfmt` and `clippy`; its build fails if rustup
would still have to download something for `rust-toolchain`, as it would otherwise do in every
job. `ci-container.yml` only builds the image on pull requests that change it or its inputs (such
as `rust-toolchain`), and publishes it on pushes to `dev`, weekly, and on manual runs. Pull
requests and the merge queue therefore run in the published image: until such a change reaches
`dev`, their jobs download what that image lacks.

The image sets `CARGO_HOME=/opt/rust/cargo`, so the `Cache Cargo Registry` step of the Linux build
jobs caches the registry and git databases of the Cargo home that a `Locate Cargo Home` step
resolves at run time (`$CARGO_HOME`, or `~/.cargo` outside the container): workflow expressions
cannot read the environment of the image. An entry that a pull request run saves is restored only
by later runs of that pull request; the merge queue and other pull requests restore the entries
that runs on `dev` save (nightly and manual runs, and pushes other than those of merge and release
commits, which build nothing).

> **Note:** `ci.yml` also checks, lints, verifies, builds, and unit tests Nanvix on Windows runners,
> and its `windows-integration-test` job runs the integration and POSIX C suites in standalone mode
> under the Windows Hypervisor Platform (WHP). That job first boots a guest to probe WHP, and fails
> if WHP is not enabled or cannot boot it, as the Linux test jobs fail when `/dev/kvm` is missing.

## Release Process

```bash
# Create a release archive.
./z build -- release

# The archive name follows this pattern:
# nanvix-<ver>-<target>-<machine>-standalone-<mode>-<log>-<memory>mb.tar.bz2
```

Releases can be created with:

```bash
# Patch release (X.Y.Z -> X.Y.(Z+1))
python3 scripts/create-release.py --patch   # Linux / macOS
python scripts/create-release.py --patch    # Windows

# Minor release (X.Y.Z -> X.(Y+1).0)
python3 scripts/create-release.py --minor   # Linux / macOS
python scripts/create-release.py --minor    # Windows

# Major release (X.Y.Z -> (X+1).0.0)
python3 scripts/create-release.py --major   # Linux / macOS
python scripts/create-release.py --major    # Windows
```

Without `--push`, the script commits the version bump on top of `HEAD`. The `Create Release` job
of `ci.yml` (on every merge to `dev`) and the `Manual Release` workflow pass `--push`: the script
then resets `dev` to its tip on `origin` (which must contain the checked out commit; the working
tree must have no uncommitted changes nor untracked files), commits the bump there, and pushes it.
If the push is rejected because `dev` moved again (another merge landed), it starts over on the
new tip, up to three times. The release of a merge commit records it in a
`Release-For: <merge commit>` trailer, and the script does nothing if `dev` already has a release
of that merge commit (for example, when the `Create Release` job is re-run). Manual releases
(`--skip-merge-check`) record no trailer.

## Pipeline Output

The pipeline tracks and reports:

- Pass/fail/skip counts per step.
- Total elapsed time.
- Detailed error output for failed steps.
