//! The performance badge, as the macOS app's `FrameMonitor`: frame rate and
//! the slowest frame of the last half second, with the app's CPU and memory.
//!
//! Slint has no display link, so a 60 Hz timer on the event loop stands in
//! for it: when the main thread is busy the ticks wait, so the gap between
//! two is how long that frame really took, and fewer ticks fit in a second.
//! Shown by default in debug builds; `KORUPSI_FPS=1` / `0` overrides.

use std::time::{Duration, Instant};

use slint::{Timer, TimerMode};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::AppWindow;

const TICK: Duration = Duration::from_micros(16_667);
const WINDOW: Duration = Duration::from_millis(500);

pub fn shown_by_default() -> bool {
    match std::env::var("KORUPSI_FPS").as_deref() {
        Ok("0") => false,
        Ok(_) => true,
        Err(_) => cfg!(debug_assertions),
    }
}

/// Starts the badge; it runs as long as the returned timer lives.
pub fn start(app: &AppWindow) -> Option<Timer> {
    shown_by_default().then(|| start_now(app))
}

/// Starts the badge whatever the default (View ▸ Show Frame Monitor).
pub fn start_now(app: &AppWindow) -> Timer {
    app.set_perf_build(if cfg!(debug_assertions) { "Debug" } else { "Release" }.into());
    let weak = app.as_weak();
    let pid = Pid::from_u32(std::process::id());
    let mut system = System::new();
    let mut last = Instant::now();
    let mut window_start = last;
    let mut ticks = 0u32;
    let mut worst = Duration::ZERO;
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, TICK, crate::window::in_window!(move || {
        let now = Instant::now();
        worst = worst.max(now - last);
        last = now;
        ticks += 1;
        let elapsed = now - window_start;
        if elapsed < WINDOW {
            return;
        }
        let Some(app) = weak.upgrade() else { return };
        let fps = (ticks as f64 / elapsed.as_secs_f64()).round().min(60.0) as i32;
        app.set_perf_fps(fps);
        app.set_perf_worst_ms(worst.as_millis() as i32);
        // CPU as Activity Monitor / Task Manager count it per core (100 =
        // one core busy), over the time since the last refresh.
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            false,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        if let Some(p) = system.process(pid) {
            app.set_perf_cpu(p.cpu_usage().round() as i32);
            app.set_perf_memory_mb((p.memory() / (1024 * 1024)) as i32);
        }
        window_start = now;
        ticks = 0;
        worst = Duration::ZERO;
    }));
    app.set_perf_shown(true);
    timer
}
