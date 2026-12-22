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
fn in_the_machines_tree_it_says_that_the_whole_container_is_not_known() {
    let r = NEIGHBOUR.report_with(|s| s.scope = Scope::Part("/box/one".into()));
    let plain = text(&r).split_whitespace().collect::<Vec<_>>().join(" ");
    for words in [
        "it is not known if the whole container was measured",
        "without --cgroupns=host",
        "Measured: the cgroup /box/one; not known if that is the whole container",
    ] {
        assert!(plain.contains(words), "{words}: {plain}");
    }
    assert!(!plain.contains("not the whole container"), "{plain}");
    assert!(json(&r).contains("\"only_part_measured\""), "{}", json(&r));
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

// Overlaps: a pause or a wait that need not lie inside the wait it is taken off from.

/// The size of one cause, in milliseconds.
fn cause(r: &Report, what: Cause) -> (u128, u128) {
    r.causes
        .iter()
        .find(|f| f.what == what)
        .map_or((0, 0), |f| (f.size.at_least.as_millis(), f.size.at_most.as_millis()))
}

#[test]
fn a_limit_on_a_part_does_not_hide_a_neighbour_of_the_rest() {
    // One CPU. The app waits 5 s for a neighbour while a helper is paused by its own limit.
    let helper = Window {
        cpus: 1,
        used: 4_900,
        others: 5_000,
        throttled_inside: 7_900,
        cpu_some: 9_900,
        cpu_full: Some(5_000),
        ..QUIET
    };
    let r = helper.report();
    assert_eq!(causes(&r), [Cause::LimitInside], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::MixedWithLimit]);
    assert!(doubt(&r, Unclear::MixedWithLimit) >= 4_900, "{r:?}");
    // The same on a kernel that does not split the wait.
    let r = Window { cpu_full: None, throttled_any_level: None, ..helper }.report();
    assert!(doubt(&r, Unclear::WaitNotSplit) >= 4_900, "{r:?}");
    // Nobody else was there: the limit is the whole answer.
    let r =
        Window { used: 9_800, others: 100, cpu_some: 7_900, cpu_full: Some(20), ..helper }.report();
    assert_eq!(causes(&r), [Cause::LimitInside], "{r:?}");
    assert_eq!(unclear(&r), []);
}

#[test]
fn the_probes_wait_can_overlap_the_applications_wait() {
    // One CPU and a low weight: the app waited 9.5 s, the probe during 3.7 s of the same time.
    let starved = Window {
        cpus: 1,
        used: 450,
        others: 9_500,
        cpu_some: 9_500,
        cpu_full: Some(9_500),
        loop_wait: 3_700,
        ..QUIET
    };
    let r = starved.report();
    assert_eq!(cause(&r, Cause::OthersOnHost), (5_800, 9_500), "{r:?}");
    // With a limit above that explains 8.2 s of 9.9 s, the rest must not vanish.
    let r = Window {
        used: 2_000,
        others: 7_900,
        throttled_any_level: Some(8_160),
        cpu_some: 9_860,
        cpu_full: Some(9_860),
        loop_wait: 6_750,
        ..starved
    }
    .report();
    assert_eq!(causes(&r), [Cause::CpuLimitAbove], "{r:?}");
    assert_eq!(doubt(&r, Unclear::MixedWithLimit), 1_700, "{r:?}");
}

#[test]
fn a_pause_by_a_limit_above_that_has_not_ended_is_not_a_neighbour() {
    // The kernel counts a pause when it ends, but the wait as it happens.
    let r = Window {
        cpus: 1,
        used: 2_000,
        others: 7_000,
        throttled_any_level: Some(7_200),
        cpu_some: 8_000,
        cpu_full: Some(8_000),
        ..QUIET
    }
    .report();
    assert_eq!(causes(&r), [Cause::CpuLimitAbove], "{r:?}");
    assert_eq!(unclear(&r), [Unclear::MixedWithLimit]);
    // More than one such pause can explain is still a neighbour.
    let r = Window {
        others: 15_000,
        throttled_any_level: Some(2_000),
        cpu_some: 5_000,
        cpu_full: Some(5_000),
        ..NEIGHBOUR
    }
    .report();
    assert_eq!(causes(&r), [Cause::OthersOnHost, Cause::CpuLimitAbove], "{r:?}");
}

#[test]
fn interrupts_and_steal_are_not_part_of_the_least_that_others_took() {
    let r = Window {
        used: 5_000,
        others: 7_600,
        irq: 5_140,
        steal: 2_170,
        steal_before: 10,
        cpu_some: 5_800,
        cpu_full: Some(5_800),
        ..QUIET
    }
    .report();
    let (low, high) = cause(&r, Cause::OthersOnHost);
    assert!((2_000..=3_690).contains(&low) && high == 5_800, "{r:?}");
}

// Sizes are times on the clock.

#[test]
fn steal_is_not_printed_as_a_sum_over_cpus() {
    // 8 busy threads that each lost about 2 s of 10 s.
    let r = Window { cpus: 8, used: 63_500, others: 0, steal: 16_300, steal_before: 10, ..QUIET }
        .report();
    let (low, high) = cause(&r, Cause::HypervisorSteal);
    assert!(low >= 1_900 && high <= 2_200, "{r:?}");
    // It is not listed before a longer wait.
    let r = Window {
        cpus: 16,
        used: 70_000,
        others: 60_000,
        steal: 12_000,
        steal_before: 10,
        cpu_some: 4_000,
        cpu_full: Some(4_000),
        ..QUIET
    }
    .report();
    assert_eq!(causes(&r), [Cause::OthersOnHost, Cause::HypervisorSteal], "{r:?}");
    assert!(cause(&r, Cause::HypervisorSteal).1 <= 1_000, "{r:?}");
}

#[test]
fn one_short_pause_on_many_cpus_is_not_the_answer() {
    // One burst of 48 threads was paused once for 96 ms, which adds up to 4.6 s.
    let once = Window {
        cpus: 48,
        used: 10_000,
        throttled: 4_600,
        paused_periods: 1,
        throttled_any_level: Some(4_600),
        cpu_some: 96,
        cpu_full: Some(96),
        ..QUIET
    };
    for used in [2_000, 10_000, 16_000] {
        let r = Window { used, ..once }.report();
        assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
        assert!(text(&r).contains("in 1 of 100 periods, but too briefly"), "{}", text(&r));
        let r = Window { used, throttled: 0, paused_periods: 0, ..once }.report();
        assert_eq!(causes(&r), [], "the same by a limit above: {r:?}");
    }
    // Four such pauses, or one that is long for the little work done, still count.
    let four = Window { throttled: 18_400, paused_periods: 4, cpu_full: Some(384), ..once };
    let four = Window { throttled_any_level: Some(18_400), cpu_some: 384, ..four };
    assert_eq!(causes(&four.report()), [Cause::OwnCpuLimit]);
    let short = Window { used: 400, others: 0, ..once };
    assert_eq!(causes(&short.report()), [Cause::OwnCpuLimit]);
}

#[test]
fn a_freeze_is_not_hidden_by_a_limit_above_on_many_cpus() {
    let r = Window {
        cpus: 16,
        used: 5_000,
        throttled_any_level: Some(6_400),
        cpu_some: 400,
        cpu_full: Some(400),
        loop_slept: 5_790,
        ..QUIET
    }
    .report();
    assert_eq!(causes(&r), [Cause::CpuLimitAbove], "{r:?}");
    assert!(doubt(&r, Unclear::ProbeDidNotRun) >= 3_500, "{r:?}");
}

// Averages over CPUs.

#[test]
fn an_average_can_hide_a_memory_wait_too() {
    // All CPUs busy, one thread stalled for 5 s.
    for cpus in [12, 16, 24, 32] {
        let all = u64::from(cpus) * 10_000;
        let w = Window { cpus, used: all - 1_000, memory_some: 5_000 / u64::from(cpus), ..QUIET };
        let r = w.report();
        assert_eq!(unclear(&r), [Unclear::AveragedOverCpus], "{cpus}: {r:?}");
        assert!(doubt(&r, Unclear::AveragedOverCpus) >= 4_900, "{r:?}");
    }
    let r = Window { memory_some: 5, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
}

#[test]
fn an_average_can_hide_the_wait_of_one_thread_that_moves() {
    // The thread lost 1.3 s to others, spread over four full CPUs.
    let moving = Window {
        cpus: 4,
        used: 8_700,
        others: 31_200,
        cpu_some: 490,
        cpu_full: Some(490),
        loop_wait: 20,
        ..QUIET
    };
    let r = moving.report();
    assert_eq!(unclear(&r), [Unclear::AveragedOverCpus], "{r:?}");
    let r = Window { others: 15_000, ..moving }.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "there was room to move: {r:?}");
}

#[test]
fn an_average_can_hide_a_limit_that_cannot_be_read() {
    // A limit on the parent group paused all 16 CPUs for 0.4 s. Nobody else ran.
    let paused = Window {
        cpus: 16,
        used: 8_200,
        others: 100,
        cpu_some: 400,
        cpu_full: Some(400),
        throttled_any_level: Some(6_400),
        ..QUIET
    };
    assert_eq!(causes(&paused.report()), [Cause::CpuLimitAbove]);
    let old_kernel = Window { throttled_any_level: None, ..paused };
    let inner = Window { throttled_any_level: Some(0), ..paused };
    let neighbour = Window {
        cpus: 8,
        used: 8_000,
        others: 68_000,
        throttled_any_level: None,
        cpu_full: None,
        ..paused
    };
    for r in [
        old_kernel.report(),
        inner.report_with(|s| s.throttle_inside = unreadable()),
        neighbour.report(),
    ] {
        assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
        assert_eq!(unclear(&r), [Unclear::AveragedOverCpus]);
        assert!(doubt(&r, Unclear::AveragedOverCpus) >= 3_000, "{r:?}");
    }
    // A quiet container on an old kernel keeps its answer.
    for cpus in [2, 8, 32] {
        for cpu_full in [Some(8), None] {
            let r = Window { cpus, cpu_full, throttled_any_level: None, ..QUIET }.report();
            assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
        }
    }
}

// I/O that is not the disk, a probe that moved, and a claim that was not checked.

#[test]
fn a_few_log_writes_do_not_turn_an_idle_server_into_a_disk_wait() {
    // An idle io_uring server counts as waiting for I/O all the time.
    for disk_operations in [50, 60, 200, 400] {
        let r = Window { io_some: 9_900, disk_operations, ..QUIET }.report();
        assert_eq!(causes(&r), [], "{disk_operations}: {r:?}");
        assert_eq!(unclear(&r), [Unclear::IoWithoutDisk]);
    }
    // 5 ms for each operation can be a slow disk, or a fast one and an idle server.
    let r = Window { io_some: 9_900, disk_operations: 2_000, ..QUIET }.report();
    assert_eq!(cause(&r, Cause::DiskWait), (200, 9_900), "{r:?}");
    assert!(text(&r).contains("io_uring"), "{}", text(&r));
}

#[test]
fn counters_of_two_different_cgroups_are_not_compared() {
    let r = quiet_but(|b, a| {
        b.scope = Scope::Part("/a".into());
        a.scope = Scope::Part("/b".into());
        // The second group did all this before the window.
        a.io_pressure = Ok(Pressure { some: ms(505_000), full: Some(ms(505_000)) });
        a.disk_operations = Ok(90_000);
    });
    assert_eq!(causes(&r), [], "{r:?}");
    assert!(unclear(&r).contains(&Unclear::SignalsMissing), "{r:?}");
    assert!(r.numbers.used.is_err() && r.numbers.io_pressure.is_err(), "{r:?}");
    assert!(text(&r).contains("moved to another cgroup"), "{}", text(&r));
}

#[test]
fn the_containers_own_threads_are_only_ruled_out_when_that_was_checked() {
    let waits = Window { used: 19_900, others: 50, loop_wait: 700, ..QUIET };
    let r = waits.report_with(|s| s.cpu_pressure = unreadable());
    assert!(unclear(&r).contains(&Unclear::LoopWaited), "{r:?}");
    assert!(!text(&r).contains("own threads do not explain"), "{}", text(&r));
}

// The third review: what single CPUs show, sizes that were too exact, and doubts beside a cause.

/// The report of a window whose CPUs were not used evenly. `on_cpus` holds the busy time and the
/// steal of the first CPUs in milliseconds. The others only did the rest of `others`, evenly.
fn uneven(w: Window, on_cpus: &[(u64, u64)]) -> Report {
    let (before, mut after) = w.samples();
    let first = u32::try_from(on_cpus.len()).unwrap();
    let rest = (w.used + w.others).saturating_sub(on_cpus.iter().map(|c| c.0).sum());
    let start = before.host.clone().unwrap();
    for (i, (id, cpu)) in after.host.as_mut().unwrap().iter_mut().enumerate() {
        let (busy, steal) = on_cpus
            .get(i)
            .map_or_else(|| (ms(rest) / (w.cpus - first).max(1), ms(0)), |c| (ms(c.0), ms(c.1)));
        cpu.busy = start[id].busy + busy;
        cpu.steal = start[id].steal + steal;
        cpu.idle = start[id].idle + ms(10_000).saturating_sub(busy + steal);
    }
    classify(&before, &after)
}

#[test]
fn a_neighbour_on_one_full_cpu_is_not_hidden_by_idle_time_on_the_others() {
    // A helper with a limit on the first CPU. The app and a neighbour share the second one.
    for cpus in [4, 8, 16, 64] {
        let w = Window {
            cpus,
            used: 7_100,
            others: 5_100,
            throttled_inside: 8_000,
            cpu_some: 6_400,
            cpu_full: Some(6_400),
            ..QUIET
        };
        let r = uneven(w, &[(2_000, 0), (10_000, 0)]);
        assert_eq!(causes(&r), [Cause::LimitInside], "{cpus}: {r:?}");
        assert!(doubt(&r, Unclear::MixedWithLimit) >= 5_000, "{cpus}: {r:?}");
        let old = Window { cpu_full: None, throttled_any_level: None, ..w };
        let r = uneven(old, &[(2_000, 0), (10_000, 0)]);
        assert!(doubt(&r, Unclear::WaitNotSplit) >= 5_000, "{cpus}: {r:?}");
    }
}

#[test]
fn work_on_other_cpus_does_not_blur_a_clear_limit() {
    let kernels = [(Some(5_000), Some(5_000)), (None, Some(5_000)), (None, None)];
    for (throttled_any_level, cpu_full) in kernels {
        let limited = Window { throttled_any_level, cpu_full, ..LIMITED };
        for cpus in [2, 4, 16, 64] {
            let r = Window { cpus, others: 1_000, ..limited }.report();
            assert_eq!(causes(&r), [Cause::OwnCpuLimit], "{cpus}: {r:?}");
            assert_eq!(unclear(&r), [], "{cpus}: {r:?}");
        }
    }
}

#[test]
fn a_disk_wait_that_the_operations_hardly_support_is_not_a_plain_cause() {
    for disk_operations in [500, 1_000, 2_000] {
        let r = Window { io_some: 9_900, disk_operations, ..QUIET }.report();
        assert_eq!(r.verdict, Verdict::PartlyExplained, "{disk_operations}: {r:?}");
        assert_eq!(doubt(&r, Unclear::IoWithoutDisk), 9_900, "{r:?}");
    }
    // Enough operations: the disk is the answer.
    let r = Window { io_some: 9_000, disk_operations: 9_000, ..QUIET }.report();
    assert_eq!((causes(&r), unclear(&r)), (vec![Cause::DiskWait], vec![]), "{r:?}");
}

#[test]
fn a_very_slow_disk_is_not_told_that_it_did_too_little() {
    for (io_some, disk_operations) in [(3_000, 100), (2_100, 100), (9_630, 480)] {
        let r = Window { io_some, disk_operations, ..QUIET }.report();
        assert_eq!(unclear(&r), [Unclear::IoWithoutDisk], "{r:?}");
        let text = text(&r);
        assert!(text.contains("a slow disk") && text.contains("io_uring"), "{text}");
        assert!(!text.contains("too little disk traffic"), "{text}");
    }
}

#[test]
fn steal_on_one_cpu_is_a_range() {
    // The container kept every CPU busy, so it also lost what the first CPU lost.
    for cpus in [8_u32, 16, 64] {
        let used = u64::from(cpus) * 10_000 - 5_300;
        let w = Window { cpus, used, others: 300, steal_before: 10, ..QUIET };
        let mut on_cpus = vec![(10_000, 0); cpus as usize];
        on_cpus[0] = (5_000, 5_000);
        let r = uneven(w, &on_cpus);
        let (low, high) = cause(&r, Cause::HypervisorSteal);
        assert!(low <= 630 && (4_600..=5_000).contains(&high), "{cpus}: {r:?}");
    }
    // One busy thread, which may have been on that CPU or not. The others kept all CPUs in use.
    let w = Window { cpus: 16, used: 5_200, others: 95_000, steal_before: 10, ..QUIET };
    let r = uneven(w, &[(5_000, 5_000)]);
    assert_eq!((causes(&r), unclear(&r)), (vec![], vec![Unclear::StealOnOneCpu]), "{r:?}");
    assert!((4_900..=5_000).contains(&doubt(&r, Unclear::StealOnOneCpu)), "{r:?}");
    assert!(!text(&r).contains("too small to matter"), "{}", text(&r));
    // It can have lost no more than its own work there allows.
    let r = uneven(Window { used: 300, ..w }, &[(5_000, 5_000)]);
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
}

#[test]
fn a_hidden_memory_or_disk_wait_is_named_beside_a_cause() {
    for cpus in [16, 64] {
        let used = u64::from(cpus) * 10_000 - 1_000;
        let w = Window { cpus, used, memory_some: 5_000 / u64::from(cpus), ..QUIET };
        let disk = Window { io_some: 620, disk_operations: 7_000, ..w }.report();
        assert_eq!(causes(&disk), [Cause::DiskWait], "{disk:?}");
        let queue = Window { cpu_some: 600, cpu_full: Some(8), ..w }.report();
        let throttled = 600 * u64::from(cpus);
        let limit = Window { throttled, paused_periods: 100, cpu_some: 600, ..w };
        let limit = Window { throttled_any_level: Some(throttled), ..limit };
        let limit = Window { cpu_full: Some(600), ..limit }.report();
        assert_eq!(causes(&limit), [Cause::OwnCpuLimit], "{limit:?}");
        for r in [disk, queue, limit] {
            assert!(doubt(&r, Unclear::AveragedOverCpus) >= 4_900, "{cpus}: {r:?}");
            assert!(text(&r).contains("memory"), "{}", text(&r));
        }
        let r = Window { io_some: 5_000 / u64::from(cpus), disk_operations: 400, ..w };
        let r = r.report();
        assert_eq!(unclear(&r), [Unclear::AveragedOverCpus], "one doubt for both: {r:?}");
    }
    // Hardly any wait does not blur a clear answer.
    let r = Window { cpus: 16, memory_some: 5, io_some: 5, disk_operations: 9, ..LIMITED };
    let r = r.report();
    assert_eq!((causes(&r), unclear(&r)), (vec![Cause::OwnCpuLimit], vec![]), "{r:?}");
}

#[test]
fn a_short_stall_of_a_quiet_container_stays_small() {
    // The average is weighted by how busy each CPU was, so a long wait would have shown.
    for cpus in [2, 8, 64] {
        for (used, wait) in [(450, 60), (250, 5), (1_200, 60)] {
            let r = Window { cpus, used, memory_some: wait, ..QUIET }.report();
            assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{cpus}: {r:?}");
            let r = Window { cpus, used, io_some: wait, disk_operations: 50, ..QUIET }.report();
            assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{cpus}: {r:?}");
        }
    }
}

#[test]
fn a_freeze_stays_visible_however_busy_the_container_was() {
    // Frozen for 4 s. A limit above paused each of 16 CPUs for 0.4 s, which adds up to 6.4 s.
    for used in [5_000, 30_000, 60_000, 89_000] {
        let w = Window {
            cpus: 16,
            used,
            throttled_any_level: Some(6_400),
            cpu_some: 400,
            cpu_full: Some(400),
            loop_slept: 5_700,
            loop_wait: 100,
            ..QUIET
        };
        assert_eq!(doubt(&w.report(), Unclear::ProbeDidNotRun), 4_000, "{:?}", w.report());
        // Without a freeze there is nothing to say about it.
        let r = Window { loop_slept: 9_700, ..w }.report();
        assert!(!unclear(&r).contains(&Unclear::ProbeDidNotRun), "{r:?}");
        // A pause that the kernel did not count as waiting is not a freeze.
        let r = Window { loop_slept: 9_350, ..w }.report();
        assert!(!unclear(&r).contains(&Unclear::ProbeDidNotRun), "{r:?}");
    }
}

#[test]
fn a_short_pause_by_another_limit_is_mentioned() {
    let above = Window { throttled_any_level: Some(90), ..NEIGHBOUR }.report();
    assert_eq!(causes(&above), [Cause::OthersOnHost], "{above:?}");
    let says = |r: &Report, what: &str| text(r).contains(what);
    assert!(says(&above, "limit above this container paused it for 0.09 s"), "{}", text(&above));
    let inside = Window { throttled_inside: 90, ..NEIGHBOUR }.report();
    assert!(says(&inside, "limit inside this container paused a part of it for 0.09 s"));
    assert!(!says(&NEIGHBOUR.report(), "too briefly"));
    // Named as the cause, so there is no need for the note.
    let r = Window { throttled_any_level: Some(5_000), ..LIMITED };
    let r = Window { throttled: 0, paused_periods: 0, ..r }.report();
    assert_eq!(causes(&r), [Cause::CpuLimitAbove], "{r:?}");
    assert!(!says(&r, "too briefly"), "{}", text(&r));
}

// The fourth review: a neighbour on a CPU that was not full, and slow disks that are not idle
// threads. The numbers of the first two tests are from simulated runs.

/// Newest kernel, 6.1 and 5.10: which of the two CPU signals exist.
fn on_every_kernel(w: Window) -> [(Window, Unclear); 3] {
    let old = Window { throttled_any_level: None, ..w };
    let oldest = Window { cpu_full: None, ..old };
    [(w, Unclear::MixedWithLimit), (old, Unclear::MixedWithLimit), (oldest, Unclear::WaitNotSplit)]
}

#[test]
fn a_neighbour_that_shares_a_half_used_cpu_is_not_hidden_by_a_limit_on_a_helper() {
    // The helper is on the first CPU. The app works in bursts on the second one, where a neighbour
    // uses 40 to 50% of the time. The app lost 1.2 to 1.8 s to it and nothing to a limit.
    for (app, others, cpu_some) in [(2_000, 4_000, 6_200), (1_500, 5_000, 6_450)] {
        for cpus in [4, 16, 64] {
            let w = Window {
                cpus,
                used: 2_200 + app,
                others,
                throttled_inside: 8_000,
                cpu_some,
                cpu_full: Some(cpu_some),
                ..QUIET
            };
            for (w, what) in on_every_kernel(w) {
                let r = uneven(w, &[(2_000, 0), (app + others, 0)]);
                assert_eq!(causes(&r), [Cause::LimitInside], "{cpus}: {r:?}");
                assert_eq!(r.verdict, Verdict::CauseFound, "{cpus}: {r:?}");
                assert!(doubt(&r, what) >= 1_800, "{cpus}: {r:?}");
            }
        }
    }
}

#[test]
fn a_neighbour_that_shares_a_half_used_cpu_is_not_hidden_by_an_own_limit() {
    // The app lost 1.62 s to a neighbour that uses 45% of its CPU, and 6.58 s to its own limit.
    for (cpus, cpu_some) in [(4, 7_380), (16, 7_350)] {
        let w = Window {
            cpus,
            used: 2_000,
            others: 4_500,
            throttled: 7_580,
            paused_periods: 100,
            throttled_any_level: Some(7_580),
            cpu_some,
            cpu_full: Some(cpu_some),
            loop_wait: 1_000,
            ..QUIET
        };
        for (w, what) in on_every_kernel(w) {
            let r = uneven(w, &[(100, 0), (6_300, 0)]);
            assert_eq!(causes(&r), [Cause::OwnCpuLimit], "{cpus}: {r:?}");
            assert_eq!(r.verdict, Verdict::CauseFound, "{cpus}: {r:?}");
            assert!(doubt(&r, what) >= 1_620, "{cpus}: {r:?}");
        }
    }
}

#[test]
fn a_little_work_on_every_cpu_does_not_blur_a_clear_limit() {
    for others_on_each in [100, 500, 1_500] {
        let w = Window { cpus: 64, others: 64 * others_on_each, ..LIMITED };
        for (w, _) in on_every_kernel(w) {
            let r = w.report();
            assert_eq!((causes(&r), unclear(&r)), (vec![Cause::OwnCpuLimit], vec![]), "{r:?}");
        }
    }
}

#[test]
fn the_doubt_about_a_neighbour_beside_a_limit_is_not_a_claim_about_the_whole_host() {
    let r = Window { cpus: 64, used: 4_200, others: 4_000, throttled_inside: 8_000, ..QUIET };
    let r =
        uneven(Window { cpu_some: 6_200, cpu_full: Some(6_200), ..r }, &[(2_000, 0), (6_000, 0)]);
    let text = text(&r);
    assert!(text.contains("tied to") && !text.contains("CPUs were also busy"), "{text}");
}

#[test]
fn a_slow_disk_is_not_doubted_when_no_thread_waited_all_the_time() {
    // One thread that reads one block after another and works a little in between.
    for cpus in [1, 2, 4, 16] {
        for disk_operations in [4_500, 1_800, 900, 450] {
            let w = Window { cpus, used: 800, io_some: 9_000, disk_operations, ..QUIET };
            let r = w.report();
            assert_eq!((causes(&r), unclear(&r)), (vec![Cause::DiskWait], vec![]), "{cpus}: {r:?}");
        }
    }
    // Averages that are too low for a thread that always waits, even if all of it was on one CPU.
    for (cpus, used, io_some, disk_operations) in [
        (1, 1_700, 7_400, 1_000),
        (1, 5_200, 5_000, 2_000),
        (4, 20_200, 2_500, 1_000),
        (8, 60_200, 1_000, 200),
        (8, 60_200, 1_000, 2_000),
        (16, 120_200, 600, 300),
    ] {
        let r = Window { cpus, used, io_some, disk_operations, ..QUIET }.report();
        assert_eq!((causes(&r), unclear(&r)), (vec![Cause::DiskWait], vec![]), "{cpus}: {r:?}");
    }
}

#[test]
fn an_idle_thread_beside_a_busy_app_is_still_doubted() {
    // It waits all the time on one CPU, and the app keeps the other CPUs busy.
    for cpus in [2_u32, 4, 8, 16] {
        let used = u64::from(cpus - 1) * 10_000;
        let io_some = 10_000 / u64::from(cpus);
        let r = Window { cpus, used, others: 0, io_some, disk_operations: 300, ..QUIET }.report();
        assert_eq!(causes(&r), [Cause::DiskWait], "{cpus}: {r:?}");
        assert_eq!(r.verdict, Verdict::PartlyExplained, "{cpus}: {r:?}");
        assert!(doubt(&r, Unclear::IoWithoutDisk) > 0, "{cpus}: {r:?}");
    }
}

#[test]
fn a_disk_wait_that_is_also_a_memory_wait_does_not_blur_it() {
    for (cpus, used, memory_some, disk_operations) in [
        (1, 1_700, 8_000, 2_000),
        (1, 300, 9_700, 2_000),
        (2, 8_200, 5_000, 2_000),
        (2, 3_200, 8_500, 3_000),
        (4, 20_200, 3_000, 1_500),
        (2, 300, 9_800, 1_000),
    ] {
        let w = Window { cpus, used, disk_operations, memory_some, ..QUIET };
        let r = Window { io_some: memory_some, ..w }.report();
        assert_eq!(causes(&r), [Cause::DiskWait, Cause::MemoryWait], "{r:?}");
        assert_eq!((r.verdict, unclear(&r)), (Verdict::CauseFound, vec![]), "{r:?}");
    }
    // Most of this wait is not a memory wait, so it still needs the doubt.
    let w = Window { io_some: 9_900, disk_operations: 1_000, memory_some: 2_000, ..QUIET };
    assert_eq!(unclear(&w.report()), [Unclear::IoWithoutDisk], "{:?}", w.report());
    // A small memory wait that is not named must not take the doubt away.
    let w = Window { used: 3_200, io_some: 600, disk_operations: 10, memory_some: 300, ..QUIET };
    assert_eq!(unclear(&w.report()), [Unclear::IoWithoutDisk], "{:?}", w.report());
}

#[test]
fn the_low_end_of_a_disk_wait_is_called_what_the_operations_prove() {
    let r = Window { io_some: 9_900, disk_operations: 6_000, ..QUIET }.report();
    assert_eq!(causes(&r), [Cause::DiskWait], "{r:?}");
    assert!(text(&r).contains("lower size is all that the counted operations can prove"));
}
