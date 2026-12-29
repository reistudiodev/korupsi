//! Windows sandbox. `plugin-host --appcontainer-exec SPEC -- ENTRY ARGS…`
//! is how the host starts a sandboxed plugin on Windows: this launcher
//! (inside the plugin's Job Object, with its pipes) starts the plugin in an
//! AppContainer, waits for it and exits with its code. Processes the plugin
//! starts stay in the container and in the job.
//!
//! An AppContainer can read system files and nothing of the user's: each
//! folder it may use is granted to the container's SID in that folder's
//! ACL (plugin folder: read and execute; temp, data and a writable
//! workspace: modify; a read-only workspace: read). The network needs the
//! `internetClient` capability, given only when granted.
//!
//! Fails closed: if the container can't be made or a folder can't be
//! granted, the plugin doesn't start.
//!
//! Grants are remembered (`appcontainer-grants.json` in the host's data
//! folder) so `plugin-host --appcontainer-forget NAME` can take them back
//! and delete the container when the plugin is uninstalled: the plugin's own
//! folders go to the Recycle Bin, but a granted workspace is the user's.

// Built everywhere so the command-line quoting is tested on every OS.
#![cfg_attr(not(windows), expect(dead_code, reason = "Windows-only sandbox; built everywhere for its tests"))]

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const LAUNCHER_FLAG: &str = "--appcontainer-exec";
pub const FORGET_FLAG: &str = "--appcontainer-forget";

/// The container of a plugin, from its sanitized data name (≤ 64 characters).
pub fn container_name(id: &str) -> String {
    format!("korupsi.plugin.{id}").chars().take(64).collect()
}

/// Where grants are remembered.
pub fn record_path() -> PathBuf {
    crate::paths::data_root().join("appcontainer-grants.json")
}

type Record = std::collections::BTreeMap<String, std::collections::BTreeSet<PathBuf>>;

fn read_record(file: &std::path::Path) -> Record {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_record(file: &std::path::Path, record: &Record) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Next to it, then renamed over it: a crash never leaves half a file.
    let temp = file.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temp, serde_json::to_vec_pretty(record)?)?;
    std::fs::rename(&temp, file)
}

/// Adds `paths` to what `container` was granted.
pub fn remember(file: &std::path::Path, container: &str, paths: &[PathBuf]) -> std::io::Result<()> {
    let mut record = read_record(file);
    record.entry(container.to_owned()).or_default().extend(paths.iter().cloned());
    write_record(file, &record)
}

/// What `container` was granted, forgotten from the record.
pub fn take(file: &std::path::Path, container: &str) -> std::io::Result<Vec<PathBuf>> {
    let mut record = read_record(file);
    let paths = record.remove(container).map(|s| s.into_iter().collect()).unwrap_or_default();
    write_record(file, &record)?;
    Ok(paths)
}

/// `--appcontainer-forget PLUGIN`: takes back what the plugin's container
/// was granted and deletes it. Never returns. A no-op off Windows.
pub fn forget_main(mut args: impl Iterator<Item = String>) -> ! {
    let Some(plugin) = args.next() else {
        eprintln!("plugin-host: {FORGET_FLAG} needs a plugin name");
        std::process::exit(2);
    };
    #[cfg(windows)]
    {
        let name = container_name(&crate::sandbox::sanitize(&plugin));
        if let Err(e) = imp::forget(&name) {
            eprintln!("plugin-host: {e}");
            std::process::exit(1);
        }
    }
    #[cfg(not(windows))]
    let _ = plugin;
    std::process::exit(0);
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Spec {
    /// Container name, one per plugin ("korupsi.plugin.<data name>").
    pub name: String,
    /// Read and execute.
    pub read: Vec<PathBuf>,
    /// Read, write and execute.
    pub write: Vec<PathBuf>,
    pub network: bool,
}

/// Entry point of the launcher process: never returns.
#[cfg(windows)]
pub fn launch(mut args: impl Iterator<Item = String>) -> ! {
    let fail = |msg: String| -> ! {
        eprintln!("plugin-host sandbox: {msg}");
        std::process::exit(126);
    };
    let spec: Spec = match args.next().map(|s| serde_json::from_str(&s)) {
        Some(Ok(spec)) => spec,
        _ => fail("missing or invalid sandbox spec".into()),
    };
    if args.next().as_deref() != Some("--") {
        fail("expected -- before the plugin".into());
    }
    let Some(entry) = args.next() else { fail("missing plugin".into()) };
    let rest: Vec<String> = args.collect();
    match imp::run(&spec, &entry, &rest) {
        Ok(code) => std::process::exit(code as i32),
        Err(e) => fail(e),
    }
}

/// A command line as CreateProcess parses it back (MSVC argv rules).
pub fn command_line(entry: &str, args: &[String]) -> String {
    std::iter::once(entry).chain(args.iter().map(String::as_str)).map(quote).collect::<Vec<_>>().join(" ")
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, ACCESS_MODE, EXPLICIT_ACCESS_W, REVOKE_ACCESS,
        SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
    };
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, FreeSid, WinCapabilityInternetClientSid, ACL, DACL_SECURITY_INFORMATION, PSID,
        SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, DELETE};
    use windows_sys::Win32::System::SystemServices::SE_GROUP_ENABLED;
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, ReleaseMutex, UpdateProcThreadAttribute, WaitForSingleObject,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    use super::Spec;

    const HRESULT_ALREADY_EXISTS: i32 = 0x800700B7u32 as i32;

    /// Serializes AppContainer profile creation, folder ACL updates, and
    /// grant-file writes across concurrent launchers. Released before the
    /// plugin itself starts.
    struct SetupLock(HANDLE);

    impl SetupLock {
        fn acquire() -> Option<Self> {
            let name = wide(OsStr::new("Local\\KorupsiAppContainerSetup"));
            // SAFETY: `name` is a NUL-terminated UTF-16 string live across the call; the handle is NULL-checked.
            unsafe {
                let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
                if handle.is_null() {
                    return None;
                }
                let wait = WaitForSingleObject(handle, INFINITE);
                if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                    Some(Self(handle))
                } else {
                    CloseHandle(handle);
                    None
                }
            }
        }
    }

    impl Drop for SetupLock {
        fn drop(&mut self) {
            // SAFETY: `self.0` is the mutex handle this lock owns, released and closed once.
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// The container's SID, creating its profile on first use.
    fn container_sid(name: &str) -> Result<PSID, String> {
        let wname = wide(OsStr::new(name));
        let display = wide(OsStr::new("Korupsi plugin"));
        let mut sid: PSID = std::ptr::null_mut();
        // SAFETY: NUL-terminated UTF-16 strings live across the calls; `sid` is an out-parameter.
        unsafe {
            let hr = CreateAppContainerProfile(wname.as_ptr(), display.as_ptr(), display.as_ptr(), std::ptr::null(), 0, &mut sid);
            if hr == HRESULT_ALREADY_EXISTS {
                let hr = DeriveAppContainerSidFromAppContainerName(wname.as_ptr(), &mut sid);
                if hr != 0 {
                    return Err(format!("can't find the AppContainer ({hr:#x})"));
                }
            } else if hr != 0 {
                return Err(format!("can't create the AppContainer ({hr:#x})"));
            }
        }
        Ok(sid)
    }

    /// Adds an inheritable allow entry for `sid` to `path`'s ACL.
    fn grant(path: &Path, sid: PSID, access: u32) -> Result<(), String> {
        set_entry(path, sid, access, SET_ACCESS)
    }

    /// Takes back what `container` was granted and deletes it.
    pub fn forget(name: &str) -> Result<(), String> {
        let _lock = SetupLock::acquire();
        let paths = super::take(&super::record_path(), name).map_err(|e| format!("can't read the grants: {e}"))?;
        let wname = wide(OsStr::new(name));
        let mut sid: PSID = std::ptr::null_mut();
        let mut problems = Vec::new();
        // SAFETY: `wname` is a live NUL-terminated UTF-16 string; `sid` is freed once below.
        unsafe {
            if DeriveAppContainerSidFromAppContainerName(wname.as_ptr(), &mut sid) == 0 {
                // Folders that are gone (the plugin's own) need nothing.
                for path in paths.iter().filter(|p| p.exists()) {
                    if let Err(e) = set_entry(path, sid, 0, REVOKE_ACCESS) {
                        problems.push(e);
                    }
                }
                FreeSid(sid);
            }
            // Fine if it never existed.
            let _ = DeleteAppContainerProfile(wname.as_ptr());
        }
        if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
    }

    /// Sets (or, with REVOKE_ACCESS, removes) `sid`'s entry in `path`'s ACL.
    fn set_entry(path: &Path, sid: PSID, access: u32, mode: ACCESS_MODE) -> Result<(), String> {
        let wpath = wide(path.as_os_str());
        // SAFETY: `wpath` is a live NUL-terminated UTF-16 string; the buffers Windows allocates are freed with LocalFree.
        unsafe {
            let mut old: *mut ACL = std::ptr::null_mut();
            let mut descriptor = std::ptr::null_mut();
            let err = GetNamedSecurityInfoW(
                wpath.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut old,
                std::ptr::null_mut(),
                &mut descriptor,
            );
            if err != 0 {
                return Err(format!("can't read the permissions of {} ({err})", path.display()));
            }
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: access,
                grfAccessMode: mode,
                grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: 0,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: sid as PWSTR,
                },
            };
            let mut new: *mut ACL = std::ptr::null_mut();
            let err = SetEntriesInAclW(1, &entry, old, &mut new);
            if err != 0 {
                LocalFree(descriptor as HLOCAL);
                return Err(format!("can't build the permissions of {} ({err})", path.display()));
            }
            let err = SetNamedSecurityInfoW(
                wpath.as_ptr() as PWSTR,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new,
                std::ptr::null_mut(),
            );
            LocalFree(new as HLOCAL);
            LocalFree(descriptor as HLOCAL);
            if err != 0 {
                return Err(format!("can't grant {} to the plugin ({err})", path.display()));
            }
        }
        Ok(())
    }

    /// Starts the plugin in its container and waits for it; its exit code.
    pub fn run(spec: &Spec, entry: &str, args: &[String]) -> Result<u32, String> {
        let sid = {
            let _lock = SetupLock::acquire();
            let sid = container_sid(&spec.name)?;
            let granted = (|| {
                let read = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
                let modify = read | FILE_GENERIC_WRITE | DELETE;
                for path in spec.read.iter().filter(|p| p.exists()) {
                    grant(path, sid, read)?;
                }
                for path in spec.write.iter().filter(|p| p.exists()) {
                    grant(path, sid, modify)?;
                }
                // Remembered for uninstalling. Not fatal: the plugin still runs.
                let granted: Vec<_> = spec.read.iter().chain(&spec.write).filter(|p| p.exists()).cloned().collect();
                if let Err(e) = super::remember(&super::record_path(), &spec.name, &granted) {
                    eprintln!("plugin-host sandbox: couldn't remember the grants: {e}");
                }
                Ok(())
            })();
            if let Err(e) = granted {
                // SAFETY: `sid` came from `profile_sid` and is freed once.
                unsafe { FreeSid(sid) };
                return Err(e);
            }
            sid
        };
        // SAFETY: `sid` is a valid AppContainer SID until it is freed on the next line.
        let result = unsafe { start(sid, spec.network, entry, args) };
        // SAFETY: `sid` came from `profile_sid` and is freed once.
        unsafe { FreeSid(sid) };
        result
    }

    unsafe fn start(sid: PSID, network: bool, entry: &str, args: &[String]) -> Result<u32, String> {
        // SAFETY: the caller passes a valid AppContainer SID; every buffer handed
        // to Windows below is live and sized for its call, and each handle is
        // closed once.
        unsafe {
            // The internetClient capability, only when the network was granted.
            let mut internet = [0u8; 68]; // SECURITY_MAX_SID_SIZE
            let mut size = internet.len() as u32;
            let mut caps: Vec<SID_AND_ATTRIBUTES> = Vec::new();
            if network {
                if CreateWellKnownSid(WinCapabilityInternetClientSid, std::ptr::null_mut(), internet.as_mut_ptr() as PSID, &mut size) == 0 {
                    return Err("can't make the network capability".into());
                }
                caps.push(SID_AND_ATTRIBUTES { Sid: internet.as_mut_ptr() as PSID, Attributes: SE_GROUP_ENABLED as u32 });
            }
            let mut security = SECURITY_CAPABILITIES {
                AppContainerSid: sid,
                Capabilities: if caps.is_empty() { std::ptr::null_mut() } else { caps.as_mut_ptr() },
                CapabilityCount: caps.len() as u32,
                Reserved: 0,
            };

            let mut list_size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut list_size);
            let mut list_buf = vec![0u8; list_size];
            let list = list_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if InitializeProcThreadAttributeList(list, 1, 0, &mut list_size) == 0 {
                return Err("can't prepare the sandboxed process".into());
            }
            let ok = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                &mut security as *mut _ as *const _,
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if ok == 0 {
                DeleteProcThreadAttributeList(list);
                return Err("can't put the process in its AppContainer".into());
            }

            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            // The host's pipes, as this launcher got them.
            startup.StartupInfo.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
            startup.StartupInfo.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
            startup.StartupInfo.hStdError = GetStdHandle(STD_ERROR_HANDLE);
            startup.lpAttributeList = list;

            let mut command = super::command_line(entry, args).encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            let created = CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // inherit the std handles
                EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                std::ptr::null(), // working directory: the launcher's
                &startup.StartupInfo,
                &mut info,
            );
            DeleteProcThreadAttributeList(list);
            if created == 0 {
                return Err(format!("can't start {entry}: {}", std::io::Error::last_os_error()));
            }
            CloseHandle(info.hThread);
            let process: HANDLE = info.hProcess;
            let mut code = 1u32;
            if WaitForSingleObject(process, INFINITE) == WAIT_OBJECT_0 {
                GetExitCodeProcess(process, &mut code);
            }
            CloseHandle(process);
            Ok(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_takes_grants() {
        let file = std::env::temp_dir().join(format!("korupsi-acgrants-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let (a, b) = (PathBuf::from("/ws"), PathBuf::from("/data"));
        remember(&file, "korupsi.plugin.x", std::slice::from_ref(&a)).unwrap();
        remember(&file, "korupsi.plugin.x", &[a.clone(), b.clone()]).unwrap();
        remember(&file, "korupsi.plugin.y", std::slice::from_ref(&b)).unwrap();
        assert_eq!(take(&file, "korupsi.plugin.x").unwrap(), vec![b.clone(), a], "each path once");
        assert!(take(&file, "korupsi.plugin.x").unwrap().is_empty(), "forgotten");
        assert_eq!(take(&file, "korupsi.plugin.y").unwrap(), vec![b]);
        std::fs::remove_file(file).unwrap();
        assert_eq!(container_name("claude-code"), "korupsi.plugin.claude-code");
        assert_eq!(container_name(&"x".repeat(100)).len(), 64);
    }

    #[test]
    fn quotes_command_lines_like_msvc() {
        assert_eq!(command_line("C:\\p\\a.exe", &["x".into()]), "C:\\p\\a.exe x");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quote("C:\\dir with space\\"), "\"C:\\dir with space\\\\\"");
    }
}
