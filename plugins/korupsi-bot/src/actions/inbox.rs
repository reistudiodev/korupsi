use crate::*;

impl KorupsiBotPlugin {
    /// Inbox, vault and Bot API (the Insights screen). True when `action` was one of these.
    pub(crate) fn inbox_action(&mut self, action: &str, values: &Values, _ui: &mut Ui) -> bool {
        if let Some(tab) = action.strip_prefix("set_inbox_tab:") {
            lock(&self.harness.state).inbox_tab = tab.to_string();
            return true;
        }
        if let Some(req_id) = action.strip_prefix("fulfill_credential:") {
            let value = val_str(values, &format!("cred_val_{req_id}"));
            let mut s = lock(&self.harness.state);
            let Some(req) = s.credential_requests.iter().find(|c| c.id == req_id && !c.fulfilled).cloned() else { return true };
            if value.trim().is_empty() {
                s.status_toast = Some(("Paste the secret value first.".into(), true));
                return true;
            }
            let store = s.store.clone();
            match crate::store::vault::store_secret(&store, &req.bot_id, &req.secret_name, value.trim()) {
                Ok(()) => {
                    if let Some(c) = s.credential_requests.iter_mut().find(|c| c.id == req_id) {
                        c.fulfilled = true;
                    }
                    s.push_notice(
                        &req.bot_id,
                        format!("🔑 `{}` saved to the vault. Use `vault_handle` to read it.", req.secret_name),
                        false,
                    );
                    crate::view::insights::append_activity(&store, &req.bot_id, "credential", &format!("Stored `{}` in the vault", req.secret_name));
                    s.status_toast = Some((format!("Saved `{}` encrypted.", req.secret_name), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("store_vault_secret:") {
            let name = val_str(values, "vault_new_name");
            let value = val_str(values, "vault_new_val");
            let mut s = lock(&self.harness.state);
            if name.trim().is_empty() || value.trim().is_empty() {
                s.status_toast = Some(("Enter both a secret name and its value.".into(), true));
                return true;
            }
            let store = s.store.clone();
            s.status_toast = Some(match crate::store::vault::store_secret(&store, bot_id, name.trim(), value.trim()) {
                Ok(()) => {
                    crate::view::insights::append_activity(&store, bot_id, "credential", &format!("Stored `{}` in the vault", name.trim()));
                    (format!("Saved `{}` encrypted.", name.trim()), false)
                }
                Err(e) => (e, true),
            });
            return true;
        }
        if let Some((bot_id, name)) = action.strip_prefix("delete_vault_secret:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            s.status_toast = Some(match crate::store::vault::delete_secret(&store, bot_id, name) {
                Ok(true) => {
                    crate::view::insights::append_activity(&store, bot_id, "credential", &format!("Removed `{name}` from the vault"));
                    (format!("Removed `{name}`."), false)
                }
                Ok(false) => (format!("`{name}` wasn't in the vault."), true),
                Err(e) => (e, true),
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("copy_bot_api_key:") {
            let key = crate::ingress::bot_api::get_or_create_bot_api_key(bot_id);
            editor::set_clipboard(&key);
            lock(&self.harness.state).status_toast = Some(("Bot API key copied.".into(), false));
            return true;
        }
        false
    }
}
