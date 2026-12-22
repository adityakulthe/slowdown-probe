//! What is read from the kernel, and how a value that could not be read is recorded.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Why a number is not available. A missing number is never replaced by zero.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Missing {
    /// The file could not be opened or read.
    Unreadable { path: PathBuf, kind: io::ErrorKind },
    /// The file was read but does not hold the expected field.
    NoField { path: PathBuf, field: &'static str },
    /// The file is covered by another mount, so it may not show the real host.
    Masked { path: PathBuf, by: String },
    /// The only cgroup directory found is the root of the whole machine.
    RootCgroup,
    /// cgroup v1 does not have this number.
    CgroupV1,
    /// The probe chose not to measure it.
    Skipped(&'static str),
    /// A counter was smaller at the end of the window than at the start.
    WentBackwards(&'static str),
    /// The numbers contradict each other, so the source is probably simulated.
    Implausible(&'static str),
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { path, kind } => write!(f, "{}: {kind}", path.display()),
            Self::NoField { path, field } => write!(f, "{} has no {field}", path.display()),
            Self::Masked { path, by } => {
                write!(f, "{} is replaced by a {by} mount", path.display())
            }
            Self::RootCgroup => {
                f.write_str("only the machine's root cgroup is visible, not a container")
            }
            Self::CgroupV1 => f.write_str("cgroup v1 does not report it"),
            Self::WentBackwards(what) => write!(f, "{what} went backwards during the window"),
            Self::Implausible(why) | Self::Skipped(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Missing {}

/// A number, or the reason it is not available.
pub type Reading<T> = Result<T, Missing>;

/// What the measured cgroup stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The top cgroup this container can see, so everything inside the container is counted.
    Container,
    /// This cgroup, found in the machine's tree. The rest of the container, if there is more,
    /// looks like "others".
    Part(String),
}

/// One CPU's counters from `/proc/stat`. Guest time is already part of `busy`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTime {
    /// Programs and the kernel working for them.
    pub busy: Duration,
    /// Interrupt work (irq and softirq). It may be for this container's own network or disk use.
    pub irq: Duration,
    /// Idle plus iowait, which the kernel documents as not reliable by itself.
    pub idle: Duration,
    pub steal: Duration,
}

impl CpuTime {
    pub(crate) fn total(&self) -> Duration {
        self.busy + self.irq + self.idle + self.steal
    }
}

/// A CPU limit: `quota` of CPU time in every `period`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub quota: Duration,
    pub period: Duration,
}

/// The CPU share when the host is full: `cpu.weight`, or `cpu.shares` in cgroup v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Weight {
    pub value: u64,
    pub default: u64,
}

/// Counters for one CPU limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Throttle {
    pub periods: u64,
    pub throttled_periods: u64,
    /// Summed over CPUs, so it can grow faster than the wall clock.
    pub time: Duration,
}

/// Total stall time from a pressure file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pressure {
    /// At least one task was waiting.
    pub some: Duration,
    /// Tasks were waiting and none was making progress. Not in kernels before 5.13 for CPU.
    pub full: Option<Duration>,
}

/// Counters of the probe's own thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Loop {
    pub on_cpu: Duration,
    pub waiting: Duration,
    /// Time the probe asked to sleep.
    pub slept: Duration,
    /// `None` until at least one unit was timed cleanly.
    pub unit: Option<UnitTime>,
}

/// Time for one unit of the fixed work, with queue time taken out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnitTime {
    /// How many units were timed.
    pub count: u32,
    /// What one unit took when the work was sized, before the first window.
    pub planned: Duration,
    pub best: Duration,
    /// 90th percentile.
    pub p90: Duration,
}

/// Everything read at one moment. Times are totals since some fixed start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// Monotonic clock.
    pub at: Duration,
    pub scope: Scope,
    /// Only the CPUs this container may use.
    pub host: Reading<BTreeMap<u32, CpuTime>>,
    pub used: Reading<Duration>,
    /// `None` means no limit on this container.
    pub limit: Reading<Option<Limit>>,
    pub weight: Reading<Weight>,
    pub throttle: Reading<Throttle>,
    /// Limits on cgroups below the measured one, with the length of their period.
    pub throttle_inside: Reading<BTreeMap<PathBuf, (Throttle, Duration)>>,
    /// `cpu.stat.local`: throttled by this container's limit or by one set above it.
    pub throttled_any_level: Reading<Duration>,
    pub cpu_pressure: Reading<Pressure>,
    pub io_pressure: Reading<Pressure>,
    pub memory_pressure: Reading<Pressure>,
    /// Finished and started disk operations, from `io.stat`.
    pub disk_operations: Reading<u64>,
    pub probe_loop: Reading<Loop>,
}
