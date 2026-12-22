//! The classifier against hand-made windows. Each test states a situation and the honest answer.

use std::collections::BTreeMap;
use std::time::Duration;

use slowdown_probe::classify::{classify, Cause, Report, Unclear, Verdict};
use slowdown_probe::report::{json, text};
use slowdown_probe::sample::{
    CpuTime, Limit, Loop, Missing, Pressure, Reading, Sample, Scope, Throttle, UnitTime, Weight,
};

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A 10 s window. Fields are the change over the window, in milliseconds.
#[derive(Clone, Copy)]
struct Window {
    cpus: u32,
    /// Including the 200 ms of the probe's loop.
    used: u64,
    others: u64,
    irq: u64,
    steal: u64,
    steal_before: u64,
    throttled: u64,
    paused_periods: u64,
    throttled_inside: u64,
    throttled_any_level: Option<u64>,
    cpu_some: u64,
    cpu_full: Option<u64>,
    io_some: u64,
    disk_operations: u64,
    memory_some: u64,
    loop_wait: u64,
    loop_slept: u64,
    loop_units: u32,
    loop_best_us: u64,
    loop_p90_us: u64,
}

const HALF_A_CORE: Limit = Limit { quota: ms(50), period: ms(100) };

const QUIET: Window = Window {
    cpus: 2,
    used: 300,
    others: 200,
    irq: 0,
    steal: 0,
    steal_before: 0,
    throttled: 0,
    paused_periods: 0,
    throttled_inside: 0,
    throttled_any_level: Some(0),
    cpu_some: 10,
    cpu_full: Some(8),
    io_some: 0,
    disk_operations: 0,
    memory_some: 0,
    loop_wait: 2,
    loop_slept: 9_790,
    loop_units: 40,
    loop_best_us: 5_000,
    loop_p90_us: 5_100,
};

/// Busy with a neighbour on two full CPUs. No limit anywhere.
const NEIGHBOUR: Window =
    Window { used: 5_000, others: 15_000, cpu_some: 4_900, cpu_full: Some(4_900), ..QUIET };

/// One busy thread with a limit of half a core and nobody else.
const LIMITED: Window = Window {
    used: 5_000,
    throttled: 5_000,
    paused_periods: 100,
    throttled_any_level: Some(5_000),
    cpu_some: 5_000,
    cpu_full: Some(5_000),
    ..QUIET
};

fn no_field() -> Missing {
    Missing::NoField { path: "cpu.stat.local".into(), field: "throttled_usec" }
}

impl Window {
    fn sample(&self, end: bool) -> Sample {
        // Counters start well above zero, as they do on a real machine.
        let start = ms(500_000);
        let add = |n: u64| if end { ms(n) } else { Duration::ZERO };
        let count = |n: u64| if end { n } else { 0 };
        let at = |n: u64| start + add(n);
        let busy = self.used + self.others;
        let idle = u64::from(self.cpus) * 10_000 - busy - self.irq - self.steal;
        let cpu = CpuTime {
            busy: start + add(busy) / self.cpus,
            irq: start + add(self.irq) / self.cpus,
            idle: start + add(idle) / self.cpus,
            steal: (ms(self.steal_before) + add(self.steal)) / self.cpus,
        };
        let pressure =
            |some, full: Option<u64>| Ok(Pressure { some: at(some), full: full.map(at) });
        let inside = Throttle {
            periods: count(100),
            throttled_periods: count(self.throttled_inside.div_ceil(100)),
            time: at(self.throttled_inside),
        };
        Sample {
            at: ms(1_000) + add(10_000),
            scope: Scope::Container,
            // CPU numbers need not start at 0 or follow each other.
            host: Ok((0..self.cpus).map(|i| (i * 3, cpu)).collect()),
            used: Ok(at(self.used)),
            limit: Ok(Some(HALF_A_CORE)),
            weight: Ok(Weight { value: 50, default: 100 }),
            throttle: Ok(Throttle {
                periods: 50 + count(100),
                throttled_periods: 7 + count(self.paused_periods),
                time: at(self.throttled),
            }),
            throttle_inside: Ok(BTreeMap::from([("app".into(), (inside, ms(100)))])),
            throttled_any_level: self.throttled_any_level.map(at).ok_or_else(no_field),
            cpu_pressure: pressure(self.cpu_some, self.cpu_full),
            io_pressure: pressure(self.io_some, Some(self.io_some)),
            memory_pressure: pressure(self.memory_some, Some(self.memory_some)),
            disk_operations: Ok(900 + count(self.disk_operations)),
            probe_loop: Ok(Loop {
                on_cpu: add(200),
                waiting: add(self.loop_wait),
                slept: add(self.loop_slept),
                unit: Some(UnitTime {
                    count: self.loop_units,
                    planned: ms(5),
                    best: Duration::from_micros(self.loop_best_us),
                    p90: Duration::from_micros(self.loop_p90_us),
                }),
            }),
        }
    }

    fn samples(&self) -> (Sample, Sample) {
        (self.sample(false), self.sample(true))
    }

    fn report(&self) -> Report {
        let (before, after) = self.samples();
        classify(&before, &after)
    }

    /// The report after changing something in both samples.
    fn report_with(&self, change: impl Fn(&mut Sample)) -> Report {
        let (mut before, mut after) = self.samples();
        change(&mut before);
        change(&mut after);
        classify(&before, &after)
    }
}

fn causes(r: &Report) -> Vec<Cause> {
    r.causes.iter().map(|f| f.what).collect()
}

fn unclear(r: &Report) -> Vec<Unclear> {
    r.unclear.iter().map(|f| f.what).collect()
}

/// The most that is claimed for a reason of doubt, in milliseconds.
fn doubt(r: &Report, what: Unclear) -> u128 {
    r.unclear.iter().find(|f| f.what == what).map_or(0, |f| f.size.at_most.as_millis())
}

#[test]
fn quiet_container_shows_no_slowdown() {
    let r = QUIET.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
    assert!(r.causes.is_empty() && r.unclear.is_empty(), "{r:?}");
}

#[test]
fn neighbour_on_the_same_cpus_is_others_on_host() {
    let r = NEIGHBOUR.report();
    assert_eq!(causes(&r), [Cause::OthersOnHost], "{r:?}");
    assert_eq!(r.verdict, Verdict::CauseFound);
}

#[test]
fn own_limit_alone_is_not_blamed_on_a_neighbour() {
    // Throttled time also shows up as CPU pressure. That is the main trap.
    let r = LIMITED.report();
    assert_eq!(causes(&r), [Cause::OwnCpuLimit], "{r:?}");
}

#[test]
fn limit_and_neighbour_together_are_both_reported() {
    let r = Window {
        used: 2_500,
        others: 17_000,
        throttled: 4_000,
        paused_periods: 40,
        throttled_any_level: Some(4_000),
        cpu_some: 7_000,
        cpu_full: Some(7_000),
        ..QUIET
    }
    .report();
    assert_eq!(causes(&r), [Cause::OthersOnHost, Cause::OwnCpuLimit], "{r:?}");
}

#[test]
fn limit_set_above_the_container_is_not_a_neighbour() {
    let r = Window {
        used: 5_000,
        others: 15_000,
        throttled_any_level: Some(5_000),
        cpu_some: 5_000,
        cpu_full: Some(5_000),
        ..QUIET
    }
    .report();
    assert_eq!(causes(&r), [Cause::CpuLimitAbove], "{r:?}");
}

#[test]
fn hidden_limit_on_an_older_kernel_cannot_be_told_from_a_neighbour() {
    // Same window, but no cpu.stat.local, and the host still had free CPU.
    let r = Window {
        used: 5_000,
        others: 3_000,
        throttled_any_level: None,
        cpu_some: 5_000,
        cpu_full: Some(5_000),
        ..QUIET
    }
    .report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert!(unclear(&r).contains(&Unclear::OutsideNotIdentified));
}

#[test]
fn outside_wait_that_others_cannot_explain_is_unclear() {
    // Nobody else used the CPUs, so "others" would contradict the host's own numbers.
    let r = Window { used: 5_000, others: 100, cpu_some: 5_000, cpu_full: Some(5_000), ..QUIET }
        .report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OutsideNotIdentified]);
}

#[test]
fn own_threads_competing_are_not_blamed_on_the_host() {
    let r =
        Window { used: 19_800, others: 100, cpu_some: 9_900, cpu_full: Some(60), ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OwnThreadsCompeting]);
}

#[test]
fn a_neighbour_on_the_other_cpu_is_a_possible_reason_not_a_cause() {
    // From a real run: the kernel put both of our threads on one CPU and the neighbour on the
    // other. No number proves that the neighbour forced this, so it is only named as possible.
    let w = Window { used: 10_000, others: 9_900, cpu_some: 9_990, cpu_full: Some(0), ..QUIET };
    let r = w.report();
    assert_eq!(causes(&r), [], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OwnThreadsOrOthers]);
}

#[test]
fn a_neighbour_is_not_blamed_for_queues_while_a_cpu_was_free() {
    let r = Window { used: 10_000, others: 5_000, cpu_some: 5_000, cpu_full: Some(0), ..QUIET }
        .report();
    assert_eq!(r.causes.len(), 0, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OwnThreadsCompeting]);
}

#[test]
fn limit_that_may_hide_a_neighbour_says_so() {
    // From a real run with both. The pauses add up over two CPUs to more than the wait.
    let both = Window {
        used: 5_020,
        others: 14_980,
        throttled: 9_990,
        paused_periods: 100,
        throttled_any_level: Some(9_990),
        cpu_some: 7_750,
        cpu_full: Some(7_700),
        ..QUIET
    };
    let r = both.report();
    assert_eq!(causes(&r), [Cause::OwnCpuLimit], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::MixedWithLimit]);

    let r = Window { others: 0, ..both }.report();
    assert_eq!(unclear(&r), [], "nobody else was there: {r:?}");
}

#[test]
fn small_waits_count_when_the_container_did_little_work() {
    // 1 s of work with 0.4 s of waiting: every request took about 40% longer.
    let r = Window { used: 1_000, others: 18_500, cpu_some: 400, cpu_full: Some(400), ..QUIET }
        .report();
    assert_eq!(causes(&r), [Cause::OthersOnHost], "{r:?}");
}

#[test]
fn disk_wait_is_reported() {
    let r = Window { io_some: 8_000, disk_operations: 20_000, ..QUIET }.report();
    assert_eq!(causes(&r), [Cause::DiskWait], "{r:?}");
}

#[test]
fn steal_is_reported() {
    let r = Window { used: 8_000, others: 200, steal: 4_000, steal_before: 10, ..QUIET }.report();
    assert_eq!(causes(&r), [Cause::HypervisorSteal], "{r:?}");
}

#[test]
fn zero_steal_is_marked_as_possibly_unreported() {
    let host = QUIET.report().numbers.host.unwrap();
    assert!(!host.steal_ever_reported);
    let host = Window { steal_before: 10, ..QUIET }.report().numbers.host.unwrap();
    assert!(host.steal_ever_reported);
}

#[test]
fn kernel_without_the_full_line_cannot_split_the_wait() {
    let r =
        Window { used: 5_000, others: 15_000, cpu_some: 5_000, cpu_full: None, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::WaitNotSplit]);
}

#[test]
fn loop_that_waits_without_container_pressure_is_unclear() {
    let r = Window { loop_wait: 150, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::LoopWaited]);
}

#[test]
fn work_rate_changes_without_a_wait_are_unclear() {
    let r = Window { loop_p90_us: 9_000, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::WorkRateVaried]);
}

/// Changes one field of a quiet window and expects "cannot tell".
fn quiet_but(change: impl Fn(&mut Sample, &mut Sample)) -> Report {
    let (mut before, mut after) = QUIET.samples();
    change(&mut before, &mut after);
    classify(&before, &after)
}

fn unreadable<T>() -> Reading<T> {
    Err(Missing::Unreadable { path: "x".into(), kind: std::io::ErrorKind::NotFound })
}

#[test]
fn any_missing_signal_blocks_the_all_clear() {
    let cases: [(&str, Report); 7] = [
        ("cpu pressure", quiet_but(|b, _| b.cpu_pressure = unreadable())),
        ("io pressure", quiet_but(|_, a| a.io_pressure = unreadable())),
        ("throttle", quiet_but(|_, a| a.throttle = unreadable())),
        ("host", quiet_but(|b, _| b.host = unreadable())),
        ("cpu use", quiet_but(|_, a| a.used = unreadable())),
        ("memory pressure", quiet_but(|_, a| a.memory_pressure = unreadable())),
        ("loop", quiet_but(|_, a| a.probe_loop = unreadable())),
    ];
    for (name, r) in cases {
        assert_eq!(r.verdict, Verdict::CannotTell, "{name}: {r:?}");
        assert_eq!(unclear(&r), [Unclear::SignalsMissing], "{name}");
    }
}

#[test]
fn limit_is_still_found_when_other_signals_are_missing() {
    // cgroup v1: throttling is readable, pressure is not.
    let (mut before, mut after) = LIMITED.samples();
    for s in [&mut before, &mut after] {
        s.cpu_pressure = Err(Missing::CgroupV1);
        s.io_pressure = Err(Missing::CgroupV1);
        s.throttled_any_level = Err(Missing::CgroupV1);
    }
    let r = classify(&before, &after);
    assert_eq!(causes(&r), [Cause::OwnCpuLimit], "{r:?}");
    assert!(unclear(&r).contains(&Unclear::SignalsMissing));
}

#[test]
fn counters_that_go_backwards_are_missing_not_zero() {
    let r = quiet_but(|_, a| a.used = Ok(ms(1)));
    assert_eq!(r.numbers.used, Err(Missing::WentBackwards("container CPU use")));

    let r = quiet_but(|_, a| a.throttle = Ok(Throttle::default()));
    assert_eq!(r.numbers.throttle, Err(Missing::WentBackwards("throttle counters")));
    assert_eq!(r.verdict, Verdict::CannotTell);

    let r = quiet_but(|_, a| a.cpu_pressure = Ok(Pressure::default()));
    assert_eq!(r.numbers.cpu_pressure, Err(Missing::WentBackwards("CPU pressure")));

    let r = quiet_but(|_, a| {
        if let Ok(cpus) = &mut a.host {
            cpus.insert(0, CpuTime::default());
        }
    });
    assert_eq!(r.numbers.host, Err(Missing::WentBackwards("/proc/stat")));
}

#[test]
fn a_proc_stat_that_does_not_add_up_is_rejected() {
    // Frozen counters, as a sandbox may show.
    let r = quiet_but(|b, a| a.host.clone_from(&b.host));
    assert!(matches!(r.numbers.host, Err(Missing::Implausible(_))), "{r:?}");
    assert_eq!(r.verdict, Verdict::CannotTell);

    // The container used more CPU than the "host" did.
    let r = quiet_but(|_, a| a.used = Ok(ms(500_000 + 9_000)));
    assert!(matches!(r.numbers.host, Err(Missing::Implausible(_))), "{r:?}");

    // A CPU came or went.
    let r = quiet_but(|_, a| {
        if let Ok(cpus) = &mut a.host {
            cpus.remove(&3);
        }
    });
    assert!(r.numbers.host.is_err());
}

#[test]
fn no_time_between_samples_cannot_be_classified() {
    let (_, after) = LIMITED.samples();
    let r = classify(&after, &after);
    assert_eq!(r.verdict, Verdict::CannotTell);
    assert_eq!(r.causes.len(), 0);
}

// Limits. Pauses are a sum over CPUs, waits are an average over CPUs.

#[test]
fn short_pauses_on_many_cpus_are_not_a_long_pause() {
    // 1 ms in every period on 16 CPUs adds up to 1.6 s, but no thread waited longer than 0.1 s.
    let burst = Window {
        cpus: 16,
        used: 20_000,
        throttled: 1_600,
        paused_periods: 100,
        throttled_any_level: Some(1_600),
        cpu_some: 100,
        cpu_full: Some(100),
        ..QUIET
    };
    let r = burst.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
    assert!(text(&r).contains("in 100 of 100 periods, but too briefly"), "{}", text(&r));

    // With a longer wait and busy neighbours, nobody can say how much of it the limit caused.
    let r = Window { others: 60_000, cpu_some: 600, cpu_full: Some(600), ..burst }.report();
    assert_eq!(causes(&r), [], "{r:?}");
    assert!(unclear(&r).contains(&Unclear::LimitNotSized), "{r:?}");
}

#[test]
fn summed_pauses_do_not_hide_a_neighbour() {
    // 20 pauses of at most 0.1 s explain at most 2 s of a 6 s wait, whatever their sum is.
    let r = Window {
        cpus: 16,
        used: 20_000,
        others: 100_000,
        throttled: 20_000,
        paused_periods: 20,
        throttled_any_level: Some(20_000),
        cpu_some: 6_000,
        cpu_full: Some(6_000),
        ..QUIET
    }
    .report();
    assert_eq!(causes(&r), [Cause::OthersOnHost, Cause::OwnCpuLimit], "{r:?}");
    assert_eq!(r.causes[0].size.at_least, ms(3_900 - 2 / 2), "less pauses and the probe's wait");
}

#[test]
fn a_limit_that_an_older_kernel_does_not_show_is_never_excluded() {
    // The host is full, but a limit on the parent group would look exactly the same.
    let r = Window { throttled_any_level: None, ..NEIGHBOUR }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OutsideNotIdentified]);
    assert!(doubt(&r, Unclear::OutsideNotIdentified) >= 4_800, "{r:?}");
}

#[test]
fn a_limit_on_a_part_of_the_container_is_not_a_neighbour() {
    let w = Window { throttled_inside: 5_000, cpu_some: 5_000, cpu_full: Some(5_000), ..NEIGHBOUR };
    let r = w.report();
    assert_eq!(causes(&r), [Cause::LimitInside], "{r:?}");
    let r = NEIGHBOUR.report_with(|s| s.throttle_inside = unreadable());
    assert_eq!(causes(&r), [], "a limit inside cannot be excluded: {r:?}");
}

// Others.

#[test]
fn others_are_not_named_without_the_hosts_numbers() {
    let r = NEIGHBOUR.report_with(|s| s.host = unreadable());
    assert_eq!(causes(&r), [], "{r:?}");
    assert!(unclear(&r).contains(&Unclear::OutsideNotIdentified), "{r:?}");
}

#[test]
fn others_are_not_named_on_a_mostly_idle_host() {
    let r = Window { used: 1_000, others: 700, cpu_some: 600, cpu_full: Some(600), ..QUIET };
    let r = r.report();
    assert_eq!(causes(&r), [], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OutsideNotIdentified]);
}

#[test]
fn interrupt_work_is_not_called_others() {
    // It may be for this container's own network traffic.
    let r = Window { others: 200, irq: 14_800, ..NEIGHBOUR }.report();
    assert_eq!(causes(&r), [], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OutsideNotIdentified]);
}

#[test]
fn a_wait_is_not_lost_when_the_limit_counters_cannot_be_read() {
    let r = NEIGHBOUR.report_with(|s| s.throttle = unreadable());
    assert_eq!(causes(&r), [], "{r:?}");
    assert!(doubt(&r, Unclear::OutsideNotIdentified) >= 4_800, "{r:?}");
}

#[test]
fn a_part_of_the_container_is_never_the_base_for_blaming_others() {
    let part = |s: &mut Sample| s.scope = Scope::Part("/box/one".into());
    for w in [NEIGHBOUR, Window { throttled_any_level: Some(5_000), ..NEIGHBOUR }] {
        let r = w.report_with(part);
        assert_eq!(causes(&r), [], "{r:?}");
        assert_eq!(unclear(&r), [Unclear::OnlyPartMeasured]);
        assert!(doubt(&r, Unclear::OnlyPartMeasured) >= 4_800, "{r:?}");
        assert!(text(&r).contains("/box/one"), "{}", text(&r));
    }
    assert_eq!(QUIET.report_with(part).verdict, Verdict::CannotTell);
    // What the kernel says about the part itself is still true.
    assert_eq!(causes(&LIMITED.report_with(part)), [Cause::OwnCpuLimit]);
}

#[test]
fn an_average_over_many_cpus_can_hide_a_wait() {
    // 8 CPUs, 2 s of work. If all the wait was on one CPU at a time, it is 0.8 s, not 0.1 s.
    let small = Window {
        cpus: 8,
        used: 2_000,
        others: 10_000,
        cpu_some: 100,
        cpu_full: Some(100),
        ..QUIET
    };
    // Four CPUs' worth of work: 0.3 s on average can be 1.2 s for one thread.
    let large = Window { used: 40_000, cpu_some: 300, cpu_full: Some(300), ..small };
    for w in [small, large] {
        let r = w.report();
        assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
        assert_eq!(unclear(&r), [Unclear::AveragedOverCpus]);
    }
    let r = Window { others: 0, ..small }.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "nobody was there to cause it: {r:?}");
}

// Disk, memory and steal.

#[test]
fn io_wait_without_disk_traffic_is_not_the_disk() {
    // Threads that wait for new requests with io_uring count as waiting for I/O.
    let r = Window { io_some: 9_000, disk_operations: 5, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::IoWithoutDisk]);
    let r = Window { io_some: 9_000, disk_operations: 9_000, ..QUIET };
    let r = r.report_with(|s| s.disk_operations = unreadable());
    assert_eq!(unclear(&r), [Unclear::IoWithoutDisk], "{r:?}");
}

#[test]
fn small_disk_waits_and_steal_count_when_the_container_did_little_work() {
    let r = Window { io_some: 400, disk_operations: 500, used: 700, ..QUIET }.report();
    assert_eq!(causes(&r), [Cause::DiskWait], "{r:?}");
    let r = Window { steal: 400, used: 1_000, others: 0, ..QUIET }.report();
    assert_eq!(causes(&r), [Cause::HypervisorSteal], "{r:?}");
}

#[test]
fn steal_on_a_large_machine_is_not_all_ours() {
    // 0.6 s of steal on 64 CPUs, of which this container used one eighth of the busy time.
    let r = Window { cpus: 64, used: 1_000, others: 5_000, steal: 600, ..QUIET }.report();
    assert_eq!(causes(&r), [], "{r:?}");
    assert!(text(&r).contains("Steal was reported"), "{}", text(&r));
}

#[test]
fn memory_wait_is_reported() {
    let r = Window { memory_some: 6_000, ..QUIET }.report();
    assert_eq!(causes(&r), [Cause::MemoryWait], "{r:?}");
}

// The probe itself.

#[test]
fn a_frozen_container_is_noticed() {
    let r = Window { loop_slept: 4_000, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(unclear(&r), [Unclear::ProbeDidNotRun]);
    assert_eq!(doubt(&r, Unclear::ProbeDidNotRun), 5_798);
}

#[test]
fn the_probes_own_waits_are_not_a_verdict_about_the_container() {
    let alone = Window { used: 200, loop_wait: 900, ..QUIET };
    let waits = |n| Window { cpu_some: n, cpu_full: Some(n), ..alone };
    let limited =
        Window { throttled: 900, paused_periods: 20, throttled_any_level: Some(900), ..waits(900) };
    for w in [limited, Window { others: 19_000, ..waits(900) }] {
        let r = w.report();
        assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
        assert_eq!(unclear(&r), [Unclear::OnlyProbeRan]);
    }
    // The application was there and got no CPU at all.
    let r = Window { others: 19_000, ..waits(9_000) }.report();
    assert_eq!(causes(&r), [Cause::OthersOnHost], "{r:?}");
    // The loop shares one CPU with one busy thread of the application.
    let r = Window { used: 9_900, others: 0, loop_wait: 400, cpu_some: 600, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
}

#[test]
fn a_few_timings_of_the_loop_prove_nothing() {
    let r = Window { loop_units: 4, loop_p90_us: 9_000, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
    assert!(text(&r).contains("too few"), "{}", text(&r));
}

#[test]
fn work_that_is_slower_in_the_whole_window_is_unclear() {
    let r = Window { loop_best_us: 7_000, loop_p90_us: 7_100, ..QUIET }.report();
    assert_eq!(unclear(&r), [Unclear::WorkRateLow], "{r:?}");
}

#[test]
fn a_size_that_is_not_known_is_not_printed_as_zero() {
    let r = Window { loop_best_us: 7_000, loop_p90_us: 7_100, ..QUIET }.report();
    let json = json(&r);
    assert!(json.contains("\"sizes_seconds\":{\"work_rate_low\":null}"), "{json}");
}

#[test]
fn a_waiting_loop_without_pressure_files_is_described_correctly() {
    let r = Window { loop_wait: 900, ..QUIET }.report_with(|s| s.cpu_pressure = unreadable());
    assert!(unclear(&r).contains(&Unclear::LoopWaited), "{r:?}");
    let page = text(&r);
    assert!(!page.contains("do not show a matching wait"), "nothing was compared: {page}");
}

// What the reader sees first.

#[test]
fn a_large_unexplained_wait_is_not_hidden_behind_a_small_cause() {
    // From a real run: four busy threads of our own and a small neighbour on two CPUs.
    let r = Window { used: 18_000, others: 2_000, cpu_some: 6_210, cpu_full: Some(990), ..QUIET }
        .report();
    assert_eq!(causes(&r), [Cause::OthersOnHost], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::OwnThreadsCompeting]);
    assert_eq!(r.verdict, Verdict::PartlyExplained);
    let page = text(&r);
    let headline = page.lines().next().unwrap();
    let own = headline.find("own threads").unwrap();
    assert!(own < headline.find("others on the host").unwrap(), "largest first: {headline}");
    assert!(headline.contains("5.1") && headline.contains("0.9"), "with sizes: {headline}");

    let json = json(&r);
    assert!(json.contains("\"verdict\":\"partly_explained\""), "{json}");
    assert!(json.contains("\"own_threads_competing\":[0.000,5.1"), "{json}");
}

#[test]
fn cannot_tell_says_why_and_how_much_at_once() {
    let page = text(&Window { throttled_any_level: None, ..NEIGHBOUR }.report());
    let headline = page.lines().next().unwrap();
    assert!(headline.starts_with("VERDICT: cannot tell") && headline.contains("4.9"), "{headline}");
}

#[test]
fn the_text_does_not_claim_more_than_the_numbers() {
    let page = text(&LIMITED.report());
    assert!(!page.contains("A neighbour does not cause this"), "{page}");
    let page = text(&NEIGHBOUR.report());
    assert!(page.contains("less than its share") && page.contains("50 (default 100)"), "{page}");
}
