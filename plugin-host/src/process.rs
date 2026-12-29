//! A plugin's process and everything it starts, as one unit the host can
//! limit, signal and kill.
//!
//! - Unix: its own process group. Limits are set between fork and exec
//!   (RLIMIT_CPU, RLIMIT_NOFILE, nice). Deliberately not set: RLIMIT_NPROC is
//!   per *user* on macOS (a low value makes every spawn fail), and RLIMIT_AS
//!   is unreliable on arm64 macOS; memory is enforced by `monitor` polling.
//! - Windows: a Job Object. The process is assigned right after it starts
//!   (std can't create it suspended), so anything it spawns afterwards is in
//!   the job; closing the job kills them all. CPU time is a job limit;
//!   memory is polled like everywhere else, summed over the job.

use std::io;
use std::process::{Child, Command, ExitStatus};

use crate::protocol::Limits;

/// How a stopped plugin ended, beyond its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// Hit its CPU time limit.
    Cpu,
    Other,
}

// ── Unix ─────────────────────────────────────────────────────────────────

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    /// Positive nice value = lower priority than the editor.
    const NICE: libc::c_int = 10;

    pub struct Group {
        pgid: i32,
    }

    pub fn prepare(cmd: &mut Command, limits: &Limits) {
        let cpu = limits.cpu_secs;
        let files = limits.open_files.clamp(16, 10_240);
        // Own process group, so killpg also reaches anything the plugin spawns.
        cmd.process_group(0);
        // SAFETY: the closure runs in the forked child before exec and only calls `setrlimit`, which is async-signal-safe.
        unsafe {
            // Only async-signal-safe calls in here.
            cmd.pre_exec(move || {
                // SIGXCPU at the soft limit, SIGKILL a second later. 0 = no limit.
                if cpu > 0 {
                    set_limit(libc::RLIMIT_CPU as _, cpu, cpu + 1)?;
                }
                set_limit(libc::RLIMIT_NOFILE as _, files, files)?;
                libc::setpriority(libc::PRIO_PROCESS as _, 0, NICE);
                Ok(())
            });
        }
    }

    fn set_limit(resource: i32, soft: u64, hard: u64) -> io::Result<()> {
        let limit = libc::rlimit { rlim_cur: soft as _, rlim_max: hard as _ };
        // SAFETY: `limit` is a live `rlimit` for the call.
        if unsafe { libc::setrlimit(resource as _, &limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn attach(child: &Child, _limits: &Limits) -> io::Result<Group> {
        Ok(Group { pgid: child.id() as i32 })
    }

    impl Group {
        /// Asks the whole group to stop (SIGTERM).
        pub fn terminate(&self) {
            // SAFETY: `killpg` takes no pointers; a stale group just fails.
            unsafe { libc::killpg(self.pgid, libc::SIGTERM) };
        }

        /// Stops the whole group now (SIGKILL).
        pub fn kill(&self) {
            // SAFETY: `killpg` takes no pointers; a stale group just fails.
            unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
        }

        /// The processes to measure: the plugin itself (sandbox wrappers exec it).
        pub fn pids(&self, pid: i32) -> Vec<i32> {
            vec![pid]
        }
    }

    pub fn ending(status: &ExitStatus, _group: &Group) -> (Option<i32>, Ending) {
        let signal = status.signal();
        (signal, if signal == Some(libc::SIGXCPU) { Ending::Cpu } else { Ending::Other })
    }
}

// ── Windows ──────────────────────────────────────────────────────────────

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_TIME,
    };
    use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

    /// Exit code `kill` gives the job's processes.
    const KILLED_EXIT: u32 = 137;

    pub struct Group {
        job: HANDLE,
    }

    // A job handle can be used from any thread.
    // SAFETY: a job object handle may be used from any thread.
    unsafe impl Send for Group {}
    // SAFETY: a job object handle may be used from any thread.
    unsafe impl Sync for Group {}

    pub fn prepare(cmd: &mut Command, _limits: &Limits) {
        cmd.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW);
    }

    pub fn attach(child: &Child, limits: &Limits) -> io::Result<Group> {
        // SAFETY: handles are NULL-checked; the limit struct is live and sized for `SetInformationJobObject`.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let group = Group { job };
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if limits.cpu_secs > 0 {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_TIME;
                // 100 ns units.
                info.BasicLimitInformation.PerProcessUserTimeLimit = (limits.cpu_secs * 10_000_000) as i64;
            }
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 || AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(group)
        }
    }

    impl Group {
        /// Windows has no "please stop" signal for a console-less process:
        /// the host already closed its stdin, which is the polite request.
        pub fn terminate(&self) {}

        pub fn kill(&self) {
            // SAFETY: `self.job` is the job handle this group owns.
            unsafe { TerminateJobObject(self.job, KILLED_EXIT) };
        }

        /// Every process in the job. A sandboxed plugin runs under a launcher,
        /// so the pid the host started isn't the plugin's.
        pub fn pids(&self, pid: i32) -> Vec<i32> {
            #[repr(C)]
            struct List {
                assigned: u32,
                listed: u32,
                ids: [usize; 64],
            }
            // SAFETY: `List` is plain C data; all zeros is valid.
            let mut list: List = unsafe { std::mem::zeroed() };
            // SAFETY: `list` is a live buffer of `size_of::<List>()` bytes for the job's pid list.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job,
                    JobObjectBasicProcessIdList,
                    &mut list as *mut _ as *mut _,
                    std::mem::size_of::<List>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || list.listed == 0 {
                return vec![pid];
            }
            list.ids[..(list.listed as usize).min(64)].iter().map(|&id| id as i32).collect()
        }

        /// Whether the job ended a process for going over its CPU time.
        fn hit_cpu_limit(&self) -> bool {
            // SAFETY: plain C data; all zeros is valid.
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: `info` is a live struct of the size passed.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut _,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            ok != 0 && info.TotalTerminatedProcesses > 0
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // KILL_ON_JOB_CLOSE: whatever is still in the job ends here.
            // SAFETY: `self.job` is the job handle this group owns, closed once.
            unsafe { CloseHandle(self.job) };
        }
    }

    /// The exit code alone can't tell: a sandboxed plugin's launcher passes
    /// on whatever code the job gave the plugin. The job's own count of
    /// limit kills can.
    pub fn ending(_status: &ExitStatus, group: &Group) -> (Option<i32>, Ending) {
        (None, if group.hit_cpu_limit() { Ending::Cpu } else { Ending::Other })
    }
}

pub use imp::{attach, ending, prepare, Group};
