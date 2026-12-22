//! Turns two samples into a verdict. Pure: no clock, no files, no state.

use std::time::Duration;

use crate::sample::{Limit, Missing, Pressure, Reading, Sample, Throttle, UnitTime};

/// A cause the numbers support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    OthersOnHost,
    OwnCpuLimit,
    /// A limit on a cgroup inside this container, for example on one service.
    LimitInside,
    CpuLimitAbove,
    DiskWait,
    MemoryWait,
    HypervisorSteal,
}

/// Something that was seen, or could not be seen, that stops a clean answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unclear {
    /// Tasks waited while this container was itself running on the same CPU.
    OwnThreadsCompeting,
    /// The same, while others used the CPUs so much that they may have forced the threads together.
    OwnThreadsOrOthers,
    /// Something outside held the CPU: other work, or a limit that is not visible from here.
    OutsideNotIdentified,
    /// A limit paused the container, but how long is only known as a sum over CPUs.
    LimitNotSized,
    /// Limit pauses and other waits overlap, and others used the CPUs as well.
    MixedWithLimit,
    /// The kernel does not say whether the wait came from inside or outside.
    WaitNotSplit,
    /// The kernel's average over CPUs is low, but the wait may have hit one CPU hard.
    AveragedOverCpus,
    /// Only a part of the container could be measured.
    OnlyPartMeasured,
    /// Nothing but the probe ran, so there was no work that could have been slowed.
    OnlyProbeRan,
    /// Tasks waited for I/O, but hardly any disk operation was counted.
    IoWithoutDisk,
    /// The probe did not run for a while, for example because the container was frozen.
    ProbeDidNotRun,
    /// The probe's own loop waited although the container's pressure is low or unknown.
    LoopWaited,
    /// The same work took much longer at some moments with no wait recorded.
    WorkRateVaried,
    /// The same work was slower in the whole window than when the probe started.
    WorkRateLow,
    /// At least one signal needed for a "nothing seen" answer is missing.
    SignalsMissing,
}

/// How long, as far as the numbers allow. Zero to zero means the size is not known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Range {
    pub at_least: Duration,
    pub at_most: Duration,
}

/// A cause, or a reason for doubt, with its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finding<T> {
    pub what: T,
    pub size: Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Verdict {
    CauseFound,
    /// A cause was found, but a larger wait has no proven cause.
    PartlyExplained,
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
    pub unit: Option<UnitTime>,
}

/// The change of every signal over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbers {
    pub window: Duration,
    pub limit: Reading<Option<Limit>>,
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
    /// Largest first.
    pub causes: Vec<Finding<Cause>>,
    /// Largest first.
    pub unclear: Vec<Finding<Unclear>>,
    pub numbers: Numbers,
}

/// A wait matters when it covers this share of the window ...
const WINDOW_SHARE: f64 = 0.05;
/// ... or this share of the time the container wanted the CPU,
const DEMAND_SHARE: f64 = 0.20;
/// as long as it also covers this share of the window.
const DEMAND_FLOOR: f64 = 0.005;
/// Below this idle share, queued work had no free CPU to move to.
const HOST_FULL_IDLE: f64 = 0.05;
/// Others count as having taken the room when they used this share of the CPUs.
const OTHERS_SHARE: f64 = 0.20;
/// Above this idle share, the CPUs were not full enough to blame other work by itself.
const HOST_IDLE_MAX: f64 = 0.20;
/// The 90th percentile of the loop's work unit over its best time.
const WORK_RATE_SPREAD: f64 = 1.5;

/// Classifies the time between two samples.
#[must_use]
pub fn classify(before: &Sample, after: &Sample) -> Report {
    let numbers = measure(before, after);
    let mut causes = Vec::new();
    let mut unclear = Vec::new();

    match outside(&numbers) {
        Outside::Others => causes.push(Cause::OthersOnHost),
        Outside::NotIdentified => unclear.push(Unclear::OutsideNotIdentified),
        Outside::NotSplit => unclear.push(Unclear::WaitNotSplit),
        Outside::Nothing => {}
    }
    if let Ok(t) = &numbers.throttle {
        if t.throttled_periods > 0 && matters(t.time, &numbers) {
            causes.push(Cause::OwnCpuLimit);
        }
    }
    if numbers.throttled_above.as_ref().is_ok_and(|t| matters(*t, &numbers)) {
        causes.push(Cause::CpuLimitAbove);
    }
    let limited = causes.iter().any(|c| *c != Cause::OthersOnHost);
    if limited && !causes.contains(&Cause::OthersOnHost) && others_may_be_hidden(&numbers) {
        unclear.push(Unclear::MixedWithLimit);
    }
    let own_queue = numbers.cpu_pressure.as_ref().is_ok_and(|p| {
        p.full
            .is_some_and(|full| share(p.some.saturating_sub(full), numbers.window) >= WINDOW_SHARE)
    });
    if own_queue {
        if causes.is_empty() && unclear.is_empty() && others_took_the_room(&numbers) {
            causes.push(Cause::OthersOnHost);
        }
        unclear.push(Unclear::OwnThreadsCompeting);
    }
    let cpu_explained = !causes.is_empty() || !unclear.is_empty();

    if numbers.io_pressure.as_ref().is_ok_and(|p| share(p.some, numbers.window) >= WINDOW_SHARE) {
        causes.push(Cause::DiskWait);
    }
    if numbers.host.as_ref().is_ok_and(|h| {
        share(h.steal, h.busy + h.steal) >= WINDOW_SHARE
            && share(h.steal, numbers.window) >= WINDOW_SHARE
    }) {
        causes.push(Cause::HypervisorSteal);
    }

    if let Ok(l) = &numbers.probe_loop {
        let waited = share(l.waiting, l.waiting + l.on_cpu) >= DEMAND_SHARE;
        if waited && !cpu_explained && unclear.is_empty() {
            unclear.push(Unclear::LoopWaited);
        }
        let varied = l.unit.is_some_and(|u| share(u.p90, u.best) >= WORK_RATE_SPREAD);
        if varied && causes.is_empty() && unclear.is_empty() {
            unclear.push(Unclear::WorkRateVaried);
        }
    }
    if numbers.any_needed_signal_missing() {
        unclear.push(Unclear::SignalsMissing);
    }

    let verdict = match (causes.is_empty(), unclear.is_empty()) {
        (false, _) => Verdict::CauseFound,
        (true, false) => Verdict::CannotTell,
        (true, true) => Verdict::NoSlowdownSeen,
    };
    let sized = |size| size;
    Report {
        verdict,
        causes: causes
            .into_iter()
            .map(|what| Finding { what, size: sized(Range::default()) })
            .collect(),
        unclear: unclear
            .into_iter()
            .map(|what| Finding { what, size: sized(Range::default()) })
            .collect(),
        numbers,
    }
}

enum Outside {
    Nothing,
    Others,
    NotIdentified,
    NotSplit,
}

/// Decides who held the CPU while the container waited for it.
///
/// Inside a cgroup, CPU `full` time is time when the group had runnable tasks on a CPU and ran
/// none of them there. So its own threads cannot be the reason: it is other work or throttling.
fn outside(n: &Numbers) -> Outside {
    let Ok(wait) = n.outside_wait else {
        let throttled = n.throttle.as_ref().map_or(Duration::ZERO, |t| t.time);
        return match &n.cpu_pressure {
            Ok(p) if p.full.is_none() && matters(p.some.saturating_sub(throttled), n) => {
                Outside::NotSplit
            }
            _ => Outside::Nothing,
        };
    };
    if !matters(wait, n) {
        return Outside::Nothing;
    }
    let every_limit_visible = n.throttled_above.is_ok();
    let host_full =
        n.host.as_ref().is_ok_and(|h| share(h.idle, h.busy + h.idle + h.steal) < HOST_IDLE_MAX);
    match &n.others {
        // While one of our tasks waits for a CPU, someone else must be using that CPU.
        Ok(others) if *others < wait / 2 => Outside::NotIdentified,
        Ok(_) if every_limit_visible || host_full => Outside::Others,
        Err(_) if every_limit_visible => Outside::Others,
        _ => Outside::NotIdentified,
    }
}

/// The container's threads queued behind each other, but only because others used the other CPUs.
///
/// The kernel may put all of one container's threads on one CPU and a neighbour on the next. Then
/// `full` stays at zero although the neighbour is the reason for the queue.
fn others_took_the_room(n: &Numbers) -> bool {
    let (Ok(host), Ok(others)) = (&n.host, &n.others) else { return false };
    let total = host.busy + host.idle + host.steal;
    share(host.idle, total) < HOST_FULL_IDLE && share(*others, total) >= OTHERS_SHARE
}

/// Limit pauses are summed over CPUs and `full` is an average, so taking all of them off can
/// remove real waits too. This takes off the least they can account for instead.
fn others_may_be_hidden(n: &Numbers) -> bool {
    let (Ok(host), Ok(others), Ok(throttle)) = (&n.host, &n.others, &n.throttle) else {
        return false;
    };
    let Ok(Pressure { full: Some(full), .. }) = n.cpu_pressure else { return false };
    let paused = throttle.time + n.throttled_above.as_ref().map_or(Duration::ZERO, |t| *t);
    let at_most = full.saturating_sub(paused / host.cpus.max(1));
    let idle = share(host.idle, host.busy + host.idle + host.steal);
    matters(at_most, n) && *others >= at_most / 2 && idle < HOST_IDLE_MAX
}

/// Whether a wait is long enough to report.
pub(crate) fn matters(wait: Duration, n: &Numbers) -> bool {
    let of_window = share(wait, n.window);
    let of_demand = n.used.as_ref().map_or(0.0, |used| share(wait, wait + *used));
    of_window >= WINDOW_SHARE || (of_window >= DEMAND_FLOOR && of_demand >= DEMAND_SHARE)
}

/// `part / whole`, or 0 when `whole` is zero.
#[must_use]
pub fn share(part: Duration, whole: Duration) -> f64 {
    if whole.is_zero() {
        0.0
    } else {
        part.as_secs_f64() / whole.as_secs_f64()
    }
}

impl Numbers {
    fn any_needed_signal_missing(&self) -> bool {
        self.used.is_err()
            || self.throttle.is_err()
            || self.cpu_pressure.is_err()
            || self.io_pressure.is_err()
            || self.host.is_err()
    }
}

fn measure(before: &Sample, after: &Sample) -> Numbers {
    let window = after.at.saturating_sub(before.at);
    let used =
        both(&before.used, &after.used).and_then(|(b, a)| since(*b, *a, "container CPU use"));
    let throttle = both(&before.throttle, &after.throttle).and_then(|(b, a)| {
        const NAME: &str = "throttle counters";
        let count = |b: u64, a: u64| a.checked_sub(b).ok_or(Missing::WentBackwards(NAME));
        Ok(Throttle {
            periods: count(b.periods, a.periods)?,
            throttled_periods: count(b.throttled_periods, a.throttled_periods)?,
            time: since(b.time, a.time, NAME)?,
        })
    });
    let throttled_any_level = both(&before.throttled_any_level, &after.throttled_any_level)
        .and_then(|(b, a)| since(*b, *a, "cpu.stat.local"));
    let throttled_above =
        both(&throttle, &throttled_any_level).map(|(own, any)| any.saturating_sub(own.time));
    let cpu_pressure = pressure(&before.cpu_pressure, &after.cpu_pressure, "CPU pressure");
    let outside_wait = both(&cpu_pressure, &throttle).and_then(|(p, own)| {
        let full = p.full.ok_or_else(no_full_line)?;
        // Throttled time is summed over CPUs and `full` is not, so this can only be too small.
        let above = throttled_above.as_ref().map_or(Duration::ZERO, |t| *t);
        Ok(full.saturating_sub(own.time + above))
    });
    let host = host(before, after, window, &used);
    let others = both(&host, &used).map(|(h, used)| h.busy.saturating_sub(*used));
    let probe_loop = both(&before.probe_loop, &after.probe_loop).and_then(|(b, a)| {
        Ok(LoopDelta {
            on_cpu: since(b.on_cpu, a.on_cpu, "loop CPU time")?,
            waiting: since(b.waiting, a.waiting, "loop wait time")?,
            unit: a.unit,
        })
    });
    Numbers {
        window,
        limit: after.limit.clone(),
        used,
        throttle,
        throttled_above,
        cpu_pressure,
        outside_wait,
        io_pressure: pressure(&before.io_pressure, &after.io_pressure, "disk pressure"),
        host,
        others,
        probe_loop,
    }
}

pub(crate) fn no_full_line() -> Missing {
    Missing::NoField { path: "cpu.pressure".into(), field: "\"full\" line" }
}

fn both<'a, A, B>(a: &'a Reading<A>, b: &'a Reading<B>) -> Reading<(&'a A, &'a B)> {
    Ok((a.as_ref().map_err(Clone::clone)?, b.as_ref().map_err(Clone::clone)?))
}

fn since(before: Duration, after: Duration, what: &'static str) -> Reading<Duration> {
    after.checked_sub(before).ok_or(Missing::WentBackwards(what))
}

fn pressure(
    before: &Reading<Pressure>,
    after: &Reading<Pressure>,
    what: &'static str,
) -> Reading<Pressure> {
    let (b, a) = both(before, after)?;
    let full = b.full.zip(a.full).map(|(b, a)| since(b, a, what)).transpose()?;
    Ok(Pressure { some: since(b.some, a.some, what)?, full })
}

fn host(
    before: &Sample,
    after: &Sample,
    window: Duration,
    used: &Reading<Duration>,
) -> Reading<HostDelta> {
    const NAME: &str = "/proc/stat";
    let (b, a) = both(&before.host, &after.host)?;
    if !b.keys().eq(a.keys()) {
        return Err(Missing::Implausible("the set of CPUs changed during the window"));
    }
    let mut sum = HostDelta {
        busy: Duration::ZERO,
        idle: Duration::ZERO,
        steal: Duration::ZERO,
        steal_ever_reported: a.values().any(|c| !c.steal.is_zero()),
        cpus: 0,
    };
    for (b, a) in b.values().zip(a.values()) {
        sum.busy += since(b.busy, a.busy, NAME)?;
        sum.idle += since(b.idle, a.idle, NAME)?;
        sum.steal += since(b.steal, a.steal, NAME)?;
        sum.cpus += 1;
    }
    let accounted = share(sum.busy + sum.idle + sum.steal, window * sum.cpus);
    if !(0.8..=1.2).contains(&accounted) {
        return Err(Missing::Implausible("/proc/stat does not add up to the window's length"));
    }
    if used.as_ref().is_ok_and(|u| *u > (sum.busy + sum.steal).mul_f64(1.1) + window / 20) {
        return Err(Missing::Implausible(
            "/proc/stat shows less CPU use than this container alone",
        ));
    }
    Ok(sum)
}
