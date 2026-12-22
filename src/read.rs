//! Reads one sample from `/proc` and `/sys/fs/cgroup`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::sample::{CpuTime, Missing, Pressure, Reading, Sample, Throttle};

/// `/proc/stat` counts in `USER_HZ`, which is 100 per second on x86 and Arm Linux.
const TICK_MILLIS: u64 = 10;

/// Where the kernel files are. Tests point it at a copy.
#[derive(Debug, Clone)]
pub struct Source {
    pub proc: PathBuf,
    pub cgroup: PathBuf,
}

impl Default for Source {
    fn default() -> Self {
        Self { proc: "/proc".into(), cgroup: "/sys/fs/cgroup".into() }
    }
}

enum Cgroup {
    V1(PathBuf),
    V2(PathBuf),
}

impl Source {
    /// Reads everything except the probe's own loop.
    #[must_use]
    pub fn sample(&self, at: Duration) -> Sample {
        let mut sample = Sample {
            at,
            host: self.host(),
            used: Err(Missing::CgroupV1),
            limit_millicores: Err(Missing::CgroupV1),
            throttle: Err(Missing::CgroupV1),
            throttled_any_level: Err(Missing::CgroupV1),
            cpu_pressure: Err(Missing::CgroupV1),
            io_pressure: Err(Missing::CgroupV1),
            probe_loop: Err(Missing::Implausible("the loop did not run")),
        };
        match self.find_cgroup() {
            Ok(Cgroup::V2(dir)) => {
                let stat = dir.join("cpu.stat");
                sample.used = field(&stat, "usage_usec").map(Duration::from_micros);
                sample.throttle = throttle(&stat, "throttled_usec", Duration::from_micros);
                sample.throttled_any_level =
                    field(&dir.join("cpu.stat.local"), "throttled_usec").map(Duration::from_micros);
                sample.limit_millicores = limit_v2(&dir.join("cpu.max"));
                sample.cpu_pressure = pressure(&dir.join("cpu.pressure"));
                sample.io_pressure = pressure(&dir.join("io.pressure"));
            }
            Ok(Cgroup::V1(dir)) => {
                sample.used = number(&dir.join("cpuacct.usage")).map(Duration::from_nanos);
                sample.throttle =
                    throttle(&dir.join("cpu.stat"), "throttled_time", Duration::from_nanos);
                sample.limit_millicores = limit_v1(&dir);
            }
            Err(e) => {
                sample.used = Err(e.clone());
                sample.limit_millicores = Err(e.clone());
                sample.throttle = Err(e.clone());
                sample.throttled_any_level = Err(e.clone());
                sample.cpu_pressure = Err(e.clone());
                sample.io_pressure = Err(e);
            }
        }
        sample
    }

    /// Run-queue numbers of the calling thread: time on a CPU and time waiting for one.
    ///
    /// # Errors
    /// When the kernel does not expose them.
    pub fn this_thread(&self) -> Reading<(Duration, Duration)> {
        let path = self.proc.join("thread-self/schedstat");
        let text = read(&path)?;
        let mut fields = text.split_ascii_whitespace().map_while(|f| f.parse().ok());
        match (fields.next(), fields.next()) {
            (Some(on_cpu), Some(waiting)) => {
                Ok((Duration::from_nanos(on_cpu), Duration::from_nanos(waiting)))
            }
            _ => Err(Missing::NoField { path, field: "run-queue delay" }),
        }
    }

    fn host(&self) -> Reading<BTreeMap<u32, CpuTime>> {
        let path = self.proc.join("stat");
        if let Some(by) = self.mounted_over("/proc/stat") {
            return Err(Missing::Masked { path, by });
        }
        let allowed = self.allowed_cpus()?;
        let bad = || Missing::NoField { path: path.clone(), field: "a line for every allowed CPU" };
        let mut cpus = BTreeMap::new();
        for line in read(&path)?.lines() {
            let mut words = line.split_ascii_whitespace();
            let id = words.next().and_then(|w| w.strip_prefix("cpu")).and_then(|w| w.parse().ok());
            let Some(id) = id.filter(|id| allowed.contains(id)) else { continue };
            let ticks: Vec<u64> = words.map_while(|w| w.parse().ok()).collect();
            // user nice system idle iowait irq softirq steal; guest time is already in user.
            let [user, nice, system, idle, iowait, irq, softirq, steal, ..] = ticks[..] else {
                return Err(bad());
            };
            let time = |ticks: &[u64]| -> Duration {
                ticks.iter().map(|t| Duration::from_millis(t.saturating_mul(TICK_MILLIS))).sum()
            };
            cpus.insert(
                id,
                CpuTime {
                    busy: time(&[user, nice, system, irq, softirq]),
                    idle: time(&[idle, iowait]),
                    steal: time(&[steal]),
                },
            );
        }
        if cpus.is_empty() || cpus.len() != allowed.len() {
            return Err(bad());
        }
        Ok(cpus)
    }

    fn allowed_cpus(&self) -> Reading<BTreeSet<u32>> {
        let path = self.proc.join("self/status");
        let text = read(&path)?;
        text.lines()
            .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
            .and_then(|list| cpu_list(list.trim()))
            .ok_or(Missing::NoField { path, field: "Cpus_allowed_list" })
    }

    /// The file system type mounted exactly on `target`, for example `fuse.lxcfs`.
    fn mounted_over(&self, target: &str) -> Option<String> {
        let text = read(&self.proc.join("self/mountinfo")).ok()?;
        text.lines().find_map(|line| {
            let (mount, fs) = line.split_once(" - ")?;
            (mount.split(' ').nth(4)? == target).then(|| fs.split(' ').next().map(String::from))?
        })
    }

    fn find_cgroup(&self) -> Reading<Cgroup> {
        let text = read(&self.proc.join("self/cgroup"))?;
        let mut v2 = None;
        for line in text.lines() {
            let mut parts = line.splitn(3, ':');
            let (Some(_), Some(controllers), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if controllers.split(',').any(|c| c == "cpu") {
                for name in [controllers, "cpu,cpuacct", "cpu"] {
                    let mount = self.cgroup.join(name);
                    if let Some(dir) = inside(&mount, path, "cpu.stat") {
                        return Ok(Cgroup::V1(dir));
                    }
                }
            } else if controllers.is_empty() {
                v2 = inside(&self.cgroup, path, "cpu.stat");
            }
        }
        let dir = v2.ok_or_else(|| Missing::NoField {
            path: self.cgroup.clone(),
            field: "cpu.stat for this container",
        })?;
        // This file exists in every cgroup except the root one.
        if dir.join("cgroup.type").exists() {
            Ok(Cgroup::V2(dir))
        } else {
            Err(Missing::RootCgroup)
        }
    }
}

/// The cgroup's own directory. In a container the mount usually starts at that cgroup already.
fn inside(mount: &Path, path: &str, file: &str) -> Option<PathBuf> {
    [mount.join(path.trim_start_matches('/')), mount.to_path_buf()]
        .into_iter()
        .find(|dir| !path.contains("..") && dir.join(file).exists())
}

fn read(path: &Path) -> Reading<String> {
    fs::read_to_string(path)
        .map_err(|e| Missing::Unreadable { path: path.to_path_buf(), kind: e.kind() })
}

fn number(path: &Path) -> Reading<u64> {
    let field = "a number";
    read(path)?.trim().parse().map_err(|_| Missing::NoField { path: path.to_path_buf(), field })
}

fn field(path: &Path, field: &'static str) -> Reading<u64> {
    read(path)?
        .lines()
        .find_map(|l| l.strip_prefix(field)?.strip_prefix(' ')?.trim().parse().ok())
        .ok_or(Missing::NoField { path: path.to_path_buf(), field })
}

fn throttle(path: &Path, time: &'static str, unit: fn(u64) -> Duration) -> Reading<Throttle> {
    Ok(Throttle {
        periods: field(path, "nr_periods")?,
        throttled_periods: field(path, "nr_throttled")?,
        time: field(path, time).map(unit)?,
    })
}

fn limit_v2(path: &Path) -> Reading<Option<u64>> {
    let text = read(path)?;
    let bad = Missing::NoField { path: path.to_path_buf(), field: "quota and period" };
    let (quota, period) = text.trim().split_once(' ').ok_or(bad.clone())?;
    if quota == "max" {
        return Ok(None);
    }
    let quota = quota.parse().ok();
    millicores(quota, period.parse().ok()).map(Some).ok_or(bad)
}

fn limit_v1(dir: &Path) -> Reading<Option<u64>> {
    let path = dir.join("cpu.cfs_quota_us");
    if read(&path)?.trim() == "-1" {
        return Ok(None);
    }
    let period = number(&dir.join("cpu.cfs_period_us"))?;
    millicores(Some(number(&path)?), Some(period))
        .map(Some)
        .ok_or(Missing::NoField { path, field: "quota" })
}

fn millicores(quota: Option<u64>, period: Option<u64>) -> Option<u64> {
    quota?.checked_mul(1_000)?.checked_div(period?)
}

fn pressure(path: &Path) -> Reading<Pressure> {
    let text = read(path)?;
    let total = |kind: &str| {
        text.lines()
            .find(|l| l.starts_with(kind))?
            .rsplit_once("total=")
            .and_then(|(_, n)| n.trim().parse().ok())
            .map(Duration::from_micros)
    };
    let some =
        total("some ").ok_or(Missing::NoField { path: path.to_path_buf(), field: "total" })?;
    Ok(Pressure { some, full: total("full ") })
}

/// Parses `0-3,7`.
fn cpu_list(text: &str) -> Option<BTreeSet<u32>> {
    let mut cpus = BTreeSet::new();
    for part in text.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        cpus.extend(first.parse().ok()?..=last.parse::<u32>().ok()?);
    }
    Some(cpus)
}
