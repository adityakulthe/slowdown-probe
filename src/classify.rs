//! Turns two samples into a verdict. Pure: no clock, no files, no state.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::sample::{
    CpuTime, Limit, Loop, Missing, Pressure, Reading, Sample, Scope, Throttle, UnitTime, Weight,
};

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
    /// It is not known if the whole container was measured.
    OnlyPartMeasured,
    /// Nothing but the probe ran, so there was no work that could have been slowed.
    OnlyProbeRan,
    /// Tasks waited for I/O, but the counted disk operations do not show that it was the disk.
    IoWithoutDisk,
    /// One CPU lost much more to steal than the average, and this container may have been there.
    StealOnOneCpu,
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
    /// A cause was found, but a wait of the same size or larger has no proven cause.
    PartlyExplained,
    NoSlowdownSeen,
    CannotTell,
}

/// Host CPU time over the window, only on the CPUs this container may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDelta {
    pub busy: Duration,
    pub irq: Duration,
    pub idle: Duration,
    pub steal: Duration,
    /// The steal counter has been above zero at some time since boot.
    pub steal_ever_reported: bool,
    pub cpus: u32,
    /// The same times for each CPU.
    pub each: Vec<CpuTime>,
}

impl HostDelta {
    fn total(&self) -> Duration {
        self.busy + self.irq + self.idle + self.steal
    }
}

/// The change of every signal over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbers {
    pub window: Duration,
    pub scope: Scope,
    pub limit: Reading<Option<Limit>>,
    pub weight: Reading<Weight>,
    pub used: Reading<Duration>,
    pub throttle: Reading<Throttle>,
    /// Limits on parts of this container.
    pub inside: Reading<Paused>,
    /// Throttled by a limit above this container, summed over CPUs.
    pub throttled_above: Reading<Duration>,
    pub cpu_pressure: Reading<Pressure>,
    /// Waiting for a CPU that this container was not using, without the pauses of known limits.
    pub outside_wait: Reading<Range>,
    pub io_pressure: Reading<Pressure>,
    pub memory_pressure: Reading<Pressure>,
    pub disk_operations: Reading<u64>,
    pub host: Reading<HostDelta>,
    /// Programs and kernel work outside this container, without interrupts.
    pub others: Reading<Duration>,
    /// The probe's fixed-work loop.
    pub probe_loop: Reading<Loop>,
    /// Time the probe did not run although it neither slept nor queued.
    pub probe_gap: Reading<Range>,
}

/// Pauses by CPU limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Paused {
    /// Summed over CPUs, as the kernel counts it.
    pub sum: Duration,
    /// The longest that all pauses together can have lasted on the clock.
    pub clock: Duration,
}

impl Paused {
    /// A limit can pause a CPU for one period at a time at most.
    fn new(t: &Throttle, period: Duration) -> Self {
        let periods = u32::try_from(t.throttled_periods).unwrap_or(u32::MAX);
        Self { sum: t.time, clock: t.time.min(period.saturating_mul(periods)) }
    }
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
/// Below this idle share, queued work had no free CPU to move to ...
const HOST_FULL_IDLE: f64 = 0.05;
/// ... as long as less than this much of one CPU was idle on a large host.
const ONE_CPU_IDLE: f64 = 0.10;
/// Others may have taken the room when they used this share of the CPUs.
const OTHERS_SHARE: f64 = 0.20;
/// Above this idle share, others are not blamed for a long wait ...
const HOST_IDLE_MAX: f64 = 0.50;
/// ... or for one that is only long compared with the little work the container did.
const HOST_IDLE_MAX_SMALL: f64 = 0.20;
/// Above this idle share of the host, others are suspected of adding to the pauses of a limit only
/// on those CPUs that were idle for less than the same share.
const ROOM_FOR_ALL: f64 = 0.70;
/// The application did nothing when it used less than this share of the window.
const APP_IDLE: f64 = 0.002;
/// The 90th percentile of the loop's work unit over its best time.
const WORK_RATE_SPREAD: f64 = 1.5;
/// The best time of the work unit over the time it was sized for.
const WORK_RATE_LOW: f64 = 1.25;
/// With fewer timings than this, one odd value decides the 90th percentile.
pub(crate) const UNITS_NEEDED: u32 = 20;
/// Limits that pause many CPUs at once are not blamed for less than this share of the window,
/// unless that is long for the work done.
const SHORT_PAUSE: f64 = 0.02;
/// Even a fast disk takes about this long for each operation. The rest may be idle `io_uring`.
const FAST_DISK: Duration = Duration::from_micros(100);
/// The disk is blamed for a wait when it needed less than this for each operation.
const BUSY_DISK: Duration = Duration::from_millis(20);
/// A disk that takes longer than this for each operation is not believed.
const SLOWEST_DISK: Duration = Duration::from_millis(200);
/// A thread that waited for less than this share of the window was not just idle.
const IDLE_THREAD: f64 = 0.98;
/// The longest period that the kernel accepts for a CPU limit.
const LONGEST_PERIOD: Duration = Duration::from_secs(1);

/// Classifies the time between two samples.
#[must_use]
pub fn classify(before: &Sample, after: &Sample) -> Report {
    let numbers = if before.scope == after.scope {
        measure(before, after)
    } else {
        measure(&without_cgroup(before), &without_cgroup(after))
    };
    let mut found = Found { n: &numbers, causes: Vec::new(), unclear: Vec::new() };
    if numbers.only_the_probe_ran() {
        found.cpu();
        if !found.causes.is_empty() || !found.unclear.is_empty() || numbers.loop_waited() {
            found.causes.clear();
            found.unclear.clear();
            found.doubt(Unclear::OnlyProbeRan, up_to(numbers.loop_waiting()));
        }
    } else {
        found.cpu();
    }
    let cpu_explained = !found.causes.is_empty() || !found.unclear.is_empty();
    found.disk_memory_steal();
    found.probe(cpu_explained);
    if numbers.scope != Scope::Container
        && !found.unclear.iter().any(|f| f.what == Unclear::OnlyPartMeasured)
    {
        found.doubt(Unclear::OnlyPartMeasured, Range::default());
    }
    if numbers.any_needed_signal_missing() {
        found.doubt(Unclear::SignalsMissing, Range::default());
    }

    let Found { mut causes, mut unclear, .. } = found;
    causes.sort_by_key(|f| std::cmp::Reverse(f.size.at_most));
    unclear.sort_by_key(|f| std::cmp::Reverse(f.size.at_most));
    let verdict = match (causes.first(), unclear.first()) {
        (Some(c), Some(u)) if u.size.at_most >= c.size.at_most => Verdict::PartlyExplained,
        (Some(_), _) => Verdict::CauseFound,
        (None, Some(_)) => Verdict::CannotTell,
        (None, None) => Verdict::NoSlowdownSeen,
    };
    Report { verdict, causes, unclear, numbers }
}

const fn up_to(at_most: Duration) -> Range {
    Range { at_least: Duration::ZERO, at_most }
}

struct Found<'a> {
    n: &'a Numbers,
    causes: Vec<Finding<Cause>>,
    unclear: Vec<Finding<Unclear>>,
}

impl Found<'_> {
    fn cause(&mut self, what: Cause, size: Range) {
        self.causes.push(Finding { what, size });
    }

    fn doubt(&mut self, what: Unclear, size: Range) {
        self.unclear.push(Finding { what, size });
    }

    fn cpu(&mut self) {
        self.limits();
        let limited = !self.causes.is_empty() || !self.unclear.is_empty();
        self.outside(limited);
        self.own_queue();
        if self.causes.is_empty() && self.unclear.is_empty() {
            if let Some(wait) = self.n.wait_hidden_by_the_average() {
                self.doubt(Unclear::AveragedOverCpus, wait);
            }
        }
    }

    fn limits(&mut self) {
        let n = self.n;
        let pressure = n.cpu_pressure.as_ref().ok();
        let full = pressure.and_then(|p| p.full);
        let own = n.throttle.as_ref().ok().map(|t| Paused::new(t, n.period()));
        // `full` does not count a pause of one part while another part ran on that CPU.
        let some = pressure.map(|p| p.some);
        let above = n.throttled_above.as_ref().ok().map(|sum| Paused { sum: *sum, clock: *sum });
        let inside = n.inside.as_ref().ok().copied();
        let every_pause = own.zip(inside).zip(above).map(|((o, i), a)| o.clock + i.clock + a.clock);
        let limits = [
            (Cause::OwnCpuLimit, own, full),
            (Cause::LimitInside, inside, some),
            (Cause::CpuLimitAbove, above, full),
        ];
        for (cause, paused, wait) in limits {
            let Some(paused) = paused.filter(|p| !p.sum.is_zero()) else { continue };
            if cause == Cause::CpuLimitAbove && n.scope != Scope::Container {
                continue; // It may be the container's own limit. `outside` reports the wait.
            }
            let size = n.pause_size(&paused, wait);
            let rest = wait.zip(every_pause).map(|(w, all)| (w + paused.clock).saturating_sub(all));
            if n.pause_is_a_cause(&paused, size, rest) {
                self.cause(cause, size);
            } else if n.matters(size.at_most) {
                self.doubt(Unclear::LimitNotSized, size);
            }
        }
    }

    /// Decides who held the CPU while the container waited for it.
    ///
    /// Inside a cgroup, CPU `full` time is time when the group had runnable tasks on a CPU and ran
    /// none of them there. So its own threads cannot be the reason: it is other work or a limit.
    fn outside(&mut self, limited: bool) {
        let n = self.n;
        let Ok(pressure) = &n.cpu_pressure else { return };
        let wait = pressure.full.unwrap_or(pressure.some).saturating_sub(n.loop_share());
        // Without the limit counters nothing can be taken off, and nobody can be blamed.
        let size = n.outside_wait.clone().unwrap_or(up_to(wait));
        if n.scope != Scope::Container {
            if n.matters(size.at_most) {
                self.doubt(Unclear::OnlyPartMeasured, size);
            }
        } else if pressure.full.is_none() {
            let known = n.known_pauses().unwrap_or_default();
            let left = wait.saturating_sub(known.clock);
            let left = if limited { left.max(n.maybe_by_others(pressure.some)) } else { left };
            if n.matters(left) {
                self.doubt(Unclear::WaitNotSplit, up_to(left));
            }
        } else if n.matters(size.at_least) && n.others_are_proven(size.at_least) {
            let others = n.others.clone().unwrap_or_default();
            let at_most = size.at_most.min(others).max(size.at_least);
            // Interrupts and steal can hold a CPU while others wait there too.
            let not_others =
                n.host.as_ref().map_or(Duration::ZERO, |h| (h.irq + h.steal) / h.cpus.max(1));
            let at_least = size.at_least.saturating_sub(not_others);
            self.cause(Cause::OthersOnHost, Range { at_least, at_most });
        } else if n.matters(size.at_least) || (!limited && n.matters(wait)) {
            self.doubt(Unclear::OutsideNotIdentified, size);
        } else if limited {
            let mixed = n.maybe_by_others(pressure.full.unwrap_or(pressure.some));
            if n.matters(mixed) {
                self.doubt(Unclear::MixedWithLimit, up_to(mixed));
            }
        }
    }

    /// Threads of this container that waited while another of its threads ran on that CPU.
    fn own_queue(&mut self) {
        let n = self.n;
        let Ok(Pressure { some, full: Some(full) }) = n.cpu_pressure else { return };
        let ran = n.probe_loop.as_ref().map_or(Duration::ZERO, |l| l.on_cpu / n.cpus_in_use());
        let inside = n.inside.as_ref().map_or(Duration::ZERO, |p| p.clock);
        let wait = (some.saturating_sub(full)).saturating_sub(n.loop_share() + ran + inside);
        if share(wait, n.window) < WINDOW_SHARE {
            return;
        }
        let others_named = self.causes.iter().any(|f| f.what == Cause::OthersOnHost);
        if others_named || !n.others_filled_the_room() {
            self.doubt(Unclear::OwnThreadsCompeting, up_to(wait));
        } else {
            self.doubt(Unclear::OwnThreadsOrOthers, up_to(wait));
        }
    }

    fn disk_memory_steal(&mut self) {
        let n = self.n;
        let mut low = Vec::new();
        if let Ok(p) = &n.io_pressure {
            let operations = n.disk_operations.as_ref().map_or(0, |o| *o);
            let operations = u32::try_from(operations).unwrap_or(u32::MAX);
            if n.matters(p.some) {
                let at_least = p.some.min(FAST_DISK.saturating_mul(operations));
                let by_disk = BUSY_DISK.saturating_mul(operations) >= p.some;
                if by_disk {
                    self.cause(Cause::DiskWait, Range { at_least, at_most: p.some });
                }
                // An idle thread that uses `io_uring` waits nearly all the time.
                let long = |wait| share(wait, n.window) >= WINDOW_SHARE;
                let longest = n.if_on_one_cpu(p.some, n.longest_wait_in(p.some));
                let maybe_idle = share(longest, n.window) >= IDLE_THREAD && !long(at_least);
                // A wait for memory that is named itself explains an equal wait for the disk.
                let by_memory = n
                    .memory_pressure
                    .as_ref()
                    .is_ok_and(|m| n.matters(m.some) && !n.matters(p.some.saturating_sub(m.some)));
                if !by_memory && (!by_disk || (maybe_idle && long(p.some))) {
                    self.doubt(Unclear::IoWithoutDisk, up_to(p.some));
                }
            } else if SLOWEST_DISK.saturating_mul(operations) >= p.some {
                low.push(p.some);
            }
        }
        if let Ok(p) = &n.memory_pressure {
            if n.matters(p.some) {
                self.cause(Cause::MemoryWait, Range { at_least: p.some, at_most: p.some });
            } else {
                low.push(p.some);
            }
        }
        match n.our_part_of_the_steal() {
            Some((true, size)) => self.cause(Cause::HypervisorSteal, size),
            Some((false, size)) => self.doubt(Unclear::StealOnOneCpu, up_to(size.at_most)),
            None => {}
        }
        for average in low {
            self.averaged(average);
        }
    }

    /// A low average of a wait for I/O or memory. It is only worth a doubt when it may hide more
    /// than all that was found.
    fn averaged(&mut self, average: Duration) {
        let n = self.n;
        let on_one_cpu = n.if_on_one_cpu(average, n.longest_wait_in(average));
        let causes = self.causes.iter().map(|f| f.size.at_most);
        let found = causes.chain(self.unclear.iter().map(|f| f.size.at_most)).max();
        if share(on_one_cpu, n.window) >= WINDOW_SHARE
            && found.is_none_or(|found| on_one_cpu > found)
            && n.hidden_wait_matters(average, on_one_cpu, n.cpus_in_use())
        {
            self.unclear.retain(|f| f.what != Unclear::AveragedOverCpus);
            self.doubt(Unclear::AveragedOverCpus, up_to(on_one_cpu));
        }
    }

    fn probe(&mut self, cpu_explained: bool) {
        let n = self.n;
        if let Ok(gap) = &n.probe_gap {
            // A limit above can explain about as much as the container waited for a CPU.
            let waited = n.cpu_pressure.as_ref().map_or(n.window, |p| p.full.unwrap_or(p.some));
            let paused = n.throttled_above.clone().unwrap_or_default().min(waited);
            if share(gap.at_most.saturating_sub(paused), n.window) >= WINDOW_SHARE {
                self.doubt(Unclear::ProbeDidNotRun, *gap);
            }
        }
        if n.loop_waited() && !cpu_explained {
            self.doubt(Unclear::LoopWaited, up_to(n.loop_waiting()));
        }
        if self.causes.is_empty() && self.unclear.is_empty() {
            if n.work_rate_varied() {
                self.doubt(Unclear::WorkRateVaried, Range::default());
            } else if n.work_rate_low() {
                self.doubt(Unclear::WorkRateLow, Range::default());
            }
        }
    }
}

impl Numbers {
    /// Whether a wait is long enough to report.
    pub(crate) fn matters(&self, wait: Duration) -> bool {
        let of_window = share(wait, self.window);
        of_window >= WINDOW_SHARE
            || (of_window >= DEMAND_FLOOR && self.part_of_the_work(wait) >= DEMAND_SHARE)
    }

    /// A time summed over CPUs, compared with the time the application ran plus this time.
    fn part_of_the_work(&self, sum: Duration) -> f64 {
        self.app_used().map_or(0.0, |used| share(sum, sum + used))
    }

    /// CPU time used by everything in the container except the probe.
    fn app_used(&self) -> Option<Duration> {
        let probe = self.probe_loop.as_ref().map_or(Duration::ZERO, |l| l.on_cpu);
        self.used.as_ref().ok().map(|used| used.saturating_sub(probe))
    }

    pub(crate) fn only_the_probe_ran(&self) -> bool {
        let idle = self.app_used().is_some_and(|used| share(used, self.window) <= APP_IDLE);
        let waited = self.cpu_pressure.as_ref().map_or(Duration::ZERO, |p| p.some);
        idle && !self.probe_loop.as_ref().is_ok_and(|l| l.on_cpu.is_zero())
            && !self.matters(waited.saturating_sub(self.loop_waiting()))
    }

    /// The loop waited, and not only for this container's own threads.
    fn loop_waited(&self) -> bool {
        let Ok(l) = &self.probe_loop else { return false };
        let own = match self.cpu_pressure {
            Ok(Pressure { some, full: Some(full) }) => some.saturating_sub(full),
            _ => Duration::ZERO,
        };
        let waited = l.waiting.saturating_sub(own.saturating_mul(self.cpus_in_use()));
        share(waited, waited + l.on_cpu) >= DEMAND_SHARE
            && share(waited, self.window) >= DEMAND_FLOOR
    }

    fn loop_waiting(&self) -> Duration {
        self.probe_loop.as_ref().map_or(Duration::ZERO, |l| l.waiting)
    }

    /// The least number of CPUs that can have done the container's work.
    fn cpus_in_use(&self) -> u32 {
        let cpus = self.host.as_ref().map_or(1, |h| h.cpus);
        let used = self.used.clone().unwrap_or_default();
        (1..cpus).find(|n| self.window * *n >= used).unwrap_or(cpus)
    }

    /// The probe's own wait on the scale of the pressure files, which average over busy CPUs.
    fn loop_share(&self) -> Duration {
        self.loop_waiting() / self.cpus_in_use()
    }

    fn period(&self) -> Duration {
        self.limit.as_ref().ok().and_then(|l| *l).map_or(self.window, |l| l.period)
    }

    /// Its own and its inner limits together. The sum of the clock times is an upper bound.
    fn known_pauses(&self) -> Reading<Paused> {
        known_pauses(&self.throttle, &self.inside, self.period())
    }

    /// The most of a wait that is left when the pauses of the whole container are taken off.
    /// A pause of one part is not: another part may have waited for others at that time.
    fn without_our_limits(&self, wait: Duration) -> Duration {
        let own = self.throttle.as_ref().map_or(Duration::ZERO, |t| t.time);
        let above = match (&self.scope, &self.throttled_above) {
            (Scope::Container, Ok(time)) => *time,
            _ => Duration::ZERO,
        };
        let cpus = self.host.as_ref().map_or(1, |h| h.cpus.max(1));
        wait.saturating_sub((own + above) / cpus)
    }

    /// How much of a wait others may have caused although a limit paused the container as well.
    fn maybe_by_others(&self, wait: Duration) -> Duration {
        let mut others = self.others.clone().unwrap_or(self.window);
        if let Some(h) =
            self.host.as_ref().ok().filter(|h| share(h.idle, h.total()) >= ROOM_FOR_ALL)
        {
            // The work may be tied to one CPU, so the idle time of the others does not help it.
            let used = h.each.iter().filter(|c| share(c.idle, c.total()) < ROOM_FOR_ALL);
            others = others.min(used.map(|c| c.busy).sum());
        }
        self.without_our_limits(wait).min(others)
    }

    /// The time of some pauses on the clock. `wait` is the pressure that contains them.
    fn pause_size(&self, paused: &Paused, wait: Option<Duration>) -> Range {
        let at_most = paused.clock.min(wait.unwrap_or(self.window)).min(self.window);
        // At worst all CPUs were paused at the same time.
        let at_least = self.host.as_ref().map_or(Duration::ZERO, |h| paused.sum / h.cpus.max(1));
        Range { at_least: at_least.min(at_most), at_most }
    }

    /// `rest` is the wait that other limits cannot explain, if that is known.
    fn pause_is_a_cause(&self, paused: &Paused, size: Range, rest: Option<Duration>) -> bool {
        let of_window = share(size.at_most, self.window);
        let long_for_the_work = of_window >= DEMAND_FLOOR
            && self.part_of_the_work(paused.sum) >= DEMAND_SHARE
            && (of_window >= SHORT_PAUSE || self.part_of_the_work(size.at_most) >= DEMAND_SHARE);
        let nobody_else = rest.zip(self.others.as_ref().ok()).is_some_and(|(rest, others)| {
            let held = self.host.as_ref().map_or(Duration::ZERO, |h| h.irq + h.steal) + *others;
            self.matters(rest.saturating_sub(held).min(size.at_most))
        });
        long_for_the_work
            || (self.matters(size.at_most) && (self.matters(size.at_least) || nobody_else))
    }

    /// Whether other programs, and nothing else, can explain this wait.
    fn others_are_proven(&self, wait: Duration) -> bool {
        let (Ok(host), Ok(others)) = (&self.host, &self.others) else { return false };
        let every_limit_seen = self.throttled_above.is_ok() && self.inside.is_ok();
        let idle_max = if share(wait, self.window) >= WINDOW_SHARE {
            HOST_IDLE_MAX
        } else {
            HOST_IDLE_MAX_SMALL
        };
        every_limit_seen
            // While one of our tasks waits for a CPU, someone else must be using that CPU.
            && *others >= wait.mul_f64(0.8)
            && *others / host.cpus.max(1) * 2 >= wait
            && *others >= host.irq + host.steal
            && share(host.idle, host.total()) < idle_max
    }

    /// Almost nothing was free, and others used a good part of it.
    fn others_filled_the_room(&self) -> bool {
        let (Ok(host), Ok(others)) = (&self.host, &self.others) else { return false };
        share(host.idle, host.total()) < HOST_FULL_IDLE
            && share(host.idle, self.window) < ONE_CPU_IDLE
            && share(*others, host.total()) >= OTHERS_SHARE
    }

    /// The kernel averages waits over the CPUs a container uses, weighted by how busy they were.
    /// So the real wait of one thread can be as many times longer as there are CPUs.
    fn if_on_one_cpu(&self, average: Duration, at_most: Duration) -> Duration {
        let cpus = self.host.as_ref().map_or(1, |h| h.cpus.max(1));
        average.saturating_mul(cpus).min(at_most)
    }

    /// The longest wait on one CPU that fits this average. The kernel weighs each CPU by the time
    /// it was not idle, and a CPU with waiting work is not idle. So with `rest` as all other time
    /// that counts, `average >= wait * wait / (wait + rest)`.
    fn longest_wait_in(&self, average: Duration) -> Duration {
        let cpu = self.cpu_pressure.as_ref().map_or(Duration::ZERO, |p| p.full.unwrap_or(p.some));
        let io = self.io_pressure.as_ref().map_or(Duration::ZERO, |p| p.some);
        let memory = self.memory_pressure.as_ref().map_or(Duration::ZERO, |p| p.some);
        let others = ((cpu + io + memory) * self.cpus_in_use()).saturating_sub(average);
        let rest = (self.used.clone().unwrap_or(self.window) + others).as_secs_f64();
        let average = average.as_secs_f64();
        let longest = average.midpoint((average * average + 4.0 * average * rest).sqrt());
        Duration::try_from_secs_f64(longest).unwrap_or(self.window).min(self.window)
    }

    /// `busy` is the number of CPUs that the average was taken over.
    fn hidden_wait_matters(&self, average: Duration, on_one_cpu: Duration, busy: u32) -> bool {
        (busy > 1 && share((average * busy).min(on_one_cpu), self.window) >= WINDOW_SHARE)
            || (share(average, self.window) >= DEMAND_FLOOR
                && self.part_of_the_work(on_one_cpu) >= DEMAND_SHARE)
    }

    fn wait_hidden_by_the_average(&self) -> Option<Range> {
        let Pressure { some, full } = *self.cpu_pressure.as_ref().ok()?;
        let host = self.host.as_ref().ok()?;
        let every_limit_seen = self.throttled_above.is_ok() && self.inside.is_ok();
        // What held the CPUs bounds the wait for them, unless it was a limit that is not visible.
        let outside = if every_limit_seen && full.is_some() {
            self.others.clone().ok()? + host.irq + host.steal
        } else {
            self.window
        };
        let full = full.unwrap_or(some);
        let known = self.known_pauses().unwrap_or_default().clock;
        let not_ours = full.saturating_sub(self.loop_share() + known);
        let ran = self.probe_loop.as_ref().map_or(Duration::ZERO, |l| l.on_cpu);
        let ours = some.saturating_sub(full).saturating_sub(ran / self.cpus_in_use());
        let on_one_cpu = self.if_on_one_cpu(not_ours, outside)
            + self.if_on_one_cpu(ours, self.app_used().unwrap_or_default());
        let on_one_cpu = on_one_cpu.min(self.window);
        // On a full host even a single thread is moved from CPU to CPU.
        let busy = if self.others_filled_the_room() { host.cpus } else { self.cpus_in_use() };
        self.hidden_wait_matters(not_ours + ours, on_one_cpu, busy)
            .then(|| Range { at_least: (not_ours + ours).min(on_one_cpu), at_most: on_one_cpu })
    }

    /// Steal is counted for the whole machine and summed over CPUs. The low end is the container's
    /// part by its share of work, on the clock: spread over the CPUs that it kept busy. The high
    /// end is for work on the one CPU that lost the most. It is only a doubt (`false`) when the
    /// container need not have run there.
    fn our_part_of_the_steal(&self) -> Option<(bool, Range)> {
        let host = self.host.as_ref().ok()?;
        let running = host.busy + host.irq;
        let used = self.app_used()?;
        let ours = host.steal.mul_f64(share(used, running).min(1.0));
        let ours = ours.div_f64(share(used + ours, self.window).max(1.0)).min(self.window);
        let of_running = share(host.steal, running + host.steal);
        let of_window = share(ours, self.window);
        let average_matters = (of_window >= WINDOW_SHARE && of_running >= WINDOW_SHARE)
            || (of_window >= DEMAND_FLOOR && of_running >= DEMAND_SHARE);

        // What this container lost on one CPU if it did `work` there.
        let lost = |c: &CpuTime, work| c.steal.mul_f64(share(work, c.busy + c.irq).min(1.0));
        let most = host.each.iter().map(|c| lost(c, used)).max().unwrap_or_default();
        // The other CPUs cannot have done more of its work than they ran in total.
        let elsewhere = |c: &CpuTime| running.saturating_sub(c.busy + c.irq);
        let certain = host.each.iter().map(|c| lost(c, used.saturating_sub(elsewhere(c)))).max();
        let long = |lost| share(lost, self.window) >= WINDOW_SHARE;
        let is_a_cause = average_matters || certain.is_some_and(long);
        let size = Range { at_least: ours, at_most: most.min(self.window).max(ours) };
        (is_a_cause || long(most)).then_some((is_a_cause, size))
    }

    fn unit(&self) -> Option<UnitTime> {
        self.probe_loop.as_ref().ok()?.unit.filter(|u| u.count >= UNITS_NEEDED)
    }

    pub(crate) fn work_rate_varied(&self) -> bool {
        self.unit().is_some_and(|u| share(u.p90, u.best) >= WORK_RATE_SPREAD)
    }

    pub(crate) fn work_rate_low(&self) -> bool {
        self.unit().is_some_and(|u| share(u.best, u.planned) >= WORK_RATE_LOW)
    }

    fn any_needed_signal_missing(&self) -> bool {
        self.used.is_err()
            || self.throttle.is_err()
            || self.cpu_pressure.is_err()
            || self.io_pressure.is_err()
            || self.memory_pressure.is_err()
            || self.host.is_err()
            || self.probe_loop.is_err()
    }
}

fn known_pauses(
    own: &Reading<Throttle>,
    inside: &Reading<Paused>,
    period: Duration,
) -> Reading<Paused> {
    let (own, inside) = both(own, inside)?;
    let own = Paused::new(own, period);
    Ok(Paused { sum: own.sum + inside.sum, clock: own.clock + inside.clock })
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

/// Readings of two different cgroups say nothing about the time between them.
fn without_cgroup(s: &Sample) -> Sample {
    let moved = Missing::Implausible("the probe was moved to another cgroup during the window");
    Sample {
        used: Err(moved.clone()),
        throttle: Err(moved.clone()),
        throttle_inside: Err(moved.clone()),
        throttled_any_level: Err(moved.clone()),
        cpu_pressure: Err(moved.clone()),
        io_pressure: Err(moved.clone()),
        memory_pressure: Err(moved.clone()),
        disk_operations: Err(moved),
        ..s.clone()
    }
}

fn measure(before: &Sample, after: &Sample) -> Numbers {
    let window = after.at.saturating_sub(before.at);
    let used =
        both(&before.used, &after.used).and_then(|(b, a)| since(*b, *a, "container CPU use"));
    let throttle = both(&before.throttle, &after.throttle).and_then(|(b, a)| throttle_since(b, a));
    let host = host(before, after, window, &used);
    let mut n = Numbers {
        window,
        scope: after.scope.clone(),
        limit: after.limit.clone(),
        weight: after.weight.clone(),
        inside: both(&before.throttle_inside, &after.throttle_inside)
            .and_then(|(b, a)| inside(b, a)),
        throttled_above: throttled_above(before, after, &throttle),
        throttle,
        cpu_pressure: pressure(&before.cpu_pressure, &after.cpu_pressure, "CPU pressure"),
        outside_wait: Err(no_full_line()),
        io_pressure: pressure(&before.io_pressure, &after.io_pressure, "I/O pressure"),
        memory_pressure: pressure(
            &before.memory_pressure,
            &after.memory_pressure,
            "memory pressure",
        ),
        disk_operations: both(&before.disk_operations, &after.disk_operations)
            .and_then(|(b, a)| a.checked_sub(*b).ok_or(Missing::WentBackwards("disk operations"))),
        others: both(&host, &used).map(|(h, used)| h.busy.saturating_sub(*used)),
        host,
        used,
        probe_loop: both(&before.probe_loop, &after.probe_loop).and_then(|(b, a)| {
            Ok(Loop {
                on_cpu: since(b.on_cpu, a.on_cpu, "loop CPU time")?,
                waiting: since(b.waiting, a.waiting, "loop wait time")?,
                slept: since(b.slept, a.slept, "loop sleep time")?,
                unit: a.unit,
            })
        }),
        probe_gap: Err(Missing::Skipped("the loop did not run")),
    };
    n.outside_wait = outside_wait(&n);
    n.probe_gap = probe_gap(&n);
    n
}

fn throttle_since(before: &Throttle, after: &Throttle) -> Reading<Throttle> {
    const NAME: &str = "throttle counters";
    let count = |b: u64, a: u64| a.checked_sub(b).ok_or(Missing::WentBackwards(NAME));
    Ok(Throttle {
        periods: count(before.periods, after.periods)?,
        throttled_periods: count(before.throttled_periods, after.throttled_periods)?,
        time: since(before.time, after.time, NAME)?,
    })
}

type Inside = BTreeMap<PathBuf, (Throttle, Duration)>;

/// Adds up the limits inside the container. A group made during the window started at zero.
fn inside(before: &Inside, after: &Inside) -> Reading<Paused> {
    if before.keys().any(|path| !after.contains_key(path)) {
        return Err(Missing::Implausible("a cgroup with a CPU limit went away during the window"));
    }
    let mut total = Paused::default();
    for (path, (end, period)) in after {
        let start = before.get(path).map_or_else(Throttle::default, |(t, _)| *t);
        let paused = Paused::new(&throttle_since(&start, end)?, *period);
        total.sum += paused.sum;
        total.clock += paused.clock;
    }
    Ok(total)
}

fn throttled_above(before: &Sample, after: &Sample, own: &Reading<Throttle>) -> Reading<Duration> {
    let (b, a) = both(&before.throttled_any_level, &after.throttled_any_level)?;
    let any = since(*b, *a, "cpu.stat.local")?;
    let own = own.as_ref().map_err(Clone::clone)?;
    // The two files are updated at slightly different moments, at both ends of the window.
    let pauses = u32::try_from(own.throttled_periods).unwrap_or(u32::MAX);
    let slack = own.time.checked_div(pauses).unwrap_or_default() * 2;
    Ok(any.saturating_sub(own.time + slack))
}

fn outside_wait(n: &Numbers) -> Reading<Range> {
    let p = n.cpu_pressure.as_ref().map_err(Clone::clone)?;
    let full = p.full.ok_or_else(no_full_line)?;
    let own = n.throttle.as_ref().map_err(Clone::clone)?;
    let inside = n.inside.as_ref().copied().unwrap_or_default();
    let known = known_pauses(&n.throttle, &Ok(inside), n.period())?;
    let above = match (&n.scope, &n.throttled_above) {
        (Scope::Container, Ok(time)) => *time,
        // For a part of the container, a limit above can be the container's own. Not taken off.
        _ => Duration::ZERO,
    };
    // A pause can begin before the window, or end after it, and be counted in full.
    let edge = if own.throttled_periods > 0 { n.period() } else { Duration::ZERO };
    // A pause that has not ended is not counted yet. The period of a limit above is not known.
    let edge_above = above.min(LONGEST_PERIOD);
    Ok(Range {
        // The probe's wait and the application's can be the same time or not.
        at_least: full.saturating_sub(n.loop_share() + known.clock + above + edge + edge_above),
        at_most: n.without_our_limits(full),
    })
}

/// Time that the probe did not run. The low end leaves out what a limit above may have paused it.
fn probe_gap(n: &Numbers) -> Reading<Range> {
    let l = n.probe_loop.as_ref().map_err(Clone::clone)?;
    // The time above is a sum over CPUs. The probe cannot have been paused for longer than this.
    let above = n.throttled_above.clone().unwrap_or_default();
    let above = match n.cpu_pressure {
        Ok(Pressure { full: Some(full), .. }) => above.min(full * n.cpus_in_use()),
        _ => above,
    };
    let known = n.known_pauses().unwrap_or_default().clock
        + n.host.as_ref().map_or(Duration::ZERO, |h| h.steal / h.cpus.max(1));
    let at_most = n.window.saturating_sub(l.slept + l.on_cpu + l.waiting + known);
    Ok(Range { at_least: at_most.saturating_sub(above), at_most })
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
        irq: Duration::ZERO,
        idle: Duration::ZERO,
        steal: Duration::ZERO,
        steal_ever_reported: a.values().any(|c| !c.steal.is_zero()),
        cpus: 0,
        each: Vec::new(),
    };
    for (b, a) in b.values().zip(a.values()) {
        let cpu = CpuTime {
            busy: since(b.busy, a.busy, NAME)?,
            irq: since(b.irq, a.irq, NAME)?,
            idle: since(b.idle, a.idle, NAME)?,
            steal: since(b.steal, a.steal, NAME)?,
        };
        sum.busy += cpu.busy;
        sum.irq += cpu.irq;
        sum.idle += cpu.idle;
        sum.steal += cpu.steal;
        sum.cpus += 1;
        sum.each.push(cpu);
    }
    if !(0.8..=1.2).contains(&share(sum.total(), window * sum.cpus)) {
        return Err(Missing::Implausible("/proc/stat does not add up to the window's length"));
    }
    let running = sum.busy + sum.irq + sum.steal;
    if used.as_ref().is_ok_and(|u| *u > running.mul_f64(1.1) + window / 20) {
        return Err(Missing::Implausible(
            "/proc/stat shows less CPU use than this container alone",
        ));
    }
    Ok(sum)
}
