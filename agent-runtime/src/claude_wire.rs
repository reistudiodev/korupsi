//! `Op`s as Claude Code's stream-json input.

use serde_json::Value;

use crate::claude_events::{self as events, Answer};
use crate::op::{Op, Reply};

/// The message for `op`. None for the ones the session sends with its own
/// request ids (`Interrupt`, `SetMode`).
pub fn message(op: &Op) -> Option<Value> {
    Some(match op {
        Op::Prompt { text, images, uuid } => {
            let message = events::user_message_with_images(text, images);
            match uuid {
                Some(uuid) => events::with_uuid(message, uuid),
                None => message,
            }
        }
        Op::Answer { request_id, reply } => match reply {
            Reply::Allow { input } => events::permission_response(request_id, Answer::Allow, input),
            Reply::AllowAlways { input, rules } => events::permission_response(request_id, Answer::AllowAlways(rules), input),
            Reply::Deny { message } => events::permission_response(request_id, Answer::Deny(message), &Value::Null),
        },
        Op::Control { request_id, request } => events::control_request(request_id, request.clone()),
        Op::Interrupt { .. } | Op::SetMode { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::image::PreparedImage;

    // What the panel sent Claude Code before engines existed, byte for byte.

    #[test]
    fn a_prompt_is_a_user_message() {
        assert_eq!(
            message(&Op::prompt("hi", &[])).unwrap().to_string(),
            r#"{"message":{"content":"hi","role":"user"},"type":"user"}"#
        );
        let queued = Op::Prompt { text: "hi".into(), images: Vec::new(), uuid: Some("u1".into()) };
        assert_eq!(message(&queued).unwrap(), json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": "hi" } }));
    }

    #[test]
    fn a_prompt_with_images_has_blocks() {
        let image = PreparedImage { path: "/a.png".into(), media_type: "image/png".into(), data: "AAA".into() };
        assert_eq!(
            message(&Op::prompt("look", &[image])).unwrap(),
            json!({ "type": "user", "message": { "role": "user", "content": [
                { "type": "text", "text": "look" },
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAA" } },
            ] } })
        );
    }

    #[test]
    fn answers_are_control_responses() {
        let answer = |reply| message(&Op::Answer { request_id: "r1".into(), reply }).unwrap();
        let wrap = |response| json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "r1", "response": response } });
        let input = json!({ "command": "ls" });
        assert_eq!(answer(Reply::Allow { input: input.clone() }), wrap(json!({ "behavior": "allow", "updatedInput": input })));
        let rules = json!([{ "type": "addRules" }]);
        assert_eq!(
            answer(Reply::AllowAlways { input: input.clone(), rules: rules.clone() }),
            wrap(json!({ "behavior": "allow", "updatedInput": input, "updatedPermissions": rules }))
        );
        assert_eq!(answer(Reply::Deny { message: "No".into() }), wrap(json!({ "behavior": "deny", "message": "No" })));
    }

    #[test]
    fn controls_are_control_requests() {
        let op = Op::Control { request_id: "korupsi-c1".into(), request: json!({ "subtype": "mcp_status" }) };
        assert_eq!(message(&op).unwrap(), json!({ "type": "control_request", "request_id": "korupsi-c1", "request": { "subtype": "mcp_status" } }));
    }

    #[test]
    fn interrupt_and_mode_use_the_sessions_ids() {
        assert_eq!(message(&Op::Interrupt { cancel_queued: true }), None);
        assert_eq!(message(&Op::SetMode { mode: "plan".into() }), None);
    }
}
