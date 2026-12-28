//! Linux sandbox. `plugin-host --landlock-exec SPEC -- ENTRY ARGS…` is how
//! the host starts a sandboxed plugin: in the new process it restricts
//! itself with Landlock, then execs the plugin, which (with everything it
//! spawns) can never leave those rules.
//!
//! Files: read and execute in system folders and the plugin's folder (plus
//! a read-only workspace), read and write in its temp/data folders (plus a
//! writable workspace); nothing else. Network: when not granted, TCP
//! connect and bind are denied (needs Landlock ABI 4, Linux 6.7).
//!
//! Fails closed: if the kernel can't enforce the file rules (Landlock
//! missing or disabled), the plugin doesn't start. On kernels older than
//! 6.7 the network rule can't be enforced; the plugin starts and the log
//! says so.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const LAUNCHER_FLAG: &str = "--landlock-exec";

#[derive(Debug, Serialize, Deserialize)]
pub struct Spec {
    /// Read and execute.
    pub read: Vec<PathBuf>,
    /// Read, write and execute.
    pub write: Vec<PathBuf>,
    pub network: bool,
}

/// Read-only system folders every program needs (libraries, certificates,
/// DNS config, the dynamic loader, /dev/null and friends).
#[cfg(target_os = "linux")]
const SYSTEM_READ: &[&str] = &["/usr", "/lib", "/lib64", "/lib32", "/bin", "/sbin", "/etc", "/opt", "/nix/store", "/proc", "/sys/devices/system/cpu"];
#[cfg(target_os = "linux")]
const SYSTEM_WRITE: &[&str] = &["/dev/null", "/dev/zero", "/dev/full", "/dev/random", "/dev/urandom", "/dev/tty", "/dev/pts"];

/// Entry point of the launcher process: never returns on success.
#[cfg(target_os = "linux")]
pub fn launch(mut args: impl Iterator<Item = String>) -> ! {
    use std::os::unix::process::CommandExt;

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
    if let Err(e) = restrict(&spec) {
        fail(e);
    }
    let err = std::process::Command::new(&entry).args(args).exec();
    fail(format!("cannot start {entry}: {err}"));
}

#[cfg(target_os = "linux")]
fn restrict(spec: &Spec) -> Result<(), String> {
    use landlock::{
        path_beneath_rules, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr,
        RulesetCreatedAttr, RulesetStatus, ABI,
    };

    let abi = ABI::V5;
    let existing = |paths: Vec<PathBuf>| paths.into_iter().filter(|p| p.exists()).collect::<Vec<_>>();
    let read: Vec<PathBuf> = existing(SYSTEM_READ.iter().map(PathBuf::from).chain(spec.read.iter().cloned()).collect());
    let write: Vec<PathBuf> = existing(SYSTEM_WRITE.iter().map(PathBuf::from).chain(spec.write.iter().cloned()).collect());

    let err = |e: landlock::RulesetError| e.to_string();
    let mut ruleset = Ruleset::default()
        // File rules are the point: refuse to run without them.
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))
        .map_err(err)?
        // Newer rights (truncate, refer, ioctl) where the kernel has them.
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(abi))
        .map_err(err)?;
    if !spec.network {
        ruleset = ruleset.handle_access(AccessNet::from_all(abi)).map_err(err)?;
    }
    let status = ruleset
        .create()
        .map_err(err)?
        .add_rules(path_beneath_rules(&read, AccessFs::from_read(abi)))
        .map_err(err)?
        .add_rules(path_beneath_rules(&write, AccessFs::from_all(abi)))
        .map_err(err)?
        .restrict_self()
        .map_err(err)?;
    match status.ruleset {
        RulesetStatus::NotEnforced => Err("Landlock is not available in this kernel; refusing to start the plugin".into()),
        RulesetStatus::PartiallyEnforced if !spec.network => {
            eprintln!("plugin-host sandbox: this kernel can't block the network (needs Linux 6.7); files are restricted");
            Ok(())
        }
        _ => Ok(()),
    }
}
