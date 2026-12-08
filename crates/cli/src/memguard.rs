//! Memory guard: GhostPane watches its own browser process, so a leak can't take the machine down.
//!
//! On 2026-12-08 a window covered by other windows kept every frame of an animated page; the service reached 42.6 GB
//! and the Mac hung until its watchdog restarted it. That leak is fixed, but the next one shouldn't hang a machine
//! either. Above the warning level the window closes (it held the leaked memory then) and the user is told; above
//! the limit GhostPane exits with [`EXIT_MEMORY`], and the service's launchd agent or systemd unit starts it again.
//!
//! Only the browser process is measured: it is the part GhostPane's own code runs in. Chromium looks after its
//! renderers (a page that runs out of memory crashes its tab, not the browser).

use std::time::{Duration, Instant};

/// Exit code above the memory limit; the service's manager restarts the process (it restarts on failure).
pub const EXIT_MEMORY: u8 = 70;

const CHECK: Duration = Duration::from_secs(2);
const MB: u64 = 1024 * 1024;

pub struct MemoryGuard {
    warning: u64,
    limit: u64,
    warned: bool,
    next: Instant,
}

/// What [`MemoryGuard::check`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum MemoryEvent {
    /// Above the warning level (reported once, until it drops well below): close the window, tell the user.
    Warning { used: u64, warning: u64 },
    /// Above the limit: exit.
    Limit { used: u64, limit: u64 },
}

impl MemoryEvent {
    pub fn describe(&self) -> String {
        match self {
            MemoryEvent::Warning { used, warning } => format!(
                "GhostPane's browser process uses {} MB of memory (warning at {} MB): the window was closed",
                used / MB,
                warning / MB
            ),
            MemoryEvent::Limit { used, limit } => format!(
                "GhostPane's browser process uses {} MB of memory (limit {} MB): it exits, and the service restarts it",
                used / MB,
                limit / MB
            ),
        }
    }
}

impl MemoryGuard {
    /// `limit_mb`: the limit from `--memory-limit` (`Some(0)` turns the guard off); `None` picks one from the
    /// machine's memory: 40% of it, between 2 and 8 GB. The warning comes at two thirds of the limit.
    pub fn new(limit_mb: Option<u64>) -> Option<Self> {
        let limit = match limit_mb {
            Some(0) => return None,
            Some(mb) => mb * MB,
            None => {
                let physical = physical_memory()?;
                (physical / 5 * 2).clamp(2048 * MB, 8192 * MB)
            }
        };
        Some(MemoryGuard { warning: limit / 3 * 2, limit, warned: false, next: Instant::now() + CHECK })
    }

    pub fn limit_mb(&self) -> u64 {
        self.limit / MB
    }

    /// Measures the process every two seconds.
    pub fn check(&mut self) -> Option<MemoryEvent> {
        if Instant::now() < self.next {
            return None;
        }
        self.next = Instant::now() + CHECK;
        self.judge(footprint()?)
    }

    fn judge(&mut self, used: u64) -> Option<MemoryEvent> {
        if used >= self.limit {
            return Some(MemoryEvent::Limit { used, limit: self.limit });
        }
        if used >= self.warning && !self.warned {
            self.warned = true;
            return Some(MemoryEvent::Warning { used, warning: self.warning });
        }
        if used < self.warning / 4 * 3 {
            self.warned = false;
        }
        None
    }
}

/// The process's memory as the system counts it against the machine: the physical footprint on macOS (resident
/// plus compressed and swapped), resident plus swapped on Linux.
#[cfg(target_os = "macos")]
pub fn footprint() -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: proc_pid_rusage fills a rusage_info_v4 for RUSAGE_INFO_V4; the buffer is that struct.
    let ok = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr() as *mut libc::rusage_info_t,
        )
    };
    // SAFETY: filled by the call above when it succeeded.
    (ok == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn footprint() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = |field: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(field))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
    };
    Some((kb("VmRSS:")? + kb("VmSwap:").unwrap_or(0)) * 1024)
}

#[cfg(not(unix))]
pub fn footprint() -> Option<u64> {
    None
}

#[cfg(unix)]
fn physical_memory() -> Option<u64> {
    // SAFETY: sysconf has no preconditions.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    (pages > 0 && size > 0).then(|| pages as u64 * size as u64)
}

#[cfg(not(unix))]
fn physical_memory() -> Option<u64> {
    None
}

/// Waits up to `limit` for the process's children (Chromium's helpers) to exit. A service that exits to be restarted
/// waits for them first: the new process shouldn't start while the old helpers still run.
#[cfg(unix)]
pub fn wait_for_children(limit: Duration) {
    let deadline = Instant::now() + limit;
    loop {
        // Reap the ones that have exited, so they don't count as running.
        // SAFETY: waitpid with WNOHANG on our own children has no other effect.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
        let running = child_count();
        if running == 0 || Instant::now() >= deadline {
            if running > 0 {
                eprintln!("{running} helper processes still run after {} s", limit.as_secs());
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(not(unix))]
pub fn wait_for_children(_: Duration) {}

#[cfg(target_os = "macos")]
fn child_count() -> usize {
    let mut pids = [0 as libc::c_int; 256];
    // SAFETY: the buffer and its size in bytes match; the call returns the number of pids written.
    let n = unsafe {
        libc::proc_listchildpids(
            libc::getpid(),
            pids.as_mut_ptr() as *mut libc::c_void,
            std::mem::size_of_val(&pids) as libc::c_int,
        )
    };
    n.max(0) as usize
}

#[cfg(all(unix, not(target_os = "macos")))]
fn child_count() -> usize {
    let me = std::process::id().to_string();
    let Ok(dir) = std::fs::read_dir("/proc") else { return 0 };
    dir.filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok())
        // Fields after the command (which may contain spaces): state, then the parent's pid.
        .filter(|stat| {
            stat.rsplit_once(") ").and_then(|(_, rest)| rest.split_whitespace().nth(1)) == Some(me.as_str())
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(limit_mb: u64) -> MemoryGuard {
        MemoryGuard::new(Some(limit_mb)).unwrap()
    }

    #[test]
    fn off_and_automatic() {
        assert!(MemoryGuard::new(Some(0)).is_none());
        #[cfg(unix)]
        {
            let auto = MemoryGuard::new(None).unwrap();
            assert!((2048..=8192).contains(&auto.limit_mb()));
        }
    }

    #[test]
    fn warning_once_then_limit() {
        let mut g = guard(300); // warning at 200 MB
        assert_eq!(g.judge(100 * MB), None);
        assert!(matches!(g.judge(210 * MB), Some(MemoryEvent::Warning { .. })));
        assert_eq!(g.judge(250 * MB), None, "the warning comes once");
        assert!(matches!(g.judge(300 * MB), Some(MemoryEvent::Limit { .. })));
    }

    #[test]
    fn warning_again_after_dropping() {
        let mut g = guard(300);
        assert!(g.judge(210 * MB).is_some());
        assert_eq!(g.judge(160 * MB), None, "not far enough below the warning level");
        assert_eq!(g.judge(210 * MB), None);
        assert_eq!(g.judge(100 * MB), None);
        assert!(matches!(g.judge(210 * MB), Some(MemoryEvent::Warning { .. })));
    }

    #[test]
    fn measures_this_process() {
        #[cfg(unix)]
        assert!(footprint().is_some_and(|b| b > MB));
    }
}
