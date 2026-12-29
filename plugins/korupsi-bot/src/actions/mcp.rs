use crate::*;

impl KorupsiBotPlugin {
    /// MCP servers, per bot and global. True when `action` was one of these.
    pub(crate) fn mcp_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(bot_id) = action.strip_prefix("toggle_bot_all_mcp:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.use_all_mcp_servers = !b.use_all_mcp_servers);
            return true;
        }
        if let Some((bot_id, srv_id)) = action.strip_prefix("toggle_bot_mcp:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                if b.mcp_server_ids.iter().any(|x| x == srv_id) {
                    b.mcp_server_ids.retain(|x| x != srv_id);
                } else {
                    b.mcp_server_ids.push(srv_id.to_string());
                }
            });
            return true;
        }
        if let Some(srv_id) = action.strip_prefix("toggle_mcp_server:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(srv) = list.iter_mut().find(|x| x.id == srv_id) {
                if !srv.enabled && !srv.missing_secrets.is_empty() {
                    lock(&self.harness.state).status_toast = Some(("Enter the missing key values first.".into(), true));
                    return true;
                }
                srv.enabled = !srv.enabled;
                srv.revision += 1;
                let _ = store::mcp_servers::save_servers(&store, &list);
            }
            lock(&self.harness.state).reload_from_disk();
            return true;
        }
        if let Some(srv_id) = action.strip_prefix("test_mcp_server:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(srv) = list.iter_mut().find(|x| x.id == srv_id) {
                let toast = match harness::mcp_external::probe_server(srv) {
                    Ok(cnt) => {
                        srv.enabled = true;
                        srv.last_test_ok = Some(true);
                        srv.last_tool_count = cnt;
                        srv.last_error = None;
                        srv.revision += 1;
                        (format!("Connected {}: {cnt} tools.", srv.name), false)
                    }
                    Err(e) => {
                        srv.enabled = false;
                        srv.last_test_ok = Some(false);
                        srv.last_error = Some(e.clone());
                        (format!("{}: {e}", srv.name), true)
                    }
                };
                let _ = store::mcp_servers::save_servers(&store, &list);
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(toast);
            }
            return true;
        }
        if let Some(srv_id) = action.strip_prefix("save_mcp_secrets:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(srv) = list.iter_mut().find(|x| x.id == srv_id) {
                for k in srv.env_keys.clone() {
                    let field = format!("mcp_sec_{srv_id}_env_{k}");
                    let val = val_str(values, &field);
                    if !val.trim().is_empty() && store::mcp_servers::set_secret(srv_id, "env", &k, &val).is_ok() {
                        srv.missing_secrets.retain(|m| m != &k);
                        ui.set_value(&field, "");
                    }
                }
                for k in srv.header_keys.clone() {
                    let field = format!("mcp_sec_{srv_id}_hdr_{k}");
                    let val = val_str(values, &field);
                    if !val.trim().is_empty() && store::mcp_servers::set_secret(srv_id, "hdr", &k, &val).is_ok() {
                        srv.missing_secrets.retain(|m| m != &k);
                        ui.set_value(&field, "");
                    }
                }
                let toast = if srv.missing_secrets.is_empty() {
                    match harness::mcp_external::probe_server(srv) {
                        Ok(cnt) => {
                            srv.enabled = true;
                            srv.last_test_ok = Some(true);
                            srv.last_tool_count = cnt;
                            srv.last_error = None;
                            srv.revision += 1;
                            (format!("Connected {}: {cnt} tools.", srv.name), false)
                        }
                        Err(e) => {
                            srv.enabled = false;
                            srv.last_test_ok = Some(false);
                            srv.last_error = Some(e.clone());
                            (format!("Saved keys, but test failed: {e}"), true)
                        }
                    }
                } else {
                    (format!("Still missing: {}", srv.missing_secrets.join(", ")), true)
                };
                let _ = store::mcp_servers::save_servers(&store, &list);
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(toast);
            }
            return true;
        }
        if let Some(srv_id) = action.strip_prefix("delete_mcp_server:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(i) = list.iter().position(|x| x.id == srv_id) {
                let removed = list.remove(i);
                store::mcp_servers::delete_server_secrets(&removed);
                let _ = store::mcp_servers::save_servers(&store, &list);
            }
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.status_toast = Some(("MCP server removed.".into(), false));
            return true;
        }
        false
    }
}
