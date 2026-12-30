//! What a build may take of the machine: the driver lowers its own CPU priority once, which
//! everything it starts inherits, and each test command, session and run of the environment
//! file is bound to at most `max_cpus` CPUs, chosen when it starts. The variables that keep
//! compiler and build servers inside the build are here too ([`server_env`]).
//!
//! Linux only: elsewhere nothing is lowered or bound and the build works without the limits.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use sys::{CpuSet, allowed, limit, lower_priority};

/// The nice value of a build.
pub const NICE: i32 = 19;
/// The time between the two reads of `/proc/stat`.
const SAMPLE: Duration = Duration::from_millis(300);
const GRADLE_NO_DAEMON: &str = "-Dorg.gradle.daemon=false";

/// Whether `name` is one of the variables of [`server_env`].
pub fn is_server_name(name: &str) -> bool {
    matches!(name, "MSBUILDDISABLENODEREUSE" | "UseSharedCompilation" | "GRADLE_OPTS" | "PYTEST_XDIST_AUTO_NUM_WORKERS")
}

/// The variables that keep a build's work out of compiler and build servers shared with other
/// processes, and leave none behind; and the number of CPUs for a tool that would not see it.
/// `get` reads the driver's environment.
pub fn server_env(max_cpus: u32, get: impl Fn(&str) -> Option<OsString>) -> Vec<(String, String)> {
    let cpus = allowed().map_or(max_cpus as usize, |a| a.len().min(max_cpus as usize));
    let gradle = match get("GRADLE_OPTS").and_then(|v| v.into_string().ok()).filter(|v| !v.is_empty()) {
        Some(own) => format!("{own} {GRADLE_NO_DAEMON}"),
        None => GRADLE_NO_DAEMON.to_string(),
    };
    vec![
        ("MSBUILDDISABLENODEREUSE".into(), "1".into()),
        ("UseSharedCompilation".into(), "false".into()),
        ("GRADLE_OPTS".into(), gradle),
        ("PYTEST_XDIST_AUTO_NUM_WORKERS".into(), cpus.to_string()),
    ]
}

/// A CPU's core: package and core id.
pub type Core = (i64, i64);

/// The busy ticks of each CPU in a `/proc/stat` text: all but idle and iowait.
pub fn busy_ticks(stat: &str) -> BTreeMap<usize, u64> {
    let one = |line: &str| {
        let mut fields = line.strip_prefix("cpu")?.split_ascii_whitespace();
        let cpu: usize = fields.next()?.parse().ok()?;
        // user nice system idle iowait irq softirq steal; the guest times are in user and nice.
        let ticks: Vec<u64> = fields.take(8).map(str::parse).collect::<Result<_, _>>().ok()?;
        (ticks.len() >= 4).then(|| (cpu, ticks.iter().enumerate().filter(|(i, _)| !matches!(i, 3 | 4)).map(|(_, t)| t).sum()))
    };
    // The line of all CPUs together starts `cpu `, not with a number.
    stat.lines().filter(|l| l.as_bytes().get(3).is_some_and(u8::is_ascii_digit)).filter_map(one).collect()
}

/// The busy ticks of each CPU between two `/proc/stat` texts; `None` when they show no CPU.
pub fn busy_between(first: &str, second: &str) -> Option<BTreeMap<usize, u64>> {
    let (first, second) = (busy_ticks(first), busy_ticks(second));
    let busy: BTreeMap<_, _> = second.iter().filter_map(|(c, t)| Some((*c, t.saturating_sub(*first.get(c)?)))).collect();
    (!busy.is_empty()).then_some(busy)
}

/// The core of each of `cpus` as the folder `dir` (`/sys/devices/system/cpu`) shows it; `None`
/// when it shows none.
pub fn cores(dir: &Path, cpus: &[usize]) -> Option<BTreeMap<usize, Core>> {
    let id = |cpu: usize, name: &str| -> Option<i64> { std::fs::read_to_string(dir.join(format!("cpu{cpu}/topology/{name}"))).ok()?.trim().parse().ok() };
    let of: BTreeMap<_, _> = cpus.iter().filter_map(|&c| Some((c, (id(c, "physical_package_id")?, id(c, "core_id")?)))).collect();
    (!of.is_empty()).then_some(of)
}

/// A number that looks random, another one for each `x` (splitmix64).
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// `n` CPUs of `allowed`, or all when it has no more: the least busy first; where equally busy,
/// one whose core has no chosen CPU yet; what is still equal in an order `seed` gives. Without
/// `busy` all are equally busy; without `core_of` each CPU is a core of its own.
pub fn choose(allowed: &[usize], busy: Option<&BTreeMap<usize, u64>>, core_of: Option<&BTreeMap<usize, Core>>, n: usize, seed: u64) -> Vec<usize> {
    if allowed.len() <= n {
        return allowed.to_vec();
    }
    // A CPU the samples do not show comes last.
    let busy_of = |cpu: usize| busy.map_or(0, |b| b.get(&cpu).copied().unwrap_or(u64::MAX));
    let core = |cpu: usize| core_of.and_then(|m| m.get(&cpu).copied());
    let seed = mix(seed);
    let mut left = allowed.to_vec();
    left.sort_by_key(|&c| (busy_of(c), mix(seed ^ c as u64)));
    let (mut taken, mut used) = (vec![], BTreeSet::new());
    while taken.len() < n {
        let least = busy_of(left[0]);
        let free = |&c: &usize| core(c).is_none_or(|k| !used.contains(&k));
        let at = left.iter().take_while(|&&c| busy_of(c) == least).position(free).unwrap_or(0);
        let cpu = left.remove(at);
        used.extend(core(cpu));
        taken.push(cpu);
    }
    taken.sort_unstable();
    taken
}

/// Another number at each call and in each process.
fn seed() -> u64 {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    mix(now ^ mix((u64::from(std::process::id()) << 32) | CALLS.fetch_add(1, Ordering::Relaxed)))
}

/// The CPUs for a process about to start, at most `max_cpus`. `None`: it keeps the driver's own,
/// which are no more than that or cannot be read. Else this takes the time between two samples.
pub fn pick(max_cpus: u32) -> Option<CpuSet> {
    let Some(allowed) = allowed() else {
        if cfg!(target_os = "linux") {
            warn_once("cannot read the CPUs of this process");
        }
        return None;
    };
    let n = max_cpus as usize;
    if allowed.len() <= n {
        return None;
    }
    let read = || std::fs::read_to_string("/proc/stat").ok();
    let busy = read().and_then(|first| {
        std::thread::sleep(SAMPLE);
        busy_between(&first, &read()?)
    });
    let core_of = cores(Path::new("/sys/devices/system/cpu"), &allowed);
    Some(CpuSet::new(&choose(&allowed, busy.as_ref(), core_of.as_ref(), n, seed())))
}

/// Warns when the process `pid`, just started with [`limit`], is not bound to `set`.
pub fn warn_unless_set(pid: u32, set: &CpuSet) {
    if sys::outside(pid, set) {
        warn_once("cannot bind a process to its CPUs");
    }
}

/// One line on stderr, for the first such problem of this process only.
fn warn_once(why: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("lanefactory: warning: {why}; the build goes on without the limit of max_cpus");
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    /// A set of CPUs in the form the kernel takes.
    #[derive(Clone, Copy)]
    pub struct CpuSet(libc::cpu_set_t);

    impl CpuSet {
        pub fn new(cpus: &[usize]) -> CpuSet {
            // SAFETY: an all-zero cpu_set_t is the empty set.
            let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
            for &c in cpus.iter().filter(|c| **c < libc::CPU_SETSIZE as usize) {
                // SAFETY: `c` is below the size of the set.
                unsafe { libc::CPU_SET(c, &mut set) };
            }
            CpuSet(set)
        }

        pub fn cpus(&self) -> Vec<usize> {
            // SAFETY: every index is below the size of the set.
            (0..libc::CPU_SETSIZE as usize).filter(|&c| unsafe { libc::CPU_ISSET(c, &self.0) }).collect()
        }
    }

    fn of_process(pid: libc::pid_t) -> Option<Vec<usize>> {
        let mut set = CpuSet::new(&[]);
        // SAFETY: the kernel writes at most the given size into `set`.
        let rc = unsafe { libc::sched_getaffinity(pid, size_of::<libc::cpu_set_t>(), &mut set.0) };
        (rc == 0).then(|| set.cpus())
    }

    /// The CPUs this process may use; `None` when they cannot be read.
    pub fn allowed() -> Option<Vec<usize>> {
        of_process(0)
    }

    /// Whether `pid` may use a CPU that is not in `set`; no when it cannot be read.
    pub(super) fn outside(pid: u32, set: &CpuSet) -> bool {
        let may = set.cpus();
        of_process(pid as libc::pid_t).is_some_and(|own| own.iter().any(|c| !may.contains(c)))
    }

    /// Binds the process `cmd` starts, and so its children, to `set`. The command runs also when
    /// that fails; [`super::warn_unless_set`] tells.
    pub fn limit(cmd: &mut Command, set: &CpuSet) {
        let set = set.0;
        // SAFETY: the closure runs in the forked child before exec and only makes one system
        // call, with a set made before the fork; it allocates nothing.
        unsafe {
            cmd.pre_exec(move || {
                libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set);
                Ok(())
            });
        }
    }

    /// Gives this process the nice value [`super::NICE`] unless it has it. Threads and children started
    /// before keep theirs, so this comes first. A failure is a warning on stderr.
    pub fn lower_priority() {
        // SAFETY: errno belongs to this thread; -1 is also a nice value, so it is cleared first.
        let now = unsafe {
            *libc::__errno_location() = 0;
            libc::getpriority(libc::PRIO_PROCESS as _, 0)
        };
        let read = if now == -1 { io::Error::last_os_error().raw_os_error().filter(|e| *e != 0) } else { None };
        if read.is_none() && now >= super::NICE {
            return;
        }
        // SAFETY: changes only the nice value of the calling thread.
        if unsafe { libc::setpriority(libc::PRIO_PROCESS as _, 0, super::NICE) } != 0 {
            let e = io::Error::last_os_error();
            eprintln!("lanefactory: warning: cannot lower the priority of this build: {e}; it goes on at its present one");
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod sys {
    use std::process::Command;

    /// Nothing is bound here.
    #[derive(Clone, Copy)]
    pub struct CpuSet;

    impl CpuSet {
        pub fn new(_cpus: &[usize]) -> CpuSet {
            CpuSet
        }
    }

    pub fn allowed() -> Option<Vec<usize>> {
        None
    }

    pub(super) fn outside(_pid: u32, _set: &CpuSet) -> bool {
        false
    }

    pub fn limit(_cmd: &mut Command, _set: &CpuSet) {}

    pub fn lower_priority() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    /// Eight CPUs on four cores: 0 and 4, 1 and 5, 2 and 6, 3 and 7.
    fn four_cores() -> BTreeMap<usize, Core> {
        (0..8).map(|c| (c, (0, c as i64 % 4))).collect()
    }

    fn ticks(of: &[u64]) -> BTreeMap<usize, u64> {
        of.iter().copied().enumerate().collect()
    }

    const ALL: [usize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

    #[test]
    fn the_least_busy_first() {
        let busy = ticks(&[9, 1, 8, 7, 2, 0, 9, 9]);
        for seed in 0..20 {
            // 1 and 5 share a core: less busy counts more.
            assert_eq!(choose(&ALL, Some(&busy), Some(&four_cores()), 3, seed), [1, 4, 5]);
        }
    }

    #[test]
    fn different_cores_first_where_equally_busy() {
        let cores = four_cores();
        for seed in 0..50 {
            let got = choose(&ALL, Some(&ticks(&[3; 8])), Some(&cores), 4, seed);
            assert_eq!(got.iter().map(|c| c % 4).collect::<BTreeSet<_>>().len(), 4, "{got:?}");
            // 0 is taken first, so its sibling 4 comes after the others of its level.
            let got = choose(&ALL, Some(&ticks(&[0, 9, 1, 1, 1, 9, 9, 9])), Some(&cores), 3, seed);
            assert_eq!(got, [0, 2, 3]);
            // More than there are cores: the siblings fill up.
            assert_eq!(choose(&ALL, None, Some(&cores), 6, seed).len(), 6);
        }
    }

    #[test]
    fn only_allowed_cpus_and_all_of_them_when_there_are_too_few() {
        let busy = ticks(&[0, 0, 0, 9, 0, 9, 9, 0]);
        for seed in 0..20 {
            assert_eq!(choose(&[3, 5, 6, 7], Some(&busy), None, 1, seed), [7]);
            let got = choose(&[3, 5, 6], Some(&busy), Some(&four_cores()), 2, seed);
            assert!(got.len() == 2 && got.iter().all(|c| [3, 5, 6].contains(c)), "{got:?}");
        }
        for n in [3, 4, u32::MAX as usize] {
            assert_eq!(choose(&[3, 5, 6], Some(&busy), None, n, 1), [3, 5, 6]);
        }
    }

    #[test]
    fn without_samples_or_topology_still_n_and_not_always_the_same() {
        let cores = four_cores();
        for core_of in [None, Some(&cores)] {
            let sets: BTreeSet<Vec<usize>> = (0..50).map(|seed| choose(&ALL, None, core_of, 3, seed)).collect();
            assert!(sets.iter().all(|s| s.iter().collect::<BTreeSet<_>>().len() == 3), "{sets:?}");
            assert!(sets.len() > 1, "the seed breaks ties");
        }
        // A CPU the samples or the topology do not show.
        assert_eq!(choose(&[0, 1, 9], Some(&ticks(&[5, 6])), Some(&cores), 2, 1), [0, 1]);
    }

    #[test]
    fn busy_ticks_of_two_samples() {
        let first = "cpu  9 9 9 9 9 9 9 9 0 0\ncpu0 10 5 5 100 7 1 1 1 10 0\ncpu1 0 0 0 0 0 0 0 0 0 0\nintr 1 2\n";
        let second = "cpu  9 9 9 9 9 9 9 9 0 0\ncpu0 12 6 6 150 99 1 1 2 12 0\ncpu1 0 0 0 30 0 0 0 0 0 0\ncpu2 1 1 1 1\nintr 1 2\n";
        assert_eq!(busy_between(first, second), Some(BTreeMap::from([(0, 5), (1, 0)])));
        assert_eq!(busy_ticks("cpu0 1 x 3 4\ncpu1 1\ncpux 1 2 3 4\n\ncpu"), BTreeMap::new());
        for (a, b) in [("", second), (first, ""), ("nonsense", "nonsense")] {
            assert_eq!(busy_between(a, b), None);
        }
    }

    #[test]
    fn topology_from_a_folder() {
        let tmp = TempDir::new("cpus-topology");
        for (cpu, package, core) in [(0, "0\n", "4\n"), (1, "1\n", "4\n"), (2, "0\n", "junk\n")] {
            let dir = tmp.path().join(format!("cpu{cpu}/topology"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("physical_package_id"), package).unwrap();
            std::fs::write(dir.join("core_id"), core).unwrap();
        }
        assert_eq!(cores(tmp.path(), &[0, 1, 2, 3]), Some(BTreeMap::from([(0, (0, 4)), (1, (1, 4))])));
        assert_eq!(cores(tmp.path(), &[2, 3]), None);
        assert_eq!(cores(&tmp.path().join("none"), &[0]), None);
    }

    #[test]
    fn the_variables() {
        let of = |max, own: Option<&str>| -> BTreeMap<String, String> {
            server_env(max, |k| own.filter(|_| k == "GRADLE_OPTS").map(OsString::from)).into_iter().collect()
        };
        let plain = of(1, None);
        assert!(plain.len() == 4 && plain.keys().all(|k| is_server_name(k)), "{plain:?}");
        assert_eq!((plain["MSBUILDDISABLENODEREUSE"].as_str(), plain["UseSharedCompilation"].as_str()), ("1", "false"));
        assert_eq!(plain["PYTEST_XDIST_AUTO_NUM_WORKERS"], "1");
        assert_eq!(plain["GRADLE_OPTS"], "-Dorg.gradle.daemon=false");
        assert_eq!(of(1, Some("")), plain);
        assert_eq!(of(1, Some("-Xmx1g"))["GRADLE_OPTS"], "-Xmx1g -Dorg.gradle.daemon=false");
        if let Some(own) = allowed() {
            assert_eq!(of(u32::MAX, None)["PYTEST_XDIST_AUTO_NUM_WORKERS"], own.len().to_string(), "what a step gets");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_runs_also_when_it_cannot_be_bound() {
        let own = allowed().unwrap();
        let run = |set: &CpuSet| {
            let mut cmd = std::process::Command::new("sleep");
            limit(cmd.arg("0.2"), set);
            let mut child = cmd.spawn().unwrap();
            let outside = sys::outside(child.id(), set);
            assert!(child.wait().unwrap().success());
            outside
        };
        assert!(!run(&CpuSet::new(&own[..1])));
        // The kernel refuses a set without a CPU.
        assert!(run(&CpuSet::new(&[])));
        assert!(pick(u32::MAX).is_none(), "nothing to bind");
        let one = pick(1).map_or(own.clone(), |s| s.cpus());
        assert!(one.len() == 1 && own.contains(&one[0]), "{one:?}");
    }
}
