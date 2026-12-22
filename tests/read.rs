//! The reader against small copies of `/proc` and `/sys/fs/cgroup`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use slowdown_probe::read::Source;
use slowdown_probe::sample::{Limit, Missing, Pressure, Scope, Throttle, Weight};

/// A directory that is removed when the test ends.
struct Tree(PathBuf);

impl Tree {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let dir =
            std::env::temp_dir().join(format!("slowdown-probe-{}-{name}", std::process::id()));
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(dir)
    }

    fn source(&self) -> Source {
        Source { proc: self.0.join("proc"), cgroup: self.0.join("cg") }
    }

    fn path(&self, p: impl AsRef<Path>) -> PathBuf {
        self.0.join(p)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const HALF_A_CORE: Limit =
    Limit { quota: Duration::from_millis(50), period: Duration::from_millis(100) };

const STAT: &str = "cpu  60 0 20 900 40 3 7 50 0 0
cpu0 10 1 5 400 20 1 2 0 0 0
cpu1 20 0 5 300 10 1 2 30 5 0
cpu3 30 0 10 200 10 1 3 20 0 0
intr 1 2 3
";
const STATUS: &str = "Name:\tx\nCpus_allowed:\ta\nCpus_allowed_list:\t1-1,3\n";
const V2_STAT: &str = "usage_usec 1500000\nuser_usec 1\nsystem_usec 2\nnr_periods 40\n\
                       nr_throttled 6\nthrottled_usec 250000\nnr_bursts 0\nburst_usec 0\n";
const PRESSURE: &str = "some avg10=1.00 avg60=0.00 avg300=0.00 total=8053\n\
                        full avg10=0.00 avg60=0.00 avg300=0.00 total=7001\n";

fn v2_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("proc/stat", STAT),
        ("proc/self/status", STATUS),
        ("proc/self/mountinfo", "1 2 0:5 / /proc rw - proc proc rw\n"),
        ("proc/self/cgroup", "0::/\n"),
        ("proc/thread-self/schedstat", "5000000 2000000 17\n"),
        ("cg/cgroup.type", "domain\n"),
        ("cg/cpu.stat", V2_STAT),
        ("cg/cpu.stat.local", "throttled_usec 260000\n"),
        ("cg/cpu.max", "50000 100000\n"),
        ("cg/cpu.pressure", PRESSURE),
        ("cg/io.pressure", PRESSURE),
        ("cg/memory.pressure", PRESSURE),
        ("cg/io.stat", "8:0 rbytes=9 wbytes=9 rios=30 wios=4 dbytes=0 dios=7\n7:1 rios=1 wios=0\n"),
        ("cg/cpu.weight", "79\n"),
    ]
}

#[test]
fn reads_a_cgroup_v2_container() {
    let t = Tree::new("v2", &v2_files());
    let s = t.source().sample(Duration::from_secs(9));
    assert_eq!(s.at, Duration::from_secs(9));
    assert_eq!(s.used, Ok(Duration::from_millis(1_500)));
    assert_eq!(s.limit, Ok(Some(HALF_A_CORE)));
    let throttle = Throttle { periods: 40, throttled_periods: 6, time: Duration::from_millis(250) };
    assert_eq!(s.throttle, Ok(throttle));
    assert_eq!(s.throttled_any_level, Ok(Duration::from_millis(260)));
    let p =
        Pressure { some: Duration::from_micros(8_053), full: Some(Duration::from_micros(7_001)) };
    assert_eq!(s.cpu_pressure, Ok(p));
    assert_eq!(s.io_pressure, Ok(p));
    assert_eq!(s.memory_pressure, Ok(p));
    assert_eq!(s.disk_operations, Ok(35));
    assert_eq!(s.weight, Ok(Weight { value: 79, default: 100 }));
    assert_eq!(s.scope, Scope::Container);
    assert_eq!(s.throttle_inside, Ok(BTreeMap::new()));

    // Only CPUs 1 and 3 are allowed. Guest time is inside user time and must not count twice.
    let host = s.host.unwrap();
    assert_eq!(host.keys().copied().collect::<Vec<_>>(), [1, 3]);
    assert_eq!(host[&1].busy, Duration::from_millis(250));
    assert_eq!(host[&1].irq, Duration::from_millis(30));
    assert_eq!(host[&1].idle, Duration::from_millis(3_100));
    assert_eq!(host[&1].steal, Duration::from_millis(300));
}

#[test]
fn no_limit_is_not_the_same_as_unknown_limit() {
    let mut files = v2_files();
    files.push(("cg/cpu.max", "max 100000\n"));
    let t = Tree::new("nolimit", &files);
    assert_eq!(t.source().sample(Duration::ZERO).limit, Ok(None));
    fs::remove_file(t.path("cg/cpu.max")).unwrap();
    assert!(t.source().sample(Duration::ZERO).limit.is_err());
}

#[test]
fn follows_the_path_when_the_whole_tree_is_visible() {
    let mut files = v2_files();
    files.retain(|(p, _)| !p.starts_with("cg/") && *p != "proc/self/cgroup");
    files.extend([
        ("proc/self/cgroup", "0::/box/one\n"),
        ("cg/cpu.stat", "usage_usec 99\n"),
        ("cg/box/one/cgroup.type", "domain\n"),
        ("cg/box/one/cpu.stat", V2_STAT),
    ]);
    let own = format!("1\n{}\n", std::process::id());
    files.push(("cg/box/one/cgroup.procs", &own));
    let t = Tree::new("nested", &files);
    let s = t.source().sample(Duration::ZERO);
    assert_eq!(s.used, Ok(Duration::from_millis(1_500)));
    assert_eq!(s.scope, Scope::Part("/box/one".into()));
    assert!(matches!(s.cpu_pressure, Err(Missing::Unreadable { .. })), "{:?}", s.cpu_pressure);
}

/// The host's tree is mounted, but `/proc/self/cgroup` is relative to the container's namespace.
/// Then the same path on the host can be somebody else's cgroup.
#[test]
fn a_cgroup_that_does_not_hold_this_process_is_not_measured() {
    let mut files = v2_files();
    files.retain(|(p, _)| *p != "cg/cgroup.type" && *p != "proc/self/cgroup");
    files.extend([
        ("proc/self/cgroup", "0::/system.slice\n"),
        ("cg/system.slice/cgroup.type", "domain\n"),
        ("cg/system.slice/cpu.stat", V2_STAT),
        ("cg/system.slice/io.pressure", PRESSURE),
    ]);
    // This process's number with one more digit: only a whole line counts.
    let (own, others) =
        (format!("{}\n", std::process::id()), format!("1{}\n0\n", std::process::id()));
    let used = |name, more: &[(&'static str, &str)]| {
        let t = Tree::new(name, &[&files[..], more].concat());
        let s = t.source().sample(Duration::ZERO);
        assert_eq!(s.used.is_ok(), s.io_pressure.is_ok());
        s.used
    };
    let procs = "cg/system.slice/cgroup.procs";
    assert!(matches!(used("others", &[(procs, &others)]), Err(Missing::NoField { .. })));
    assert!(used("unknown", &[]).is_err(), "no list of processes: not known, so not used");
    assert!(used("own", &[(procs, &own)]).is_ok());
    // In a threaded cgroup the kernel refuses to list processes, but it lists threads.
    assert!(used("threads", &[("cg/system.slice/cgroup.threads", &own)]).is_ok());
}

#[test]
fn the_machines_root_cgroup_is_not_a_container() {
    let mut files = v2_files();
    files.retain(|(p, _)| *p != "cg/cgroup.type");
    let t = Tree::new("root", &files);
    let s = t.source().sample(Duration::ZERO);
    assert_eq!(s.used, Err(Missing::RootCgroup));
    assert_eq!(s.throttle, Err(Missing::RootCgroup));
    assert_eq!(s.cpu_pressure, Err(Missing::RootCgroup));
}

#[test]
fn reads_what_cgroup_v1_has() {
    let t = Tree::new(
        "v1",
        &[
            ("proc/self/cgroup", "5:cpu,cpuacct:/docker/abc\n3:memory:/docker/abc\n0::/x\n"),
            ("cg/cpu,cpuacct/cpu.stat", "nr_periods 9\nnr_throttled 4\nthrottled_time 7000000\n"),
            ("cg/cpu,cpuacct/cpuacct.usage", "8000000\n"),
            ("cg/cpu,cpuacct/cpu.cfs_quota_us", "-1\n"),
            ("cg/cpu,cpuacct/cpu.cfs_period_us", "100000\n"),
        ],
    );
    let s = t.source().sample(Duration::ZERO);
    let throttle = Throttle { periods: 9, throttled_periods: 4, time: Duration::from_millis(7) };
    assert_eq!(s.throttle, Ok(throttle));
    assert_eq!(s.used, Ok(Duration::from_millis(8)));
    assert_eq!(s.limit, Ok(None));
    assert_eq!(s.cpu_pressure, Err(Missing::CgroupV1));
    assert!(s.throttled_any_level.is_err(), "older kernels do not have cpu.stat.local");
}

#[test]
fn a_replaced_proc_stat_is_not_trusted() {
    let mut files = v2_files();
    files.push((
        "proc/self/mountinfo",
        "1 2 0:5 / /proc rw - proc proc rw\n9 1 0:50 /proc/stat /proc/stat rw shared:3 - \
         fuse.lxcfs lxcfs rw\n",
    ));
    let t = Tree::new("lxcfs", &files);
    let host = t.source().sample(Duration::ZERO).host;
    assert!(matches!(&host, Err(Missing::Masked { by, .. }) if by == "fuse.lxcfs"), "{host:?}");
}

#[test]
fn the_check_for_a_replaced_proc_stat_is_never_skipped() {
    let t = Tree::new("latin1", &v2_files());
    let info = t.path("proc/self/mountinfo");
    let host = || t.source().sample(Duration::ZERO).host;
    // A mount path that is not UTF-8. The kernel writes such bytes as they are.
    let odd = b"8 1 0:9 / /srv/caf\xe9 rw - ext4 /dev/sda rw\n";
    fs::write(&info, odd).unwrap();
    assert!(host().is_ok(), "{:?}", host());
    let lxcfs = b"9 1 0:50 /proc/stat /proc/stat rw - fuse.lxcfs lxcfs rw\n";
    fs::write(&info, [&odd[..], lxcfs].concat()).unwrap();
    assert!(matches!(host(), Err(Missing::Masked { .. })), "{:?}", host());
    fs::remove_file(&info).unwrap();
    assert!(matches!(host(), Err(Missing::Unreadable { .. })), "{:?}", host());
}

#[test]
fn missing_and_broken_files_are_missing_values() {
    let t = Tree::new("empty", &[("proc/x", "")]);
    let s = t.source().sample(Duration::ZERO);
    assert!(s.host.is_err() && s.used.is_err() && s.throttle.is_err());
    assert!(s.cpu_pressure.is_err() && s.io_pressure.is_err() && s.limit.is_err());

    let mut files = v2_files();
    files.extend([
        ("proc/stat", "cpu1 1 2 three\n"),
        ("cg/cpu.stat", "usage_usec -5\n"),
        ("cg/cpu.pressure", "some avg10=0.00\n"),
        ("cg/cpu.max", "50000 0\n"),
    ]);
    let t = Tree::new("broken", &files);
    let s = t.source().sample(Duration::ZERO);
    assert!(s.host.is_err() && s.used.is_err() && s.throttle.is_err());
    assert!(s.cpu_pressure.is_err() && s.limit.is_err());
}

#[test]
fn old_kernels_without_a_cpu_full_line_are_read() {
    let mut files = v2_files();
    files.push(("cg/cpu.pressure", "some avg10=0.00 avg60=0.00 avg300=0.00 total=5\n"));
    let t = Tree::new("nofull", &files);
    let p = t.source().sample(Duration::ZERO).cpu_pressure.unwrap();
    assert_eq!(p, Pressure { some: Duration::from_micros(5), full: None });
}

#[test]
fn a_host_that_has_been_up_for_years_is_read() {
    let mut files = v2_files();
    // More 10 ms ticks than 32 bits hold: about 579 days of idle time on one CPU.
    let stat = STAT.replace("300 10", "5000000000 10");
    files[0] = ("proc/stat", &stat);
    let host = Tree::new("uptime", &files).source().sample(Duration::ZERO).host.unwrap();
    assert_eq!(host[&1].idle, Duration::from_millis(50_000_000_100));
}

/// A container with its own init system: the probe runs in a small cgroup inside it.
fn nested_files() -> Vec<(&'static str, &'static str)> {
    let mut files = v2_files();
    files.retain(|(p, _)| *p != "proc/self/cgroup");
    files.extend([
        ("proc/self/cgroup", "0::/system.slice/probe.service\n"),
        ("cg/system.slice/cgroup.type", "domain\n"),
        ("cg/system.slice/cpu.stat", "usage_usec 90\nuser_usec 1\nsystem_usec 2\n"),
        ("cg/system.slice/app/cgroup.type", "domain\n"),
        ("cg/system.slice/app/cpu.stat", V2_STAT),
        ("cg/system.slice/app/cpu.max", "20000 100000\n"),
        ("cg/system.slice/probe.service/cgroup.type", "domain\n"),
        ("cg/system.slice/probe.service/cpu.stat", "usage_usec 7\n"),
    ]);
    files
}

#[test]
fn the_whole_container_is_measured_not_the_probes_own_small_cgroup() {
    let t = Tree::new("inner", &nested_files());
    let s = t.source().sample(Duration::ZERO);
    assert_eq!(s.used, Ok(Duration::from_millis(1_500)));
    assert_eq!(s.scope, Scope::Container);
    let throttle = Throttle { periods: 40, throttled_periods: 6, time: Duration::from_millis(250) };
    let inside =
        BTreeMap::from([(t.path("cg/system.slice/app"), (throttle, Duration::from_millis(100)))]);
    assert_eq!(s.throttle_inside, Ok(inside), "a limit on a part of the container counts too");
}

#[test]
fn the_tightest_limit_over_the_probe_is_found() {
    let mut files = nested_files();
    let t = Tree::new("tight1", &files);
    assert_eq!(t.source().tightest_limit(), Some(HALF_A_CORE));
    files.push(("cg/system.slice/probe.service/cpu.max", "5000 100000\n"));
    let t = Tree::new("tight2", &files);
    assert_eq!(t.source().tightest_limit().unwrap().quota, Duration::from_millis(5));
}

#[test]
fn a_cgroup_without_the_cpu_controller_has_no_limit_and_no_pauses() {
    let mut files = v2_files();
    files.retain(|(p, _)| *p != "cg/cpu.max");
    files.push(("cg/cpu.stat", "usage_usec 1500000\nuser_usec 1\nsystem_usec 2\n"));
    let s = Tree::new("nocpu", &files).source().sample(Duration::ZERO);
    assert_eq!(s.throttle, Ok(Throttle::default()));
    assert_eq!(s.limit, Ok(None));
}

#[test]
fn allowed_cpus_that_are_offline_are_left_out() {
    let mut files = v2_files();
    files.push(("proc/self/status", "Cpus_allowed_list:\t0-127\n"));
    let host = Tree::new("offline", &files).source().sample(Duration::ZERO).host.unwrap();
    assert_eq!(host.keys().copied().collect::<Vec<_>>(), [0, 1, 3]);

    files.push(("proc/self/status", "Cpus_allowed_list:\t64-127\n"));
    assert!(Tree::new("alloff", &files).source().sample(Duration::ZERO).host.is_err());
}

#[test]
fn the_machines_root_in_cgroup_v1_is_not_a_container() {
    let files = [
        ("proc/self/cgroup", "5:cpu,cpuacct:/\n"),
        ("cg/cpu,cpuacct/release_agent", "\n"),
        ("cg/cpu,cpuacct/cpu.stat", "nr_periods 0\nnr_throttled 0\nthrottled_time 0\n"),
        ("cg/cpu,cpuacct/cpuacct.usage", "8000000\n"),
    ];
    let s = Tree::new("v1root", &files).source().sample(Duration::ZERO);
    assert_eq!(s.used, Err(Missing::RootCgroup));
}

#[test]
fn cgroup_v1_reads_local_pauses_and_shares_where_the_kernel_has_them() {
    let files = [
        ("proc/self/cgroup", "5:cpu,cpuacct:/docker/abc\n"),
        ("cg/cpu,cpuacct/cpu.stat", "nr_periods 9\nnr_throttled 4\nthrottled_time 7000000\n"),
        ("cg/cpu,cpuacct/cpu.stat.local", "throttled_time 9000000\n"),
        ("cg/cpu,cpuacct/cpu.shares", "512\n"),
    ];
    let s = Tree::new("v1local", &files).source().sample(Duration::ZERO);
    assert_eq!(s.throttled_any_level, Ok(Duration::from_millis(9)));
    assert_eq!(s.weight, Ok(Weight { value: 512, default: 1_024 }));
}
