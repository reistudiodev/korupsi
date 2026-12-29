//! Diagnostics (`/diagnostics`): Korupsi's processes (the app,
//! its plugin hosts, plugins and the agents they started) with their CPU
//! and memory, a Stop for those this plugin started, and the latest errors
//! in its log.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use korupsi_plugin_sdk::view::*;

#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub cpu: f32,
    /// Resident memory, in KB.
    pub rss_kb: u64,
    pub command: String,
    /// How deep under the app (0 = the app).
    pub depth: usize,
    /// Started by this plugin (so it may be stopped from here).
    pub ours: bool,
}

/// `ps -axo pid=,ppid=,%cpu=,rss=,command=`.
pub fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            let cpu = parts.next()?.parse().ok()?;
            let rss_kb = parts.next()?.parse().ok()?;
            let command = parts.collect::<Vec<_>>().join(" ");
            Some(Proc { pid, ppid, cpu, rss_kb, command, depth: 0, ours: false })
        })
        .collect()
}

/// The tree under `root` (it first), each child after its parent; `own`'s
/// descendants marked ours.
pub fn tree(all: &[Proc], root: u32, own: u32) -> Vec<Proc> {
    fn walk(all: &[Proc], pid: u32, depth: usize, ours: bool, own: u32, out: &mut Vec<Proc>) {
        let Some(p) = all.iter().find(|p| p.pid == pid) else { return };
        out.push(Proc { depth, ours, ..p.clone() });
        for child in all.iter().filter(|c| c.ppid == pid && c.pid != pid) {
            walk(all, child.pid, depth + 1, ours || pid == own, own, out);
        }
    }
    let mut out = Vec::new();
    walk(all, root, 0, false, own, &mut out);
    out
}

fn parent_of(pid: u32) -> Option<u32> {
    let out = Command::new("ps").args(["-o", "ppid=", "-p", &pid.to_string()]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// The app's process tree, from this plugin (plugin → plugin host → app).
pub fn processes() -> Vec<Proc> {
    if !cfg!(unix) {
        return Vec::new();
    }
    let own = std::process::id();
    let host = parent_of(own).unwrap_or(own);
    let app = parent_of(host).filter(|p| *p > 1).unwrap_or(host);
    let text = Command::new("ps").args(["-axo", "pid=,ppid=,%cpu=,rss=,command="]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    tree(&parse_ps(&text), app, own)
}

/// Stops process `pid` if this plugin started it (and it isn't itself).
pub fn stop(pid: u32) -> Result<String, String> {
    let found = processes().into_iter().find(|p| p.pid == pid && p.ours && p.pid != std::process::id());
    let Some(p) = found else { return Err("Only processes Makelar Code started can be stopped here.".into()) };
    let ok = Command::new("kill").arg(pid.to_string()).status().is_ok_and(|s| s.success());
    if ok { Ok(format!("Stopped {}.", short(&p.command))) } else { Err(format!("Couldn't stop pid {pid}.")) }
}

/// A command line, its program's name and the start of its arguments.
fn short(command: &str) -> String {
    let mut parts = command.split_whitespace();
    let program = parts.next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
    let rest: String = parts.collect::<Vec<_>>().join(" ").chars().take(50).collect();
    if rest.is_empty() { program.to_owned() } else { format!("{program} {rest}") }
}

/// The last `n` lines of the log that tell of a failure.
pub fn recent_errors(log: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut out: Vec<String> = text
        .lines()
        .rev()
        .filter(|l| {
            let l = l.to_lowercase();
            l.contains("error") || l.contains("failed") || l.contains("panic") || l.contains("couldn't")
        })
        .take(n)
        .map(|l| l.chars().take(200).collect())
        .collect();
    out.reverse();
    out
}

pub fn view(procs: &[Proc], errors: &[String], log: Option<&str>) -> Node {
    let profile = ActivityProfile::current();
    let saver_note = if profile == ActivityProfile::BatterySaver {
        if on_battery() { "On battery: scheduled tasks wait for power, background checks run less often." } else { "Plugged in: everything runs as usual until the battery is used." }
    } else {
        "Scheduled tasks and background checks run on time."
    };
    let activity = vec![
        hstack([
            choice("Normal", ActivityProfile::Normal, profile),
            choice("Battery Saver", ActivityProfile::BatterySaver, profile),
            spacer(),
        ])
        .spacing(6.0),
        text(saver_note).font("caption").foreground("secondary"),
    ];
    let head = hstack([
        button("Done", "diagnostics_close").icon("chevron.left").borderless(),
        spacer(),
        label("Diagnostics", "stethoscope").font("headline"),
        spacer(),
        button("Refresh", "diagnostics_open").icon("arrow.clockwise").borderless(),
    ])
    .spacing(8.0)
    .padding(10.0);
    let cpu: f32 = procs.iter().map(|p| p.cpu).sum();
    let mem: u64 = procs.iter().map(|p| p.rss_kb).sum();
    let pressure = current_memory_pressure();
    let pressure_label = match pressure {
        MemoryPressure::Normal => "Memory: Normal",
        MemoryPressure::Warn => "Memory: Low (Warn)",
        MemoryPressure::Critical => "Memory: Critical",
    };
    let mut rows = vec![text(&format!("{} processes · {cpu:.0}% CPU · {} MB · {pressure_label}", procs.len(), mem / 1024))
        .font("callout")
        .foreground(if pressure == MemoryPressure::Normal { "primary" } else { "orange" })];
    for p in procs {
        let name = format!("{}{}", "  ".repeat(p.depth), short(&p.command));
        let mut row = vec![
            text(&name).font("monospaced").max_lines(1).help(&p.command),
            spacer(),
            text(&format!("{:.0}% · {} MB", p.cpu, p.rss_kb / 1024)).font("caption").foreground(if p.cpu > 80.0 { "orange" } else { "secondary" }),
        ];
        if p.ours && p.pid != std::process::id() {
            row.push(button("Stop", &format!("diagnostics_stop:{}", p.pid)).borderless().help(&format!("pid {}", p.pid)));
        }
        rows.push(hstack(row).spacing(6.0));
    }
    let mut failures: Vec<Node> = if errors.is_empty() {
        vec![text("No errors in the log.").font("caption").foreground("secondary")]
    } else {
        errors.iter().map(|e| text(e).font("caption").selectable()).collect()
    };
    if let Some(log) = log {
        failures.push(hstack([spacer(), button("Open Log", &format!("open:0:{log}")).borderless()]));
    }
    vstack([head, divider(), form([section("Processes", rows), section("Background Activity", activity), section("Managed Policy", policy_rows()), section("Recent Failures", failures)])]).spacing(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_overload_is_offered_once_with_where_to_move() {
        assert_eq!(parse_loadavg("{ 3.10 2.50 2.00 }"), Some(3.1));
        assert_eq!(parse_loadavg("0.52 0.40 0.30 1/200 42"), Some(0.52));
        assert!(overload_offer(OVERLOAD_CHECKS - 1, 2.0, &[]).is_none());
        assert!(overload_offer(OVERLOAD_CHECKS, 2.0, &["studio".into()]).unwrap().contains("to studio"));
        assert!(overload_offer(OVERLOAD_CHECKS, 2.0, &[]).unwrap().contains("/link"));
        assert!(overload_offer(OVERLOAD_CHECKS + 1, 2.0, &[]).is_none(), "once per overload");
    }

    #[test]
    fn the_tree_marks_what_this_plugin_started() {
        let ps = "  10     1  2.0  200000 /Applications/Korupsi Editor.app/Contents/MacOS/korupsi-desktop\n  20    10  0.5   30000 plugin-host\n  30    20  1.0   50000 makelar-code\n  40    30 50.0  400000 /usr/local/bin/claude --print\n  50    20  0.0   10000 other-plugin\n  99     1  0.0    1000 unrelated\n";
        let t = tree(&parse_ps(ps), 10, 30);
        assert_eq!(t.iter().map(|p| (p.pid, p.depth, p.ours)).collect::<Vec<_>>(), [(10, 0, false), (20, 1, false), (30, 2, false), (40, 3, true), (50, 2, false)]);
        assert_eq!(short(&t[3].command), "claude --print");
    }

    #[test]
    fn failures_are_picked_from_the_log() {
        let dir = std::env::temp_dir().join(format!("korupsi-diag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("x.log");
        std::fs::write(&log, "ok\nError: boom\nfine\nturn failed\n").unwrap();
        assert_eq!(recent_errors(&log, 5), ["Error: boom", "turn failed"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn memory_pressure_and_battery_saver_scale_poll_intervals() {
        assert_eq!(parse_memory_pressure("The system has 65% free memory.\n"), MemoryPressure::Normal);
        assert_eq!(parse_memory_pressure("System-wide memory free percentage: 12%\n"), MemoryPressure::Warn);
        assert_eq!(parse_memory_pressure("System-wide memory free percentage: 4%\n"), MemoryPressure::Critical);
        assert_eq!(ActivityProfile::Normal.poll_secs(15), 15);
        assert_eq!(ActivityProfile::BatterySaver.poll_secs(15), 60);
        assert_eq!(ActivityProfile::from_setting("batterySaver"), ActivityProfile::BatterySaver);
        assert_eq!(ActivityProfile::from_setting("anything"), ActivityProfile::Normal);
        assert!(ActivityProfile::BatterySaver.defers_background(true));
        assert!(!ActivityProfile::BatterySaver.defers_background(false));
        assert!(!ActivityProfile::Normal.defers_background(true));
    }

    #[test]
    fn battery_power_is_read_from_pmset() {
        assert!(parse_pmset_batt("Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t80%; discharging;"));
        assert!(!parse_pmset_batt("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged;"));
    }

    #[test]
    fn low_memory_warns_once_per_drop() {
        assert_eq!(memory_warning(MemoryPressure::Normal, MemoryPressure::Normal, 900), None);
        let warn = memory_warning(MemoryPressure::Normal, MemoryPressure::Warn, 900).unwrap();
        assert!(warn.contains("900 MB"), "{warn}");
        assert_eq!(memory_warning(MemoryPressure::Warn, MemoryPressure::Warn, 900), None);
        assert!(memory_warning(MemoryPressure::Warn, MemoryPressure::Critical, 900).is_some());
        assert_eq!(memory_warning(MemoryPressure::Critical, MemoryPressure::Warn, 900), None);
    }
}

/// macOS memory pressure level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPressure {
    Normal,
    Warn,
    Critical,
}

/// Parses `memory_pressure -Q` output into a pressure tier.
pub fn parse_memory_pressure(output: &str) -> MemoryPressure {
    let pct = output
        .split_whitespace()
        .find_map(|tok| tok.strip_suffix('%').and_then(|n| n.parse::<u32>().ok()));
    match pct {
        Some(p) if p <= 5 => MemoryPressure::Critical,
        Some(p) if p <= 15 => MemoryPressure::Warn,
        _ => MemoryPressure::Normal,
    }
}

/// Queries current macOS memory pressure (`Normal` on non-macOS).
pub fn current_memory_pressure() -> MemoryPressure {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("memory_pressure").arg("-Q").output() {
            if out.status.success() {
                return parse_memory_pressure(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }
    MemoryPressure::Normal
}

/// What the machine's managed policy sets.
fn policy_rows() -> Vec<Node> {
    match crate::policy::current() {
        Ok(None) => vec![text(&format!("None. An administrator can put one at {}.", crate::policy::locations()[0].display())).font("caption").foreground("secondary")],
        Err(e) => vec![text(&format!("Not applied, it can't be read: {e}")).font("caption").foreground("red").selectable()],
        Ok(Some(p)) => {
            let mut rows = vec![text(&format!("{} · {}", p.organization, p.path.display())).font("callout")];
            if let Some(url) = &p.support_url {
                rows.push(text(&format!("Help: {url}")).font("caption").selectable());
            }
            let list = |m: &serde_json::Map<String, serde_json::Value>| m.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join(", ");
            if !p.locked.is_empty() {
                rows.push(text(&format!("Locked: {}", list(&p.locked))).font("caption").selectable());
            }
            if !p.defaults.is_empty() {
                rows.push(text(&format!("Defaults: {}", list(&p.defaults))).font("caption").foreground("secondary").selectable());
            }
            if let Some(engines) = &p.engines {
                rows.push(text(&format!("Engines: {}", engines.join(", "))).font("caption"));
            }
            if let Some(mode) = &p.max_mode {
                rows.push(text(&format!("Permission modes up to: {mode}")).font("caption"));
            }
            rows
        }
    }
}

fn choice(title: &str, this: ActivityProfile, current: ActivityProfile) -> Node {
    let b = button(title, &format!("diagnostics_profile:{}", this.id())).chip();
    if this == current {
        b.prominent()
    } else {
        b
    }
}

/// What to tell the user when memory pressure goes from `before` to `now`:
/// only when it gets worse, with what this plugin's agents
/// use.
pub fn memory_warning(before: MemoryPressure, now: MemoryPressure, agents_mb: u64) -> Option<String> {
    let rank = |p: MemoryPressure| match p {
        MemoryPressure::Normal => 0,
        MemoryPressure::Warn => 1,
        MemoryPressure::Critical => 2,
    };
    if rank(now) <= rank(before) {
        return None;
    }
    let level = if now == MemoryPressure::Critical { "critically low" } else { "low" };
    Some(format!("Memory is {level}. Agents started here use {agents_mb} MB. Open /diagnostics to stop one."))
}

/// Memory of the processes this plugin started (its agents), in MB.
pub fn agents_mb(procs: &[Proc]) -> u64 {
    procs.iter().filter(|p| p.ours && p.pid != std::process::id()).map(|p| p.rss_kb).sum::<u64>() / 1024
}

/// `pmset -g batt` says the Mac runs on its battery.
/// Load per core past which the computer counts as overloaded,
/// and how many checks in a row it must stay there.
pub const OVERLOAD: f64 = 1.5;
pub const OVERLOAD_CHECKS: u32 = 3;

/// `sysctl -n vm.loadavg` (`{ 3.10 2.50 2.00 }`) or `/proc/loadavg`
/// (`3.10 2.50 2.00 1/200 42`): the 1-minute load.
pub fn parse_loadavg(text: &str) -> Option<f64> {
    text.trim().trim_start_matches('{').split_whitespace().next()?.parse().ok()
}

/// This computer's 1-minute load over its cores (1.0 = all busy).
pub fn load_per_core() -> Option<f64> {
    let text = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/loadavg").ok()?
    } else {
        String::from_utf8(Command::new("sysctl").args(["-n", "vm.loadavg"]).output().ok()?.stdout).ok()?
    };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    parse_loadavg(&text).map(|l| l / cores)
}

/// What to say once the computer has been overloaded `streak` checks in a
/// row (only at [`OVERLOAD_CHECKS`]: once per overload), and where heavy
/// work could go: `linked`, the linked computers' names.
pub fn overload_offer(streak: u32, load: f64, linked: &[String]) -> Option<String> {
    if streak != OVERLOAD_CHECKS {
        return None;
    }
    let mut text = format!("This computer is overloaded (load {load:.1} per core): chats here may slow down.");
    match linked.first() {
        Some(name) => text.push_str(&format!(
            " Move a heavy chat to {name} with /move-thread, or let the agent hand tasks to the least busy linked computer (linked_run, computer \"auto\")."
        )),
        None => text.push_str(" Stop a background task (Tasks), or link another computer (/link) to hand work to."),
    }
    Some(text)
}

pub fn parse_pmset_batt(output: &str) -> bool {
    output.contains("'Battery Power'")
}

/// The computer runs on battery (macOS `pmset`, Linux `power_supply`);
/// false when it can't tell.
pub fn on_battery() -> bool {
    #[cfg(target_os = "macos")]
    {
        return Command::new("pmset").args(["-g", "batt"]).output().is_ok_and(|o| parse_pmset_batt(&String::from_utf8_lossy(&o.stdout)));
    }
    #[cfg(target_os = "linux")]
    {
        return std::fs::read_dir("/sys/class/power_supply")
            .map(|dir| dir.flatten().any(|e| std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "Discharging")))
            .unwrap_or(false);
    }
    #[expect(unreachable_code, reason = "the fallback after the per-OS returns")]
    false
}

/// Background activity profile (Battery saver):
/// `makelarCode.activityProfile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityProfile {
    #[default]
    Normal,
    BatterySaver,
}

static BATTERY_SAVER: AtomicBool = AtomicBool::new(false);

impl ActivityProfile {
    pub fn from_setting(value: &str) -> Self {
        if value == "batterySaver" {
            Self::BatterySaver
        } else {
            Self::Normal
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::BatterySaver => "batterySaver",
        }
    }

    /// The profile the settings chose, for the background loops.
    pub fn current() -> Self {
        if BATTERY_SAVER.load(Ordering::Relaxed) {
            Self::BatterySaver
        } else {
            Self::Normal
        }
    }

    pub fn set_current(self) {
        BATTERY_SAVER.store(self == Self::BatterySaver, Ordering::Relaxed);
    }

    /// Scheduled tasks wait: Battery saver while on battery.
    pub fn defers_background(self, on_battery: bool) -> bool {
        self == Self::BatterySaver && on_battery
    }

    pub fn poll_secs(self, base_secs: u64) -> u64 {
        match self {
            Self::Normal => base_secs,
            Self::BatterySaver => base_secs.saturating_mul(4).max(60),
        }
    }
}
