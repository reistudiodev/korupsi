use crate::*;

impl ClaudePanel {
    /// Preferences: budgets, notifications, text generation, voice, export, memory, schedules. True when `action` was one of these.
    pub(crate) fn preferences_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "budget_set" => {
                if let Ok(usd) = value(values, "budget_set").parse::<f64>() {
                    let usd = usd.max(0.0);
                    let ws = lock(&self.state).workspace.clone();
                    if let Err(e) = settings::write_makelar_key(ws.as_deref(), "sessionBudgetUsd", &serde_json::json!(usd)) {
                        lock(&self.state).settings_message = Some((e, true));
                    } else {
                        for conv in self.tabs.all() {
                            let mut s = lock(&conv.state);
                            s.ui.session_budget_usd = usd;
                            if usd == 0.0 || s.total_cost_usd < usd {
                                s.budget_warned = false;
                            }
                        }
                    }
                }
            }
            "toggle_notifications" => {
                let on = values
                    .get("toggle_notifications")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| !lock(&self.state).ui.notifications);
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), "notifications", &serde_json::json!(on)) {
                    lock(&self.state).settings_message = Some((e, true));
                } else {
                    for conv in self.tabs.all() {
                        lock(&conv.state).ui.notifications = on;
                    }
                }
            }
            // Settings ▸ General ▸ Text Generation.
            "textgen_provider" => {
                let picked = value(values, "textgen_provider").trim().to_string();
                if textgen::Provider::from_id(&picked).is_some() {
                    let ws = lock(&self.state).workspace.clone();
                    let result = settings::write_makelar_key(ws.as_deref(), "textGen.provider", &serde_json::json!(picked));
                    let mut s = lock(&self.state);
                    s.textgen_test = None;
                    if let Err(e) = result {
                        s.settings_message = Some((e, true));
                    }
                }
            }
            "textgen_save" => {
                let ws = lock(&self.state).workspace.clone();
                let fields = [
                    ("tg_model", "textGen.model"),
                    ("tg_title", "textGen.titleInstructions"),
                    ("tg_commit", "textGen.commitInstructions"),
                    ("tg_pr", "textGen.prInstructions"),
                    ("tg_branch", "textGen.branchInstructions"),
                ];
                let failed = fields
                    .iter()
                    .filter(|(field, _)| values.contains_key(*field))
                    .find_map(|(field, key)| settings::write_makelar_key(ws.as_deref(), key, &serde_json::json!(value(values, field).trim())).err());
                let mut s = lock(&self.state);
                s.textgen_test = None;
                s.settings_message = Some(failed.map_or_else(|| ("Saved the text generator's settings.".to_string(), false), |e| (e, true)));
            }
            "toggle_textgen_titles" => {
                let on = values
                    .get("toggle_textgen_titles")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| !settings::textgen_config(lock(&self.state).workspace.as_deref()).auto_titles);
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), "textGen.autoTitles", &serde_json::json!(on)) {
                    lock(&self.state).settings_message = Some((e, true));
                }
            }
            "textgen_test" => {
                if std::mem::replace(&mut lock(&self.state).textgen_testing, true) {
                    { ui.skip_render(); return true; }
                }
                lock(&self.state).textgen_test = None;
                let (config, env) = textgen_env(&self.state, &self.install);
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                std::thread::spawn(move || {
                    let started = Instant::now();
                    let answer = textgen::generate(&config, &env, None, "Reply with the single word OK.", 10, Duration::from_secs(45));
                    let who = if config.model().is_empty() { config.provider.label().to_string() } else { format!("{} · {}", config.provider.label(), config.model()) };
                    let outcome = match answer {
                        Ok(text) => (format!("{who} answered in {:.1} s: “{}”", started.elapsed().as_secs_f32(), text.chars().take(40).collect::<String>()), false),
                        Err(e) => (format!("{who}: {e}"), true),
                    };
                    let mut s = lock(&state);
                    s.textgen_testing = false;
                    s.textgen_test = Some(outcome);
                    drop(s);
                    renderer.mark(Change::Full);
                });
            }
            // Settings ▸ General ▸ Voice.
            "voice_engine" => {
                let Some(engine) = voice::Engine::from_id(value(values, "voice_engine").trim()) else { ui.skip_render(); return true };
                let ws = lock(&self.state).workspace.clone();
                match settings::write_makelar_key(ws.as_deref(), "voice.engine", &serde_json::json!(engine.id())) {
                    Err(e) => lock(&self.state).settings_message = Some((e, true)),
                    Ok(_) => {
                        for conv in self.tabs.all() {
                            lock(&conv.state).ui.voice_record = engine != voice::Engine::System;
                        }
                        lock(&self.state).voice_outcome = None;
                        // Auto-download the local whisper model when switching to Local.
                        if engine == voice::Engine::Local {
                            let model = settings::voice_config(ws.as_deref()).model;
                            if !voice::model_path(&model).is_file() && lock(&self.state).voice_busy.is_none() {
                                lock(&self.state).voice_busy = Some(format!("Downloading the {model} model…"));
                                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                                std::thread::spawn(move || {
                                    let outcome = match voice::download_model(&model) {
                                        Ok(path) => (format!("The {model} model is ready ({}).", path.display()), false),
                                        Err(e) => (e, true),
                                    };
                                    let mut s = lock(&state);
                                    s.voice_busy = None;
                                    s.voice_outcome = Some(outcome);
                                    drop(s);
                                    renderer.mark(Change::Full);
                                });
                            }
                        }
                    }
                }
            }
            "voice_model" => {
                let model = value(values, "voice_model").trim().to_string();
                if voice::MODELS.iter().any(|(id, _)| *id == model) {
                    let ws = lock(&self.state).workspace.clone();
                    if let Err(e) = settings::write_makelar_key(ws.as_deref(), "voice.model", &serde_json::json!(model)) {
                        lock(&self.state).settings_message = Some((e, true));
                    } else if !voice::model_path(&model).is_file() && lock(&self.state).voice_busy.is_none() {
                        lock(&self.state).voice_busy = Some(format!("Downloading the {model} model…"));
                        let (state, renderer) = (self.state.clone(), self.renderer.clone());
                        std::thread::spawn(move || {
                            let outcome = match voice::download_model(&model) {
                                Ok(path) => (format!("The {model} model is ready ({}).", path.display()), false),
                                Err(e) => (e, true),
                            };
                            let mut s = lock(&state);
                            s.voice_busy = None;
                            s.voice_outcome = Some(outcome);
                            drop(s);
                            renderer.mark(Change::Full);
                        });
                    }
                }
            }
            "voice_save" => {
                let ws = lock(&self.state).workspace.clone();
                let fields = [("vc_language", "voice.language"), ("vc_dictionary", "voice.dictionary"), ("vc_cloud_url", "voice.cloudBaseUrl"), ("vc_cloud_model", "voice.cloudModel")];
                let failed = fields
                    .iter()
                    .filter(|(field, _)| values.contains_key(*field))
                    .find_map(|(field, key)| settings::write_makelar_key(ws.as_deref(), key, &serde_json::json!(value(values, field).trim())).err());
                let typed_key = value(values, "vc_key").trim().to_string();
                let failed = failed.or_else(|| (!typed_key.is_empty()).then(|| voice::set_key(&typed_key).err()).flatten());
                if !typed_key.is_empty() && failed.is_none() {
                    ui.set_value("vc_key", "");
                }
                lock(&self.state).voice_outcome = Some(failed.map_or_else(|| ("Saved the voice settings.".to_string(), false), |e| (e, true)));
            }
            "voice_key_forget" => {
                voice::forget_key();
                lock(&self.state).voice_outcome = Some(("Removed the cloud key from the keychain.".into(), false));
            }
            "toggle_voice_translate" | "toggle_voice_cleanup" => {
                let (field, setting) = if action == "toggle_voice_translate" { ("toggle_voice_translate", "voice.translate") } else { ("toggle_voice_cleanup", "voice.cleanup") };
                let ws = lock(&self.state).workspace.clone();
                let current = settings::voice_config(ws.as_deref());
                let was = if setting == "voice.translate" { current.translate } else { current.cleanup };
                let on = values.get(field).and_then(Value::as_bool).unwrap_or(!was);
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), setting, &serde_json::json!(on)) {
                    lock(&self.state).settings_message = Some((e, true));
                }
            }
            "voice_download" => {
                if lock(&self.state).voice_busy.is_some() {
                    { ui.skip_render(); return true; }
                }
                let model = settings::voice_config(lock(&self.state).workspace.as_deref()).model;
                {
                    let mut s = lock(&self.state);
                    s.voice_busy = Some(format!("Downloading the {model} model…"));
                    s.voice_outcome = None;
                }
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                std::thread::spawn(move || {
                    let outcome = match voice::download_model(&model) {
                        Ok(path) => (format!("The {model} model is ready ({}).", path.display()), false),
                        Err(e) => (e, true),
                    };
                    let mut s = lock(&state);
                    s.voice_busy = None;
                    s.voice_outcome = Some(outcome);
                    drop(s);
                    renderer.mark(Change::Full);
                });
            }
            // Live streaming partial preview while recording.
            "voice_transcribe_partial" => {
                let wav = std::path::PathBuf::from(value(values, "path"));
                let (config, project) = {
                    let s = lock(&self.state);
                    (settings::voice_config(s.workspace.as_deref()), s.worktree_dir().or_else(|| s.workspace.clone()))
                };
                std::thread::spawn(move || {
                    let project = project.map(std::path::PathBuf::from);
                    let text = voice::transcribe_streaming_preview(&wav, &config, project.as_deref()).unwrap_or_default();
                    let _ = std::fs::remove_file(&wav);
                    if !text.is_empty() {
                        static PSEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                        let seq = PSEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        render::publish_values(vec![(view::VOICE_VALUE, serde_json::json!({ "seq": seq, "partial": true, "text": text }))], true);
                    }
                });
                ui.skip_render()
            }
            // The host recorded the microphone (`dictationRecord`): the text
            // goes back as `_voice`, and the host adds it to the draft.
            "voice_transcribe" => {
                let wav = std::path::PathBuf::from(value(values, "path"));
                let (mut config, project) = {
                    let s = lock(&self.state);
                    (settings::voice_config(s.workspace.as_deref()), s.worktree_dir().or_else(|| s.workspace.clone()))
                };
                let (tg_config, tg_env) = textgen_env(&self.state, &self.install);
                std::thread::spawn(move || {
                    let project = project.map(std::path::PathBuf::from);
                    let words = voice::dictionary(&config, project.as_deref());
                    // Cloud models like gpt-4o-transcribe don't support `/audio/translations`:
                    // transcribe first, then translate via textgen.
                    let post_translate = config.engine == voice::Engine::Cloud
                        && config.translate
                        && voice::cloud_needs_text_translation(&config.cloud_model);
                    if post_translate {
                        config.translate = false;
                    }
                    let result = voice::transcribe(&wav, &config, project.as_deref()).map(|mut text| {
                        if text.is_empty() {
                            return text;
                        }
                        if post_translate {
                            let asked = voice::translate_request(&text, &words);
                            if let Ok(tr) = textgen::generate(&tg_config, &tg_env, project.as_deref(), &asked, 1200, Duration::from_secs(30)) {
                                if let Some(clean) = voice::cleanup_answer(&tr, &text) {
                                    text = clean;
                                }
                            }
                        }
                        if !config.cleanup {
                            return text;
                        }
                        let asked = voice::cleanup_request(&text, &words);
                        let tidy = textgen::generate(&tg_config, &tg_env, project.as_deref(), &asked, 1200, Duration::from_secs(30)).ok();
                        tidy.and_then(|a| voice::cleanup_answer(&a, &text)).unwrap_or(text)
                    });
                    let _ = std::fs::remove_file(&wav);
                    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let v = match result {
                        Ok(text) => serde_json::json!({ "seq": seq, "text": text }),
                        Err(e) => serde_json::json!({ "seq": seq, "error": e }),
                    };
                    render::publish_values(vec![(view::VOICE_VALUE, v)], true);
                });
                ui.skip_render()
            }
            // Settings ▸ General ▸ Compact idle chats.
            "toggle_idle_compaction" => {
                let on = values
                    .get("toggle_idle_compaction")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| !lock(&self.state).ui.idle_compaction);
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), "idleCompaction", &serde_json::json!(on)) {
                    lock(&self.state).settings_message = Some((e, true));
                } else {
                    for conv in self.tabs.all() {
                        lock(&conv.state).ui.idle_compaction = on;
                    }
                }
            }
            // Settings ▸ General ▸ Suggest the next message.
            "toggle_suggest_next" => {
                let on = values
                    .get("toggle_suggest_next")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| !lock(&self.state).ui.suggest_next_prompt);
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), "suggestNextPrompt", &serde_json::json!(on)) {
                    lock(&self.state).settings_message = Some((e, true));
                } else {
                    for conv in self.tabs.all() {
                        let mut s = lock(&conv.state);
                        s.ui.suggest_next_prompt = on;
                        if !on {
                            s.suggestion = None;
                        }
                    }
                }
            }
            "toggle_notification_sound" => {
                let on = values
                    .get("toggle_notification_sound")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| !lock(&self.state).ui.notification_sound);
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), "notificationSound", &serde_json::json!(on)) {
                    lock(&self.state).settings_message = Some((e, true));
                } else {
                    for conv in self.tabs.all() {
                        lock(&conv.state).ui.notification_sound = on;
                    }
                }
            }
            "audit_export_csv" => {
                let (dir, ws) = {
                    let s = lock(&self.state);
                    (s.data_dir.clone(), s.workspace.clone())
                };
                if let Some(dir) = dir {
                    match audit::export_csv(Path::new(&dir), ws.as_deref()) {
                        Ok((path, count)) => {
                            let path_str = path.to_string_lossy().to_string();
                            lock(&self.state).settings_message = Some((format!("Exported {count} audit entries to {path_str}"), false));
                            korupsi_plugin_sdk::editor::open_file(&path_str, None);
                        }
                        Err(e) => lock(&self.state).settings_message = Some((e, true)),
                    }
                }
            }
            "export_md" | "export_json" | "export_html" => {
                let (items, title, engine, model) = {
                    let s = lock(&self.state);
                    let m = if !s.model.is_empty() { s.model.clone() } else { s.chosen_model.clone() };
                    (s.items.clone(), s.conversation_title(), s.engine.label().to_string(), m)
                };
                let (ext, body) = match action {
                    "export_json" => ("json", search_index::export_json(&items, &title, &engine, &model)),
                    "export_html" => ("html", search_index::export_html(&items, &title, &engine, &model)),
                    _ => ("md", search_index::export_markdown(&items, &title, &engine, &model)),
                };
                let safe_stem: String = title
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                    .take(48)
                    .collect();
                let filename = format!("{}.{ext}", if safe_stem.trim_matches('-').is_empty() { "conversation" } else { safe_stem.trim_matches('-') });
                match history::save_export(&body, &filename) {
                    Ok(path) => {
                        let msg = format!("Exported conversation to {}", path.display());
                        lock(&self.state).settings_message = Some((msg.clone(), false));
                        lock(&self.state).push(ItemKind::Notice { text: msg, is_error: false });
                    }
                    Err(e) => lock(&self.state).settings_message = Some((e, true)),
                }
            }
            "mission_search" => {
                let q = value(values, "mission_q").trim().to_string();
                let dir = lock(&self.state).data_dir.clone();
                let hits = search_index::search_all_projects(dir.as_deref().map(Path::new), &q, 20);
                let count = hits.len();
                let mut s = lock(&self.state);
                s.mission_query = q;
                s.mission_hits = hits;
                s.settings_message = Some((format!("Found {count} matching conversation(s) across projects."), false));
            }
            // "Draft for Me": the agent writes the project's instructions
            // file. Writing it still asks like any edit.
            "memory_draft" => {
                let claude = lock(&self.state).engine == EngineKind::Claude;
                {
                    let mut s = lock(&self.state);
                    s.customize_open = false;
                    s.settings_open = false;
                }
                self.send(memory::draft_prompt(claude), ui);
            }
            "memory_open_user" => {
                if let Some(path) = memory::user_memory_path() {
                    if !path.exists() {
                        let _ = memory::save_user_memory("# User Memory\n\n- Coding preferences and style notes shared across all Makelar Code engines.\n");
                    }
                    korupsi_plugin_sdk::editor::open_file(&path.to_string_lossy(), None);
                }
            }
            "memory_open_project" => {
                if let Some(ws) = lock(&self.state).workspace.clone() {
                    let path = memory::project_memory_path(Path::new(&ws));
                    if !path.exists() {
                        let _ = memory::save_project_memory(
                            Path::new(&ws),
                            "# Project Memory\n\n- Architecture decisions, build/test commands, and conventions shared across all engines.\n",
                        );
                    }
                    korupsi_plugin_sdk::editor::open_file(&path.to_string_lossy(), None);
                }
            }
            "schedule_add" => {
                let name = value(values, "sched_name").trim().to_string();
                let cron = {
                    let raw = value(values, "sched_cron").trim().to_string();
                    if raw.is_empty() { "0 9 * * 1-5".to_string() } else { raw }
                };
                let prompt = value(values, "sched_prompt").trim().to_string();
                let destination = scheduler::one_of(&Value::String(value(values, "sched_destination").into()), &[scheduler::DEST_NEW, scheduler::DEST_THREAD, scheduler::DEST_FRESH]);
                let delivery = scheduler::one_of(&Value::String(value(values, "sched_delivery").into()), &[scheduler::DELIVERY_QUEUE, scheduler::DELIVERY_STEER]);
                let gate_script = value(values, "sched_gate").trim().to_string();
                if let Err(e) = scheduler::validate_cron(&cron) {
                    lock(&self.state).settings_message = Some((e, true));
                } else if !name.is_empty() && !prompt.is_empty() {
                    // The task's own engine and model: the form's,
                    // else the picker's now. A model that engine doesn't
                    // list is its current one.
                    let (dir, ws, eng, model) = {
                        let s = lock(&self.state);
                        let kind = EngineKind::from_id(value(values, "sched_engine")).unwrap_or(s.default_engine);
                        let asked = value(values, "sched_model").trim().to_string();
                        let choices = s.model_choices_for(kind);
                        let model = if choices.iter().any(|(id, _)| *id == asked) { asked } else { s.model_for(kind) };
                        (s.data_dir.clone(), s.workspace.clone().unwrap_or_default(), kind.id(), model)
                    };
                    if let Some(dir) = dir {
                        let mut list = scheduler::load(Path::new(&dir));
                        list.push(scheduler::Schedule {
                            id: format!("sched-{}", scheduler::now_secs()),
                            name: name.clone(),
                            cron,
                            timezone: String::new(),
                            workspace: ws,
                            engine: eng,
                            prompt,
                            auto_worktree: true,
                            max_budget_usd: 2.0,
                            enabled: true,
                            last_run_at: 0,
                            last_status: String::new(),
                            history: Vec::new(),
                            destination,
                            delivery,
                            gate_script,
                            thread_id: String::new(),
                            model,
                        });
                        match scheduler::save(Path::new(&dir), &list) {
                            Ok(()) => lock(&self.state).settings_message = Some((format!("Added schedule “{name}”."), false)),
                            Err(e) => lock(&self.state).settings_message = Some((e, true)),
                        }
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
