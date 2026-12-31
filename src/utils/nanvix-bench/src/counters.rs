// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Performance counters of the processes that host the User VMs of a benchmark (`-counters`):
//! events of `perf_event_open()` on Linux, and the TSC-based `QueryProcessCycleTime()` on Windows.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use self::linux as platform;
#[cfg(windows)]
use self::windows as platform;

use ::std::io::{
    self,
    Write,
};
use ::tokio::process::{
    Child,
    Command,
};

// Names of the counters whose ratio is the IPC.
const CYCLES: &str = "cycles";
const INSTRUCTIONS: &str = "instructions";

/// Quantiles that the statistics report, as the latency tables do.
const QUANTILES: [f64; 3] = [0.50, 0.95, 0.99];

/// Value of a counter, which counts the threads and processes that inherited it too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Value {
    /// Number of events counted.
    count: u64,
    /// Time during which the counter was enabled (zero where counters are never multiplexed).
    enabled: u64,
    /// Time during which the counter was counting: shorter than `enabled` if it was multiplexed.
    running: u64,
}

/// Whether the host supports a counter: the name of the counter, and how it counts, or else why it
/// is unavailable, with a hint on how to fix the host.
#[derive(Clone, Debug)]
struct Status(&'static str, Result<String, (String, Option<&'static str>)>);

/// Counters that the host supports.
#[derive(Clone, Debug)]
pub struct Config {
    /// Configuration of the supported counters.
    platform: platform::Config,
    /// Whether the host supports each counter.
    statuses: Vec<Status>,
    /// Modes that the supported counters count.
    mode: &'static str,
}

/// Samples of the counters over the iterations of a benchmark.
#[derive(Debug, Default)]
struct Statistics {
    /// Names of the counters.
    names: Vec<&'static str>,
    /// Samples of each counter.
    samples: Vec<Vec<u64>>,
    /// Instructions per cycle of each iteration that counted both.
    ipc: Vec<f64>,
    /// Reason of the first failure to open or read the counters.
    failure: Option<String>,
    /// Whether an iteration recorded counts, even if none of them is valid.
    recorded: bool,
}

/// Collects the counters of the processes that host the User VMs of a benchmark, iteration by
/// iteration, in groups (e.g., one per payload size), and prints their statistics. Without a
/// configuration, it collects nothing.
pub struct Recorder {
    /// Counters to collect, if any.
    config: Option<Config>,
    /// Names of the supported counters, in the order in which they are read.
    names: Vec<&'static str>,
    /// Open counters of the counted processes.
    counters: Option<platform::Counters>,
    /// Why the counters of the counted processes could not be opened, if they could not.
    open_failure: Option<String>,
    /// Values of the counters at the start of the current iteration.
    start: Option<Result<Vec<Value>, String>>,
    /// Label and samples of each group, in the order in which the groups started.
    groups: Vec<(String, Statistics)>,
    /// Index of the group of the next samples.
    current: usize,
}

impl Value {
    /// Creates a value.
    const fn new(count: u64, enabled: u64, running: u64) -> Self {
        Self {
            count,
            enabled,
            running,
        }
    }

    /// Returns the count since an earlier value, scaled up if the kernel multiplexed the counter
    /// in between, or `None` if the counter was enabled but never counted.
    fn since(self, earlier: Self) -> Option<u64> {
        let count: u64 = self.count.checked_sub(earlier.count)?;
        let enabled: u64 = self.enabled.saturating_sub(earlier.enabled);
        let running: u64 = self.running.saturating_sub(earlier.running);
        if running == enabled {
            return Some(count);
        }
        if running == 0 {
            return None;
        }
        u64::try_from(u128::from(count) * u128::from(enabled) / u128::from(running)).ok()
    }
}

impl Config {
    /// Finds out which counters the host supports.
    pub fn probe() -> Self {
        platform::probe()
    }
}

impl Statistics {
    /// Creates empty statistics of the counters `names`.
    fn new(names: Vec<&'static str>) -> Self {
        Self {
            samples: vec![Vec::new(); names.len()],
            names,
            ..Self::default()
        }
    }

    /// Records the counts of an iteration, and its IPC if it counted cycles and instructions.
    fn record(&mut self, counts: &[Option<u64>]) {
        self.recorded = true;
        for (samples, count) in self.samples.iter_mut().zip(counts) {
            samples.extend(*count);
        }
        let count = |name: &str| -> Option<u64> {
            let index: usize = self.names.iter().position(|counter| *counter == name)?;
            counts.get(index).copied().flatten()
        };
        if let (Some(cycles), Some(instructions)) = (count(CYCLES), count(INSTRUCTIONS))
            && cycles > 0
        {
            self.ipc.push(instructions as f64 / cycles as f64);
        }
    }

    /// Records a failure to open or read the counters, of which the iteration gets no sample.
    fn fail(&mut self, reason: String) {
        self.failure.get_or_insert(reason);
    }

    /// Adds the samples and the first failure of other statistics of the same counters.
    fn absorb(&mut self, other: Self) {
        for (samples, other) in self.samples.iter_mut().zip(other.samples) {
            samples.extend(other);
        }
        self.ipc.extend(other.ipc);
        self.recorded |= other.recorded;
        if let Some(failure) = other.failure {
            self.fail(failure);
        }
    }

    /// Checks whether there is nothing to print: no iteration recorded counts, and none failed.
    fn is_empty(&self) -> bool {
        !self.recorded && self.failure.is_none()
    }

    /// Prints the number of samples and the p50, p95, and p99 of each counter, and of the IPC.
    fn print(&mut self, out: &mut dyn Write, title: &str) -> io::Result<()> {
        writeln!(out, "\nCounters of {title}")?;
        writeln!(
            out,
            "{:<22} {:>8} {:>14} {:>14} {:>14}",
            "Counter", "Samples", "p50", "p95", "p99"
        )?;
        writeln!(out, "{}", "-".repeat(76))?;
        for (name, samples) in self.names.iter().zip(&mut self.samples) {
            samples.sort_unstable();
            print_row(out, name, samples, |count| count.to_string())?;
            if *name == INSTRUCTIONS && self.names.contains(&CYCLES) {
                self.ipc.sort_by(f64::total_cmp);
                print_row(out, "ipc", &self.ipc, |ipc| format!("{ipc:.2}"))?;
            }
        }
        if let Some(failure) = &self.failure {
            writeln!(out, "some iterations have no counts: {failure}")?;
        }
        Ok(())
    }
}

impl Recorder {
    /// Creates a recorder of the counters of `config`, or one that collects nothing, which is also
    /// the case if the host supports none of them.
    pub fn new(config: Option<Config>) -> Self {
        let names: Vec<&'static str> = config
            .iter()
            .flat_map(|config| &config.statuses)
            .filter_map(|Status(name, result)| result.is_ok().then_some(*name))
            .collect();
        Self::with_names(config, names)
    }

    /// Creates a recorder of the counters `names` of `config`, without samples.
    fn with_names(config: Option<Config>, names: Vec<&'static str>) -> Self {
        Self {
            groups: vec![(String::new(), Statistics::new(names.clone()))],
            current: 0,
            names,
            config,
            counters: None,
            open_failure: None,
            start: None,
        }
    }

    /// Returns a recorder of the same counters, without samples, for a task that spawns a process
    /// of its own. [`Recorder::merge()`] then adds its samples to this recorder.
    pub fn fork(&self) -> Self {
        Self::with_names(self.config.clone(), self.names.clone())
    }

    /// Adds the samples of a fork (see [`Recorder::fork()`]) to this recorder, group by group.
    pub fn merge(&mut self, fork: Self) {
        let current: usize = self.current;
        for (label, statistics) in fork.groups {
            self.group(label);
            self.statistics().absorb(statistics);
        }
        self.current = current;
    }

    /// Makes the next samples part of the group `label` (e.g., a payload size), which starts if it
    /// is new. Each group gets a table of its own.
    pub fn group(&mut self, label: impl Into<String>) {
        let label: String = label.into();
        self.current = match self.groups.iter().position(|(group, _)| *group == label) {
            Some(index) => index,
            None => {
                self.groups
                    .push((label, Statistics::new(self.names.clone())));
                self.groups.len() - 1
            },
        };
    }

    /// Returns the statistics of the current group.
    fn statistics(&mut self) -> &mut Statistics {
        &mut self.groups[self.current].1
    }

    /// Returns the configuration of the counters, if the host supports any.
    fn supported(&self) -> Option<&Config> {
        self.config.as_ref().filter(|_| !self.names.is_empty())
    }

    /// Prints whether the host supports each counter, with a hint below each unavailable one.
    pub fn print_report(&self, out: &mut dyn Write) -> io::Result<()> {
        let Some(config) = &self.config else {
            return Ok(());
        };
        writeln!(out, "{:<18} {:<12} Details", "Counter", "Status")?;
        writeln!(out, "{}", "-".repeat(62))?;
        for Status(name, result) in &config.statuses {
            match result {
                Ok(detail) => writeln!(out, "{name:<18} {:<12} {detail}", "ok")?,
                Err((reason, hint)) => {
                    writeln!(out, "{name:<18} {:<12} {reason}", "unavailable")?;
                    if let Some(hint) = hint {
                        writeln!(out, "{:<31} hint: {hint}", "")?;
                    }
                },
            }
        }
        writeln!(out)
    }

    /// Counts the current process. On Linux, the counters count the calling thread and the threads
    /// that it starts afterwards, so call it before the process starts other threads.
    pub fn count_current_process(&mut self) {
        if let Some(config) = self.supported() {
            let counters: Result<platform::Counters, String> =
                platform::Counters::current_process(&config.platform);
            self.set_counters(counters);
        }
    }

    /// Spawns a command and counts its process from its start on, with its threads and the
    /// processes that it starts, instead of the processes counted so far.
    pub fn spawn(&mut self, command: &mut Command) -> io::Result<Child> {
        // Close the counters of the processes counted so far first, or the new one inherits them.
        self.counters = None;
        let Some(config) = self.supported() else {
            return command.spawn();
        };
        let (child, counters): (Child, Result<platform::Counters, String>) =
            platform::spawn(&config.platform, command)?;
        self.set_counters(counters);
        Ok(child)
    }

    /// Counts the processes of `counters` from now on, or, if they could not be opened, makes every
    /// sample until counters open report why, in the group of the sample.
    fn set_counters(&mut self, counters: Result<platform::Counters, String>) {
        (self.counters, self.open_failure) = match counters {
            Ok(counters) => (Some(counters), None),
            Err(reason) => (None, Some(reason)),
        };
    }

    /// Starts an iteration.
    pub fn start(&mut self) {
        self.start = self.counters.as_ref().map(platform::Counters::read);
    }

    /// Ends an iteration, and records the counts since its start, or else since the counters were
    /// opened, or else why they could not be opened.
    pub fn stop(&mut self) {
        let start: Option<Result<Vec<Value>, String>> = self.start.take();
        let Some(counters) = &self.counters else {
            if let Some(reason) = self.open_failure.clone() {
                self.statistics().fail(reason);
            }
            return;
        };
        let counts: Result<Vec<Option<u64>>, String> = start.transpose().and_then(|start| {
            let end: Vec<Value> = counters.read()?;
            let start: Vec<Value> = start.unwrap_or_else(|| vec![Value::default(); end.len()]);
            Ok(end
                .iter()
                .zip(start)
                .map(|(end, start)| end.since(start))
                .collect())
        });
        match counts {
            Ok(counts) => self.statistics().record(&counts),
            Err(reason) => self.statistics().fail(reason),
        }
    }

    /// Prints the statistics of each group to stderr, titled with `scope` and the label of the
    /// group, unless it collects nothing.
    pub fn print(&mut self, scope: &str) -> io::Result<()> {
        let Some(config) = self.supported() else {
            return Ok(());
        };
        let mode: &'static str = config.mode;
        self.write(&mut io::stderr(), scope, mode)
    }

    /// Prints the statistics of each group that has samples or a failure.
    fn write(&mut self, out: &mut dyn Write, scope: &str, mode: &str) -> io::Result<()> {
        for (label, statistics) in &mut self.groups {
            if statistics.is_empty() {
                continue;
            }
            let title: String = if label.is_empty() {
                format!("{scope} ({mode})")
            } else {
                format!("{scope}, {label} ({mode})")
            };
            statistics.print(out, &title)?;
        }
        Ok(())
    }
}

/// Prints the number of samples and the p50, p95, and p99 of sorted samples, as the latency
/// tables compute them.
fn print_row<T: Copy>(
    out: &mut dyn Write,
    name: &str,
    sorted: &[T],
    format: impl Fn(T) -> String,
) -> io::Result<()> {
    let [p50, p95, p99]: [String; 3] = QUANTILES.map(|quantile| {
        let index: usize = (sorted.len() as f64 * quantile) as usize;
        let index: usize = index.min(sorted.len().saturating_sub(1));
        sorted
            .get(index)
            .map_or_else(|| "-".to_string(), |value| format(*value))
    });
    writeln!(out, "{name:<22} {:>8} {p50:>14} {p95:>14} {p99:>14}", sorted.len())
}

#[cfg(test)]
mod tests;
