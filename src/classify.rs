//! Turns two samples into a verdict. Pure: no clock, no files, no state.

use std::time::Duration;

use crate::sample::{Missing, Pressure, Reading, Sample, Throttle};

/// A cause the numbers support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    OthersOnHost,
    OwnCpuLimit,
    CpuLimitAbove,
    DiskWait,
    HypervisorSteal,
}

/// Something that was seen, or could not be seen, that stops a clean answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unclear {
    /// Tasks waited while this container was itself running on the same CPU.
    OwnThreadsCompeting,
    /// Something outside held the CPU: other work, or a limit that is not visible from here.
    OutsideNotIdentified,
    /// The kernel does not say whether the wait came from inside or outside.
    WaitNotSplit,
    /// The probe's own loop waited although the container's pressure is low.
    LoopWaited,
    /// The same work took much longer at some moments with no wait recorded.
    WorkRateVaried,
    /// At least one signal needed for a "nothing seen" answer is missing.
    SignalsMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Verdict {
    CauseFound,
    NoSlowdownSeen,
    CannotTell,
}

/// Host CPU time over the window, only on the CPUs this container may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostDelta {
    pub busy: Duration,
    pub idle: Duration,
    pub steal: Duration,
    /// The steal counter has been above zero at some time since boot.
    pub steal_ever_reported: bool,
    pub cpus: u32,
}

/// The probe's fixed-work loop over the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopDelta {
    pub on_cpu: Duration,
    pub waiting: Duration,
    pub unit_best: Duration,
    pub unit_p90: Duration,
}

/// The change of every signal over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbers {
    pub window: Duration,
    pub limit_millicores: Reading<Option<u64>>,
    pub used: Reading<Duration>,
    pub throttle: Reading<Throttle>,
    /// Throttled by a limit above this container.
    pub throttled_above: Reading<Duration>,
    pub cpu_pressure: Reading<Pressure>,
    /// Waiting for a CPU that this container was not using, after removing known throttling.
    pub outside_wait: Reading<Duration>,
    pub io_pressure: Reading<Pressure>,
    pub host: Reading<HostDelta>,
    pub others: Reading<Duration>,
    pub probe_loop: Reading<LoopDelta>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub verdict: Verdict,
    pub causes: Vec<Cause>,
    pub unclear: Vec<Unclear>,
    pub numbers: Numbers,
}

/// Classifies the time between two samples.
#[must_use]
pub fn classify(before: &Sample, after: &Sample) -> Report {
    let missing = Missing::Implausible("not implemented");
    Report {
        verdict: Verdict::CannotTell,
        causes: Vec::new(),
        unclear: Vec::new(),
        numbers: Numbers {
            window: after.at.saturating_sub(before.at),
            limit_millicores: after.limit_millicores.clone(),
            used: Err(missing.clone()),
            throttle: Err(missing.clone()),
            throttled_above: Err(missing.clone()),
            cpu_pressure: Err(missing.clone()),
            outside_wait: Err(missing.clone()),
            io_pressure: Err(missing.clone()),
            host: Err(missing.clone()),
            others: Err(missing.clone()),
            probe_loop: Err(missing),
        },
    }
}
