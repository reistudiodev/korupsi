//! What the terminal asks of the OS beyond the PTY itself: the foreground
//! job (its process group, name and working directory) and the shell's exit
//! status. macOS and Linux read them from the PTY master and the process
//! table. Windows (ConPTY) has no foreground process group: there the
//! foreground job is the shell's newest child process (its name from the
//! process snapshot; its folder isn't readable without poking its memory,
//! so none), and killing it ends that child's tree, never the shell.

use std::io;
use std::process::ExitStatus;

use alacritty_terminal::tty::Pty;

/// Our own handle on the PTY, for asking who is in the foreground (the
/// event loop owns the original).
pub struct Master(
    #[cfg(unix)] std::os::fd::OwnedFd,
    /// The shell's pid.
    #[cfg(windows)]
    Option<u32>,
);

#[cfg(unix)]
pub fn master(pty: &Pty) -> io::Result<Master> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: `dup` of a descriptor the `Pty` keeps open; failure is checked below.
    let fd = unsafe { libc::dup(pty.file().as_raw_fd()) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor from `dup` that nothing else owns.
    Ok(Master(unsafe { OwnedFd::from_raw_fd(fd) }))
}

#[cfg(windows)]
pub fn master(pty: &Pty) -> io::Result<Master> {
    Ok(Master(pty.child_watcher().pid().map(|p| p.get())))
}

/// Process group in the foreground of the terminal (the shell at its
/// prompt, or the job it is running).
#[cfg(unix)]
pub fn foreground_pgrp(master: &Master) -> Option<i32> {
    use std::os::fd::AsRawFd;
    // SAFETY: `tcgetpgrp` on an open descriptor only reads.
    let pgrp = unsafe { libc::tcgetpgrp(master.0.as_raw_fd()) };
    (pgrp > 0).then_some(pgrp)
}

#[cfg(windows)]
pub fn foreground_pgrp(master: &Master) -> Option<i32> {
    let shell = master.0?;
    let procs = windows::processes();
    // The newest direct child (snapshot order is creation order), not the
    // console host ConPTY adds.
    let job = procs
        .iter()
        .rfind(|p| p.parent == shell && !p.name.eq_ignore_ascii_case("conhost.exe") && !p.name.eq_ignore_ascii_case("OpenConsole.exe"))
        .map(|p| p.pid);
    Some(job.unwrap_or(shell) as i32)
}

#[cfg(unix)]
pub fn kill_group(pgrp: i32) -> bool {
    // SAFETY: `kill` takes no pointers; a stale group just fails.
    unsafe { libc::kill(-pgrp, libc::SIGKILL) == 0 }
}

#[cfg(windows)]
pub fn kill_group(pid: i32) -> bool {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW: no console flashing up over the windowed app.
    std::process::Command::new("taskkill")
        .creation_flags(0x0800_0000)
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The exit code, or 128 + the signal that ended it (as shells report).
pub fn exit_code(status: ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.code().or_else(|| status.signal().map(|s| 128 + s))
    }
    #[cfg(windows)]
    {
        status.code()
    }
}

#[cfg(target_os = "macos")]
pub fn process_name(pid: i32) -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `proc_name` writes at most `buf.len()` bytes into `buf`.
    let len = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (len > 0).then(|| String::from_utf8_lossy(&buf[..len as usize]).into_owned())
}

#[cfg(target_os = "macos")]
pub fn process_cwd(pid: i32) -> Option<String> {
    // SAFETY: `proc_vnodepathinfo` is plain C data; all zeros is valid.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
    // SAFETY: `proc_pidinfo` writes at most `size` bytes into `info`.
    let read = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&mut info as *mut libc::proc_vnodepathinfo).cast(), size)
    };
    if read != size {
        return None;
    }
    // SAFETY: the kernel NUL-terminates `vip_path`, which started zeroed.
    let path = unsafe { std::ffi::CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast()) };
    let path = path.to_string_lossy();
    (!path.is_empty()).then(|| path.into_owned())
}

#[cfg(target_os = "linux")]
pub fn process_name(pid: i32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(target_os = "linux")]
pub fn process_cwd(pid: i32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    Some(path.to_string_lossy().into_owned())
}

#[cfg(windows)]
pub fn process_name(pid: i32) -> Option<String> {
    let name = windows::processes().into_iter().find(|p| p.pid == pid as u32)?.name;
    Some(name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(&name).to_owned())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn process_name(_pid: i32) -> Option<String> {
    None
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    pub struct Proc {
        pub pid: u32,
        pub parent: u32,
        pub name: String,
    }

    /// Every process, in the snapshot's (creation) order.
    pub fn processes() -> Vec<Proc> {
        let mut out = Vec::new();
        // SAFETY: the snapshot handle is checked and closed once; `entry` is a live, sized PROCESSENTRY32W.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut entry) != 0;
            while ok {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                out.push(Proc {
                    pid: entry.th32ProcessID,
                    parent: entry.th32ParentProcessID,
                    name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                });
                ok = Process32NextW(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
        }
        out
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn process_cwd(_pid: i32) -> Option<String> {
    None
}
