//! A small fixed piece of work, repeated during the window, as a direct check on the counters.

use std::hint::black_box;
use std::thread;
use std::time::{Duration, Instant};

use crate::classify::{classify, Report};
use crate::read::Source;
use crate::sample::{Loop, Missing, Reading};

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
    pub fn calibrate() -> Self {
        const TRIAL: u32 = 200_000;
        let best = (0..10).map(|_| Self { rounds: TRIAL }.run()).min().unwrap_or(UNIT);
        let scale = UNIT.as_secs_f64() / best.as_secs_f64().max(1e-6);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the value is clamped to a range that fits"
        )]
        let rounds = (f64::from(TRIAL) * scale).clamp(1_000.0, 1e9) as u32;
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

/// Measures for `window` and classifies it. The calling thread also runs the fixed work.
#[must_use]
pub fn measure(source: &Source, work: Work, window: Duration) -> Report {
    let start = Instant::now();
    let mut before = source.sample(start.elapsed());
    before.probe_loop = thread_totals(source, &[]);

    let mut units = Vec::new();
    let mut next = Duration::ZERO;
    while next < window {
        thread::sleep(next.saturating_sub(start.elapsed()));
        if start.elapsed() >= window {
            break;
        }
        units.extend(one_unit(source, work));
        // Skip missed turns instead of catching up with a burst of work.
        while next <= start.elapsed() {
            next += PERIOD;
        }
    }
    thread::sleep(window.saturating_sub(start.elapsed()));

    let mut after = source.sample(start.elapsed());
    after.probe_loop = thread_totals(source, &units);
    classify(&before, &after)
}

/// Time for one unit without the time spent queued for a CPU.
fn one_unit(source: &Source, work: Work) -> Reading<Duration> {
    let (_, queued_before) = source.this_thread()?;
    let wall = work.run();
    let (_, queued_after) = source.this_thread()?;
    Ok(wall.saturating_sub(queued_after.saturating_sub(queued_before)))
}

fn thread_totals(source: &Source, units: &[Duration]) -> Reading<Loop> {
    let (on_cpu, waiting) = source.this_thread()?;
    if on_cpu.is_zero() {
        return Err(Missing::Implausible("this thread's schedstat is all zero"));
    }
    let mut sorted = units.to_vec();
    sorted.sort_unstable();
    let unit_best = sorted.first().copied().unwrap_or_default();
    let unit_p90 = sorted.get(sorted.len() * 9 / 10).copied().unwrap_or_default();
    Ok(Loop { on_cpu, waiting, unit_best, unit_p90 })
}
