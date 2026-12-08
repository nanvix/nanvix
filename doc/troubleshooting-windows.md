# Troubleshooting (Windows)

This document provides guidance for diagnosing and resolving common issues encountered when
developing, building, or running Nanvix on Windows 11.

## Table of Contents

- [Windows Hypervisor Platform Not Enabled](#windows-hypervisor-platform-not-enabled)
- [Crash Dumps](#crash-dumps)
- [Cleaning on Windows](#cleaning-on-windows)

---

## Windows Hypervisor Platform Not Enabled

**Description:** The UserVM fails to start because WHP is not enabled.

**Symptom:** Error messages mentioning WHP or hypervisor platform when running `uservm.exe`.

**Fix:**

```powershell
# Run in an elevated PowerShell prompt.
Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All
# Restart your machine after enabling the feature.
```

Verify it is enabled:

```powershell
Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

## Crash Dumps

**Description:** A process that hosts User VMs (`nanvixd.exe` or `nanvix-bench.exe`) crashes, for
example with exit code `0xC0000005` (access violation), and leaves nothing to diagnose the crash
with.

**Fix:** Set `NANVIX_CRASH_DUMP_DIR` to a directory before starting the process. If the process
crashes with an unhandled exception, a minidump of it is written to that directory, named after
the executable, the process ID, and the start time of the process (UTC), for example
`nanvixd-1234-20261204T170444Z.dmp`. The process still exits with the exception code. This needs no
administrator rights. Fail-fast exceptions, such as panics in release builds, produce no dump.

The dump is written by a crash dumper: a second process of the same executable, which the process
starts in the background when crash dumps are enabled and which exits with it. The dumper is idle
until the process crashes, has no console, and holds no handle of the process, so it keeps no pipe
of it open. A crash while the dumper is still starting waits for it. The dumper dumps a snapshot of
the crashing process, which suspends that process for milliseconds only, so the process exits at
most 30 s after the crash even if the dump blocks. A dumper differs from the process that it watches
in its parent process (that process), its command line (the executable alone), and its environment
(`NANVIX_CRASH_DUMPER` is set).

```powershell
$env:NANVIX_CRASH_DUMP_DIR = "$env:TEMP\nanvix-crash-dumps"
.\bin\nanvix-bench.exe -benchmark boot-time -iterations 100
```

To analyze a dump, open it in WinDbg with the executable and its PDB in the symbol and image paths.
Cargo names the PDBs after the crates, so `nanvix-bench.exe` goes with `nanvix_bench.pdb`, which
the build leaves in the Cargo output directory (for example, `target\release-profiling`).

The `Windows Benchmark` CI job sets `NANVIX_CRASH_DUMP_DIR`. If the job fails, it prints the crashes
that Windows Error Reporting logged in the Application event log during the job, and uploads the
dumps, together with the executables and their PDBs, as the
`nanvix-benchmark-windows-baremetal-crash-dumps-<machine>-<attempt>` artifact (kept for 7 days).

## Cleaning on Windows

```powershell
# Quick clean (removes UserVM build artifacts and cache).
.\z.ps1 clean

# Full clean (cargo clean + remove all build artifacts).
.\z.ps1 distclean
```
