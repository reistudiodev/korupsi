//! Google Antigravity's `agy`, backed by `agent_runtime::antigravity`.

pub use agent_runtime::antigravity::{models, panel_mode, AntigravityEngine, DEFAULT_MODEL};

use crate::agent::event::Event;

pub fn start(
    model: &str,
    effort: &str,
    mode: &str,
    workspace: Option<&str>,
    resume: Option<&str>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<crate::engine::Engine, String> {
    let hold = antigravity::settings::AntigravitySettings::load(workspace).queued_messages == "queue";
    // Isolation Mode: agy inside the container (put there the first time),
    // on the isolation account: never this Mac's agy or its key.
    let (install, api_key, rehost) = match crate::engine::runtime::isolation_target(workspace) {
        Some(target) => {
            if !target.has(korupsi_isolation::AGY_IN_CONTAINER) {
                crate::engine::runtime::prepare_agy(target);
                return Err("Antigravity is being put into the isolated container (the first time it downloads about 90 MB). Send again in a minute.".into());
            }
            let install = antigravity::agy::Install {
                program: korupsi_isolation::AGY_IN_CONTAINER.into(),
                path_env: None,
                version: korupsi_isolation::AGY_BUILD.split('-').next().unwrap_or_default().to_owned(),
            };
            let key = (korupsi_isolation::accounts::account("antigravity") == korupsi_isolation::accounts::Account::ApiKey)
                .then(|| korupsi_isolation::accounts::engine_env("antigravity").into_iter().next().map(|(_, v)| v))
                .flatten();
            let rehost: antigravity::agy::Rehost = std::sync::Arc::new(move |cmd: &std::process::Command| korupsi_isolation::rehost_agy(cmd, &target));
            (install, key, Some(rehost))
        }
        None => (crate::engine::agy_install::locate()?, crate::engine::agy_key::get(), None),
    };
    let engine = agent_runtime::antigravity::start_with_install(
        &install,
        api_key.as_deref(),
        model,
        effort,
        mode,
        workspace,
        resume,
        hold,
        rehost,
        on_event,
        on_exit,
    )?;
    Ok(crate::engine::Engine::Antigravity(engine))
}
