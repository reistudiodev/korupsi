//! Structure from language plugins' grammar files: foldable regions and
//! (later) definitions. Rules are data (grammar JSON); the scanning here is
//! generic. Nothing is indexed or kept in memory beyond the compiled rules:
//! work happens when a buffer changes (folding) or on request.

pub mod definition;
pub mod folding;
pub mod lexer;
pub mod rules;
#[cfg(feature = "syntax-tree")]
pub mod tree;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::manager::{self, BufferId};

pub use definition::{find_definitions, Location};
pub use folding::{FoldKind, FoldRange};
pub use rules::Rules;

fn languages() -> &'static Mutex<HashMap<String, Arc<Rules>>> {
    static LANGUAGES: OnceLock<Mutex<HashMap<String, Arc<Rules>>>> = OnceLock::new();
    LANGUAGES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn buffer_languages() -> &'static Mutex<HashMap<BufferId, String>> {
    static BUFFERS: OnceLock<Mutex<HashMap<BufferId, String>>> = OnceLock::new();
    BUFFERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registers (or replaces) a language's rules from its grammar JSON, with
/// the file extensions its plugin claims.
pub fn register_language(id: &str, json: &str, extensions: &[String]) -> Result<(), String> {
    let mut rules = Rules::from_json(json)?;
    rules.extensions = extensions.iter().map(|e| e.trim_start_matches('.').to_lowercase()).collect();
    languages().lock().unwrap().insert(id.to_string(), Arc::new(rules));
    Ok(())
}

/// Forgets every registered language (the plugin set changed).
pub fn clear_languages() {
    languages().lock().unwrap().clear();
}

/// Which language a buffer is in; `None` = plain text.
pub fn set_buffer_language(buffer: BufferId, language: Option<&str>) {
    let mut map = buffer_languages().lock().unwrap();
    match language {
        Some(id) => map.insert(buffer, id.to_string()),
        None => map.remove(&buffer),
    };
}

pub(crate) fn rules_for_language(id: &str) -> Option<Arc<Rules>> {
    languages().lock().unwrap().get(id).cloned()
}

pub(crate) fn rules_for_buffer(buffer: BufferId) -> Option<Arc<Rules>> {
    let id = buffer_languages().lock().unwrap().get(&buffer).cloned()?;
    rules_for_language(&id)
}

/// The buffer's foldable regions. Scans a snapshot of the text, so the
/// buffer lock is held only for the (O(1)) rope clone.
pub fn buffer_fold_ranges(buffer: BufferId) -> Vec<FoldRange> {
    // A syntax tree knows the blocks for sure (strings, macros, Python).
    #[cfg(feature = "syntax-tree")]
    if tree::has_language(buffer) {
        let (rope, version) = {
            let m = manager::lock_global();
            (m.rope_snapshot(buffer), m.version(buffer))
        };
        if let Some(found) = rope.and_then(|rope| tree::fold_ranges(buffer, version, &rope)) {
            return found;
        }
    }
    let Some(rules) = rules_for_buffer(buffer) else { return Vec::new() };
    let Some(rope) = manager::lock_global().rope_snapshot(buffer) else { return Vec::new() };
    folding::fold_ranges(&rope, &rules)
}

#[cfg(test)]
mod tests;
