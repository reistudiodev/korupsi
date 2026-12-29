use crate::*;

impl KorupsiBotPlugin {
    /// Skill drafts and the skill editor. True when `action` was one of these.
    pub(crate) fn skill_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(draft_id) = action.strip_prefix("approve_skill_draft:") {
            let store = lock(&self.harness.state).store.clone();
            match skills::approve_draft(&store, draft_id) {
                Ok(s) => {
                    let mut st = lock(&self.harness.state);
                    st.reload_from_disk();
                    st.status_toast = Some((format!("Approved skill '/{}' to library.", s.slash_name()), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(draft_id) = action.strip_prefix("discard_skill_draft:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = skills::discard_draft(&store, draft_id);
            let mut st = lock(&self.harness.state);
            st.reload_from_disk();
            st.status_toast = Some(("Draft skill discarded.".into(), false));
            return true;
        }
        if let Some(draft_id) = action.strip_prefix("open_skill_draft_file:") {
            let path = lock(&self.harness.state).store.skills_review_dir().join(draft_id).join("SKILL.md");
            open_external_text(&path);
            ui.skip_render();
            return true;
        }
        if let Some(skill_id) = action.strip_prefix("edit_skill:") {
            lock(&self.harness.state).editing_skill_id = Some(skill_id.to_string());
            return true;
        }
        if let Some(skill_id) = action.strip_prefix("save_skill_edit:") {
            let desc = val_str(values, "edit_skill_desc");
            let body = val_str(values, "edit_skill_body");
            let (store, name) = {
                let s = lock(&self.harness.state);
                let name = s.skills.iter().find(|k| k.id == skill_id).map(|k| k.name.clone()).unwrap_or_else(|| skill_id.to_string());
                (s.store.clone(), name)
            };
            match skills::save_skill(&store, &name, &desc, &body) {
                Ok(_) => {
                    let mut st = lock(&self.harness.state);
                    st.editing_skill_id = None;
                    st.reload_from_disk();
                    st.status_toast = Some((format!("Updated skill '{name}'."), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(skill_id) = action.strip_prefix("open_skill_file:") {
            let path = lock(&self.harness.state).store.skills_library_dir().join(skill_id).join("SKILL.md");
            open_external_text(&path);
            ui.skip_render();
            return true;
        }
        if let Some(skill_id) = action.strip_prefix("toggle_skill_enabled:") {
            let store = lock(&self.harness.state).store.clone();
            let mut meta = skills::load_skill_meta(&store, skill_id);
            meta.enabled = !meta.enabled;
            let _ = skills::save_skill_meta(&store, skill_id, &meta);
            let mut st = lock(&self.harness.state);
            st.reload_from_disk();
            st.status_toast = Some((
                if meta.enabled { format!("Switched on skill '/{skill_id}'.") } else { format!("Switched off skill '/{skill_id}'.") },
                false,
            ));
            return true;
        }
        if let Some(skill_id) = action.strip_prefix("toggle_skill_all:") {
            let store = lock(&self.harness.state).store.clone();
            let mut meta = skills::load_skill_meta(&store, skill_id);
            meta.assign_all = !meta.assign_all;
            let _ = skills::save_skill_meta(&store, skill_id, &meta);
            lock(&self.harness.state).reload_from_disk();
            return true;
        }
        if let Some((skill_id, dept)) = action.strip_prefix("toggle_skill_dept:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            let mut meta = skills::load_skill_meta(&store, skill_id);
            if meta.departments.iter().any(|d| d.eq_ignore_ascii_case(dept)) {
                meta.departments.retain(|d| !d.eq_ignore_ascii_case(dept));
            } else {
                meta.departments.push(dept.to_string());
            }
            let _ = skills::save_skill_meta(&store, skill_id, &meta);
            lock(&self.harness.state).reload_from_disk();
            return true;
        }
        if let Some(skill_id) = action.strip_prefix("delete_skill:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = skills::delete_skill(&store, skill_id);
            let mut st = lock(&self.harness.state);
            if st.editing_skill_id.as_deref() == Some(skill_id) {
                st.editing_skill_id = None;
            }
            st.reload_from_disk();
            st.status_toast = Some(("Skill deleted.".into(), false));
            return true;
        }
        false
    }
}
