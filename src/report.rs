//! The report as text for people, JSON for programs and metrics for Prometheus.

use std::fmt::Write as _;
use std::time::Duration;

use crate::classify::{matters, no_full_line, share, Cause, Numbers, Report, Unclear, Verdict};
use crate::sample::{Limit, Missing, Reading};

impl Verdict {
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
                 outside it. That can be another container or the host's own work; this tool \
                 cannot say which."
            }
            Self::OwnCpuLimit => {
                "The kernel paused this container because it used up its CPU limit. \
                 A neighbour does not cause this."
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
                 slow. A low memory limit can cause it too, by making the kernel read files again."
            }
            Self::HypervisorSteal => {
                "The machine under this container is virtual and did not get all the CPU time it \
                 asked for. The cause can be other virtual machines or a cap on this one. The lost \
                 time is counted for the whole machine, so it may have hit other work on it."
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
            Self::ProbeDidNotRun => "probe_did_not_run",
            Self::WorkRateLow => "work_rate_low",
            Self::LoopWaited => "loop_waited",
            Self::WorkRateVaried => "work_rate_varied",
            Self::SignalsMissing => "signals_missing",
        }
    }

    const fn meaning(self) -> &'static str {
        match self {
            Self::OwnThreadsCompeting => {
                "Some of the CPU wait happened while this container was itself running on the same \
                 CPU, so its own threads waited for each other. Either it has more busy threads \
                 than CPUs, or others left it too few CPUs."
            }
            Self::OutsideNotIdentified => {
                "Something outside kept this container off a CPU, but the numbers do not show \
                 whether it was other work or a CPU limit that is not visible from here."
            }
            Self::MixedWithLimit => {
                "The host's CPUs were also busy with other work. Waits because of that overlap \
                 with the limit's pauses, so this tool cannot say if others slowed the container \
                 as well."
            }
            Self::WaitNotSplit => {
                "There was CPU wait, but this kernel does not report whether it came from inside \
                 or outside the container."
            }
            Self::LoopWaited => {
                "The probe's own small work loop had to wait for a CPU, but the container's \
                 pressure numbers do not show a matching wait."
            }
            Self::WorkRateVaried => {
                "The same small piece of work took much longer at some moments, with no recorded \
                 wait. Unreported steal, a shared CPU core or a changing clock speed can all do \
                 this, and they look the same from here."
            }
            Self::OwnThreadsOrOthers
            | Self::LimitNotSized
            | Self::AveragedOverCpus
            | Self::OnlyPartMeasured
            | Self::OnlyProbeRan
            | Self::IoWithoutDisk
            | Self::ProbeDidNotRun
            | Self::WorkRateLow => "",
            Self::SignalsMissing => {
                "Some numbers could not be read (listed below), so other causes cannot be ruled \
                 out."
            }
        }
    }
}

/// How much of the window a cause covers, in words.
fn size(cause: Cause, n: &Numbers) -> Option<String> {
    let window = n.window.as_secs_f64();
    let seconds = |d: Duration| format!("{:.2} s of the {window:.1} s", d.as_secs_f64());
    match cause {
        Cause::OthersOnHost => {
            let direct = n.outside_wait.as_ref().ok().filter(|w| matters(**w, n));
            let others = n.others.as_ref().ok();
            direct.map(|w| format!("At least {}.", seconds(*w))).or_else(|| {
                others.map(|o| {
                    format!(
                        "Its threads queued while others used {:.2} s of CPU time and no CPU was \
                         free, so the exact share is not known.",
                        o.as_secs_f64()
                    )
                })
            })
        }
        Cause::OwnCpuLimit => n.throttle.as_ref().ok().map(|t| {
            format!("It was paused in {} of {} limit periods.", t.throttled_periods, t.periods)
        }),
        Cause::LimitInside | Cause::MemoryWait => None,
        Cause::CpuLimitAbove => n
            .throttled_above
            .as_ref()
            .ok()
            .map(|d| format!("Paused for {:.2} s, added up over all CPUs.", d.as_secs_f64())),
        Cause::DiskWait => {
            n.io_pressure.as_ref().ok().map(|p| format!("About {}.", seconds(p.some)))
        }
        Cause::HypervisorSteal => n
            .host
            .as_ref()
            .ok()
            .map(|h| format!("{:.2} s, added up over {} CPUs.", h.steal.as_secs_f64(), h.cpus)),
    }
}

fn own_queue(n: &Numbers) -> Option<Duration> {
    let p = n.cpu_pressure.as_ref().ok()?;
    Some(p.some.saturating_sub(p.full?))
}

/// Facts a reader needs in order not to read too much into the numbers.
fn notes(r: &Report) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if let Ok(host) = &r.numbers.host {
        if !host.steal_ever_reported {
            notes.push(
                "Steal is 0 and has been 0 since the machine started. That can mean there was \
                 none, or that this machine does not report it. It is not proof that nobody else \
                 used the physical CPU.",
            );
        }
    }
    if r.numbers.throttled_above.is_err() {
        notes.push("A CPU limit set above this container would not be visible here.");
    }
    if r.verdict == Verdict::NoSlowdownSeen {
        notes.push(
            "This covers CPU and disk only. Network, databases, locks and slow code are not \
             measured.",
        );
    }
    notes
}

/// Every value as (JSON name, label, reading in its own unit).
fn rows(n: &Numbers) -> Vec<(&'static str, &'static str, Reading<Value>)> {
    let seconds = |r: &Reading<Duration>| r.clone().map(Value::Seconds);
    let throttle = n.throttle.as_ref().map_err(Clone::clone);
    let host = n.host.as_ref().map_err(Clone::clone);
    let work = n.probe_loop.as_ref().map_err(Clone::clone);
    let unit = n.probe_loop.as_ref().map_err(Clone::clone).and_then(|l| {
        l.unit.ok_or(Missing::Implausible("no unit of work could be timed without an interruption"))
    });
    let cpu = n.cpu_pressure.as_ref().map_err(Clone::clone);
    let full = cpu.clone().and_then(|p| p.full.map(Value::Seconds).ok_or_else(no_full_line));
    vec![
        ("cpu_used_seconds", "CPU time used by this container", seconds(&n.used)),
        ("cpu_limit_cores", "CPU limit on this container", n.limit.clone().map(Value::Limit)),
        (
            "own_limit_paused_seconds",
            "Paused by its own limit, summed over CPUs",
            throttle.clone().map(|t| Value::Seconds(t.time)),
        ),
        (
            "own_limit_paused_periods",
            "Limit periods with a pause",
            throttle.clone().map(|t| Value::Count(t.throttled_periods)),
        ),
        ("own_limit_periods", "Limit periods in total", throttle.map(|t| Value::Count(t.periods))),
        (
            "limit_above_paused_seconds",
            "Paused by a limit above, summed over CPUs",
            seconds(&n.throttled_above),
        ),
        (
            "cpu_wait_seconds",
            "Some work waited for a CPU",
            cpu.clone().map(|p| Value::Seconds(p.some)),
        ),
        ("cpu_wait_not_running_seconds", "Work waited, none of it ran on that CPU", full),
        ("cpu_wait_outside_seconds", "The same, less all limit pauses", seconds(&n.outside_wait)),
        (
            "disk_wait_seconds",
            "Some work waited for disk",
            n.io_pressure.clone().map(|p| Value::Seconds(p.some)),
        ),
        (
            "host_cpus",
            "Host CPUs this container may use",
            host.clone().map(|h| Value::Count(h.cpus.into())),
        ),
        ("host_others_used_seconds", "CPU time used by others on them", seconds(&n.others)),
        ("host_idle_seconds", "Idle time on them", host.clone().map(|h| Value::Seconds(h.idle))),
        ("host_steal_seconds", "Steal on them, as reported", host.map(|h| Value::Seconds(h.steal))),
        ("loop_on_cpu_seconds", "Probe loop: ran", work.clone().map(|l| Value::Seconds(l.on_cpu))),
        (
            "loop_waited_seconds",
            "Probe loop: waited for a CPU",
            work.map(|l| Value::Seconds(l.waiting)),
        ),
        (
            "loop_unit_best_seconds",
            "Probe loop: best time for one unit",
            unit.clone().map(|u| Value::Short(u.best)),
        ),
        ("loop_unit_p90_seconds", "Probe loop: 90th percentile", unit.map(|u| Value::Short(u.p90))),
    ]
}

#[derive(Debug, Clone, Copy)]
enum Value {
    Seconds(Duration),
    Short(Duration),
    Count(u64),
    /// `None` is "no limit".
    Limit(Option<Limit>),
}

impl Value {
    /// The bare number, or `None` for "no limit".
    fn number(self) -> Option<String> {
        match self {
            Self::Seconds(d) | Self::Short(d) => Some(format!("{:.6}", d.as_secs_f64())),
            Self::Count(n) => Some(n.to_string()),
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
            Self::Limit(None) => "none".into(),
            Self::Limit(Some(l)) => format!("{:.3} cores", share(l.quota, l.period)),
        }
    }
}

/// Plain-language report.
#[must_use]
pub fn text(r: &Report) -> String {
    let mut headline = match r.verdict {
        Verdict::CauseFound | Verdict::PartlyExplained => {
            r.causes.iter().map(|c| c.what.title()).collect::<Vec<_>>().join("; and ")
        }
        Verdict::NoSlowdownSeen => "no slowdown seen in the signals this container can read".into(),
        Verdict::CannotTell => "cannot tell".into(),
    };
    if r.verdict == Verdict::CauseFound {
        for u in &r.unclear {
            headline.push_str(match u.what {
                Unclear::OwnThreadsCompeting => "; its own threads also waited for each other",
                Unclear::MixedWithLimit => "; others on the host may have added to it",
                _ => "",
            });
        }
    }
    let mut lines = vec![format!("VERDICT: {headline}"), String::new()];
    for c in r.causes.iter().map(|c| c.what) {
        let size = size(c, &r.numbers).map_or_default(|s| format!(" {s}"));
        lines.push(format!("- {}{size}", c.meaning()));
    }
    for u in r.unclear.iter().map(|u| u.what) {
        let size = own_queue(&r.numbers)
            .filter(|_| u == Unclear::OwnThreadsCompeting)
            .map_or_default(|d| {
                format!(
                    " About {:.2} s of the {:.1} s.",
                    d.as_secs_f64(),
                    r.numbers.window.as_secs_f64()
                )
            });
        lines.push(format!("- Not clear: {}{size}", u.meaning()));
    }
    lines.extend(notes(r).iter().map(|n| format!("- Note: {n}")));
    lines.push(String::new());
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

/// One JSON object. Missing numbers are `null`, with the reason under `missing`.
#[must_use]
pub fn json(r: &Report) -> String {
    let list = |items: Vec<&str>| {
        format!("[{}]", items.into_iter().map(quote).collect::<Vec<_>>().join(","))
    };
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
        "{{\"verdict\":{},\"causes\":{},\"unclear\":{},\"window_seconds\":{:.3},\
         \"numbers\":{{{}}},\"missing\":{{{}}},\"notes\":{}}}\n",
        quote(r.verdict.id()),
        list(r.causes.iter().map(|c| c.what.id()).collect()),
        list(r.unclear.iter().map(|u| u.what.id()).collect()),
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
    for v in [Verdict::CauseFound, Verdict::NoSlowdownSeen, Verdict::CannotTell] {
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
