//! The report as text for people, JSON for programs and metrics for Prometheus.

use std::fmt::Write as _;
use std::time::Duration;

use crate::classify::{
    no_full_line, share, Cause, HostDelta, Numbers, Range, Report, Unclear, Verdict, UNITS_NEEDED,
};
use crate::sample::{Limit, Loop, Missing, Reading, Scope, UnitTime, Weight};

impl Verdict {
    pub const ALL: [Self; 4] =
        [Self::CauseFound, Self::PartlyExplained, Self::NoSlowdownSeen, Self::CannotTell];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::CauseFound => "cause_found",
            Self::PartlyExplained => "partly_explained",
            Self::NoSlowdownSeen => "no_slowdown_seen",
            Self::CannotTell => "cannot_tell",
        }
    }
}

impl Cause {
    pub const ALL: [Self; 7] = [
        Self::OthersOnHost,
        Self::OwnCpuLimit,
        Self::LimitInside,
        Self::MemoryWait,
        Self::CpuLimitAbove,
        Self::DiskWait,
        Self::HypervisorSteal,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::OthersOnHost => "others_on_host",
            Self::OwnCpuLimit => "own_cpu_limit",
            Self::LimitInside => "cpu_limit_inside_container",
            Self::MemoryWait => "memory_wait",
            Self::CpuLimitAbove => "cpu_limit_above_container",
            Self::DiskWait => "disk_wait",
            Self::HypervisorSteal => "hypervisor_steal",
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::OthersOnHost => "waiting for CPU because of others on the host",
            Self::OwnCpuLimit => "this container's own CPU limit",
            Self::LimitInside => "a CPU limit on a part of this container",
            Self::MemoryWait => "waiting for memory",
            Self::CpuLimitAbove => "a CPU limit set above this container",
            Self::DiskWait => "waiting for disk",
            Self::HypervisorSteal => "hypervisor steal",
        }
    }

    const fn meaning(self) -> &'static str {
        match self {
            Self::OthersOnHost => {
                "Work in this container was ready to run, but a CPU was busy with something \
                 outside it. That can be another container or the host's own work, even work the \
                 host does for this container's disk or network. It does not mean that this \
                 container got less than its share: the CPU weight below sets that share."
            }
            Self::OwnCpuLimit => {
                "The kernel paused this container because it used up its CPU limit. \
                 The pause itself comes from the limit, not from a full host. Work that others \
                 delayed earlier can still make it reach the limit."
            }
            Self::LimitInside => {
                "The kernel paused a group of programs inside this container because that group \
                 used up its own CPU limit. The rest of the container was not paused by it."
            }
            Self::MemoryWait => {
                "Work in this container was waiting for memory: the kernel had to free some first, \
                 or read back what it had dropped. A memory limit that is too low does this."
            }
            Self::CpuLimitAbove => {
                "The kernel paused this container because of a CPU limit on a group that \
                 contains it. That group may hold only this container or others too."
            }
            Self::DiskWait => {
                "Work in this container was waiting for disk. This does not say why the disk was \
                 slow. A low memory limit can cause it too, by making the kernel read files again. \
                 Threads that wait for new requests with io_uring are counted as well, \
                 so the lower size is all that the counted operations can prove."
            }
            Self::HypervisorSteal => {
                "The machine under this container is virtual and did not get all the CPU time it \
                 asked for. The cause can be other virtual machines or a cap on this one. The lost \
                 time is counted for the whole machine, as a sum over CPUs. The size here is an \
                 estimate: this container's part by its share of the CPU use, for each CPU that it \
                 kept busy. If two sizes are given, the higher one is for work on the CPU that lost \
                 the most."
            }
        }
    }
}

impl Unclear {
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::OwnThreadsCompeting => "own_threads_competing",
            Self::OutsideNotIdentified => "outside_not_identified",
            Self::WaitNotSplit => "wait_not_split",
            Self::MixedWithLimit => "mixed_with_limit",
            Self::OwnThreadsOrOthers => "own_threads_or_others",
            Self::LimitNotSized => "limit_not_sized",
            Self::AveragedOverCpus => "averaged_over_cpus",
            Self::OnlyPartMeasured => "only_part_measured",
            Self::OnlyProbeRan => "only_probe_ran",
            Self::IoWithoutDisk => "io_without_disk",
            Self::StealOnOneCpu => "steal_on_one_cpu",
            Self::ProbeDidNotRun => "probe_did_not_run",
            Self::WorkRateLow => "work_rate_low",
            Self::LoopWaited => "loop_waited",
            Self::WorkRateVaried => "work_rate_varied",
            Self::SignalsMissing => "signals_missing",
        }
    }

    /// For the first line.
    const fn title(self) -> &'static str {
        match self {
            Self::OwnThreadsCompeting => "its own threads waited for each other",
            Self::OwnThreadsOrOthers => {
                "its own threads waited for each other, maybe because others used the other CPUs"
            }
            Self::OutsideNotIdentified => "others or a CPU limit that is not visible from here",
            Self::LimitNotSized => "a CPU limit paused it, but it is not known for how long",
            Self::MixedWithLimit => "others may have added to the limit's pauses",
            Self::WaitNotSplit => "work waited for a CPU, from inside or outside",
            Self::AveragedOverCpus => "the low average over all CPUs may hide a longer wait on one",
            Self::OnlyPartMeasured => "it is not known if the whole container was measured",
            Self::OnlyProbeRan => "nothing but this probe ran",
            Self::IoWithoutDisk => {
                "work waited for I/O: a slow disk, or idle threads that use io_uring"
            }
            Self::StealOnOneCpu => "one CPU lost much time to steal, maybe while this ran there",
            Self::ProbeDidNotRun => "the probe itself did not run for a while",
            Self::LoopWaited => "the probe's own loop waited for a CPU",
            Self::WorkRateVaried => "the same work took much longer at some moments",
            Self::WorkRateLow => "the same work took longer than when the probe started",
            Self::SignalsMissing => "some numbers could not be read",
        }
    }

    const fn meaning(self) -> &'static str {
        match self {
            Self::OwnThreadsCompeting => {
                "Some of the CPU wait happened while this container was itself running on the same \
                 CPU, so its own threads waited for each other. Either it has more busy threads \
                 than CPUs, or others left it too few CPUs."
            }
            Self::OwnThreadsOrOthers => {
                "Threads of this container waited while another of its threads ran on the same CPU. \
                 It may have more busy threads than CPUs. But others used a good part of the CPUs \
                 and almost nothing was free, so they may have forced its threads together."
            }
            Self::OutsideNotIdentified => {
                "Something outside kept this container off a CPU, but the numbers do not show \
                 whether it was other work or a CPU limit that is not visible from here. Kernels \
                 before 6.6 do not show a limit that is set above the container."
            }
            Self::LimitNotSized => {
                "A CPU limit paused this container, but the kernel only gives the sum over all \
                 CPUs. So it is not known how much of the wait came from the limit."
            }
            Self::MixedWithLimit => {
                "Other work ran on some of the host's CPUs. It slowed this container only if the \
                 container needed the same CPUs, for example because it is tied to them. Such \
                 waits overlap with the limit's pauses, so this tool cannot tell."
            }
            Self::WaitNotSplit => {
                "There was CPU wait, but this kernel does not report whether it came from inside \
                 or outside the container."
            }
            Self::AveragedOverCpus => {
                "The kernel gives the average wait for CPU, disk or memory over all CPUs that this \
                 container used. The average is low, but one thread on one CPU may have waited up \
                 to this long."
            }
            Self::OnlyPartMeasured => {
                "The machine's whole cgroup tree is visible here, so the probe cannot know whether \
                 the cgroup named below is the whole container or only a part of it. What held the \
                 CPU can be another part of this same container, so others on the host and limits \
                 above are not blamed. For a full answer, give the container its own cgroup \
                 namespace: in Docker without --cgroupns=host, in Kubernetes without privileged."
            }
            Self::OnlyProbeRan => {
                "Only this probe ran in the container, so the wait is its own. It says nothing \
                 about an application. Measure again while the application works."
            }
            Self::IoWithoutDisk => {
                "The kernel counted this as waiting for I/O, but the counted disk operations do not \
                 show that the disk was the reason. It can be a slow disk, I/O that is not counted \
                 here, or threads that only wait for new requests with io_uring."
            }
            Self::StealOnOneCpu => {
                "The hypervisor took much time from one CPU of this machine. For the average CPU \
                 it was little. Work of this container that ran on that CPU may have lost up to \
                 this long, but it is not known if it ran there."
            }
            Self::ProbeDidNotRun => {
                "For this long the probe neither ran, slept nor waited for a CPU. The container \
                 may have been frozen, or the machine suspended. If two sizes are given, a CPU \
                 limit above the container may explain the difference."
            }
            Self::LoopWaited => {
                "The probe's own small work loop had to wait for a CPU. Work outside this container \
                 can be the reason, or its own threads if its CPU pressure could not be read in \
                 full. Whether other work here was delayed as well is not known."
            }
            Self::WorkRateVaried => {
                "The same small piece of work took much longer at some moments, with no recorded \
                 wait. Unreported steal, a shared CPU core or a changing clock speed can all do \
                 this, and they look the same from here."
            }
            Self::WorkRateLow => {
                "The same small piece of work took longer in the whole window than when the probe \
                 sized it at the start. Unreported steal, a shared CPU core or a lower clock speed \
                 can all do this."
            }
            Self::SignalsMissing => {
                "Some numbers could not be read (listed below), so other causes cannot be ruled \
                 out."
            }
        }
    }
}

fn seconds(d: Duration) -> String {
    let d = d.as_secs_f64();
    if d < 1.0 {
        format!("{d:.2}")
    } else {
        format!("{d:.1}")
    }
}

/// A size in words, or `None` when it is not known.
fn size(r: Range) -> Option<String> {
    let (low, high) = (seconds(r.at_least), seconds(r.at_most));
    if r.at_most.is_zero() {
        None
    } else if low == high {
        Some(format!("{high} s"))
    } else if r.at_least.is_zero() {
        Some(format!("up to {high} s"))
    } else {
        Some(format!("{low} to {high} s"))
    }
}

/// Every cause and every doubt in one list, largest first.
fn findings(r: &Report) -> Vec<(String, Range)> {
    let causes = r.causes.iter().map(|f| (f.what.title().to_owned(), f.size));
    let unclear = r.unclear.iter().map(|f| (format!("not clear: {}", f.what.title()), f.size));
    let mut all: Vec<_> = causes.chain(unclear).collect();
    all.sort_by_key(|(_, size)| std::cmp::Reverse(size.at_most));
    all
}

/// Facts a reader needs in order not to read too much into the numbers.
fn notes(r: &Report) -> Vec<String> {
    let n = &r.numbers;
    let mut notes = Vec::new();
    let limit_reported = r.causes.iter().any(|f| f.what == Cause::OwnCpuLimit)
        || r.unclear.iter().any(|f| f.what == Unclear::LimitNotSized);
    if let Some(t) = n.throttle.as_ref().ok().filter(|t| t.throttled_periods > 0) {
        if !limit_reported {
            notes.push(format!(
                "The CPU limit paused this container in {} of {} periods, but too briefly to \
                 matter in this window.",
                t.throttled_periods, t.periods
            ));
        }
    }
    // When only the probe ran, a pause was not judged.
    let sized = |cause| {
        n.only_the_probe_ran()
            || r.causes.iter().any(|f| f.what == cause)
            || r.unclear.iter().any(|f| f.what == Unclear::LimitNotSized)
    };
    let shown = |paused: &Duration| *paused >= Duration::from_millis(5);
    let above = n.throttled_above.as_ref().ok().filter(|_| n.scope == Scope::Container);
    if let Some(paused) = above.filter(|p| shown(p) && !sized(Cause::CpuLimitAbove)) {
        notes.push(format!(
            "A CPU limit above this container paused it for {} s (sum over CPUs), too briefly to \
             matter in this window.",
            seconds(*paused)
        ));
    }
    let inside = n.inside.as_ref().ok().map(|p| p.sum);
    if let Some(paused) = inside.filter(|p| shown(p) && !sized(Cause::LimitInside)) {
        notes.push(format!(
            "A CPU limit inside this container paused a part of it for {} s (sum over CPUs), too \
             briefly to matter in this window.",
            seconds(paused)
        ));
    }
    if let Ok(host) = &n.host {
        if !host.steal_ever_reported {
            notes.push(
                "Steal is 0 and has been 0 since the machine started. That can mean there was \
                 none, or that this machine does not report it. It is not proof that nobody else \
                 used the physical CPU."
                    .into(),
            );
        } else if !host.steal.is_zero()
            && !r.causes.iter().any(|f| f.what == Cause::HypervisorSteal)
            && !r.unclear.iter().any(|f| f.what == Unclear::StealOnOneCpu)
        {
            notes.push(
                "Steal was reported for this machine, but this container's part of it is too \
                 small to matter."
                    .into(),
            );
        }
    }
    if n.throttled_above.is_err() {
        notes.push("A CPU limit set above this container would not be visible here.".into());
    }
    if n.only_the_probe_ran() {
        notes.push(
            "Almost only this probe ran in the window, so there was little work that could have \
             been slowed."
                .into(),
        );
    }
    if let Some(unit) = n.probe_loop.as_ref().ok().and_then(|l| l.unit) {
        if unit.count < UNITS_NEEDED {
            notes.push(format!(
                "Only {} units of the probe's loop could be timed, too few to compare its speed.",
                unit.count
            ));
        }
    }
    let rate_reported =
        r.unclear.iter().any(|f| matches!(f.what, Unclear::WorkRateVaried | Unclear::WorkRateLow));
    if !rate_reported && (n.work_rate_varied() || n.work_rate_low()) {
        notes.push("The probe's own work also ran more slowly at times.".into());
    }
    if matches!(r.verdict, Verdict::NoSlowdownSeen | Verdict::CannotTell) {
        notes.push(
            "Network, databases, locks and slow code are not measured. Any of them can make an \
             application slow without a trace here."
                .into(),
        );
    }
    notes
}

type Row = (&'static str, &'static str, Reading<Value>);

/// Every value as (JSON name, label, reading in its own unit).
fn rows(n: &Numbers) -> Vec<Row> {
    let mut rows = own_rows(n);
    rows.extend(host_rows(n));
    rows.extend(loop_rows(n));
    rows
}

/// One field of a reading as a value.
fn field<T>(r: &Reading<T>, value: impl Fn(&T) -> Value) -> Reading<Value> {
    r.as_ref().map(value).map_err(Clone::clone)
}

fn own_rows(n: &Numbers) -> Vec<Row> {
    let time = |r: &Reading<Duration>| field(r, |d| Value::Seconds(*d));
    let full =
        n.cpu_pressure.clone().and_then(|p| p.full.map(Value::Seconds).ok_or_else(no_full_line));
    vec![
        ("cpu_used_seconds", "CPU time used by this container", time(&n.used)),
        ("cpu_limit_cores", "CPU limit on this container", field(&n.limit, |l| Value::Limit(*l))),
        (
            "cpu_weight",
            "CPU weight (its share of a full host)",
            field(&n.weight, |w| Value::Weight(*w)),
        ),
        (
            "own_limit_paused_seconds",
            "Paused by its own limit, sum over CPUs",
            field(&n.throttle, |t| Value::Seconds(t.time)),
        ),
        (
            "own_limit_paused_periods",
            "Limit periods with a pause",
            field(&n.throttle, |t| Value::Count(t.throttled_periods)),
        ),
        (
            "own_limit_periods",
            "Limit periods in total",
            field(&n.throttle, |t| Value::Count(t.periods)),
        ),
        (
            "limit_inside_paused_seconds",
            "Paused by limits inside, sum over CPUs",
            field(&n.inside, |p| Value::Seconds(p.sum)),
        ),
        (
            "limit_above_paused_seconds",
            "Paused by a limit above, sum over CPUs",
            time(&n.throttled_above),
        ),
        (
            "cpu_wait_seconds",
            "Work waited for a CPU (average of CPUs)",
            field(&n.cpu_pressure, |p| Value::Seconds(p.some)),
        ),
        ("cpu_wait_not_running_seconds", "Same, and none of it ran on that CPU", full),
        (
            "cpu_wait_outside_seconds",
            "At least this much not by a known limit",
            field(&n.outside_wait, |w| Value::Seconds(w.at_least)),
        ),
        (
            "io_wait_seconds",
            "Work waited for I/O (average of CPUs)",
            field(&n.io_pressure, |p| Value::Seconds(p.some)),
        ),
        ("disk_operations", "Disk operations", field(&n.disk_operations, |o| Value::Count(*o))),
        (
            "memory_wait_seconds",
            "Work waited for memory (average of CPUs)",
            field(&n.memory_pressure, |p| Value::Seconds(p.some)),
        ),
    ]
}

fn host_rows(n: &Numbers) -> Vec<Row> {
    let host = |value: fn(&HostDelta) -> Value| field(&n.host, value);
    vec![
        ("host_cpus", "Host CPUs this container may use", host(|h| Value::Count(h.cpus.into()))),
        (
            "host_others_used_seconds",
            "CPU time on them outside this container",
            field(&n.others, |d| Value::Seconds(*d)),
        ),
        ("host_irq_seconds", "Interrupt work on them", host(|h| Value::Seconds(h.irq))),
        ("host_idle_seconds", "Idle time on them", host(|h| Value::Seconds(h.idle))),
        ("host_steal_seconds", "Steal on them, sum over CPUs", host(|h| Value::Seconds(h.steal))),
    ]
}

fn loop_rows(n: &Numbers) -> Vec<Row> {
    let work = |value: fn(&Loop) -> Value| field(&n.probe_loop, value);
    let unit = |value: fn(&UnitTime) -> Duration| {
        n.probe_loop.clone().and_then(|l| {
            let unit = l.unit.as_ref().map(value).map(Value::Short);
            unit.ok_or(Missing::Skipped(
                "nothing was timed: always interrupted, or left out under a very small CPU limit",
            ))
        })
    };
    vec![
        ("loop_on_cpu_seconds", "Probe loop: ran", work(|l| Value::Seconds(l.on_cpu))),
        (
            "loop_waited_seconds",
            "Probe loop: waited for a CPU",
            work(|l| Value::Seconds(l.waiting)),
        ),
        (
            "loop_gap_seconds",
            "Probe loop: not running for no known reason",
            field(&n.probe_gap, |gap| Value::Seconds(gap.at_least)),
        ),
        ("loop_unit_best_seconds", "Probe loop: best time for one unit", unit(|u| u.best)),
        ("loop_unit_p90_seconds", "Probe loop: 90th percentile", unit(|u| u.p90)),
    ]
}

#[derive(Debug, Clone, Copy)]
enum Value {
    Seconds(Duration),
    Short(Duration),
    Count(u64),
    /// `None` is "no limit".
    Limit(Option<Limit>),
    Weight(Weight),
}

impl Value {
    /// The bare number, or `None` for "no limit".
    fn number(self) -> Option<String> {
        match self {
            Self::Seconds(d) | Self::Short(d) => Some(format!("{:.6}", d.as_secs_f64())),
            Self::Count(n) => Some(n.to_string()),
            Self::Weight(w) => Some(w.value.to_string()),
            Self::Limit(l) => l.map(|l| format!("{:.3}", share(l.quota, l.period))),
        }
    }

    fn text(self, window: Duration) -> String {
        match self {
            Self::Seconds(d) => {
                format!("{:.2} s ({:.1}% of the window)", d.as_secs_f64(), 100.0 * share(d, window))
            }
            Self::Short(d) => format!("{:.2} ms", d.as_secs_f64() * 1_000.0),
            Self::Count(n) => n.to_string(),
            Self::Weight(w) => format!("{} (default {})", w.value, w.default),
            Self::Limit(None) => "none".into(),
            Self::Limit(Some(l)) => format!("{:.3} cores", share(l.quota, l.period)),
        }
    }
}

/// Plain-language report.
#[must_use]
pub fn text(r: &Report) -> String {
    let window = seconds(r.numbers.window);
    let sized = |title: &str, range| {
        size(range).map_or_else(|| title.to_owned(), |s| format!("{title} ({s} of {window} s)"))
    };
    let all: Vec<_> = findings(r).iter().map(|(title, range)| sized(title, *range)).collect();
    let headline = match r.verdict {
        Verdict::CauseFound => all.join("; and "),
        Verdict::PartlyExplained => format!("only partly explained. {}", all.join("; and ")),
        Verdict::NoSlowdownSeen => "no slowdown seen in the signals this container can read".into(),
        Verdict::CannotTell => {
            let why: Vec<_> = r.unclear.iter().map(|f| sized(f.what.title(), f.size)).collect();
            format!("cannot tell. {}", why.join("; and "))
        }
    };
    let mut lines = vec![format!("VERDICT: {headline}"), String::new()];
    let detail = |range| size(range).map_or_default(|s| format!(" Size: {s} of {window} s."));
    for f in &r.causes {
        lines.push(format!("- {}{}", f.what.meaning(), detail(f.size)));
    }
    for f in &r.unclear {
        lines.push(format!("- Not clear: {}{}", f.what.meaning(), detail(f.size)));
    }
    lines.extend(notes(r).iter().map(|n| format!("- Note: {n}")));
    lines.push(String::new());
    lines.push(format!("Measured: {}", measured(&r.numbers.scope)));
    lines.push(format!("Numbers for a window of {:.1} s:", r.numbers.window.as_secs_f64()));
    for (_, label, value) in rows(&r.numbers) {
        let value = match value {
            Ok(v) => v.text(r.numbers.window),
            Err(why) => format!("not available: {why}"),
        };
        lines.push(format!("  {label:<42} {value}"));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn measured(scope: &Scope) -> String {
    match scope {
        Scope::Container => "the whole container".into(),
        Scope::Part(path) => format!("the cgroup {path}; not known if that is the whole container"),
    }
}

/// One JSON object. Missing numbers are `null`, with the reason under `missing`. A size that is not
/// known is `null` too.
#[must_use]
pub fn json(r: &Report) -> String {
    let list = |items: Vec<String>| {
        format!("[{}]", items.iter().map(|i| quote(i)).collect::<Vec<_>>().join(","))
    };
    let sizes = r.causes.iter().map(|f| (f.what.id(), f.size));
    let sizes = sizes.chain(r.unclear.iter().map(|f| (f.what.id(), f.size)));
    let sizes: Vec<_> = sizes
        .map(|(id, s)| {
            if s.at_most.is_zero() {
                return format!("{}:null", quote(id));
            }
            let (low, high) = (s.at_least.as_secs_f64(), s.at_most.as_secs_f64());
            format!("{}:[{low:.3},{high:.3}]", quote(id))
        })
        .collect();
    let mut numbers = Vec::new();
    let mut missing = Vec::new();
    for (name, _, value) in rows(&r.numbers) {
        let number = match value {
            Ok(v) => v.number(),
            Err(why) => {
                missing.push(format!("{}:{}", quote(name), quote(&why.to_string())));
                None
            }
        };
        numbers.push(format!("{}:{}", quote(name), number.as_deref().unwrap_or("null")));
    }
    format!(
        "{{\"verdict\":{},\"causes\":{},\"unclear\":{},\"sizes_seconds\":{{{}}},\
         \"measured\":{},\"window_seconds\":{:.3},\
         \"numbers\":{{{}}},\"missing\":{{{}}},\"notes\":{}}}\n",
        quote(r.verdict.id()),
        list(r.causes.iter().map(|c| c.what.id().into()).collect()),
        list(r.unclear.iter().map(|u| u.what.id().into()).collect()),
        sizes.join(","),
        quote(&measured(&r.numbers.scope)),
        r.numbers.window.as_secs_f64(),
        numbers.join(","),
        missing.join(","),
        list(notes(r)),
    )
}

/// Prometheus text format. Missing numbers are left out.
#[must_use]
pub fn metrics(r: &Report) -> String {
    let mut out = String::from(
        "# HELP slowdown_probe_verdict The verdict for the last window.\n\
         # TYPE slowdown_probe_verdict gauge\n",
    );
    for v in Verdict::ALL {
        let on = u8::from(v == r.verdict);
        push(&mut out, format_args!("slowdown_probe_verdict{{verdict=\"{}\"}} {on}\n", v.id()));
    }
    out.push_str(
        "# HELP slowdown_probe_cause 1 when the numbers show this cause. 0 does not rule it out.\n\
         # TYPE slowdown_probe_cause gauge\n",
    );
    for c in Cause::ALL {
        let on = u8::from(r.causes.iter().any(|f| f.what == c));
        push(&mut out, format_args!("slowdown_probe_cause{{cause=\"{}\"}} {on}\n", c.id()));
    }
    for (name, label, value) in rows(&r.numbers) {
        if let Some(number) = value.ok().and_then(Value::number) {
            push(
                &mut out,
                format_args!(
                    "# HELP slowdown_probe_{name} {label} (last window).\n\
                     # TYPE slowdown_probe_{name} gauge\nslowdown_probe_{name} {number}\n"
                ),
            );
        }
    }
    out
}

fn push(out: &mut String, text: std::fmt::Arguments<'_>) {
    // Writing to a String cannot fail.
    out.write_fmt(text).unwrap_or_default();
}

fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => push(&mut out, format_args!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(quote("a\"b\\c\nd"), r#""a\"b\\c\u000ad""#);
    }
}
