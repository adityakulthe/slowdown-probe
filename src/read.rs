//! Reads one sample from `/proc` and `/sys/fs/cgroup`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::classify::share;
use crate::sample::{CpuTime, Limit, Missing, Pressure, Reading, Sample, Scope, Throttle, Weight};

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
    V1(PathBuf, Scope),
    V2(PathBuf, Scope),
}

impl Source {
    /// Reads everything except the probe's own loop.
    #[must_use]
    pub fn sample(&self, at: Duration) -> Sample {
        steady(|| self.sample_once(at), || self.find_cgroup().and_then(|c| c.throttle()))
    }

    fn sample_once(&self, at: Duration) -> Sample {
        let none = |e: &Missing| Sample {
            at,
            scope: Scope::Container,
            host: self.host(),
            used: Err(e.clone()),
            limit: Err(e.clone()),
            weight: Err(e.clone()),
            throttle: Err(e.clone()),
            throttle_inside: Err(e.clone()),
            throttled_any_level: Err(e.clone()),
            cpu_pressure: Err(e.clone()),
            io_pressure: Err(e.clone()),
            memory_pressure: Err(e.clone()),
            disk_operations: Err(e.clone()),
            probe_loop: Err(Missing::Skipped("the loop did not run")),
        };
        let cgroup = match self.find_cgroup() {
            Ok(cgroup) => cgroup,
            Err(e) => return none(&e),
        };
        let mut sample = none(&Missing::CgroupV1);
        sample.throttle = cgroup.throttle();
        match &cgroup {
            Cgroup::V2(dir, scope) => {
                sample.scope = scope.clone();
                sample.used = field(&dir.join("cpu.stat"), "usage_usec").map(Duration::from_micros);
                sample.throttled_any_level =
                    field(&dir.join("cpu.stat.local"), "throttled_usec").map(Duration::from_micros);
                sample.cpu_pressure = pressure(&dir.join("cpu.pressure"));
                sample.limit = limit(&cgroup, dir);
                sample.weight =
                    number(&dir.join("cpu.weight")).map(|value| Weight { value, default: 100 });
                sample.io_pressure = pressure(&dir.join("io.pressure"));
                sample.memory_pressure = pressure(&dir.join("memory.pressure"));
                sample.disk_operations = disk_operations(&dir.join("io.stat"));
            }
            Cgroup::V1(dir, scope) => {
                sample.scope = scope.clone();
                sample.used = number(&dir.join("cpuacct.usage")).map(Duration::from_nanos);
                sample.throttled_any_level =
                    field(&dir.join("cpu.stat.local"), "throttled_time").map(Duration::from_nanos);
                sample.limit = limit(&cgroup, dir);
                sample.weight =
                    number(&dir.join("cpu.shares")).map(|value| Weight { value, default: 1_024 });
            }
        }
        sample.throttle_inside = cgroup.throttle_inside();
        sample
    }

    /// The tightest CPU limit between the probe's own cgroup and the top one it can see.
    #[must_use]
    pub fn tightest_limit(&self) -> Option<Limit> {
        let cgroup = self.find_cgroup().ok()?;
        let top = cgroup.dir();
        let text = read(&self.proc.join("self/cgroup")).ok()?;
        let path = cgroup_paths(&text).find_map(|(controllers, path)| {
            let v1 = controllers.split(',').any(|c| c == "cpu");
            let wanted = if matches!(cgroup, Cgroup::V1(..)) { v1 } else { controllers.is_empty() };
            wanted.then_some(path)
        })?;
        let own = top.join(path.trim_start_matches('/'));
        let own = if own.starts_with(top) && own.exists() && !path.contains("..") {
            own
        } else {
            top.to_path_buf()
        };
        own.ancestors()
            .take_while(|dir| dir.starts_with(top))
            .filter_map(|dir| limit(&cgroup, dir).ok().flatten())
            .min_by(|a, b| share(a.quota, a.period).total_cmp(&share(b.quota, b.period)))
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
        if let Some(by) = self.mounted_over("/proc/stat")? {
            return Err(Missing::Masked { path, by });
        }
        let allowed = self.allowed_cpus()?;
        let bad = |field| Missing::NoField { path: path.clone(), field };
        let mut cpus = BTreeMap::new();
        for line in read(&path)?.lines() {
            let mut words = line.split_ascii_whitespace();
            let id = words.next().and_then(|w| w.strip_prefix("cpu")).and_then(|w| w.parse().ok());
            let Some(id) = id.filter(|id| allowed.contains(id)) else { continue };
            let ticks: Vec<u64> = words.map_while(|w| w.parse().ok()).collect();
            // user nice system idle iowait irq softirq steal; guest time is already in user.
            let [user, nice, system, idle, iowait, irq, softirq, steal, ..] = ticks[..] else {
                return Err(bad("the steal column"));
            };
            let time = |ticks: &[u64]| -> Duration {
                ticks.iter().map(|t| Duration::from_millis(t.saturating_mul(TICK_MILLIS))).sum()
            };
            cpus.insert(
                id,
                CpuTime {
                    busy: time(&[user, nice, system]),
                    irq: time(&[irq, softirq]),
                    idle: time(&[idle, iowait]),
                    steal: time(&[steal]),
                },
            );
        }
        // The allowed list can name CPUs that are possible but not online. Those have no line.
        if cpus.is_empty() {
            return Err(bad("line for any allowed CPU"));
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
    fn mounted_over(&self, target: &str) -> Reading<Option<String>> {
        let text = read(&self.proc.join("self/mountinfo"))?;
        Ok(text.lines().find_map(|line| {
            let (mount, fs) = line.split_once(" - ")?;
            (mount.split(' ').nth(4)? == target).then(|| fs.split(' ').next().map(String::from))?
        }))
    }

    fn find_cgroup(&self) -> Reading<Cgroup> {
        let text = read(&self.proc.join("self/cgroup"))?;
        let mut v2 = None;
        for (controllers, path) in cgroup_paths(&text) {
            if controllers.split(',').any(|c| c == "cpu") {
                for name in [controllers, "cpu,cpuacct", "cpu"] {
                    let mount = self.cgroup.join(name);
                    // Only the machine's root has this file in cgroup v1.
                    let is_root = |dir: &Path| dir.join("release_agent").exists();
                    if let Some((dir, scope)) = top(&mount, path, is_root)? {
                        return Ok(Cgroup::V1(dir, scope));
                    }
                }
            } else if controllers.is_empty() {
                // In cgroup v2 every cgroup except the machine's root has this file.
                v2 = Some(top(&self.cgroup, path, |dir| !dir.join("cgroup.type").exists()));
            }
        }
        match v2.transpose()?.flatten() {
            Some((dir, scope)) => Ok(Cgroup::V2(dir, scope)),
            None => Err(Missing::NoField {
                path: self.cgroup.clone(),
                field: "cpu.stat for this container",
            }),
        }
    }
}

impl Cgroup {
    fn dir(&self) -> &Path {
        match self {
            Self::V1(dir, _) | Self::V2(dir, _) => dir,
        }
    }

    fn throttle(&self) -> Reading<Throttle> {
        self.throttle_of(self.dir())
    }

    fn throttle_of(&self, dir: &Path) -> Reading<Throttle> {
        let stat = dir.join("cpu.stat");
        match self {
            Self::V1(..) => throttle(&stat, "throttled_time", Duration::from_nanos),
            // Without the CPU controller there are no counters, because no limit can be set here.
            Self::V2(..) if controller_off(dir) => Ok(Throttle::default()),
            Self::V2(..) => throttle(&stat, "throttled_usec", Duration::from_micros),
        }
    }

    /// The counters of every limit below this cgroup. The kernel does not add them up.
    fn throttle_inside(&self) -> Reading<BTreeMap<PathBuf, (Throttle, Duration)>> {
        const MOST: usize = 2_000;
        let mut found = BTreeMap::new();
        let mut open = vec![self.dir().to_path_buf()];
        let mut seen = 0;
        while let Some(dir) = open.pop() {
            let children = match fs::read_dir(&dir) {
                Ok(children) => children,
                // A cgroup may be removed while this runs.
                Err(e) if e.kind() == io::ErrorKind::NotFound && dir != self.dir() => continue,
                Err(e) => return Err(Missing::Unreadable { path: dir, kind: e.kind() }),
            };
            for child in children.flatten() {
                if !child.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                seen += 1;
                if seen > MOST {
                    return Err(Missing::Skipped("too many cgroups inside this container"));
                }
                let dir = child.path();
                match self.throttle_of(&dir) {
                    Ok(t) if t.periods > 0 => {
                        let period = limit(self, &dir).ok().flatten().map_or(LONGEST, |l| l.period);
                        found.insert(dir.clone(), (t, period));
                    }
                    Err(e) if dir.exists() => return Err(e),
                    _ => {}
                }
                open.push(dir);
            }
        }
        Ok(found)
    }
}

/// Takes a sample at a moment when no limit pause ends.
///
/// The files cannot be read at one instant. A pause that ends between two of them would look like
/// a second limit or like a neighbour, so such a sample is taken again.
fn steady(sample: impl Fn() -> Sample, mut throttle: impl FnMut() -> Reading<Throttle>) -> Sample {
    const TRIES: usize = 4;
    let mut taken = sample();
    for _ in 1..TRIES {
        if throttle() == taken.throttle {
            break;
        }
        taken = sample();
    }
    taken
}

/// The longest limit period the kernel accepts.
const LONGEST: Duration = Duration::from_secs(1);

fn controller_off(dir: &Path) -> bool {
    !dir.join("cpu.max").exists()
        && field(&dir.join("cpu.stat"), "usage_usec").is_ok()
        && field(&dir.join("cpu.stat"), "nr_periods").is_err()
}

/// The controllers and the path of each line in `/proc/self/cgroup`.
fn cgroup_paths(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| line.split_once(':')?.1.split_once(':'))
}

/// The cgroup to measure under `mount`, if there is one.
///
/// In a container the mount normally starts at the container's own cgroup. The probe may run in a
/// smaller one below it (systemd, LXC, a container in a container), which is not the container.
/// When the whole machine's tree is mounted, only the probe's own cgroup can be named, and it is
/// not known whether that is the whole container.
fn top(
    mount: &Path,
    path: &str,
    is_root: impl Fn(&Path) -> bool,
) -> Reading<Option<(PathBuf, Scope)>> {
    let has = |dir: &Path| dir.join("cpu.stat").exists();
    let own = mount.join(path.trim_start_matches('/'));
    if has(mount) && !is_root(mount) {
        Ok(Some((mount.to_path_buf(), Scope::Container)))
    } else if path != "/" && !path.contains("..") && has(&own) {
        holds_this_process(&own)?;
        Ok(Some((own, Scope::Part(path.to_string()))))
    } else if has(mount) {
        Err(Missing::RootCgroup)
    } else {
        Ok(None)
    }
}

/// Checks that the kernel lists this process in `dir`.
///
/// The path in `/proc/self/cgroup` is relative to the cgroup namespace, but the mount may show the
/// machine's tree. The same path there can be a cgroup of somebody else.
fn holds_this_process(dir: &Path) -> Reading<()> {
    let path = dir.join("cgroup.procs");
    // The kernel does not list processes in a threaded cgroup, only threads. The first thread of a
    // process has the number of the process.
    let list = read(&path).or_else(|e| read(&dir.join("cgroup.threads")).map_err(|_| e))?;
    let own = std::process::id().to_string();
    if list.lines().any(|id| id == own) {
        Ok(())
    } else {
        Err(Missing::NoField { path, field: "entry for this process, so it is another cgroup" })
    }
}

/// Mount and program names can hold any bytes, so text that is not UTF-8 is not an error.
fn read(path: &Path) -> Reading<String> {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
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

fn limit(cgroup: &Cgroup, dir: &Path) -> Reading<Option<Limit>> {
    let (path, quota, period) = match cgroup {
        Cgroup::V2(..) if controller_off(dir) => return Ok(None),
        Cgroup::V2(..) => {
            let path = dir.join("cpu.max");
            let text = read(&path)?;
            let (quota, period) = text.trim().split_once(' ').unwrap_or_default();
            if quota == "max" {
                return Ok(None);
            }
            (path, quota.parse().ok(), period.parse().ok())
        }
        Cgroup::V1(..) => {
            let path = dir.join("cpu.cfs_quota_us");
            if read(&path)?.trim() == "-1" {
                return Ok(None);
            }
            let quota = number(&path)?;
            (path, Some(quota), Some(number(&dir.join("cpu.cfs_period_us"))?))
        }
    };
    let micros = |n: Option<u64>| n.filter(|n| *n > 0).map(Duration::from_micros);
    match (micros(quota), micros(period)) {
        (Some(quota), Some(period)) => Ok(Some(Limit { quota, period })),
        _ => Err(Missing::NoField { path, field: "quota and period" }),
    }
}

/// Reads and writes over all disks. The file is empty before the first one.
fn disk_operations(path: &Path) -> Reading<u64> {
    let text = read(path)?;
    let count = |word: &str| {
        word.strip_prefix("rios=").or_else(|| word.strip_prefix("wios="))?.parse::<u64>().ok()
    };
    Ok(text.split_ascii_whitespace().filter_map(count).sum())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_sample_is_taken_again_when_a_pause_ends_while_reading() {
        let source = Source { proc: "/nonexistent".into(), cgroup: "/nonexistent".into() };
        let periods = Cell::new(0);
        let counters = |n| Ok(Throttle { periods: n, ..Throttle::default() });
        let sample = || Sample { throttle: counters(periods.get()), ..source.sample_once(LONGEST) };
        // One period ends after the first sample, none after the second.
        let mut ends = [1, 0].into_iter();
        let taken = steady(sample, || {
            periods.set(periods.get() + ends.next().unwrap_or(0));
            counters(periods.get())
        });
        assert_eq!(taken.throttle, counters(1));
    }
}
