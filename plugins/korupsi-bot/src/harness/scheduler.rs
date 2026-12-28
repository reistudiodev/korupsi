//! The automations scheduler, its runs and their reports.
//!
//! Every 15 seconds the scheduler starts what came due. After downtime the
//! newest occurrence still within 12 hours runs late and the ones before it
//! close as missed on one row; when even the newest is older, they all do,
//! and the chat says so. Each run works in a conversation of its own, in a
//! fresh engine session (`run:<id>` in `live` and the engines), so the bot's
//! chat goes on meanwhile. Only the run's final reply reaches the chat: one
//! message under the automation's name, which the chat's own session reads
//! with the next message. NOTHING NEW posts nothing; a card the run waits on
//! shows in the bot's chat, and answering it there answers the run.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use agent_runtime::Op;
use serde_json::{json, Value};

use super::broker::ApprovalSource;
use super::{lock, Harness};
use crate::state::{next_id, preview_line, run_lane_key, AppState, BotLive, RunLane};
use crate::store::routines::{
    self, RoutineRun, RoutineSpec, RunReply, RunReport, RunStatus, RunTrigger, MAX_TIMEOUT_MINUTES, MIN_TIMEOUT_MINUTES, STAGGER_SECS, STAGGER_STEPS,
};
use crate::store::transcript::{self, AutomationMark, ChangeMark, TranscriptEntry};
use crate::store::now_secs;

const TICK: Duration = Duration::from_secs(15);

/// How a run ended.
pub enum RunEnd {
    /// Its engine finished with this final reply (and its cost, when said).
    Reply { text: String, cost_usd: Option<f64> },
    Failed(String),
    /// Stopped by the person, or let go because its bot was paused.
    Cancelled(String),
}

/// Spreads the late starts of one pass 15 seconds apart.
fn stagger(now: u64, index: &mut u64) -> Option<u64> {
    let step = *index % STAGGER_STEPS;
    *index += 1;
    (step > 0).then(|| now + step * STAGGER_SECS)
}

/// What one pass did to one routine.
#[derive(Default)]
struct Planned {
    routine_changed: bool,
    runs_changed: bool,
    /// A missed row the person is told about in the chat.
    told: Option<String>,
}

/// Queues what came due for routine `r`.
fn plan_routine(r: &mut RoutineSpec, runs: &mut Vec<RoutineRun>, now: u64, startup: bool, paused: Option<&str>, late: &mut u64) -> Planned {
    let mut out = Planned::default();
    // One saved before the scheduler, or turned on elsewhere, has no next run yet.
    if r.enabled && r.next_run_secs.is_none() && !r.is_done(now) {
        if let Some(next) = r.when.as_ref().and_then(|w| routines::next_occurrence(w, now)) {
            r.next_run_secs = Some(next);
            out.routine_changed = true;
        }
    }
    let rid = r.id.clone();
    let active = |runs: &Vec<RoutineRun>| runs.iter().any(|x| x.routine_id == rid && x.status.is_active());
    let startup_run = startup && r.enabled && r.run_on_startup;
    let mut queued = false;
    if let (true, Some(when), Some(next)) = (r.enabled, r.when.clone(), r.next_run_secs) {
        if next <= now {
            let plan = routines::plan_occurrence(&when, next, now);
            r.next_run_secs = routines::next_occurrence(&when, plan.through);
            out.routine_changed = true;
            if let Some(why) = paused {
                // Let go quietly, with the paused line in its run log.
                let mut row = RoutineRun::new(r, plan.scheduled_for, RunStatus::Cancelled, RunTrigger::Schedule, now);
                row.error = Some(why.to_string());
                row.seen = true;
                runs.push(row);
                out.runs_changed = true;
            } else if active(runs) {
                // The previous run still works: this one is passed over.
                r.skipped_runs = r.skipped_runs.saturating_add(plan.count);
            } else if plan.too_old && !startup_run {
                let mut row = RoutineRun::new(r, plan.scheduled_for, RunStatus::Missed, RunTrigger::Schedule, now);
                row.missed_count = plan.count;
                row.error = Some(routines::missed_line(plan.count, plan.count == 1));
                out.told = Some(row.id.clone());
                runs.push(row);
                out.runs_changed = true;
            } else {
                if let Some((first, count)) = plan.older {
                    let mut row = RoutineRun::new(r, first, RunStatus::Missed, RunTrigger::Schedule, now);
                    row.missed_count = count;
                    row.error = Some(routines::missed_line(count, false));
                    row.seen = true;
                    runs.push(row);
                }
                if plan.too_old {
                    // "Also run when Korupsi starts" covers what was missed by more than 12 hours.
                    let mut row = RoutineRun::new(r, plan.scheduled_for, RunStatus::Missed, RunTrigger::Schedule, now);
                    row.missed_count = plan.count;
                    row.error = Some(routines::missed_line(plan.count, plan.count == 1));
                    row.seen = true;
                    runs.push(row);
                }
                let trigger = if plan.too_old { RunTrigger::Startup } else { RunTrigger::Schedule };
                let mut row = RoutineRun::new(r, if plan.too_old { now } else { plan.scheduled_for }, RunStatus::Queued, trigger, now);
                if plan.late || plan.too_old {
                    row.retry_at = stagger(now, late);
                }
                runs.push(row);
                out.runs_changed = true;
                queued = true;
            }
        }
    }
    if startup_run && !queued && paused.is_none() && !active(runs) {
        let mut row = RoutineRun::new(r, now, RunStatus::Queued, RunTrigger::Startup, now);
        row.retry_at = stagger(now, late);
        runs.push(row);
        out.runs_changed = true;
    }
    out
}

/// After Korupsi closed while runs worked: each starts again once;
/// one that already did fails.
fn recover_runs(store: &crate::store::Store, bot_id: &str, runs: &mut [RoutineRun], lanes: &HashMap<String, RunLane>, now: u64) -> bool {
    let mut changed = false;
    for run in runs.iter_mut().filter(|r| matches!(r.status, RunStatus::Running | RunStatus::Waiting)) {
        if lanes.contains_key(&run_lane_key(&run.id)) {
            continue;
        }
        changed = true;
        run.waiting_since = None;
        if run.retried {
            run.status = RunStatus::Failed;
            run.error = Some("Failed after one automatic retry: Korupsi closed while it ran".into());
            run.finished_secs = Some(now);
        } else {
            run.status = RunStatus::Queued;
            run.retried = true;
            run.started_secs = None;
            run.error = Some("Starting again shortly after Korupsi restarted while it ran".into());
            run.retry_at = Some(now + STAGGER_SECS);
            let _ = std::fs::remove_file(routines::run_transcript_path(store, bot_id, &run.id));
        }
    }
    changed
}

/// The message a run posts: its report under the automation's name, or a
/// line saying it failed, was missed or recovered.
fn automation_entry(bot_name: &str, run: &RoutineRun, text: &str, notice: Option<bool>, needs_you: bool) -> TranscriptEntry {
    let mut entry = match notice {
        Some(is_error) => TranscriptEntry::notice(next_id("auto"), text, is_error),
        None => TranscriptEntry::assistant(next_id("auto"), bot_name, text, true),
    };
    entry.automation = Some(AutomationMark {
        routine_id: run.routine_id.clone(),
        routine_name: run.routine_name.clone(),
        run_id: run.id.clone(),
        ran_at: run.started_secs.unwrap_or(run.created_secs),
        needs_you,
    });
    entry
}

/// Posts run `run`'s report into its chat; `None` when the bot is gone.
fn post_report(s: &mut AppState, bot_id: &str, thread: Option<&str>, run: &RoutineRun, text: &str, question: bool) -> Option<RunReport> {
    let bot_name = s.bot(bot_id)?.name.clone();
    let entry = automation_entry(&bot_name, run, text, None, question);
    let context = routines::report_context(&run.routine_name, now_secs(), if question { "asked" } else { "reported" }, text);
    let (thread_id, entry_id) = s.post_to_thread(bot_id, thread, entry, Some(context))?;
    let (kind, title) = if question { ("question", format!("{bot_name} asks you ({})", run.routine_name)) } else { ("report", format!("{bot_name}: {}", run.routine_name)) };
    crate::view::insights::notify(&s.store, bot_id, kind, &title, text, question);
    Some(RunReport::Posted { thread_id, entry_id })
}

/// Posts a line about run `run` (failed, missed, recovered) into its chat.
fn post_line(s: &mut AppState, bot_id: &str, thread: Option<&str>, run: &RoutineRun, text: &str, is_error: bool) -> Option<RunReport> {
    let entry = automation_entry("", run, text, Some(is_error), false);
    let what = if is_error { "could not finish" } else { "recovered" };
    let context = routines::report_context(&run.routine_name, now_secs(), what, text);
    let (thread_id, entry_id) = s.post_to_thread(bot_id, thread, entry, Some(context))?;
    if is_error {
        crate::view::insights::notify(&s.store, bot_id, "failure", &format!("{} couldn't finish", run.routine_name), text, true);
    }
    Some(RunReport::Posted { thread_id, entry_id })
}

impl Harness {
    /// Starts the scheduler's thread once; it ticks while the plugin runs.
    pub fn start_scheduler(self: &Arc<Self>) {
        if self.scheduler_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            let mut startup = true;
            loop {
                let Some(harness) = weak.upgrade() else { return };
                let store = lock(&harness.state).store.clone();
                let leader = store.claim_scheduler(std::process::id(), now_secs());
                harness.scheduler_leader.store(leader, Ordering::SeqCst);
                if leader {
                    harness.scheduler_tick(now_secs(), startup);
                    startup = false;
                }
                drop(harness);
                std::thread::sleep(TICK);
            }
        });
    }

    /// This process starts runs: it holds the scheduler's lease, or runs no
    /// scheduler at all (tests).
    fn executes_runs(&self) -> bool {
        !self.scheduler_started.load(Ordering::SeqCst) || self.scheduler_leader.load(Ordering::SeqCst)
    }

    fn has_room(&self) -> bool {
        let s = lock(&self.state);
        s.delegations.busy_count() < s.config.max_concurrent_bots.max(1)
    }

    /// One pass: on `startup`, what a closed Korupsi left working starts again
    /// and "run when Korupsi starts" routines queue; then what came due
    /// queues, queued runs start while there's room, runs over their limit
    /// stop, and reports that waited for a chat's turn are posted.
    pub fn scheduler_tick(self: &Arc<Self>, now: u64, startup: bool) {
        let mut to_start = Vec::new();
        let mut to_stop = Vec::new();
        let mut idle_bots = Vec::new();
        let mut due_waits = Vec::new();
        {
            let store_probe = lock(&self.state).store.clone();
            let mut ledger = crate::runtime::load_ledger(&store_probe);
            let mut ledger_dirty = false;
            if startup && ledger.reconcile_on_startup() > 0 {
                ledger_dirty = true;
            }
            due_waits.extend(ledger.take_due_waits(now));
            if !due_waits.is_empty() {
                ledger_dirty = true;
            }
            if ledger_dirty {
                let _ = crate::runtime::save_ledger(&store_probe, &ledger);
            }
        }
        for w in due_waits {
            self.wake_from_wait(&w);
        }
        {
            let mut s = lock(&self.state);
            let store = s.store.clone();
            let bots: Vec<_> = s.bots.iter().filter(|b| !b.archived).cloned().collect();
            let mut problems = 0;
            let mut late = 0u64;
            for bot in bots {
                let paused = s.paused_reason(&bot.id);
                let mut list = routines::load_routines(&store, &bot.id);
                let mut runs = routines::load_runs(&store, &bot.id);
                let mut routines_changed = false;
                let mut runs_changed = startup && recover_runs(&store, &bot.id, &mut runs, &s.run_lanes, now);
                let mut told = Vec::new();
                for r in list.iter_mut() {
                    let planned = plan_routine(r, &mut runs, now, startup, paused.as_deref(), &mut late);
                    routines_changed |= planned.routine_changed;
                    runs_changed |= planned.runs_changed;
                    if let Some(run_id) = planned.told {
                        told.push((run_id, r.results_thread_id.clone()));
                    }
                }
                for (run_id, thread) in told {
                    if let Some(run) = runs.iter_mut().find(|x| x.id == run_id) {
                        let line = format!("“{}”: {}.", run.routine_name, run.error.clone().unwrap_or_default());
                        run.report = post_line(&mut s, &bot.id, thread.as_deref(), run, &line, true);
                    }
                }
                for run in runs.iter_mut().filter(|r| r.status.is_active()) {
                    let routine = list.iter().find(|r| r.id == run.routine_id);
                    match run.status {
                        RunStatus::Queued if run.retry_at.is_none_or(|t| t <= now) => {
                            let gone = routine.is_none();
                            if let Some(why) = paused.as_deref().or(gone.then_some("Its automation was deleted.")) {
                                run.status = RunStatus::Cancelled;
                                run.error = Some(why.to_string());
                                run.finished_secs = Some(now);
                                run.seen = true;
                                runs_changed = true;
                            } else {
                                to_start.push((bot.id.clone(), run.id.clone()));
                            }
                        }
                        RunStatus::Running => {
                            if let Some(limit) = routine.and_then(|r| r.timeout_minutes) {
                                if run.worked_secs(now) > u64::from(limit) * 60 {
                                    to_stop.push((run_lane_key(&run.id), format!("Stopped after reaching the {limit}-minute run limit")));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                problems += runs.iter().filter(|r| r.is_problem()).count();
                if routines_changed {
                    let _ = routines::save_routines(&store, &bot.id, &list);
                }
                if runs_changed {
                    let _ = routines::save_runs(&store, &bot.id, &mut runs);
                }
                if !s.live.get(&bot.id).is_some_and(|l| l.busy) {
                    idle_bots.push(bot.id.clone());
                }
            }
            let retention_days = s.config.closed_thread_retention_days;
            if retention_days > 0 {
                let ids: Vec<String> = s.bots.iter().map(|b| b.id.clone()).collect();
                for id in ids {
                    s.update_bot(&id, |b| {
                        let _ = crate::store::threads::purge_expired_closed_threads(&store, b, retention_days, now);
                    });
                }
            }
            s.automation_problems = problems;
        }
        for (key, why) in to_stop {
            self.end_run(&key, RunEnd::Failed(why));
        }
        for (bot_id, run_id) in to_start {
            if !self.has_room() {
                break;
            }
            let _ = self.start_run(&bot_id, &run_id);
        }
        for bot_id in idle_bots {
            self.flush_reports(&bot_id);
        }
        self.request_render();
    }

    /// Starts queued run `run_id` of `bot_id` in a conversation of its own.
    pub fn start_run(self: &Arc<Self>, bot_id: &str, run_id: &str) -> Result<(), String> {
        let key = run_lane_key(run_id);
        let (lane, prompt) = {
            let mut s = lock(&self.state);
            if s.run_lanes.contains_key(&key) {
                return Ok(());
            }
            let store = s.store.clone();
            let now = now_secs();
            let mut runs = routines::load_runs(&store, bot_id);
            let list = routines::load_routines(&store, bot_id);
            let i = runs.iter().position(|r| r.id == run_id && r.status == RunStatus::Queued).ok_or("That run isn't waiting to start.")?;
            let routine = list.iter().find(|r| r.id == runs[i].routine_id).cloned();
            let refusal = match &routine {
                None => Some("Its automation was deleted.".to_string()),
                // A run started by hand fails with the paused line.
                Some(_) => s.paused_reason(bot_id),
            };
            if let Some(why) = refusal {
                let run = &mut runs[i];
                run.status = RunStatus::Failed;
                run.error = Some(why.clone());
                run.finished_secs = Some(now);
                let _ = routines::save_runs(&store, bot_id, &mut runs);
                return Err(why);
            }
            let routine = routine.unwrap_or_default();
            let caps = s.bot(bot_id).map(|b| b.engine.caps()).unwrap_or_default();
            let carry = if routine.continuity { routines::continuity_carry(&runs, &routine.id, run_id) } else { None };
            let prompt = routines::run_prompt_with_payload(&routine, runs[i].trigger, carry, runs[i].webhook_payload.as_deref());
            let run = &mut runs[i];
            run.status = RunStatus::Running;
            run.started_secs = Some(now);
            run.retry_at = None;
            if !run.retried {
                run.error = None;
            }
            routines::save_runs(&store, bot_id, &mut runs)?;
            let lane = RunLane { bot_id: bot_id.to_string(), run_id: run_id.to_string(), routine_id: routine.id.clone(), routine_name: routine.name.clone() };
            s.run_lanes.insert(key.clone(), lane.clone());
            // Its conversation starts with what it was asked.
            let entry = TranscriptEntry::user(next_id("u"), format!("Automation · {}", routine.name), prompt.clone());
            let _ = transcript::append_to(&routines::run_transcript_path(&store, bot_id, run_id), &entry);
            s.live.insert(key.clone(), BotLive { transcript: vec![entry], busy: true, activity_label: "Starting…".into(), caps, ..BotLive::default() });
            s.delegations.mark_busy(&key);
            (lane, prompt)
        };
        self.request_render();
        if let Err(err) = self.start_engine(&key, bot_id, Some(&lane)) {
            self.end_run(&key, RunEnd::Failed(err.clone()));
            return Err(err);
        }
        let sent = lock(&self.engines).get(&key).map(|e| e.send(&Op::prompt(&prompt, &[])).map_err(|e| e.to_string()));
        match sent {
            Some(Ok(())) => Ok(()),
            Some(Err(err)) => {
                self.end_run(&key, RunEnd::Failed(format!("Couldn't send it its instructions: {err}")));
                Err(err)
            }
            None => {
                self.end_run(&key, RunEnd::Failed("Its engine did not start.".into()));
                Err("Its engine did not start.".into())
            }
        }
    }

    /// Ends run `key`: its record, its report (or why it didn't finish) in
    /// the bot's chat, the cards it waited on, and its engine. Nothing once
    /// it has ended.
    pub fn end_run(self: &Arc<Self>, key: &str, end: RunEnd) {
        // The run's Chrome tab goes with it.
        self.close_browser_tab(key);
        {
            let mut s = lock(&self.state);
            let Some(lane) = s.run_lanes.remove(key) else { return };
            s.live.remove(key);
            s.delegations.mark_idle(key);
            for a in s.pending_approvals.iter().filter(|a| a.engine_key == key) {
                if let ApprovalSource::Delegation { reply, .. } = &a.source {
                    let _ = reply.send(false);
                }
            }
            s.pending_approvals.retain(|a| a.engine_key != key);
            let store = s.store.clone();
            let now = now_secs();
            let mut runs = routines::load_runs(&store, &lane.bot_id);
            let mut list = routines::load_routines(&store, &lane.bot_id);
            let thread = list.iter().find(|r| r.id == lane.routine_id).and_then(|r| r.results_thread_id.clone());
            // Whether this routine's run before this one failed: a quiet run then says it recovered.
            let previous_failed = runs
                .iter()
                .filter(|r| r.routine_id == lane.routine_id && r.id != lane.run_id && r.finished_secs.is_some() && r.status != RunStatus::Missed)
                .max_by_key(|r| r.finished_secs)
                .is_some_and(|r| r.status == RunStatus::Failed);
            let main_busy = s.live.get(&lane.bot_id).is_some_and(|l| l.busy);
            let open_thread = s.bot(&lane.bot_id).map(|b| crate::store::threads::existing_or_open(b, thread.as_deref()) == b.thread_id).unwrap_or(true);
            let mut status_text = String::new();
            if let Some(run) = runs.iter_mut().find(|r| r.id == lane.run_id) {
                run.finished_secs = Some(now);
                if let Some(since) = run.waiting_since.take() {
                    run.waited_secs += now.saturating_sub(since);
                }
                match end {
                    RunEnd::Reply { text, cost_usd } => {
                        run.status = RunStatus::Completed;
                        run.cost_usd = cost_usd;
                        run.output = Some(text.clone());
                        match routines::read_run_reply(&text) {
                            RunReply::Quiet => {
                                run.report = Some(RunReport::Quiet);
                                status_text = "Nothing new".into();
                                if previous_failed {
                                    let line = format!("Recovered: {} finished OK at {}", run.routine_name, routines::local(now).format("%H:%M"));
                                    run.report = post_line(&mut s, &lane.bot_id, thread.as_deref(), run, &line, false);
                                }
                            }
                            RunReply::Report { text, question } => {
                                status_text = if question.is_some() { "Asked you something".into() } else { "Reported".into() };
                                run.question = question.clone();
                                // Nothing lands in the middle of a turn in that chat: it waits for the turn to end.
                                run.report = if main_busy && open_thread {
                                    Some(RunReport::Pending)
                                } else {
                                    post_report(&mut s, &lane.bot_id, thread.as_deref(), run, &text, question.is_some())
                                };
                            }
                        }
                    }
                    RunEnd::Failed(why) => {
                        run.status = RunStatus::Failed;
                        run.error = Some(why.clone());
                        status_text = format!("Failed: {}", preview_line(&why));
                        let line = format!("“{}” couldn't finish: {why}", run.routine_name);
                        run.report = post_line(&mut s, &lane.bot_id, thread.as_deref(), run, &line, true);
                    }
                    RunEnd::Cancelled(why) => {
                        run.status = RunStatus::Cancelled;
                        run.error = Some(why);
                        run.seen = true;
                        status_text = "Cancelled".into();
                    }
                }
            }
            if let Some(r) = list.iter_mut().find(|r| r.id == lane.routine_id) {
                r.last_run_secs = Some(now);
                r.last_status = Some(status_text);
                let _ = routines::save_routines(&store, &lane.bot_id, &list);
            }
            let _ = routines::save_runs(&store, &lane.bot_id, &mut runs);
            s.automation_problems = s.automation_problems.saturating_add(runs.iter().filter(|r| r.id == lane.run_id && r.is_problem()).count());
        }
        // Dropping the engine stops its process; not on this thread, which may be the engine's own.
        if let Some(engine) = lock(&self.engines).remove(key) {
            std::thread::spawn(move || drop(engine));
        }
        self.request_render();
    }

    /// A run waits while one of its cards is open, and works again once none is.
    pub fn sync_run_waiting(&self, key: &str) {
        let s = lock(&self.state);
        let Some(lane) = s.run_lanes.get(key).cloned() else { return };
        let waiting = s.pending_approvals.iter().any(|a| a.engine_key == key);
        let store = s.store.clone();
        drop(s);
        let mut runs = routines::load_runs(&store, &lane.bot_id);
        let Some(run) = runs.iter_mut().find(|r| r.id == lane.run_id) else { return };
        let now = now_secs();
        match (waiting, run.status) {
            (true, RunStatus::Running) => {
                run.status = RunStatus::Waiting;
                run.waiting_since = Some(now);
            }
            (false, RunStatus::Waiting) => {
                run.status = RunStatus::Running;
                if let Some(since) = run.waiting_since.take() {
                    run.waited_secs += now.saturating_sub(since);
                }
            }
            _ => return,
        }
        let _ = routines::save_runs(&store, &lane.bot_id, &mut runs);
    }

    /// Posts the reports that waited for a turn in `bot_id`'s chat to end.
    pub fn flush_reports(self: &Arc<Self>, bot_id: &str) {
        let mut s = lock(&self.state);
        if s.live.get(bot_id).is_some_and(|l| l.busy) {
            return;
        }
        let store = s.store.clone();
        let mut runs = routines::load_runs(&store, bot_id);
        if !runs.iter().any(|r| r.report == Some(RunReport::Pending)) {
            return;
        }
        let list = routines::load_routines(&store, bot_id);
        for run in runs.iter_mut().filter(|r| r.report == Some(RunReport::Pending)) {
            let thread = list.iter().find(|r| r.id == run.routine_id).and_then(|r| r.results_thread_id.clone());
            run.report = match routines::read_run_reply(run.output.as_deref().unwrap_or_default()) {
                RunReply::Report { text, question } => post_report(&mut s, bot_id, thread.as_deref(), run, &text, question.is_some()),
                RunReply::Quiet => Some(RunReport::Quiet),
            };
        }
        let _ = routines::save_runs(&store, bot_id, &mut runs);
        drop(s);
        self.request_render();
    }

    /// Runs routine `routine_id` of `bot_id` now, by hand or by the bot.
    /// Returns the run's id; it may wait for room among the bots working.
    pub fn run_now(self: &Arc<Self>, bot_id: &str, routine_id: &str, trigger: RunTrigger) -> Result<String, String> {
        let run_id = {
            let s = lock(&self.state);
            let store = s.store.clone();
            let routine = routines::load_routines(&store, bot_id).into_iter().find(|r| r.id == routine_id).ok_or("No such automation.")?;
            let mut runs = routines::load_runs(&store, bot_id);
            if runs.iter().any(|r| r.routine_id == routine_id && r.status.is_active()) {
                return Err(format!("“{}” is already running.", routine.name));
            }
            let now = now_secs();
            if let Some(why) = s.paused_reason(bot_id) {
                let mut row = RoutineRun::new(&routine, now, RunStatus::Failed, trigger, now);
                row.error = Some(why.clone());
                runs.push(row);
                let _ = routines::save_runs(&store, bot_id, &mut runs);
                return Err(why);
            }
            let row = RoutineRun::new(&routine, now, RunStatus::Queued, trigger, now);
            let id = row.id.clone();
            runs.push(row);
            routines::save_runs(&store, bot_id, &mut runs)?;
            id
        };
        if self.executes_runs() && self.has_room() {
            self.start_run(bot_id, &run_id)?;
        }
        self.request_render();
        Ok(run_id)
    }

    /// Stops `bot_id`'s runs: those working, and those waiting to start.
    pub fn cancel_runs_of(self: &Arc<Self>, bot_id: &str, why: &str) {
        let keys: Vec<String> = lock(&self.state).run_lanes.iter().filter(|(_, l)| l.bot_id == bot_id).map(|(k, _)| k.clone()).collect();
        for key in keys {
            self.end_run(&key, RunEnd::Cancelled(why.to_string()));
        }
        let store = lock(&self.state).store.clone();
        let mut runs = routines::load_runs(&store, bot_id);
        let now = now_secs();
        let mut changed = false;
        for run in runs.iter_mut().filter(|r| r.status == RunStatus::Queued) {
            run.status = RunStatus::Cancelled;
            run.error = Some(why.to_string());
            run.finished_secs = Some(now);
            run.seen = true;
            changed = true;
        }
        if changed {
            let _ = routines::save_runs(&store, bot_id, &mut runs);
        }
    }

    // ── The bot's tools ──

    /// `trigger_info`: the bot's automations, or one with its last 10 runs.
    pub fn trigger_info(&self, bot_id: &str, args: &Value) -> Result<String, String> {
        if args["action"].as_str() == Some("events") {
            return Err("Connected-app events aren't available in Korupsi Bot yet: use a schedule.".into());
        }
        let store = lock(&self.state).store.clone();
        let now = now_secs();
        let list = routines::load_routines(&store, bot_id);
        let runs = routines::load_runs(&store, bot_id);
        let last_run = |id: &str| {
            runs.iter().filter(|r| r.routine_id == id && !r.status.is_active()).max_by_key(|r| r.finished_secs).map(|r| {
                json!({
                    "status": r.status.label(),
                    "finishedAt": r.finished_secs.map(routines::rfc3339),
                    "summary": r.error.clone().or_else(|| r.output.as_deref().map(preview_line)),
                })
            })
        };
        let summary = |r: &RoutineSpec| {
            json!({
                "trigger_id": r.id,
                "name": r.name,
                "when": r.schedule,
                "enabled": r.enabled,
                "done": r.is_done(now),
                "nextRunAt": r.next_run_secs.map(routines::rfc3339),
                "lastRun": last_run(&r.id),
                "skippedRuns": r.skipped_runs,
            })
        };
        let body = match args["trigger_id"].as_str() {
            Some(id) => {
                let r = list.iter().find(|r| r.id == id).ok_or("No automation with that trigger_id: call trigger_info with action=list.")?;
                let mut one = summary(r);
                one["instructions"] = json!(r.prompt);
                one["schedule"] = json!(r.when);
                one["continuity"] = json!(r.continuity);
                one["runOnStartup"] = json!(r.run_on_startup);
                one["timeoutMinutes"] = json!(r.timeout_minutes);
                one["modelOverride"] = json!(r.model_override);
                one["isWebhook"] = json!(r.webhook_id.is_some());
                let mut fires: Vec<&RoutineRun> = runs.iter().filter(|x| x.routine_id == id).collect();
                fires.sort_by_key(|x| std::cmp::Reverse(x.created_secs));
                one["runs"] = fires
                    .into_iter()
                    .take(10)
                    .map(|x| {
                        json!({
                            "status": x.status.label(),
                            "trigger": x.trigger.label(),
                            "scheduledFor": routines::rfc3339(x.scheduled_for),
                            "finishedAt": x.finished_secs.map(routines::rfc3339),
                            "summary": x.error.clone().or_else(|| x.output.as_deref().map(preview_line)),
                        })
                    })
                    .collect();
                one
            }
            None => json!({ "automations": list.iter().map(summary).collect::<Vec<_>>() }),
        };
        let mut out = json!({ "now": routines::rfc3339(now), "timeZone": routines::zone_label() });
        if let (Some(o), Some(b)) = (out.as_object_mut(), body.as_object()) {
            o.extend(b.clone());
        }
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    /// `trigger`: makes, changes, pauses, resumes or runs one of the bot's
    /// automations. Applies at once, with a line in its chat carrying Undo.
    pub fn trigger_tool(self: &Arc<Self>, bot_id: &str, args: &Value) -> Result<String, String> {
        let action = args["action"].as_str().unwrap_or_default();
        if args["for_bot_id"].as_str().is_some_and(|b| b != bot_id) {
            return Err("Korupsi Bot automations belong to their own bot: ask that bot to set it up.".into());
        }
        let now = now_secs();
        let store = lock(&self.state).store.clone();
        let mut list = routines::load_routines(&store, bot_id);
        if action == "run_now" {
            let id = args["trigger_id"].as_str().ok_or("Give the trigger_id from trigger_info.")?;
            let name = list.iter().find(|r| r.id == id).map(|r| r.name.clone()).ok_or("No automation with that trigger_id.")?;
            self.run_now(bot_id, id, RunTrigger::Bot)?;
            return Ok(format!("Started a run of “{name}”. Its result will appear in your chat with the person when it's done."));
        }
        let timeout = match args["timeout_minutes"].as_u64() {
            Some(m) => Some(
                u32::try_from(m)
                    .ok()
                    .filter(|m| (MIN_TIMEOUT_MINUTES..=MAX_TIMEOUT_MINUTES).contains(m))
                    .ok_or("A run limit is 5 to 240 minutes.")?,
            ),
            None => None,
        };
        let (routine, before, line) = match action {
            "create" => {
                let when_mode = args["when"].as_str().unwrap_or("schedule");
                if !matches!(when_mode, "schedule" | "webhook") {
                    return Err("Only schedules and webhooks (`when`: \"schedule\" or \"webhook\") are available in Korupsi Bot right now.".into());
                }
                let name = args["name"].as_str().unwrap_or_default().trim();
                let instructions = args["instructions"].as_str().unwrap_or_default().trim();
                if name.is_empty() || instructions.is_empty() {
                    return Err("Give the automation a `name` and its `instructions`.".into());
                }
                let (when, webhook_id, webhook_secret_hash, banner_secret) = if when_mode == "webhook" {
                    let (hid, secret, verifier) = crate::ingress::webhooks::generate_credentials();
                    (None, Some(hid), Some(verifier), Some(secret))
                } else {
                    if args["schedule"].is_null() {
                        return Err("A `schedule` is required, such as {\"type\":\"weekly\",\"time\":\"08:30\",\"weekdays\":[\"monday\"]}.".into());
                    }
                    (Some(routines::schedule_from_args(&args["schedule"], now, None)?), None, None, None)
                };
                let mut r = RoutineSpec {
                    id: routines::new_routine_id(&list, name),
                    name: name.chars().take(80).collect(),
                    prompt: instructions.to_string(),
                    enabled: true,
                    when,
                    webhook_id: webhook_id.clone(),
                    webhook_secret_hash,
                    continuity: args["continuity"].as_bool().unwrap_or(false),
                    run_on_startup: args["run_on_startup"].as_bool().unwrap_or(false),
                    timeout_minutes: timeout,
                    model_override: args["model"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                    revision: 1,
                    created_secs: now,
                    updated_secs: now,
                    ..RoutineSpec::default()
                };
                r.reschedule(now);
                if let (Some(hid), Some(sec)) = (&webhook_id, &banner_secret) {
                    let port = self.ensure_webhook_server().unwrap_or_else(|| self.webhook_port());
                    lock(&self.state).last_webhook_secret_banner = Some(crate::ingress::webhooks::format_secret_banner(port, hid, sec));
                }
                let line = if let Some(hid) = &webhook_id {
                    format!("Set up webhook “{}” (/hooks/{hid} — copy secret in Automations)", r.name)
                } else {
                    let first = r.next_run_secs.map_or_else(|| "none".to_string(), |at| routines::format_when(at, now));
                    format!("Set up “{}”: {} · first run {first}", r.name, r.schedule)
                };
                list.push(r.clone());
                (r, None, line)
            }
            "update" | "pause" | "resume" => {
                let id = args["trigger_id"].as_str().ok_or("Give the trigger_id from trigger_info.")?;
                let i = list.iter().position(|r| r.id == id).ok_or("No automation with that trigger_id.")?;
                let before = list[i].clone();
                let r = &mut list[i];
                let line = match action {
                    "pause" => {
                        r.enabled = false;
                        format!("Paused “{}”", r.name)
                    }
                    "resume" => {
                        if r.is_done(now) {
                            return Err("That time is already past. Give it a later time to switch it on again.".into());
                        }
                        r.enabled = true;
                        String::new()
                    }
                    _ => {
                        if let Some(name) = args["name"].as_str().map(str::trim).filter(|n| !n.is_empty()) {
                            r.name = name.chars().take(80).collect();
                        }
                        if let Some(text) = args["instructions"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                            r.prompt = text.to_string();
                        }
                        if !args["schedule"].is_null() {
                            r.when = Some(routines::schedule_from_args(&args["schedule"], now, r.when.as_ref())?);
                            // A one-time routine given a new time turns back on.
                            if r.is_done(now) {
                                r.enabled = false;
                            } else if matches!(r.when, Some(routines::Schedule::Once { .. })) {
                                r.enabled = true;
                            }
                        }
                        if let Some(on) = args["continuity"].as_bool() {
                            r.continuity = on;
                        }
                        if let Some(on) = args["run_on_startup"].as_bool() {
                            r.run_on_startup = on;
                        }
                        if timeout.is_some() {
                            r.timeout_minutes = timeout;
                        }
                        if args["clear_timeout"].as_bool() == Some(true) {
                            r.timeout_minutes = None;
                        }
                        if let Some(m) = args["model"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            r.model_override = Some(m.to_string());
                        }
                        if args["clear_model"].as_bool() == Some(true) {
                            r.model_override = None;
                        }
                        String::new()
                    }
                };
                r.revision += 1;
                r.updated_secs = now;
                r.reschedule(now);
                let line = if line.is_empty() {
                    let next = r.next_run_secs.map_or_else(|| "none".to_string(), |at| routines::format_when(at, now));
                    format!("{} “{}”: {} · next run {next}", if action == "resume" { "Resumed" } else { "Changed" }, r.name, r.schedule)
                } else {
                    line
                };
                (r.clone(), Some(before), line)
            }
            _ => return Err("Choose an `action`: create, update, pause, resume or run_now.".into()),
        };
        routines::save_routines(&store, bot_id, &list)?;
        let change_id = routines::record_change(&store, bot_id, &routine, before, false)?;
        self.post_change_line(bot_id, &line, &routine.prompt, &change_id);
        let mut reply = json!({
            "ok": true,
            "applied": line,
            "trigger_id": routine.id,
            "name": routine.name,
            "when": routine.schedule,
            "enabled": routine.enabled,
            "nextRunAt": routine.next_run_secs.map(routines::rfc3339),
            "timeZone": routines::zone_label(),
            "resultsAppear": "as a single message in the person's chat with you, labelled with the automation's name",
            "note": "Done; it can be reversed with Undo in the chat. Now tell them in a sentence or two: the schedule (time zone in ordinary words, not an id), what each run will do, where the results land, and when it first runs. Refer to it as an automation.",
        });
        if let Some(hid) = &routine.webhook_id {
            reply["webhook"] = json!({
                "hookId": hid,
                "path": format!("/hooks/{hid}"),
                "secretShownInAppOnly": true,
                "secretNote": "The webhook secret is never shown to bots; tell the person to copy the address and Bearer secret from the Automations page."
            });
        }
        serde_json::to_string_pretty(&reply).map_err(|e| e.to_string())
    }

    /// Handles an authenticated incoming webhook POST from `ingress::webhooks`.
    pub fn handle_webhook_delivery(
        self: &Arc<Self>,
        hook_id: &str,
        presented_secret: &str,
        content_type: &str,
        body: &str,
    ) -> crate::ingress::webhooks::WebhookReply {
        use crate::ingress::webhooks::{verify_secret, WebhookReply};
        let found = {
            let s = lock(&self.state);
            let mut matched = None;
            for bot in s.bots.iter().filter(|b| !b.archived) {
                for r in routines::load_routines(&s.store, &bot.id) {
                    if r.webhook_id.as_deref() == Some(hook_id) {
                        matched = Some((bot.id.clone(), r));
                        break;
                    }
                }
                if matched.is_some() {
                    break;
                }
            }
            matched
        };
        let Some((bot_id, routine)) = found else {
            return WebhookReply::not_found();
        };
        let expected_hash = routine.webhook_secret_hash.as_deref().unwrap_or_default();
        if !verify_secret(presented_secret, expected_hash) {
            return WebhookReply::unauthorized();
        }
        let queue_outcome = {
            let s = lock(&self.state);
            if !routine.enabled {
                return WebhookReply::accepted(r#"{"ok":true,"queued":false,"reason":"automation_paused"}"#);
            }
            if s.paused_reason(&bot_id).is_some() {
                return WebhookReply::accepted(r#"{"ok":true,"queued":false,"reason":"bot_paused"}"#);
            }
            let store = s.store.clone();
            let mut runs = routines::load_runs(&store, &bot_id);
            if runs.iter().any(|r| r.routine_id == routine.id && r.status.is_active()) {
                return WebhookReply::accepted(r#"{"ok":true,"queued":false,"reason":"already_running"}"#);
            }
            let now = now_secs();
            let mut row = RoutineRun::new(&routine, now, RunStatus::Queued, RunTrigger::Webhook, now);
            let formatted = if content_type.is_empty() {
                body.to_string()
            } else {
                format!("Content-Type: {content_type}\n\n{body}")
            };
            if !formatted.trim().is_empty() {
                row.webhook_payload = Some(formatted);
            }
            let run_id = row.id.clone();
            runs.push(row);
            if let Err(e) = routines::save_runs(&store, &bot_id, &mut runs) {
                Err(e)
            } else {
                Ok(run_id)
            }
        };
        let run_id = match queue_outcome {
            Ok(id) => id,
            Err(_) => return WebhookReply { status: 500, json_body: r#"{"ok":false,"error":"save_failed"}"#.into() },
        };
        if self.executes_runs() && self.has_room() {
            let harness = Arc::clone(self);
            let bot_id_c = bot_id.clone();
            let run_id_c = run_id.clone();
            std::thread::spawn(move || {
                let _ = harness.start_run(&bot_id_c, &run_id_c);
            });
        }
        self.request_render();
        WebhookReply::accepted(format!(r#"{{"ok":true,"queued":true,"runId":"{run_id}"}}"#))
    }

    /// `delete_trigger`: deletes one of the bot's automations, with Undo.
    pub fn delete_trigger(&self, bot_id: &str, args: &Value) -> Result<String, String> {
        let id = args["trigger_id"].as_str().ok_or("Give the trigger_id from trigger_info.")?;
        let store = lock(&self.state).store.clone();
        let mut list = routines::load_routines(&store, bot_id);
        let i = list.iter().position(|r| r.id == id).ok_or("No automation with that trigger_id.")?;
        let routine = list.remove(i);
        routines::save_routines(&store, bot_id, &list)?;
        let change_id = routines::record_change(&store, bot_id, &routine, Some(routine.clone()), true)?;
        let line = format!("Deleted “{}”", routine.name);
        self.post_change_line(bot_id, &line, &routine.prompt, &change_id);
        Ok(format!("{line}. Undo is available in the chat."))
    }

    /// The one line a bot's change shows in its chat, with Details and Undo.
    /// A wait (`wait_until` / `check_back`) is over: the conversation that
    /// set it goes on. When that thread is the open one, the bot is woken
    /// now; a parked thread gets the reminder (its engine reads it with the
    /// next message) and the person a notification, rather than the open
    /// conversation getting a message that isn't its own.
    pub(crate) fn wake_from_wait(self: &Arc<Self>, w: &crate::runtime::WaitEntry) {
        let wake = format!("[Wait elapsed: {}] Continue where you left off.", w.reason);
        let parked = {
            let s = lock(&self.state);
            let Some(bot) = s.bot(&w.bot_id) else { return };
            bot.thread_id != w.thread_id && bot.threads.iter().any(|t| t.id == w.thread_id)
        };
        if !parked {
            let h = Arc::clone(self);
            let bot_id = w.bot_id.clone();
            std::thread::spawn(move || {
                let _ = h.send_prompt(&bot_id, "Wait Timer", &wake);
            });
            return;
        }
        let mut s = lock(&self.state);
        let entry = TranscriptEntry::notice(next_id("wait"), format!("⏰ Wait over: {}. Open this conversation to continue.", w.reason), false);
        if s.post_to_thread(&w.bot_id, Some(&w.thread_id), entry, Some(wake)).is_some() {
            let name = s.bot(&w.bot_id).map_or(w.bot_id.clone(), |b| b.name.clone());
            crate::view::insights::notify(&s.store, &w.bot_id, "wait", &format!("{name}: a wait is over"), &w.reason, true);
        }
        drop(s);
        self.render_now();
    }

    pub(crate) fn post_change_line(&self, bot_id: &str, line: &str, details: &str, change_id: &str) {
        let mut entry = TranscriptEntry::notice(next_id("chg"), line, false);
        entry.change = Some(ChangeMark { change_id: change_id.to_string(), details: details.to_string(), undone: false });
        let mut s = lock(&self.state);
        s.post_to_thread(bot_id, None, entry, None);
        drop(s);
        self.render_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::threads;
    use crate::store::transcript::EntryKind;
    use crate::store::roster;
    use crate::store::routines::Schedule;

    use crate::harness::test_support::harness_with;

    fn add_routine(harness: &Harness, bot_id: &str, when: Schedule, next: u64) -> RoutineSpec {
        let store = lock(&harness.state).store.clone();
        let r = RoutineSpec {
            id: "r-check".into(),
            name: "Check the site".into(),
            prompt: "Look at the status page.".into(),
            enabled: true,
            when: Some(when),
            next_run_secs: Some(next),
            revision: 1,
            ..RoutineSpec::default()
        };
        routines::save_routines(&store, bot_id, std::slice::from_ref(&r)).unwrap();
        r
    }

    /// A bot on an API provider works in its folder through the host tools:
    /// Autonomous writes at once; at Ask a command waits for its card, and
    /// runs once allowed.
    #[cfg(unix)]
    #[test]
    fn an_api_bot_writes_files_and_waits_for_approval_to_run_commands() {
        use crate::harness::test_support::{add_api_bot, fake_sse_model, sse_text, sse_tool_call, wait_for};
        use crate::store::roster::TrustPolicy;
        let (harness, _, dir) = harness_with("api-tools", "cat >/dev/null");
        let done = |bot: &str, text: &str| {
            let (bot, text) = (bot.to_string(), text.to_string());
            let h = Arc::clone(&harness);
            move || lock(&h.state).live.get(&bot).is_some_and(|l| !l.busy && l.transcript.iter().any(|e| e.kind == EntryKind::Assistant && e.text == text))
        };

        let writer_model = fake_sse_model(vec![sse_tool_call("c1", "write_file", serde_json::json!({ "path": "notes/plan.md", "content": "# Plan" })), sse_text("Wrote the plan.")]);
        let writer = add_api_bot(&harness, "Writer", &writer_model, TrustPolicy::Autonomous);
        harness.send_prompt(&writer, "You", "Write the plan").unwrap();
        assert!(wait_for(5_000, done(&writer, "Wrote the plan.")), "{:?}", lock(&harness.state).live.get(&writer).map(|l| l.transcript.clone()));
        let cwd = std::path::PathBuf::from(lock(&harness.state).bot_cwd(&writer));
        assert_eq!(std::fs::read_to_string(cwd.join("notes/plan.md")).unwrap(), "# Plan");

        let runner_model = fake_sse_model(vec![sse_tool_call("c1", "run_command", serde_json::json!({ "command": "echo built > out.txt" })), sse_text("Built.")]);
        let runner = add_api_bot(&harness, "Runner", &runner_model, TrustPolicy::Ask);
        harness.send_prompt(&runner, "You", "Build it").unwrap();
        assert!(wait_for(5_000, || lock(&harness.state).pending_approvals.iter().any(|a| a.bot_id == runner && a.tool_name == "Bash")));
        let cwd = std::path::PathBuf::from(lock(&harness.state).bot_cwd(&runner));
        assert!(!cwd.join("out.txt").exists(), "nothing runs before it is allowed");
        let id = lock(&harness.state).pending_approvals.iter().find(|a| a.bot_id == runner).unwrap().id.clone();
        harness.resolve_approval(&id, true, false);
        assert!(wait_for(5_000, done(&runner, "Built.")));
        assert_eq!(std::fs::read_to_string(cwd.join("out.txt")).unwrap().trim(), "built");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Waits until `bot_id`'s run of `routine_id` has ended.
    fn wait_for_end(harness: &Harness, bot_id: &str) -> RoutineRun {
        let store = lock(&harness.state).store.clone();
        for _ in 0..200 {
            let runs = routines::load_runs(&store, bot_id);
            if let Some(run) = runs.iter().rev().find(|r| r.status != RunStatus::Missed && !r.status.is_active()) {
                return run.clone();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the run never ended");
    }

    #[cfg(unix)]
    #[test]
    fn a_due_run_works_apart_and_posts_one_report_into_the_chat() {
        let (harness, bot_id, dir) = harness_with("report", "cat >/dev/null; echo 'Status page: 2 incidents.'");
        let now = now_secs();
        let r = add_routine(&harness, &bot_id, Schedule::Daily { time: "09:00".into(), weekdays: (0..7).collect() }, now - 30);
        harness.scheduler_tick(now, false);
        let run = wait_for_end(&harness, &bot_id);
        assert_eq!(run.status, RunStatus::Completed);
        assert!(matches!(run.report, Some(RunReport::Posted { .. })));
        let s = lock(&harness.state);
        let chat = &s.live[&bot_id].transcript;
        let report = chat.iter().find(|e| e.automation.is_some()).expect("a report in the bot's chat");
        assert_eq!(report.text, "Status page: 2 incidents.");
        assert_eq!(report.automation.as_ref().unwrap().routine_name, r.name);
        assert!(!chat.iter().any(|e| e.text.contains("Look at the status page")), "the run's prompt stays in its own conversation");
        assert_eq!(s.bot(&bot_id).unwrap().unread, 1);
        let ctx = &s.bot(&bot_id).unwrap().threads[0].pending_context;
        assert!(ctx[0].contains("Check the site") && ctx[0].contains("2 incidents"), "the chat's session reads it next turn");
        let next = routines::load_routines(&s.store, &bot_id)[0].next_run_secs.unwrap();
        assert!(next > now, "the next run moved on");
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bot_corrects_its_memory_with_undo_and_logs_to_its_journal() {
        let (harness, bot_id, dir) = harness_with("memory-tools", "cat >/dev/null");
        let store = lock(&harness.state).store.clone();
        roster::write_memory(&store, &bot_id, "# Memory\n\n- The staging server is staging-old.example.com.\n").unwrap();
        let out = harness
            .handle_mcp_tool(&bot_id, "", "memory_update", serde_json::json!({ "find": "staging-old.example.com", "replace": "staging.example.com" }))
            .unwrap();
        assert!(out.contains("Undo"), "{out}");
        assert!(roster::read_memory(&store, &bot_id).contains("staging.example.com.") && !roster::read_memory(&store, &bot_id).contains("staging-old"));
        // The line in chat carries the change's id, so its Undo works.
        let chg = crate::store::changes::load_changes(&store, &bot_id).pop().unwrap();
        let posted = lock(&harness.state).live.get(&bot_id).map(|l| l.transcript.clone()).unwrap_or_default();
        assert!(posted.iter().any(|e| e.change.as_ref().is_some_and(|c| c.change_id == chg.id)), "the chat line names change {}", chg.id);
        crate::store::changes::undo_change(&store, &bot_id, &chg.id).unwrap();
        assert!(roster::read_memory(&store, &bot_id).contains("staging-old"));

        harness.handle_mcp_tool(&bot_id, "", "memory_log", serde_json::json!({ "entry": "Moved the release to Thursday." })).unwrap();
        let recalled = crate::harness::memory_upkeep::recall_relevant_memories(&store, &bot_id, "when is the release", 5);
        assert!(recalled.iter().any(|l| l.contains("Thursday")), "{recalled:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn coordination_and_chief_tools_keep_to_their_bounds() {
        let (harness, member, dir) = harness_with("team-tools", "cat >/dev/null; echo done");
        let chief = "chief-of-staff".to_string();
        let call = |bot: &str, tool: &str, args: serde_json::Value| harness.handle_mcp_tool(bot, "", tool, args);

        // Whom a bot can reach: the Chief is there, and an allowed_peers list is honoured.
        let targets: serde_json::Value = serde_json::from_str(&call(&member, "list_room_targets", serde_json::json!({})).unwrap()).unwrap();
        let cos = targets["bots"].as_array().unwrap().iter().find(|b| b["id"] == chief.as_str()).cloned().unwrap();
        assert_eq!(cos["youMayAsk"], true);
        lock(&harness.state).update_bot(&member, |b| b.allowed_peers = Some(Vec::new()));
        let targets: serde_json::Value = serde_json::from_str(&call(&member, "list_room_targets", serde_json::json!({})).unwrap()).unwrap();
        assert!(targets["bots"].as_array().unwrap().iter().all(|b| b["youMayAsk"] == false));

        // A note to another of its own threads, not to a made-up one.
        let (store, other) = {
            let mut s = lock(&harness.state);
            let store = s.store.clone();
            let bot = s.bot_mut(&member).unwrap();
            let first = bot.thread_id.clone();
            threads::new_thread(&store, bot, None).unwrap();
            let clone = bot.clone();
            roster::save_bot(&store, &clone).unwrap();
            (store, first)
        };
        assert!(call(&member, "post_to_thread", serde_json::json!({ "thread_id": "nope", "text": "hi" })).is_err());
        call(&member, "post_to_thread", serde_json::json!({ "thread_id": other, "text": "The client said yes." })).unwrap();
        let bot = lock(&harness.state).bot(&member).cloned().unwrap();
        let parked = transcript::load_from(&threads::thread_path(&store, &bot, &other));
        assert!(parked.iter().any(|e| e.text == "The client said yes."));
        assert!(bot.threads.iter().find(|t| t.id == other).unwrap().pending_context.iter().any(|c| c.contains("The client said yes.")));

        // Chief-only tools.
        assert!(call(&member, "list_team_setup", serde_json::json!({})).is_err());
        assert!(call(&member, "list_team_library", serde_json::json!({})).is_err());
        let setup = call(&chief, "list_team_setup", serde_json::json!({})).unwrap();
        assert!(setup.contains(&member), "{setup}");
        assert!(call(&chief, "list_team_library", serde_json::json!({})).unwrap().contains("library"));

        // Deletion: only asked for, never done by the tool.
        assert!(call(&member, "propose_bot_deletion", serde_json::json!({ "bot_id": chief })).is_err());
        call(&chief, "propose_bot_deletion", serde_json::json!({ "bot_id": member, "reason": "Asked by the person" })).unwrap();
        assert!(lock(&harness.state).bot(&member).is_some(), "the bot is still there");
        let card = lock(&harness.state).live.get(&chief).and_then(|l| l.transcript.iter().find(|e| e.deletion_request.is_some()).cloned());
        assert_eq!(card.and_then(|c| c.deletion_request).as_deref(), Some(member.as_str()));

        // Retry: nothing to retry after a good turn; a failed one is sent again.
        {
            let mut s = lock(&harness.state);
            let live = s.live.entry(member.clone()).or_default();
            live.transcript = vec![
                crate::store::transcript::TranscriptEntry::user("u1", "You", "Build the weekly report"),
                crate::store::transcript::TranscriptEntry::assistant("a1", "Watcher", "Here it is.", true),
            ];
        }
        assert!(call(&chief, "retry_thread", serde_json::json!({ "bot_id": member })).unwrap_err().contains("didn't fail"));
        lock(&harness.state).live.get_mut(&member).unwrap().transcript.push(crate::store::transcript::TranscriptEntry::user("u2", "You", "Build the monthly report"));
        lock(&harness.state).live.get_mut(&member).unwrap().transcript.push(crate::store::transcript::TranscriptEntry::notice("n1", "Engine crashed", true));
        call(&chief, "retry_thread", serde_json::json!({ "bot_id": member })).unwrap();
        let said = lock(&harness.state).live.get(&member).map(|l| l.transcript.clone()).unwrap();
        assert_eq!(said.iter().filter(|e| e.kind == EntryKind::User && e.text == "Build the monthly report").count(), 2, "sent again");

        // Nothing is waited on yet.
        let waiting: serde_json::Value = serde_json::from_str(&call(&chief, "assignment_status", serde_json::json!({})).unwrap()).unwrap();
        assert!(waiting["waitingOn"].as_array().unwrap().is_empty());
        assert!(call(&chief, "assignment_status", serde_json::json!({ "id": "asg-x" })).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bot_hands_over_a_file_from_its_folder_only() {
        let (harness, bot_id, dir) = harness_with("attach", "cat >/dev/null");
        let own = lock(&harness.state).bot_cwd(&bot_id);
        std::fs::write(std::path::Path::new(&own).join("summary.md"), "# Summary\n").unwrap();
        let out = harness.handle_mcp_tool(&bot_id, "", "attach_file", serde_json::json!({ "path": "summary.md", "caption": "This week's summary" })).unwrap();
        assert!(out.contains("summary.md"), "{out}");
        let entry = lock(&harness.state).live.get(&bot_id).and_then(|l| l.transcript.iter().rev().find(|e| e.file.is_some()).cloned()).unwrap();
        assert_eq!(entry.text, "This week's summary");
        let file = entry.file.unwrap();
        assert_eq!(std::fs::read_to_string(&file.path).unwrap(), "# Summary\n");
        let elsewhere = dir.join("elsewhere.txt");
        std::fs::write(&elsewhere, "x").unwrap();
        assert!(harness.handle_mcp_tool(&bot_id, "", "attach_file", serde_json::json!({ "path": elsewhere.to_string_lossy() })).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn extract_and_decide_fall_back_to_the_bots_own_engine() {
        let (harness, bot_id, dir) = harness_with("helpers", r#"cat >/dev/null; echo 'Here: {"invoice_total": 12.5, "answers": [{"question": "Retry?", "answer": "yes", "probabilities": {"yes": 0.8, "no": 0.2}}]}'"#);
        let out: serde_json::Value = serde_json::from_str(
            &harness
                .handle_mcp_tool(&bot_id, "", "extract", serde_json::json!({ "fields": { "invoice_total": "number", "due_date": "date" }, "text": "Total: 12.50 EUR" }))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out, serde_json::json!({ "invoice_total": 12.5, "due_date": null }), "exactly the fields asked for");
        let decided = harness.handle_mcp_tool(&bot_id, "", "decide", serde_json::json!({ "state": "Build failed twice.", "questions": [{ "question": "Retry?" }] })).unwrap();
        assert!(decided.contains("\"probabilities\""), "{decided}");
        assert!(harness.handle_mcp_tool(&bot_id, "", "decide", serde_json::json!({ "state": "x" })).is_err());
        // The helper's threads are gone.
        assert!(lock(&harness.state).bot(&bot_id).unwrap().threads.iter().all(|t| !t.hidden));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_burst_runs_in_batches_keeps_order_and_survives_a_failed_part() {
        // Each part answers with its own name; part-3 fails.
        let script = "input=$(cat); p=$(printf '%s' \"$input\" | grep -o 'part-[0-9]*' | head -1); \
                      case \"$p\" in part-3) echo boom >&2; exit 3;; esac; echo \"did $p\"";
        let (harness, bot_id, dir) = harness_with("burst-batches", script);
        let parts: Vec<String> = (1..=5).map(|i| format!("Do part-{i}.")).collect();
        let out = harness.handle_mcp_tool(&bot_id, "", "burst", serde_json::json!({ "parts": parts })).unwrap();
        let got: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        assert_eq!(got.len(), 5, "{out}");
        for (i, r) in got.iter().enumerate() {
            let n = i + 1;
            if n == 3 {
                assert_eq!(r["ok"], false, "a part whose engine failed isn't reported as done: {r}");
            } else {
                assert_eq!(r["ok"], true, "{r}");
                assert_eq!(r["result"].as_str().map(str::trim), Some(format!("did part-{n}").as_str()), "in order: {out}");
            }
        }
        // No more than the per-bot limit ran at once: none is left running.
        assert!(lock(&harness.state).thread_lanes.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn coordinate_bots_reports_each_teammate_and_an_unknown_one_fails_alone() {
        let (harness, caller, dir) = harness_with("coordinate", "cat >/dev/null; echo caller");
        let ana = crate::harness::test_support::add_bot(&harness, "Ana", "Eng", "cat >/dev/null; echo Ana did it", agent_runtime::custom::CustomProtocol::PlainText);
        // Delegating needs the person's OK below Autonomous.
        lock(&harness.state).update_bot(&caller, |b| b.trust = roster::TrustPolicy::Autonomous);
        let out = harness
            .handle_mcp_tool(&caller, "", "coordinate_bots", serde_json::json!({ "tasks": [
                { "target_bot_id": ana, "prompt": "Check the build." },
                { "target_bot_id": "nobody", "prompt": "Check the docs." }
            ] }))
            .unwrap();
        let got: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        let by = |id: &str| got.iter().find(|r| r["bot"] == id).cloned().unwrap();
        assert_eq!(by(&ana)["ok"], true, "{out}");
        assert!(by(&ana)["result"].as_str().unwrap().contains("Ana did it"));
        assert_eq!(by("nobody")["ok"], false, "{out}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_wait_wakes_its_own_thread_once_can_be_cancelled_and_outlives_a_restart() {
        let (harness, bot_id, dir) = harness_with("waits", "cat >/dev/null; echo back to it");
        let store = lock(&harness.state).store.clone();
        let wakes = |h: &Harness| h_live_users(h, &bot_id).iter().filter(|t| t.contains("Wait elapsed")).count();
        fn h_live_users(h: &Harness, bot: &str) -> Vec<String> {
            lock(&h.state).live.get(bot).map(|l| l.transcript.iter().filter(|e| e.kind == EntryKind::User).map(|e| e.text.clone()).collect()).unwrap_or_default()
        }

        // Set, then a "restart": a new harness on the same data still has it.
        harness.handle_mcp_tool(&bot_id, "", "check_back", serde_json::json!({ "minutes": 1, "reason": "Look at the deploy" })).unwrap();
        let restarted = Harness::new(AppState::new(store.clone()));
        let listed = restarted.handle_mcp_tool(&bot_id, "", "list_waits", serde_json::json!({})).unwrap();
        assert!(listed.contains("Look at the deploy"), "{listed}");

        // Not due yet: nothing. Due: once, however many ticks.
        restarted.scheduler_tick(now_secs(), false);
        assert_eq!(wakes(&restarted), 0);
        restarted.scheduler_tick(now_secs() + 120, false);
        restarted.scheduler_tick(now_secs() + 180, false);
        assert!(crate::harness::test_support::wait_for(3_000, || wakes(&restarted) == 1), "woken once");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(wakes(&restarted), 1);

        // Cancelled: never.
        let set = restarted.handle_mcp_tool(&bot_id, "", "check_back", serde_json::json!({ "minutes": 1, "reason": "Never mind" })).unwrap();
        let wid = set.split('`').nth(1).unwrap().to_string();
        restarted.handle_mcp_tool(&bot_id, "", "cancel_wait", serde_json::json!({ "wait_id": wid })).unwrap();
        restarted.scheduler_tick(now_secs() + 600, false);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(wakes(&restarted), 1);

        // Set in one thread, due after the person opened another: it lands
        // in its own thread, not in the open one.
        let first = lock(&restarted.state).bot(&bot_id).unwrap().thread_id.clone();
        restarted.handle_mcp_tool(&bot_id, "", "check_back", serde_json::json!({ "minutes": 1, "reason": "Recheck invoices" })).unwrap();
        {
            let mut s = lock(&restarted.state);
            let st = s.store.clone();
            let bot = s.bot_mut(&bot_id).unwrap();
            threads::new_thread(&st, bot, None).unwrap();
            let clone = bot.clone();
            roster::save_bot(&st, &clone).unwrap();
        }
        let open_before = h_live_users(&restarted, &bot_id).len();
        restarted.scheduler_tick(now_secs() + 120, false);
        std::thread::sleep(Duration::from_millis(300));
        let bot = lock(&restarted.state).bot(&bot_id).cloned().unwrap();
        let parked = transcript::load_from(&threads::thread_path(&store, &bot, &first));
        assert!(parked.iter().any(|e| e.text.contains("Recheck invoices")), "the reminder is in the thread that set it");
        assert!(bot.threads.iter().find(|t| t.id == first).unwrap().pending_context.iter().any(|c| c.contains("Recheck invoices")));
        assert_eq!(h_live_users(&restarted, &bot_id).len(), open_before, "the open conversation got nothing");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn team_memory_changes_post_an_undo_line_with_their_id() {
        let (harness, bot_id, dir) = harness_with("team-memory-line", "cat >/dev/null");
        harness.handle_mcp_tool(&bot_id, "", "propose_team_memory", serde_json::json!({ "note": "Releases ship on Thursdays." })).unwrap();
        let store = lock(&harness.state).store.clone();
        let chg = crate::store::changes::load_changes(&store, &bot_id).pop().unwrap();
        let posted = lock(&harness.state).live.get(&bot_id).map(|l| l.transcript.clone()).unwrap_or_default();
        assert!(posted.iter().any(|e| e.change.as_ref().is_some_and(|c| c.change_id == chg.id)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_heavy_turn_is_looked_back_at_in_a_hidden_thread_when_learning_is_on() {
        let seen_dir = std::env::temp_dir().join(format!("kbot-learn-seen-{}-{}", std::process::id(), now_secs()));
        std::fs::create_dir_all(&seen_dir).unwrap();
        let seen = seen_dir.join("review.txt");
        // The engine keeps what it was asked, and finds nothing worth a skill.
        let (harness, bot_id, dir) = harness_with("auto-learn", &format!("cat > '{}'; echo NO SKILL", seen.display()));
        let turn = |harness: &Harness, steps: usize| {
            let mut s = lock(&harness.state);
            let live = s.live.entry(bot_id.clone()).or_default();
            live.transcript = vec![
                crate::store::transcript::TranscriptEntry::user("u1", "You", "Release the crate to crates.io"),
                crate::store::transcript::TranscriptEntry::assistant("a1", "Watcher", "Released 1.2.0.", true),
            ];
            live.run_steps = (0..steps).map(|i| format!("step {i}")).collect();
        };
        let set = |harness: &Harness, on: bool| {
            let mut s = lock(&harness.state);
            s.config.auto_learn_skills = on;
            s.config.skill_authoring = true;
        };
        let wait_for_review = |harness: &Harness| {
            for _ in 0..200 {
                let gone = lock(&harness.state).bot(&bot_id).is_some_and(|b| b.threads.iter().all(|t| !t.hidden));
                if seen.exists() && gone && lock(&harness.state).thread_lanes.is_empty() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            false
        };

        // Off: nothing, however many steps.
        set(&harness, false);
        turn(&harness, 20);
        harness.maybe_auto_learn(&bot_id);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!seen.exists(), "no review with the switch off");

        // On, but a short turn: nothing.
        set(&harness, true);
        turn(&harness, crate::harness::auto_learn::MIN_STEPS - 1);
        harness.maybe_auto_learn(&bot_id);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!seen.exists(), "no review of a short turn");

        // On and tool-heavy: reviewed in a thread nobody sees, gone after.
        turn(&harness, crate::harness::auto_learn::MIN_STEPS);
        harness.maybe_auto_learn(&bot_id);
        assert!(wait_for_review(&harness), "the review ran and its thread went away");
        let asked = std::fs::read_to_string(&seen).unwrap();
        assert!(asked.contains("Release the crate to crates.io") && asked.contains("skill_draft"), "{asked}");
        let bot = lock(&harness.state).bot(&bot_id).cloned().unwrap();
        assert!(threads::ordered(&bot).iter().all(|t| t.title != "Skill review"));

        // Not again for this thread within the hour.
        std::fs::remove_file(&seen).unwrap();
        harness.maybe_auto_learn(&bot_id);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!seen.exists(), "once an hour per thread");

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(seen_dir);
    }

    #[cfg(unix)]
    #[test]
    fn parts_of_a_burst_each_work_in_a_folder_of_their_own() {
        // The engine answers with the folder it was started in.
        let (harness, bot_id, dir) = harness_with("burst-folders", "cat >/dev/null; pwd");
        let out = harness.handle_mcp_tool(&bot_id, "", "burst", serde_json::json!({ "parts": ["Part one.", "Part two."] })).unwrap();
        let parts: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        assert_eq!(parts.len(), 2, "{out}");
        let worked_in: Vec<String> = parts.iter().map(|p| p["result"].as_str().unwrap_or_default().trim().to_string()).collect();
        let own = lock(&harness.state).store.bot_dir(&bot_id).join("threads");
        let own = std::fs::canonicalize(own).unwrap();
        for (p, cwd) in parts.iter().zip(&worked_in) {
            assert!(p["ok"] == true, "{out}");
            assert!(std::path::Path::new(cwd).starts_with(&own), "a part worked in {cwd}, not its own folder under {}", own.display());
        }
        assert_ne!(worked_in[0], worked_in[1], "the two parts shared a folder");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn one_bot_runs_two_automations_each_in_its_results_threads_folder() {
        // The engine answers with the folder it was started in.
        let (harness, bot_id, dir) = harness_with("two-folders", "cat >/dev/null; pwd");
        let folder_a = dir.join("linkedin-data");
        let folder_b = dir.join("shop-data");
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let (thread_a, thread_b) = {
            let mut s = lock(&harness.state);
            let store = s.store.clone();
            let bot = s.bot_mut(&bot_id).unwrap();
            let a = threads::new_thread(&store, bot, Some(folder_a.to_string_lossy().into_owned())).unwrap();
            let b = threads::new_thread(&store, bot, Some(folder_b.to_string_lossy().into_owned())).unwrap();
            let clone = bot.clone();
            roster::save_bot(&store, &clone).unwrap();
            (a, b)
        };
        // Thread B is the one open in the chat; A's automation must still work in A's folder.
        assert_eq!(lock(&harness.state).bot(&bot_id).unwrap().thread_id, thread_b);

        let now = now_secs();
        let routine = |id: &str, name: &str, thread: &str| RoutineSpec {
            id: id.into(),
            name: name.into(),
            prompt: "Download today's data.".into(),
            enabled: true,
            when: Some(Schedule::Daily { time: "09:00".into(), weekdays: (0..7).collect() }),
            next_run_secs: Some(now - 30),
            results_thread_id: Some(thread.into()),
            revision: 1,
            ..RoutineSpec::default()
        };
        let store = lock(&harness.state).store.clone();
        routines::save_routines(&store, &bot_id, &[routine("r-a", "LinkedIn download", &thread_a), routine("r-b", "Shop download", &thread_b)]).unwrap();

        harness.scheduler_tick(now, false);
        let mut ended = Vec::new();
        for _ in 0..400 {
            ended = routines::load_runs(&store, &bot_id).into_iter().filter(|r| r.status != RunStatus::Missed && !r.status.is_active()).collect();
            if ended.len() >= 2 {
                break;
            }
            harness.scheduler_tick(now_secs(), false);
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(ended.len(), 2, "both automations of the one bot ran: {ended:?}");

        let worked_in = |routine_id: &str| {
            let run = ended.iter().find(|r| r.routine_id == routine_id).expect("a run");
            assert_eq!(run.status, RunStatus::Completed, "{routine_id}: {:?}", run.error);
            let said = transcript::load_from(&routines::run_transcript_path(&store, &bot_id, &run.id));
            said.iter().rev().find(|e| e.kind == EntryKind::Assistant).map(|e| e.text.trim().to_string()).unwrap_or_default()
        };
        let a_cwd = worked_in("r-a");
        let b_cwd = worked_in("r-b");
        assert!(a_cwd.ends_with("linkedin-data"), "LinkedIn automation ran in {a_cwd}");
        assert!(b_cwd.ends_with("shop-data"), "Shop automation ran in {b_cwd}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_new_posts_nothing() {
        let (harness, bot_id, dir) = harness_with("quiet", "cat >/dev/null; echo 'Looked.'; echo 'NOTHING NEW'");
        let now = now_secs();
        add_routine(&harness, &bot_id, Schedule::Daily { time: "09:00".into(), weekdays: (0..7).collect() }, now - 5);
        harness.scheduler_tick(now, false);
        let run = wait_for_end(&harness, &bot_id);
        assert_eq!((run.status, run.report.clone()), (RunStatus::Completed, Some(RunReport::Quiet)));
        let s = lock(&harness.state);
        assert!(!s.live[&bot_id].transcript.iter().any(|e| e.automation.is_some()));
        assert_eq!(s.bot(&bot_id).unwrap().unread, 0);
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_run_says_so_and_the_next_quiet_one_recovers() {
        let (harness, bot_id, dir) = harness_with("fail", "cat >/dev/null; echo 'boom' >&2; exit 3");
        let now = now_secs();
        add_routine(&harness, &bot_id, Schedule::Daily { time: "09:00".into(), weekdays: (0..7).collect() }, now - 5);
        harness.scheduler_tick(now, false);
        assert_eq!(wait_for_end(&harness, &bot_id).status, RunStatus::Failed);
        {
            let s = lock(&harness.state);
            let line = s.live[&bot_id].transcript.iter().find(|e| e.automation.is_some()).unwrap();
            assert!(line.is_error && line.text.contains("couldn't finish"), "got {}", line.text);
            assert_eq!(s.automation_problems, 1);
        }
        // The bot answers again, quietly: one line says it recovered.
        {
            let mut s = lock(&harness.state);
            let id = bot_id.clone();
            s.update_bot(&id, |b| {
                b.custom_cli.as_mut().unwrap().args = vec!["-c".into(), "cat >/dev/null; echo 'NOTHING NEW'".into()];
            });
        }
        harness.run_now(&bot_id, "r-check", RunTrigger::Manual).unwrap();
        for _ in 0..200 {
            let runs = routines::load_runs(&lock(&harness.state).store, &bot_id);
            if runs.iter().filter(|r| !r.status.is_active()).count() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let s = lock(&harness.state);
        let lines: Vec<&TranscriptEntry> = s.live[&bot_id].transcript.iter().filter(|e| e.automation.is_some()).collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[1].text.starts_with("Recovered: Check the site finished OK"), "got {}", lines[1].text);
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn downtime_catches_up_once_and_a_paused_bot_lets_runs_go() {
        let (harness, bot_id, dir) = harness_with("catchup", "cat >/dev/null; echo hi");
        let now = now_secs();
        let hourly = Schedule::Interval { every_minutes: 60, anchor_at: now - 10 * 3600, weekdays: None, window: None, ends_at: None };
        // Paused: what comes due is let go quietly.
        lock(&harness.state).config.all_paused = true;
        add_routine(&harness, &bot_id, hourly.clone(), now - 30);
        harness.scheduler_tick(now, false);
        let store = lock(&harness.state).store.clone();
        let runs = routines::load_runs(&store, &bot_id);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, RunStatus::Cancelled);
        assert!(runs[0].seen);
        // Three hours down: the newest runs (late, so it waits its turn), two close as missed.
        lock(&harness.state).config.all_paused = false;
        std::fs::remove_file(routines::runs_path(&store, &bot_id)).unwrap();
        add_routine(&harness, &bot_id, hourly, now - 3 * 3600 - 300);
        harness.scheduler_tick(now, false);
        let runs = routines::load_runs(&store, &bot_id);
        let missed: Vec<&RoutineRun> = runs.iter().filter(|r| r.status == RunStatus::Missed).collect();
        assert_eq!((missed.len(), missed[0].missed_count, missed[0].seen), (1, 3, true));
        assert_eq!(runs.iter().filter(|r| r.status.is_active() || r.status == RunStatus::Completed).count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_bot_sets_up_changes_and_deletes_automations_with_undo() {
        let (harness, bot_id, dir) = harness_with("tool", "cat");
        let made = harness
            .trigger_tool(
                &bot_id,
                &json!({
                    "action": "create",
                    "name": "Morning brief",
                    "instructions": "Summarize yesterday's tickets.",
                    "schedule": {"type": "weekly", "time": "08:30", "weekdays": ["monday", "wednesday"]},
                    "continuity": true,
                }),
            )
            .unwrap();
        let reply: Value = serde_json::from_str(&made).unwrap();
        let id = reply["trigger_id"].as_str().unwrap().to_string();
        assert_eq!(reply["when"], "Mon, Wed at 08:30");
        let store = lock(&harness.state).store.clone();
        let saved = routines::load_routines(&store, &bot_id);
        assert!(saved[0].enabled && saved[0].continuity && saved[0].next_run_secs.is_some());

        // Its chat shows one line with Undo.
        let change_id = {
            let s = lock(&harness.state);
            let line = s.live[&bot_id].transcript.iter().find(|e| e.change.is_some()).unwrap();
            assert!(line.text.starts_with("Set up “Morning brief”: Mon, Wed at 08:30"));
            line.change.as_ref().unwrap().change_id.clone()
        };

        harness.trigger_tool(&bot_id, &json!({"action": "pause", "trigger_id": id})).unwrap();
        assert!(!routines::load_routines(&store, &bot_id)[0].enabled);
        // Undoing the creation is refused: it changed since.
        assert!(routines::undo_change(&store, &bot_id, &change_id, now_secs()).is_err());

        let info: Value = serde_json::from_str(&harness.trigger_info(&bot_id, &json!({"action": "list"})).unwrap()).unwrap();
        assert_eq!(info["automations"][0]["enabled"], false);
        assert!(info["timeZone"].as_str().is_some());

        harness.delete_trigger(&bot_id, &json!({"trigger_id": id})).unwrap();
        assert!(routines::load_routines(&store, &bot_id).is_empty());
        let undo_delete = {
            let s = lock(&harness.state);
            s.live[&bot_id].transcript.iter().rev().find_map(|e| e.change.clone()).unwrap().change_id
        };
        routines::undo_change(&store, &bot_id, &undo_delete, now_secs()).unwrap();
        assert_eq!(routines::load_routines(&store, &bot_id)[0].name, "Morning brief");
        let _ = std::fs::remove_dir_all(dir);
    }
}
