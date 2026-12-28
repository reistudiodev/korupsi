//! The few protocol shapes the editor reads and writes, as plain structs
//! (the rest stays `serde_json::Value`).

use serde_json::{json, Value};

/// 0-based line, UTF-16 column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

impl Position {
    pub fn new(line: usize, character: usize) -> Self {
        Self { line: line as u32, character: character as u32 }
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self { line: v["line"].as_u64()? as u32, character: v["character"].as_u64()? as u32 })
    }

    pub fn to_json(self) -> Value {
        json!({ "line": self.line, "character": self.character })
    }
}

impl Range {
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self { start: Position::from_json(&v["start"])?, end: Position::from_json(&v["end"])? })
    }

    pub fn to_json(self) -> Value {
        json!({ "start": self.start.to_json(), "end": self.end.to_json() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl Severity {
    fn from_json(v: &Value) -> Self {
        match v.as_u64() {
            Some(2) => Severity::Warning,
            Some(3) => Severity::Information,
            Some(4) => Severity::Hint,
            // No severity: the client decides; errors are what's told most.
            _ => Severity::Error,
        }
    }
}

/// A problem a server reported in a document.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub range: Range,
    pub severity: Severity,
    pub message: String,
    /// Who found it ("rustc", "ts", "Pyright"…) and its code, if any.
    pub source: String,
    pub code: String,
    /// The diagnostic as the server sent it (code actions take it back).
    pub raw: Value,
}

impl Diagnostic {
    pub fn from_json(v: &Value) -> Option<Self> {
        let code = match &v["code"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        Some(Self {
            range: Range::from_json(&v["range"])?,
            severity: Severity::from_json(&v["severity"]),
            message: v["message"].as_str()?.to_owned(),
            source: v["source"].as_str().unwrap_or_default().to_owned(),
            code,
            raw: v.clone(),
        })
    }
}

/// A change to a document since the version the server has: the range
/// replaced (in the old text) and the new text; `None` range = all of it.
#[derive(Clone, Debug, PartialEq)]
pub struct TextChange {
    pub range: Option<Range>,
    pub text: String,
}

impl TextChange {
    pub fn to_json(&self) -> Value {
        match self.range {
            Some(r) => json!({ "range": r.to_json(), "text": self.text }),
            None => json!({ "text": self.text }),
        }
    }
}
