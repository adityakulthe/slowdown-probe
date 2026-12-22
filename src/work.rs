//! A small fixed piece of work, repeated during the window, as a direct check on the counters.

use std::hint::black_box;
use std::thread;
use std::time::{Duration, Instant};

use crate::classify::{classify, Report};
use crate::read::Source;
use crate::sample::{Limit, Loop, Missing, Reading, UnitTime};

const UNIT: Duration = Duration::from_millis(5);
/// One unit per period costs about 2% of one CPU.
const PERIOD: Duration = Duration::from_millis(250);

/// Repeats the same integer work, sized to take about 5 ms on this machine.
#[derive(Debug, Clone, Copy)]
pub struct Work {
    rounds: u32,
}

impl Work {
    /// Sizes the work. The fastest of several tries is used, because tries can be interrupted.
    #[must_use]
    pub fn calibrate(source: &Source) -> Self {
        const TRIAL: u32 = 50_000;
        let best = (0..10).map(|_| Self { rounds: TRIAL }.run()).min().unwrap_or(UNIT);
        if let Some(limit) = source.tightest_limit() {
            // Do not start the window with a budget that the tries have used up.
            thread::sleep(limit.period.min(Duration::from_secs(1)));
        }
        Self { rounds: TRIAL }.scaled(UNIT, best)
    }

    /// The work that takes `to` when this one takes `from`.
    fn scaled(self, to: Duration, from: Duration) -> Self {
        let scale = to.as_secs_f64() / from.as_secs_f64().max(1e-6);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the value is clamped to a range that fits"
        )]
        let rounds = (f64::from(self.rounds) * scale).clamp(1_000.0, 1e9) as u32;
        Self { rounds }
    }

    fn run(self) -> Duration {
        let start = Instant::now();
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..self.rounds {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x = black_box(x);
        }
        start.elapsed()
    }
}

/// How long one unit may take, so that the probe does not run into the CPU limit by itself.
///
/// `None` under a very small limit, where reading the counters already uses a good part of it.
fn unit_for(limit: Option<Limit>) -> Option<Duration> {
    const SMALLEST_QUOTA: Duration = Duration::from_millis(5);
    let Some(limit) = limit else { return Some(UNIT) };
    (limit.quota >= SMALLEST_QUOTA).then(|| (limit.quota / 20).min(UNIT))
}

/// Measures for `window` and classifies it. The calling thread also runs the fixed work.
#[must_use]
pub fn measure(source: &Source, work: Work, window: Duration) -> Report {
    let start = Instant::now();
    let mut before = source.sample(start.elapsed());
    // The kernel adds up a thread's CPU time at its next timer tick or sleep. A new thread can read
    // zero until then, so only the reading after the window can show a counter that does not work.
    before.probe_loop =
        source.this_thread().map(|(on_cpu, waiting)| Loop { on_cpu, waiting, ..Loop::default() });

    let planned = unit_for(source.tightest_limit());
    let mut units = Vec::new();
    let mut slept = Duration::ZERO;
    let mut sleep = |time| {
        thread::sleep(time);
        slept += time;
    };
    let mut next = Duration::ZERO;
    while next < window {
        sleep(next.saturating_sub(start.elapsed()));
        if start.elapsed() >= window {
            break;
        }
        units.extend(planned.and_then(|unit| one_unit(source, work.scaled(unit, UNIT))));
        // Skip missed turns instead of catching up with a burst of work.
        while next <= start.elapsed() {
            next += PERIOD;
        }
    }
    sleep(window.saturating_sub(start.elapsed()));

    let mut after = source.sample(start.elapsed());
    after.probe_loop = loop_totals(source, slept, planned.and_then(|p| unit_time(units, p)));
    classify(&before, &after)
}

/// Time for one unit without the time spent queued for a CPU.
///
/// The queue counter and the clock cannot be read at the same instant. When the thread loses the
/// CPU between the two reads, that wait would be taken off the wrong interval, so such a unit is
/// dropped. The loop's total waiting time still includes it.
fn one_unit(source: &Source, work: Work) -> Option<Duration> {
    let outer = Instant::now();
    let (_, queued_before) = source.this_thread().ok()?;
    let wall = work.run();
    let (_, queued_after) = source.this_thread().ok()?;
    clean_unit(wall, outer.elapsed(), queued_after.checked_sub(queued_before)?)
}

fn clean_unit(wall: Duration, with_reads: Duration, queued: Duration) -> Option<Duration> {
    const READS_MAX: Duration = Duration::from_micros(500);
    (with_reads.saturating_sub(wall) <= READS_MAX).then(|| wall.checked_sub(queued)).flatten()
}

fn loop_totals(source: &Source, slept: Duration, unit: Option<UnitTime>) -> Reading<Loop> {
    let (on_cpu, waiting) = source.this_thread()?;
    if on_cpu.is_zero() {
        return Err(Missing::Implausible("this thread's schedstat is all zero"));
    }
    Ok(Loop { on_cpu, waiting, slept, unit })
}

fn unit_time(mut units: Vec<Duration>, planned: Duration) -> Option<UnitTime> {
    units.sort_unstable();
    Some(UnitTime {
        count: u32::try_from(units.len()).unwrap_or(u32::MAX),
        planned,
        best: *units.first()?,
        p90: *units.get((units.len() - 1) * 9 / 10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loop_is_small_compared_with_the_limit() {
        let ms = Duration::from_millis;
        let limit = |quota| Some(Limit { quota, period: ms(100) });
        assert_eq!(unit_for(None), Some(ms(5)));
        assert_eq!(unit_for(limit(ms(400))), Some(ms(5)));
        assert_eq!(unit_for(limit(ms(20))), Some(ms(1)));
        assert_eq!(unit_for(limit(ms(5))), Some(Duration::from_micros(250)));
        assert_eq!(unit_for(limit(ms(4))), None, "even a short loop would cause pauses");
    }

    #[test]
    fn the_time_asleep_is_counted() {
        let dir = std::env::temp_dir().join(format!("slowdown-probe-work-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("thread-self")).unwrap();
        std::fs::write(dir.join("thread-self/schedstat"), "1000 0 1\n").unwrap();
        let source = Source { proc: dir.clone(), cgroup: "/nonexistent".into() };
        let window = Duration::from_millis(600);
        let report = measure(&source, Work { rounds: 1_000 }, window);
        std::fs::remove_dir_all(&dir).unwrap();
        let slept = report.numbers.probe_loop.unwrap().slept;
        assert!(slept > window.mul_f64(0.9) && slept <= window, "{slept:?}");
    }

    #[test]
    fn a_new_thread_may_start_at_zero_but_not_stay_there() {
        let dir = std::env::temp_dir().join(format!("slowdown-probe-fresh-{}", std::process::id()));
        let file = dir.join("thread-self/schedstat");
        std::fs::create_dir_all(dir.join("thread-self")).unwrap();
        let source = Source { proc: dir.clone(), cgroup: "/nonexistent".into() };
        let ran = |later: &'static str| {
            std::fs::write(&file, "0 5000 1\n").unwrap();
            let file = file.clone();
            let kernel = thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                std::fs::write(file, later).unwrap();
            });
            let report = measure(&source, Work { rounds: 1_000 }, Duration::from_millis(400));
            kernel.join().unwrap();
            report.numbers.probe_loop.map(|l| l.on_cpu)
        };
        let (started, stayed) = (ran("7000000 5000 2\n"), ran("0 0 0\n"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(started, Ok(Duration::from_millis(7)));
        assert!(matches!(stayed, Err(Missing::Implausible(_))), "{stayed:?}");
    }

    #[test]
    fn a_wait_between_the_two_reads_drops_the_unit() {
        let ms = Duration::from_millis;
        assert_eq!(clean_unit(ms(9), ms(9), ms(4)), Some(ms(5)));
        // Seen in a real run: the 8 ms wait was not inside the 5 ms of work.
        assert_eq!(clean_unit(ms(5), ms(13), ms(8)), None);
        assert_eq!(clean_unit(ms(9), ms(13), ms(8)), None);
    }
}
