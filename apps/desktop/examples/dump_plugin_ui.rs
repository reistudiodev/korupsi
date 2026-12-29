//! Development aid: starts a plugin through plugin-host and writes its
//! first rendered view tree to stdout. `cargo run --example dump_plugin_ui -- <plugin folder> <workspace>`
#![expect(clippy::unwrap_used, reason = "a development tool; a failure is its output")]
use std::sync::mpsc;
use std::time::Duration;

use korupsi_plugin_client::permissions::{instance_name, Request};
use korupsi_plugin_client::{Event, HostClient, InstalledPlugin};

fn main() {
    let mut args = std::env::args().skip(1);
    let folder = std::path::PathBuf::from(args.next().expect("plugin folder"));
    let workspace = std::path::PathBuf::from(args.next().expect("workspace"));
    let plugin = InstalledPlugin::read(&folder).expect("plugin.json");
    let instance = instance_name(&plugin.name, &workspace);
    let (tx, rx) = mpsc::channel();
    let host = HostClient::new(korupsi_plugin_client::locate_host().expect("plugin-host"), move |e| {
        let _ = tx.send(e);
    });
    let ws = workspace.to_string_lossy().into_owned();
    host.spawn(&plugin, &instance, Some(&ws), Request::of(&plugin).allowed()).expect("spawn");
    host.ui_event(&instance, serde_json::json!({"type": "panel:opened"})).unwrap();
    let mut renders = 0;
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(8)) {
        match e {
            Event::Message { payload, .. } if payload["method"] == "ui:render" => {
                renders += 1;
                println!("{}", serde_json::to_string_pretty(&payload["params"]["root"]).unwrap());
                if renders == 2 { break; }
            }
            Event::Message { payload, .. } => eprintln!("message {}", payload["method"]),
            other => eprintln!("{other:?}"),
        }
    }
    host.shutdown();
}
