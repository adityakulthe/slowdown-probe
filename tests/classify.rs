//! The classifier against hand-made windows. Each test states a situation and the honest answer.

use std::collections::BTreeMap;
use std::time::Duration;

use slowdown_probe::classify::{classify, Cause, Report, Unclear, Verdict};
use slowdown_probe::report::text;
use slowdown_probe::sample::{
    CpuTime, Limit, Loop, Missing, Pressure, Reading, Sample, Scope, Throttle, UnitTime, Weight,
};

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A 10 s window on two CPUs. Fields are the change over the window, in milliseconds.
struct Window {
    used: u64,
    others: u64,
    steal: u64,
    steal_before: u64,
    throttled: u64,
    throttled_any_level: Option<u64>,
    cpu_some: u64,
    cpu_full: Option<u64>,
    io_some: u64,
    loop_wait: u64,
    loop_p90_us: u64,
}

const HALF_A_CORE: Limit = Limit { quota: ms(50), period: ms(100) };

const QUIET: Window = Window {
    used: 100,
    others: 200,
    steal: 0,
    steal_before: 0,
    throttled: 0,
    throttled_any_level: Some(0),
    cpu_some: 10,
    cpu_full: Some(8),
    io_some: 0,
    loop_wait: 2,
    loop_p90_us: 5_100,
};

fn no_field() -> Missing {
    Missing::NoField { path: "cpu.stat.local".into(), field: "throttled_usec" }
}

impl Window {
    fn samples(&self) -> (Sample, Sample) {
        // Counters start well above zero, as they do on a real machine.
        let start = ms(500_000);
        let host = |busy: u64, idle: u64, steal: u64| {
            let per_cpu = CpuTime {
                busy: start + ms(busy) / 2,
                idle: start + ms(idle) / 2,
                irq: start,
                steal: ms(self.steal_before + steal) / 2,
            };
            Ok(BTreeMap::from([(0, per_cpu), (3, per_cpu)]))
        };
        let busy = self.used + self.others;
        let before = Sample {
            at: ms(1_000),
            host: host(0, 0, 0),
            used: Ok(start),
            limit: Ok(Some(HALF_A_CORE)),
            weight: Ok(Weight { value: 100, default: 100 }),
            scope: Scope::Container,
            throttle_inside: Ok(BTreeMap::new()),
            memory_pressure: Ok(Pressure { some: start, full: Some(start) }),
            disk_operations: Ok(900),
            throttle: Ok(Throttle { periods: 50, throttled_periods: 7, time: start }),
            throttled_any_level: self.throttled_any_level.map(|_| start).ok_or_else(no_field),
            cpu_pressure: Ok(Pressure { some: start, full: self.cpu_full.map(|_| start) }),
            io_pressure: Ok(Pressure { some: start, full: Some(start) }),
            probe_loop: Ok(Loop::default()),
        };
        let after = Sample {
            at: ms(11_000),
            host: host(busy, 20_000 - busy - self.steal, self.steal),
            used: Ok(start + ms(self.used)),
            limit: Ok(Some(HALF_A_CORE)),
            weight: Ok(Weight { value: 100, default: 100 }),
            scope: Scope::Container,
            throttle_inside: Ok(BTreeMap::new()),
            memory_pressure: Ok(Pressure { some: start, full: Some(start) }),
            disk_operations: Ok(900),
            throttle: Ok(Throttle {
                periods: 150,
                throttled_periods: 7 + self.throttled.div_ceil(100),
                time: start + ms(self.throttled),
            }),
            throttled_any_level: self
                .throttled_any_level
                .map(|t| start + ms(t))
                .ok_or_else(no_field),
            cpu_pressure: Ok(Pressure {
                some: start + ms(self.cpu_some),
                full: self.cpu_full.map(|f| start + ms(f)),
            }),
            io_pressure: Ok(Pressure {
                some: start + ms(self.io_some),
                full: Some(start + ms(self.io_some)),
            }),
            probe_loop: Ok(Loop {
                on_cpu: ms(200),
                waiting: ms(self.loop_wait),
                unit: Some(UnitTime {
                    count: 40,
                    planned: ms(5),
                    best: ms(5),
                    p90: Duration::from_micros(self.loop_p90_us),
                }),
                slept: ms(9_790),
            }),
        };
        (before, after)
    }

    fn report(&self) -> Report {
        let (before, after) = self.samples();
        classify(&before, &after)
    }
}

#[test]
fn quiet_container_shows_no_slowdown() {
    let r = QUIET.report();
    assert_eq!(r.verdict, Verdict::NoSlowdownSeen, "{r:?}");
    assert!(r.causes.is_empty() && r.unclear.is_empty(), "{r:?}");
}

#[test]
fn neighbour_on_the_same_cpus_is_others_on_host() {
    let r = Window { used: 5_000, others: 15_000, cpu_some: 4_900, cpu_full: Some(4_900), ..QUIET }
        .report();
    assert_eq!(r.causes, [Cause::OthersOnHost], "{r:?}");
    assert_eq!(r.verdict, Verdict::CauseFound);
}

#[test]
fn own_limit_alone_is_not_blamed_on_a_neighbour() {
    // Throttled time also shows up as CPU pressure. That is the main trap.
    let r = Window {
        used: 5_000,
        throttled: 5_000,
        throttled_any_level: Some(5_000),
        cpu_some: 5_000,
        cpu_full: Some(5_000),
        ..QUIET
    }
    .report();
    assert_eq!(r.causes, [Cause::OwnCpuLimit], "{r:?}");
}

#[test]
fn limit_and_neighbour_together_are_both_reported() {
    let r = Window {
        used: 2_500,
        others: 17_000,
        throttled: 4_000,
        throttled_any_level: Some(4_000),
        cpu_some: 7_000,
        cpu_full: Some(7_000),
        ..QUIET
    }
    .report();
    assert_eq!(r.causes, [Cause::OthersOnHost, Cause::OwnCpuLimit], "{r:?}");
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
    assert_eq!(r.causes, [Cause::CpuLimitAbove], "{r:?}");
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
    assert!(r.unclear.contains(&Unclear::OutsideNotIdentified));
}

#[test]
fn outside_wait_that_others_cannot_explain_is_unclear() {
    // Nobody else used the CPUs, so "others" would contradict the host's own numbers.
    let r = Window { used: 5_000, others: 100, cpu_some: 5_000, cpu_full: Some(5_000), ..QUIET }
        .report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(r.unclear, [Unclear::OutsideNotIdentified]);
}

#[test]
fn own_threads_competing_are_not_blamed_on_the_host() {
    let r =
        Window { used: 19_800, others: 100, cpu_some: 9_900, cpu_full: Some(60), ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(r.unclear, [Unclear::OwnThreadsCompeting]);
}

#[test]
fn neighbour_that_fills_a_whole_cpu_is_found() {
    // From a real run: the kernel put both of our threads on one CPU and the neighbour on the
    // other. Our threads then wait for each other, but only because the other CPU was taken.
    let r = Window { used: 10_000, others: 9_900, cpu_some: 9_990, cpu_full: Some(0), ..QUIET }
        .report();
    assert_eq!(r.causes, [Cause::OthersOnHost], "{r:?}");
    assert_eq!(r.unclear, [Unclear::OwnThreadsCompeting]);
}

#[test]
fn a_neighbour_is_not_blamed_for_queues_while_a_cpu_was_free() {
    let r = Window { used: 10_000, others: 5_000, cpu_some: 5_000, cpu_full: Some(0), ..QUIET }
        .report();
    assert_eq!(r.causes.len(), 0, "{r:?}");
    assert_eq!(r.unclear, [Unclear::OwnThreadsCompeting]);
}

#[test]
fn limit_that_may_hide_a_neighbour_says_so() {
    // From a real run with both. The pauses add up over two CPUs to more than the wait.
    let both = Window {
        used: 5_020,
        others: 14_980,
        throttled: 9_990,
        throttled_any_level: Some(9_990),
        cpu_some: 7_750,
        cpu_full: Some(7_700),
        ..QUIET
    };
    let r = both.report();
    assert_eq!(r.causes, [Cause::OwnCpuLimit], "{r:?}");
    assert_eq!(r.unclear, [Unclear::MixedWithLimit]);

    let r = Window { others: 0, ..both }.report();
    assert_eq!(r.unclear, [], "nobody else was there: {r:?}");
}

#[test]
fn small_waits_count_when_the_container_did_little_work() {
    // 1 s of work with 0.4 s of waiting: every request took about 40% longer.
    let r = Window { used: 1_000, others: 18_500, cpu_some: 400, cpu_full: Some(400), ..QUIET }
        .report();
    assert_eq!(r.causes, [Cause::OthersOnHost], "{r:?}");
}

#[test]
fn disk_wait_is_reported() {
    let r = Window { io_some: 8_000, ..QUIET }.report();
    assert_eq!(r.causes, [Cause::DiskWait], "{r:?}");
}

#[test]
fn steal_is_reported() {
    let r = Window { used: 8_000, others: 200, steal: 4_000, steal_before: 10, ..QUIET }.report();
    assert_eq!(r.causes, [Cause::HypervisorSteal], "{r:?}");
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
    assert_eq!(r.unclear, [Unclear::WaitNotSplit]);
}

#[test]
fn loop_that_waits_without_container_pressure_is_unclear() {
    let r = Window { loop_wait: 150, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(r.unclear, [Unclear::LoopWaited]);
}

#[test]
fn work_rate_changes_without_a_wait_are_unclear() {
    let r = Window { loop_p90_us: 9_000, ..QUIET }.report();
    assert_eq!(r.verdict, Verdict::CannotTell, "{r:?}");
    assert_eq!(r.unclear, [Unclear::WorkRateVaried]);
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
    let cases: [(&str, Report); 4] = [
        ("cpu pressure", quiet_but(|b, _| b.cpu_pressure = unreadable())),
        ("io pressure", quiet_but(|_, a| a.io_pressure = unreadable())),
        ("throttle", quiet_but(|_, a| a.throttle = unreadable())),
        ("host", quiet_but(|b, _| b.host = unreadable())),
    ];
    for (name, r) in cases {
        assert_eq!(r.verdict, Verdict::CannotTell, "{name}: {r:?}");
        assert_eq!(r.unclear, [Unclear::SignalsMissing], "{name}");
    }
}

#[test]
fn limit_is_still_found_when_other_signals_are_missing() {
    // cgroup v1: throttling is readable, pressure is not.
    let (mut before, mut after) = Window { used: 5_000, throttled: 5_000, ..QUIET }.samples();
    for s in [&mut before, &mut after] {
        s.cpu_pressure = Err(Missing::CgroupV1);
        s.io_pressure = Err(Missing::CgroupV1);
        s.throttled_any_level = Err(Missing::CgroupV1);
    }
    let r = classify(&before, &after);
    assert_eq!(r.causes, [Cause::OwnCpuLimit], "{r:?}");
    assert!(r.unclear.contains(&Unclear::SignalsMissing));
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
            cpus.insert(3, CpuTime::default());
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
    let (_, after) =
        Window { throttled: 5_000, cpu_some: 5_000, cpu_full: Some(5_000), ..QUIET }.samples();
    let r = classify(&after, &after);
    assert_eq!(r.verdict, Verdict::CannotTell);
    assert_eq!(r.causes.len(), 0);
}

#[test]
fn the_text_says_how_much_each_part_weighs() {
    // From a real run: four busy threads of our own and a small neighbour on two CPUs.
    let r = Window { used: 18_000, others: 2_000, cpu_some: 6_210, cpu_full: Some(990), ..QUIET }
        .report();
    let page = text(&r);
    let headline = page.lines().next().unwrap();
    assert!(headline.contains("others on the host"), "{headline}");
    assert!(headline.contains("its own threads also waited for each other"), "{headline}");
    assert!(page.contains("At least 0.99 s of the 10.0 s."), "{page}");
    assert!(page.contains("About 5.22 s of the 10.0 s."), "{page}");
}
