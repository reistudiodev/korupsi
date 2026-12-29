//! Periodic health checks: memory footprint, idle time and heartbeat.

use std::time::{Duration, Instant};

use crate::supervisor::{self, KillReason};

const TICK: Duration = Duration::from_millis(500);
const MB: u64 = 1024 * 1024;

pub fn start() {
    std::thread::spawn(|| loop {
        std::thread::sleep(TICK);
        check_all();
    });
}

fn check_all() {
    let now = Instant::now();
    let mut kills = Vec::new();
    {
        let mut st = supervisor::state();
        for (name, p) in st.plugins.iter_mut() {
            let limits = p.config.limits;
            let footprint: Option<u64> = p.group.pids(p.pid).into_iter().filter_map(phys_footprint).reduce(|a, b| a + b);
            let reason = if footprint.is_some_and(|bytes| bytes > limits.memory_mb * MB) {
                Some(KillReason::Memory)
            } else if limits.idle_secs > 0 && now - p.last_activity > Duration::from_secs(limits.idle_secs) {
                Some(KillReason::Idle)
            } else {
                match p.outstanding_ping {
                    Some(sent) if now - sent > Duration::from_secs(limits.heartbeat_timeout_secs) => {
                        Some(KillReason::Unresponsive)
                    }
                    Some(_) => None,
                    None => {
                        if now - p.last_ping >= Duration::from_secs(limits.heartbeat_secs) {
                            p.send_ping(now);
                        }
                        None
                    }
                }
            };
            if let Some(reason) = reason {
                kills.push((name.clone(), p.generation, reason));
            }
        }
    }
    for (name, generation, reason) in kills {
        supervisor::kill_plugin(&name, Some(generation), reason);
    }
}

#[cfg(target_os = "macos")]
fn phys_footprint(pid: i32) -> Option<u64> {
    // SAFETY: `rusage_info_v4` is plain C data; all zeros is valid.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `proc_pid_rusage` writes one `rusage_info_v4` into `info`.
    let ret = unsafe {
        libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t)
    };
    (ret == 0).then_some(info.ri_phys_footprint)
}

/// Resident memory (VmRSS), the closest Linux has to the footprint.
#[cfg(target_os = "linux")]
fn phys_footprint(pid: i32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Private bytes (commit charge), as Task Manager's "Memory" column.
#[cfg(windows)]
fn phys_footprint(pid: i32) -> Option<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: the process handle is NULL-checked and closed once; `counters` is sized for the call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
        if process.is_null() {
            return None;
        }
        let mut info: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        info.cb = size;
        let ok = GetProcessMemoryInfo(process, &mut info as *mut _ as *mut _, size);
        CloseHandle(process);
        (ok != 0).then_some(info.PrivateUsage as u64)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn phys_footprint(_pid: i32) -> Option<u64> {
    None
}
