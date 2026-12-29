use crate::*;

impl KorupsiBotPlugin {
    /// AskUserQuestion cards. True when `action` was one of these.
    pub(crate) fn ask_action(&mut self, action: &str, values: &Values, _ui: &mut Ui) -> bool {
        if let Some(rest) = action.strip_prefix("answer_ask:") {
            let mut parts = rest.split(':');
            if let (Some(apr_id), Some(qi_s), Some(oi_s)) = (parts.next(), parts.next(), parts.next()) {
                if let (Ok(qi), Ok(oi)) = (qi_s.parse::<usize>(), oi_s.parse::<usize>()) {
                    let pair = {
                        let s = lock(&self.harness.state);
                        s.pending_approvals.iter().find(|a| a.id == apr_id).and_then(|a| {
                            let q = a.questions.get(qi)?;
                            let (opt_label, _) = q.options.get(oi)?;
                            Some((q.question.clone(), opt_label.clone()))
                        })
                    };
                    if let Some((question, answer)) = pair {
                        self.harness.answer_ask_question(apr_id, &[(question, answer)]);
                    }
                }
            }
            return true;
        }
        if let Some(apr_id) = action.strip_prefix("answer_ask_custom:") {
            let custom = val_str(values, &format!("ask_custom_{apr_id}")).trim().to_string();
            if custom.is_empty() {
                return true;
            }
            let question = {
                let s = lock(&self.harness.state);
                s.pending_approvals
                    .iter()
                    .find(|a| a.id == apr_id)
                    .and_then(|a| a.questions.first().map(|q| q.question.clone()))
                    .unwrap_or_else(|| "Answer".into())
            };
            self.harness.answer_ask_question(apr_id, &[(question, custom)]);
            return true;
        }
        false
    }

    /// Permission Broker cards. True when `action` was one of these.
    pub(crate) fn approval_action(&mut self, action: &str, _values: &Values, ui: &mut Ui) -> bool {
        if let Some(apr_id) = action.strip_prefix("approve_allow:") {
            self.harness.resolve_approval(apr_id, true, false);
            return true;
        }
        if let Some(apr_id) = action.strip_prefix("approve_always:") {
            self.harness.resolve_approval(apr_id, true, true);
            return true;
        }
        if let Some(apr_id) = action.strip_prefix("approve_deny:") {
            self.harness.resolve_approval(apr_id, false, false);
            return true;
        }
        if let Some(apr_id) = action.strip_prefix("approve_diff:") {
            let diff_req = {
                let s = lock(&self.harness.state);
                s.pending_approvals.iter().find(|a| a.id == apr_id).and_then(|a| {
                    let hint = a.diff_hint.as_ref()?;
                    let ws = s.bot_cwd(&a.bot_id);
                    let proposed = broker::compute_proposed_content(hint, Some(&ws))?;
                    Some((hint.path.clone(), proposed, a.summary.clone()))
                })
            };
            if let Some((path, proposed, title)) = diff_req {
                editor::request_tagged(
                    &format!("diff:{apr_id}"),
                    "editor/showDiff",
                    json!({ "path": path, "proposed": proposed, "title": title, "apply": false }),
                );
                ui.skip_render();
            } else {
                lock(&self.harness.state).status_toast = Some(("Diff preview unavailable for this edit.".into(), true));
            }
        }
        false
    }
}
