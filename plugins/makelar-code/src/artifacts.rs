//! Live Artifact extraction, version history, diffing, and sandboxed
//! strict-CSP offline HTML/React/SVG/Mermaid/Markdown/Table preview generation
//! for Makelar Code.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use imara_diff::{Algorithm, Diff, InternedInput};
use serde_json::{json, Value};

use crate::state::{Item, ItemKind};

const STRICT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data: blob:;";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactKind {
    Html,
    React,
    Svg,
    Mermaid,
    DataTable,
    Markdown,
}

impl ArtifactKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::React => "react",
            Self::Svg => "svg",
            Self::Mermaid => "mermaid",
            Self::DataTable => "table",
            Self::Markdown => "markdown",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::React => "jsx",
            Self::Svg => "svg",
            Self::Mermaid => "mmd",
            Self::DataTable => "csv",
            Self::Markdown => "md",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub id: String,
    pub slug: String,
    pub version: usize,
    pub kind: ArtifactKind,
    pub title: String,
    pub code: String,
    pub item_id: String,
}

/// Scans assistant messages in `items` and extracts fenced artifact blocks
/// (`html`, `jsx`/`tsx`/`react`, `svg`, `mermaid`, `csv`, `artifact:table`,
/// `artifact:markdown`), automatically versioning updates to the same slug.
pub fn extract_from_items(items: &[Item]) -> Vec<Artifact> {
    let mut versions: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for item in items {
        let ItemKind::Assistant { text, .. } = &item.kind else { continue };
        for (idx, (lang, title_hint, code)) in parse_fenced_blocks(text).into_iter().enumerate() {
            let Some(kind) = classify_block(&lang, &code) else { continue };
            let title = title_hint
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| default_title(&kind, &code, out.len() + 1));
            let slug = slugify(&title);
            let ver = versions.entry(slug.clone()).and_modify(|v| *v += 1).or_insert(1);
            let version = *ver;
            out.push(Artifact {
                id: format!("{slug}-v{version}-{}-{idx}", item.id),
                slug,
                version,
                kind,
                title,
                code,
                item_id: item.id.clone(),
            });
        }
    }
    out
}

/// Finds the immediately preceding version (`version - 1`) of `artifact` with
/// the same slug, if any.
pub fn previous_version<'a>(all: &'a [Artifact], artifact: &Artifact) -> Option<&'a Artifact> {
    if artifact.version <= 1 {
        return None;
    }
    all.iter().find(|a| a.slug == artifact.slug && a.version == artifact.version - 1)
}

/// Computes a unified line diff between two versions of an artifact.
pub fn diff_versions(prev: &Artifact, next: &Artifact) -> String {
    let input = InternedInput::new(prev.code.as_str(), next.code.as_str());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let mut out = format!("--- {} (v{})\n+++ {} (v{})\n", prev.title, prev.version, next.title, next.version);
    let before: Vec<&str> = prev.code.lines().collect();
    let after: Vec<&str> = next.code.lines().collect();
    let mut b_pos = 0usize;
    let mut a_pos = 0usize;
    for hunk in diff.hunks() {
        let bs = hunk.before.start as usize;
        let be = hunk.before.end as usize;
        let as_ = hunk.after.start as usize;
        let ae = hunk.after.end as usize;
        // Include up to 2 context lines before hunk.
        let ctx_start = bs.saturating_sub(2).max(b_pos);
        for line in &before[ctx_start..bs] {
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        }
        for line in &before[bs..be] {
            out.push('-');
            out.push_str(line);
            out.push('\n');
        }
        for line in &after[as_..ae] {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        a_pos = ae;
        let ctx_end = (be + 2).min(before.len());
        for line in &before[be..ctx_end] {
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        }
        b_pos = ctx_end;
    }
    if b_pos == 0 && a_pos == 0 {
        out.push_str("(No textual differences)\n");
    }
    out
}

/// Renders a strict-CSP standalone HTML preview file on disk (safe offline
/// preview without external network/filesystem access).
#[expect(dead_code, reason = "sandboxed artifact preview, not wired up yet")]
pub fn write_sandboxed_preview(data_dir: &Path, artifact: &Artifact) -> Result<PathBuf, String> {
    write_sandboxed_preview_with_prev(data_dir, artifact, None)
}

/// Renders a strict-CSP standalone HTML preview file on disk, optionally
/// embedding a diff tab against `prev` and inlining local offline runtimes
/// from `<data_dir>/runtime/` when present.
pub fn write_sandboxed_preview_with_prev(data_dir: &Path, artifact: &Artifact, prev: Option<&Artifact>) -> Result<PathBuf, String> {
    let dir = data_dir.join("artifacts");
    fs::create_dir_all(&dir).map_err(|e| format!("create artifacts dir: {e}"))?;
    let path = dir.join(format!("{}-v{}.html", artifact.slug, artifact.version));
    let runtime_dir = data_dir.join("runtime");
    let html = render_sandboxed_html_with_runtime(artifact, prev, runtime_dir.is_dir().then_some(runtime_dir.as_path()));
    fs::write(&path, html).map_err(|e| format!("write artifact preview: {e}"))?;
    Ok(path)
}

/// Writes the raw source of an artifact into `~/Downloads` (or `dest_dir`).
pub fn download_artifact(artifact: &Artifact) -> Result<PathBuf, String> {
    let name = format!("{}-v{}.{}", artifact.slug, artifact.version, artifact.kind.extension());
    crate::history::save_export(&artifact.code, &name)
}

/// Builds a strict-CSP HTML document for previewing HTML, React/JSX, SVG,
/// Mermaid, CSV/JSON Data Tables, or Markdown safely offline.
#[cfg(test)]
pub fn render_sandboxed_html(artifact: &Artifact) -> String {
    render_sandboxed_html_with_runtime(artifact, None, None)
}

pub fn render_sandboxed_html_with_runtime(artifact: &Artifact, prev: Option<&Artifact>, runtime_dir: Option<&Path>) -> String {
    let title = html_escape(&artifact.title);
    if artifact.kind == ArtifactKind::Html && artifact.code.to_ascii_lowercase().contains("<html") {
        let body = artifact.code.clone();
        if body.to_ascii_lowercase().contains("content-security-policy") {
            return body;
        }
        if let Some(pos) = body.to_ascii_lowercase().find("<head>") {
            let mut patched = body;
            patched.insert_str(
                pos + 6,
                &format!("\n<meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_CSP}\">"),
            );
            return patched;
        }
    }

    let diff_html = prev.map(|p| render_diff_html(&diff_versions(p, artifact)));
    let (preview_html, extra_script) = match artifact.kind {
        ArtifactKind::Html => (artifact.code.clone(), String::new()),
        ArtifactKind::Svg => (
            format!("<div class=\"svg-stage\">{}</div>", artifact.code),
            String::new(),
        ),
        ArtifactKind::DataTable => (render_table_html(&artifact.code), String::new()),
        ArtifactKind::Markdown => (
            format!("<article class=\"md\">{}</article>", render_markdown_html(&artifact.code)),
            String::new(),
        ),
        ArtifactKind::Mermaid => {
            if let Some(js) = runtime_dir.and_then(|d| fs::read_to_string(d.join("mermaid.min.js")).ok()) {
                let block = format!("<div class=\"mermaid\">{}</div>", html_escape(&artifact.code));
                let script = format!(
                    "<script>{js}</script><script>if(window.mermaid){{mermaid.initialize({{startOnLoad:true,theme:'dark',securityLevel:'strict'}});}}</script>"
                );
                (block, script)
            } else {
                (render_mermaid_svg(&artifact.code), String::new())
            }
        }
        ArtifactKind::React => {
            let mount = "<div id=\"root\" class=\"react-stage\"></div><div id=\"react-err\" class=\"err\" hidden></div>".to_string();
            let encoded = serde_json::to_string(&artifact.code).unwrap_or_else(|_| "\"\"".into());
            let script = format!("<script>{MICRO_REACT_RUNTIME}\n__korupsiMountReact({encoded});</script>");
            (mount, script)
        }
    };

    let diff_tab_btn = if let Some(p) = prev {
        format!("<button class=\"tab\" data-tab=\"diff\">Diff vs v{}</button>", p.version)
    } else {
        String::new()
    };
    let diff_panel = match diff_html {
        Some(d) => format!("<section id=\"panel-diff\" class=\"panel\" hidden>{d}</section>"),
        None => String::new(),
    };
    let source_panel = format!(
        "<section id=\"panel-source\" class=\"panel\" hidden><pre><code>{}</code></pre></section>",
        html_escape(&artifact.code)
    );

    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_CSP}\">\
         <title>{title} (v{})</title>\
         <style>{ARTIFACT_CSS}</style></head>\
         <body>\
         <header class=\"bar\"><div class=\"meta\"><strong>{title}</strong><span class=\"pill\">{} · v{}</span></div>\
         <nav class=\"tabs\"><button class=\"tab active\" data-tab=\"preview\">Preview</button>\
         <button class=\"tab\" data-tab=\"source\">Source</button>{diff_tab_btn}</nav></header>\
         <main>\
         <section id=\"panel-preview\" class=\"panel\">{preview_html}</section>\
         {source_panel}{diff_panel}\
         </main>\
         <script>{TAB_SWITCH_JS}</script>{extra_script}\
         </body></html>",
        artifact.version,
        artifact.kind.as_str(),
        artifact.version,
    )
}

const ARTIFACT_CSS: &str = "\
*{box-sizing:border-box}\
body{font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;margin:0;background:#111318;color:#e6e8ee;line-height:1.55;}\
.bar{display:flex;align-items:center;justify-content:space-between;padding:10px 18px;border-bottom:1px solid #262b36;background:#161922;position:sticky;top:0;z-index:5;}\
.meta{display:flex;align-items:center;gap:10px;font-size:13px;}\
.pill{font-size:11px;padding:2px 8px;border-radius:999px;background:#232836;color:#9aa4b5;text-transform:uppercase;letter-spacing:.04em;}\
.tabs{display:flex;gap:6px;}\
.tab{background:#202533;color:#c2c9d6;border:1px solid #2f3647;border-radius:6px;padding:4px 10px;font-size:12px;cursor:pointer;}\
.tab.active{background:#3b82f6;border-color:#3b82f6;color:#fff;}\
main{padding:18px;}\
.svg-stage,.mmd-stage{display:flex;align-items:center;justify-content:center;min-height:60vh;overflow:auto;padding:12px;background:#141720;border:1px solid #242938;border-radius:10px;}\
.react-stage{background:#141720;border:1px solid #242938;border-radius:10px;padding:18px;min-height:220px;}\
.react-stage button{background:#3b82f6;color:#fff;border:none;border-radius:6px;padding:6px 12px;cursor:pointer;font-size:13px;}\
.react-stage button:hover{background:#2563eb;}\
.react-stage input,.react-stage select,.react-stage textarea{background:#0f1219;color:#e6e8ee;border:1px solid #30374a;border-radius:6px;padding:6px 8px;}\
.err{margin-top:12px;padding:12px;border-radius:8px;background:#2c161b;border:1px solid #7f1d1d;color:#fecaca;font-family:ui-monospace,monospace;font-size:12px;white-space:pre-wrap;}\
table{border-collapse:collapse;width:100%;font-size:13px;}th,td{border:1px solid #2b303b;padding:6px 10px;text-align:left;}\
th{background:#1b1f27;}pre{background:#161922;padding:14px;border-radius:8px;overflow:auto;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12px;}\
code{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12.5px;background:#1c212e;padding:1px 5px;border-radius:4px;}\
pre code{background:none;padding:0;}\
.md{max-width:780px;margin:0 auto;}.md h1,.md h2,.md h3{margin-top:1.2em;border-bottom:1px solid #242938;padding-bottom:4px;}\
.md blockquote{border-left:3px solid #3b82f6;margin:10px 0;padding:4px 12px;color:#aeb7c7;background:#161a24;border-radius:0 6px 6px 0;}\
.md a{color:#60a5fa;}\
.diff{font-family:ui-monospace,monospace;font-size:12px;background:#141720;border:1px solid #242938;border-radius:8px;overflow:auto;padding:8px 0;}\
.diff div{padding:1px 12px;white-space:pre;}.diff .add{background:#132a1d;color:#86efac;}.diff .del{background:#2e1519;color:#fca5a5;}.diff .hdr{color:#93c5fd;font-weight:600;}";

const TAB_SWITCH_JS: &str = "\
document.querySelectorAll('.tab').forEach(function(btn){\
btn.addEventListener('click',function(){\
var target=btn.getAttribute('data-tab');\
document.querySelectorAll('.tab').forEach(function(b){b.classList.toggle('active',b===btn);});\
document.querySelectorAll('.panel').forEach(function(p){p.hidden=(p.id!=='panel-'+target);});\
});});";

/// Self-contained offline Micro-React + lightweight JSX/TSX transpiler so
/// React artifacts render interactively under strict offline CSP (`default-src 'none'`).
const MICRO_REACT_RUNTIME: &str = r#"
(function(){
  const Fragment = Symbol('Fragment');
  let _hooks = [], _idx = 0, _rootComp = null, _rootEl = null;
  function renderNow(){
    if(!_rootComp || !_rootEl) return;
    _idx = 0;
    const vnode = _rootComp({});
    _rootEl.innerHTML = '';
    _rootEl.appendChild(mount(vnode));
  }
  function useState(init){
    const i = _idx++;
    if(!(i in _hooks)) _hooks[i] = typeof init === 'function' ? init() : init;
    const set = (v) => {
      _hooks[i] = typeof v === 'function' ? v(_hooks[i]) : v;
      renderNow();
    };
    return [_hooks[i], set];
  }
  function useRef(init){
    const i = _idx++;
    if(!(i in _hooks)) _hooks[i] = { current: init };
    return _hooks[i];
  }
  function useMemo(fn, deps){
    const i = _idx++;
    const prev = _hooks[i];
    if(!prev || !deps || !prev.deps || deps.some((d,k)=>d!==prev.deps[k])){
      _hooks[i] = { val: fn(), deps: deps };
    }
    return _hooks[i].val;
  }
  function useCallback(fn, deps){ return useMemo(()=>fn, deps); }
  function useEffect(fn, deps){
    const i = _idx++;
    const prev = _hooks[i];
    if(!prev || !deps || !prev.deps || deps.some((d,k)=>d!==prev.deps[k])){
      _hooks[i] = { deps: deps };
      queueMicrotask(()=>{ try{ fn(); }catch(e){} });
    }
  }
  function h(type, props){
    const children = [];
    for(let i=2;i<arguments.length;i++) flatten(arguments[i], children);
    return { type, props: props || {}, children };
  }
  function flatten(c, out){
    if(c === null || c === undefined || typeof c === 'boolean') return;
    if(Array.isArray(c)){ for(const x of c) flatten(x, out); return; }
    out.push(c);
  }
  function mount(node){
    if(node === null || node === undefined || typeof node === 'boolean') return document.createTextNode('');
    if(typeof node === 'string' || typeof node === 'number') return document.createTextNode(String(node));
    if(Array.isArray(node)){
      const f = document.createDocumentFragment();
      node.forEach(n => f.appendChild(mount(n)));
      return f;
    }
    if(node.type === Fragment){
      const f = document.createDocumentFragment();
      node.children.forEach(c => f.appendChild(mount(c)));
      return f;
    }
    if(typeof node.type === 'function'){
      return mount(node.type(Object.assign({}, node.props, { children: node.children })));
    }
    const el = document.createElement(node.type);
    for(const [k, v] of Object.entries(node.props || {})){
      if(k === 'key' || k === 'children') continue;
      if(k === 'className'){ el.className = v || ''; }
      else if(k === 'style' && v && typeof v === 'object'){ Object.assign(el.style, v); }
      else if(k.startsWith('on') && typeof v === 'function'){ el.addEventListener(k.slice(2).toLowerCase(), v); }
      else if(typeof v === 'boolean'){ if(v) el.setAttribute(k, ''); }
      else if(v !== undefined && v !== null){ el.setAttribute(k, String(v)); if(k in el) try{ el[k] = v; }catch(_){} }
    }
    for(const c of node.children) el.appendChild(mount(c));
    return el;
  }
  const React = { createElement: h, Fragment, useState, useEffect, useMemo, useRef, useCallback };
  const ReactDOM = { createRoot: (el) => ({ render: (v) => { _rootEl = el; _rootComp = () => v; renderNow(); } }) };

  // Lightweight JSX -> React.createElement transpiler for self-contained artifacts.
  function transpileJsx(src){
    let s = src
      .replace(/^\s*import\s+[\s\S]*?;\s*$/gm, '')
      .replace(/^\s*interface\s+\w+[\s\S]*?\n\}\s*$/gm, '')
      .replace(/^\s*type\s+\w+\s*=\s*[^;]+;\s*$/gm, '')
      .replace(/export\s+default\s+function\s+(\w+)/g, 'window.__EXPORT_DEFAULT = function $1')
      .replace(/export\s+default\s+/g, 'window.__EXPORT_DEFAULT = ')
      .replace(/export\s+(const|function|class)\s+/g, '$1 ');

    let i = 0, n = s.length;
    function parseCode(stopChar){
      let out = '';
      while(i < n){
        const ch = s[i];
        if(stopChar && ch === stopChar) return out;
        if(ch === '"' || ch === "'" || ch === '`'){
          out += readString();
          continue;
        }
        if(ch === '/' && s[i+1] === '/'){
          while(i < n && s[i] !== '\n') out += s[i++];
          continue;
        }
        if(ch === '/' && s[i+1] === '*'){
          out += '/*'; i += 2;
          while(i < n && !(s[i] === '*' && s[i+1] === '/')) out += s[i++];
          if(i < n){ out += '*/'; i += 2; }
          continue;
        }
        if(ch === '<' && isJsxStart(out)){
          out += parseElement();
          continue;
        }
        if(ch === '{'){
          i++; out += '{' + parseCode('}') + (i < n ? s[i++] : '');
          continue;
        }
        out += s[i++];
      }
      return out;
    }
    function isJsxStart(prev){
      const next = s[i+1];
      if(!next) return false;
      if(next === '>') return true;
      if(!/[A-Za-z]/.test(next)) return false;
      const t = prev.trimEnd();
      if(!t) return true;
      const last = t[t.length - 1];
      return '=(,[{:;!?&|+-'.includes(last) || /\b(return|case|=>)$/.test(t);
    }
    function readString(){
      const q = s[i++]; let out = q;
      while(i < n){
        const c = s[i++]; out += c;
        if(c === '\\' && i < n){ out += s[i++]; continue; }
        if(c === q) break;
      }
      return out;
    }
    function skipWs(){ while(i < n && /\s/.test(s[i])) i++; }
    function parseElement(){
      i++; // '<'
      if(s[i] === '>'){
        i++;
        const kids = parseChildren('');
        return 'React.createElement(React.Fragment,null' + (kids.length ? ',' + kids.join(',') : '') + ')';
      }
      let tag = '';
      while(i < n && /[A-Za-z0-9_.$:-]/.test(s[i])) tag += s[i++];
      const tagExpr = /^[A-Z]/.test(tag) ? tag : JSON.stringify(tag);
      const props = [];
      while(i < n){
        skipWs();
        if(s[i] === '/' && s[i+1] === '>'){ i += 2; return 'React.createElement(' + tagExpr + ',' + (props.length ? '{' + props.join(',') + '}' : 'null') + ')'; }
        if(s[i] === '>'){ i++; break; }
        if(s[i] === '{' && s.slice(i+1, i+4) === '...'){
          i++; const expr = parseCode('}'); i++;
          props.push(expr);
          continue;
        }
        let key = '';
        while(i < n && /[A-Za-z0-9_-]/.test(s[i])) key += s[i++];
        if(!key){ i++; continue; }
        skipWs();
        if(s[i] === '='){
          i++; skipWs();
          if(s[i] === '"' || s[i] === "'"){ props.push(JSON.stringify(key) + ':' + readString()); }
          else if(s[i] === '{'){ i++; const expr = parseCode('}'); i++; props.push(JSON.stringify(key) + ':' + expr); }
        } else {
          props.push(JSON.stringify(key) + ':true');
        }
      }
      const kids = parseChildren(tag);
      return 'React.createElement(' + tagExpr + ',' + (props.length ? '{' + props.join(',') + '}' : 'null') + (kids.length ? ',' + kids.join(',') : '') + ')';
    }
    function parseChildren(closingTag){
      const kids = [];
      let text = '';
      function flush(){
        const cleaned = text.replace(/\s+/g, ' ');
        if(cleaned.trim()) kids.push(JSON.stringify(cleaned));
        text = '';
      }
      while(i < n){
        if(s[i] === '<' && s[i+1] === '/'){
          flush();
          i += 2;
          while(i < n && s[i] !== '>') i++;
          if(i < n) i++;
          break;
        }
        if(s[i] === '<'){
          flush();
          kids.push(parseElement());
          continue;
        }
        if(s[i] === '{'){
          flush();
          i++;
          const expr = parseCode('}');
          if(i < n) i++;
          if(expr.trim()) kids.push('(' + expr + ')');
          continue;
        }
        text += s[i++];
      }
      return kids;
    }
    return parseCode(null);
  }

  window.__korupsiMountReact = function(source){
    const rootEl = document.getElementById('root');
    const errEl = document.getElementById('react-err');
    try {
      const compiled = transpileJsx(source);
      const fn = new Function('React','ReactDOM','useState','useEffect','useMemo','useRef','useCallback','Fragment',
        compiled + '\n;return window.__EXPORT_DEFAULT || (typeof App!=="undefined" && App) || (typeof Component!=="undefined" && Component) || null;');
      const Comp = fn(React, ReactDOM, useState, useEffect, useMemo, useRef, useCallback, Fragment);
      if(typeof Comp === 'function'){
        _rootEl = rootEl;
        _rootComp = Comp;
        renderNow();
      } else if(Comp && typeof Comp === 'object'){
        _rootEl = rootEl;
        _rootComp = () => Comp;
        renderNow();
      } else {
        errEl.hidden = false;
        errEl.textContent = 'No default export or App() component found. Inspect Source tab.';
      }
    } catch(e){
      errEl.hidden = false;
      errEl.textContent = 'Artifact render error: ' + (e && e.message ? e.message : String(e));
    }
  };
})();
"#;

/// Renders a Mermaid flowchart, state diagram, or sequence diagram directly
/// into themed inline SVG without any network dependency.
pub fn render_mermaid_svg(code: &str) -> String {
    let first_non_empty = code
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .unwrap_or_default();
    let lower = first_non_empty.to_ascii_lowercase();
    if lower.starts_with("sequencediagram") {
        return format!("<div class=\"mmd-stage\">{}</div>", render_sequence_svg(code));
    }
    if lower.starts_with("flowchart") || lower.starts_with("graph") || lower.starts_with("statediagram") {
        let horizontal = lower.contains(" lr") || lower.contains(" rl");
        return format!("<div class=\"mmd-stage\">{}</div>", render_flowchart_svg(code, horizontal));
    }
    format!(
        "<div class=\"mmd-stage\"><pre class=\"mermaid\">{}</pre></div>",
        html_escape(code)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeShape {
    Rect,
    Round,
    Diamond,
    Circle,
}

fn render_flowchart_svg(code: &str, horizontal: bool) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut labels: HashMap<String, (String, NodeShape)> = HashMap::new();
    let mut edges: Vec<(String, String, String)> = Vec::new();

    let mut ensure_node = |id: &str, label: Option<(String, NodeShape)>| {
        if !labels.contains_key(id) {
            order.push(id.to_string());
            labels.insert(id.to_string(), label.unwrap_or_else(|| (id.to_string(), NodeShape::Rect)));
        } else if let Some(lbl) = label {
            labels.insert(id.to_string(), lbl);
        }
    };

    for raw in code.lines().skip(1) {
        let line = raw.trim().trim_end_matches(';');
        if line.is_empty()
            || line.starts_with("%%")
            || line.starts_with("subgraph")
            || line == "end"
            || line.starts_with("classDef")
            || line.starts_with("class ")
            || line.starts_with("style ")
            || line.starts_with("direction ")
        {
            continue;
        }
        if let Some((lhs, edge_label, rhs)) = split_mermaid_edge(line) {
            let (lid, llbl) = parse_mermaid_node(lhs);
            let (rid, rlbl) = parse_mermaid_node(rhs);
            if !lid.is_empty() && !rid.is_empty() {
                ensure_node(&lid, llbl);
                ensure_node(&rid, rlbl);
                edges.push((lid, rid, edge_label));
            }
        } else {
            let (nid, nlbl) = parse_mermaid_node(line);
            if !nid.is_empty() && nlbl.is_some() {
                ensure_node(&nid, nlbl);
            }
        }
    }

    if order.is_empty() {
        return format!("<pre class=\"mermaid\">{}</pre>", html_escape(code));
    }

    // Topological layer assignment via BFS from root nodes.
    let mut indeg: HashMap<&str, usize> = order.iter().map(|id| (id.as_str(), 0)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (u, v, _) in &edges {
        *indeg.entry(v.as_str()).or_default() += 1;
        adj.entry(u.as_str()).or_default().push(v.as_str());
    }
    let mut layer: HashMap<&str, usize> = HashMap::new();
    let mut q: VecDeque<&str> = VecDeque::new();
    for id in &order {
        if indeg.get(id.as_str()).copied().unwrap_or(0) == 0 {
            layer.insert(id.as_str(), 0);
            q.push_back(id.as_str());
        }
    }
    if q.is_empty() {
        layer.insert(order[0].as_str(), 0);
        q.push_back(order[0].as_str());
    }
    let mut steps = 0usize;
    while let Some(u) = q.pop_front() {
        steps += 1;
        if steps > order.len() * 8 {
            break;
        }
        let lu = layer.get(u).copied().unwrap_or(0);
        for &v in adj.get(u).into_iter().flatten() {
            let next = lu + 1;
            if layer.get(v).copied().is_none_or(|cur| next > cur && next < order.len()) {
                layer.insert(v, next);
                q.push_back(v);
            }
        }
    }
    for id in &order {
        layer.entry(id.as_str()).or_insert(0);
    }

    let mut columns: HashMap<usize, Vec<&str>> = HashMap::new();
    let mut max_layer = 0usize;
    for id in &order {
        let l = layer[id.as_str()];
        max_layer = max_layer.max(l);
        columns.entry(l).or_default().push(id.as_str());
    }

    let (node_w, node_h, gap_x, gap_y) = (170.0_f64, 48.0_f64, 64.0_f64, 52.0_f64);
    let pad = 36.0_f64;
    let mut pos: HashMap<&str, (f64, f64)> = HashMap::new();
    let mut max_x = 0.0_f64;
    let mut max_y = 0.0_f64;

    for l in 0..=max_layer {
        let Some(nodes) = columns.get(&l) else { continue };
        for (idx, &id) in nodes.iter().enumerate() {
            let (x, y) = if horizontal {
                (pad + l as f64 * (node_w + gap_x), pad + idx as f64 * (node_h + gap_y))
            } else {
                (pad + idx as f64 * (node_w + gap_x), pad + l as f64 * (node_h + gap_y))
            };
            pos.insert(id, (x, y));
            max_x = max_x.max(x + node_w);
            max_y = max_y.max(y + node_h);
        }
    }

    let svg_w = (max_x + pad).max(320.0);
    let svg_h = (max_y + pad).max(160.0);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{svg_w:.0}\" height=\"{svg_h:.0}\" viewBox=\"0 0 {svg_w:.0} {svg_h:.0}\">\
         <defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\">\
         <path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#60a5fa\"/></marker></defs>"
    );

    // Draw edges first so nodes sit cleanly on top.
    for (u, v, elabel) in &edges {
        let (Some(&(ux, uy)), Some(&(vx, vy))) = (pos.get(u.as_str()), pos.get(v.as_str())) else { continue };
        let (x1, y1, x2, y2) = if horizontal {
            (ux + node_w, uy + node_h / 2.0, vx, vy + node_h / 2.0)
        } else {
            (ux + node_w / 2.0, uy + node_h, vx + node_w / 2.0, vy)
        };
        let (mx, my) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
        let d = if horizontal {
            format!("M {x1:.1} {y1:.1} C {mx:.1} {y1:.1}, {mx:.1} {y2:.1}, {x2:.1} {y2:.1}")
        } else {
            format!("M {x1:.1} {y1:.1} C {x1:.1} {my:.1}, {x2:.1} {my:.1}, {x2:.1} {y2:.1}")
        };
        svg.push_str(&format!("<path d=\"{d}\" fill=\"none\" stroke=\"#60a5fa\" stroke-width=\"1.8\" marker-end=\"url(#arrow)\"/>"));
        if !elabel.is_empty() {
            svg.push_str(&format!(
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"18\" rx=\"4\" fill=\"#111318\" stroke=\"#334155\"/>\
                 <text x=\"{mx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#cbd5e1\" font-size=\"11\" font-family=\"sans-serif\">{}</text>",
                mx - (elabel.len() as f64 * 3.6 + 8.0),
                my - 10.0,
                elabel.len() as f64 * 7.2 + 16.0,
                my + 3.0,
                html_escape(elabel)
            ));
        }
    }

    for id in &order {
        let Some(&(x, y)) = pos.get(id.as_str()) else { continue };
        let (label, shape) = &labels[id];
        let (cx, cy) = (x + node_w / 2.0, y + node_h / 2.0);
        match shape {
            NodeShape::Diamond => {
                svg.push_str(&format!(
                    "<polygon points=\"{cx:.1},{y:.1} {:.1},{cy:.1} {cx:.1},{:.1} {x:.1},{cy:.1}\" fill=\"#1e293b\" stroke=\"#60a5fa\" stroke-width=\"1.5\"/>",
                    x + node_w,
                    y + node_h
                ));
            }
            NodeShape::Circle => {
                svg.push_str(&format!(
                    "<ellipse cx=\"{cx:.1}\" cy=\"{cy:.1}\" rx=\"{:.1}\" ry=\"{:.1}\" fill=\"#1e293b\" stroke=\"#60a5fa\" stroke-width=\"1.5\"/>",
                    node_w / 2.0,
                    node_h / 2.0
                ));
            }
            NodeShape::Round => {
                svg.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{node_w:.1}\" height=\"{node_h:.1}\" rx=\"22\" fill=\"#1b2434\" stroke=\"#60a5fa\" stroke-width=\"1.5\"/>"
                ));
            }
            NodeShape::Rect => {
                svg.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{node_w:.1}\" height=\"{node_h:.1}\" rx=\"8\" fill=\"#1b2434\" stroke=\"#60a5fa\" stroke-width=\"1.5\"/>"
                ));
            }
        }
        let clipped: String = if label.chars().count() > 22 {
            format!("{}…", label.chars().take(21).collect::<String>())
        } else {
            label.clone()
        };
        svg.push_str(&format!(
            "<text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#f1f5f9\" font-size=\"12.5\" font-family=\"sans-serif\">{}</text>",
            cy + 4.5,
            html_escape(&clipped)
        ));
    }

    svg.push_str("</svg>");
    svg
}

fn render_sequence_svg(code: &str) -> String {
    let mut actors: Vec<String> = Vec::new();
    let mut msgs: Vec<(String, String, String, bool)> = Vec::new();
    let mut ensure_actor = |a: &str| {
        let a = a.trim();
        if !a.is_empty() && !actors.iter().any(|x| x == a) {
            actors.push(a.to_string());
        }
    };
    for raw in code.lines().skip(1) {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("participant ").or_else(|| line.strip_prefix("actor ")) {
            let name = rest.split(" as ").next().unwrap_or(rest).trim();
            ensure_actor(name);
            continue;
        }
        for (arrow, dashed) in [("-->>", true), ("->>", false), ("-->", true), ("->", false)] {
            if let Some((lhs, rhs_all)) = line.split_once(arrow) {
                let (rhs, text) = rhs_all.split_once(':').unwrap_or((rhs_all, ""));
                let (from, to) = (lhs.trim(), rhs.trim().trim_start_matches(['+', '-']));
                if !from.is_empty() && !to.is_empty() {
                    ensure_actor(from);
                    ensure_actor(to);
                    msgs.push((from.to_string(), to.to_string(), text.trim().to_string(), dashed));
                }
                break;
            }
        }
    }
    if actors.is_empty() {
        return format!("<pre class=\"mermaid\">{}</pre>", html_escape(code));
    }
    let col_w = 170.0_f64;
    let pad = 40.0_f64;
    let top = 24.0_f64;
    let box_w = 120.0_f64;
    let box_h = 34.0_f64;
    let row_h = 42.0_f64;
    let svg_w = (pad * 2.0 + (actors.len().saturating_sub(1) as f64) * col_w + box_w).max(320.0);
    let bottom = top + box_h + 26.0 + (msgs.len().max(1) as f64) * row_h + 20.0;
    let svg_h = bottom + 24.0;
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{svg_w:.0}\" height=\"{svg_h:.0}\" viewBox=\"0 0 {svg_w:.0} {svg_h:.0}\">\
         <defs><marker id=\"seq-arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto\">\
         <path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#60a5fa\"/></marker></defs>"
    );
    let actor_x = |name: &str| -> f64 {
        let idx = actors.iter().position(|a| a == name).unwrap_or(0);
        pad + box_w / 2.0 + idx as f64 * col_w
    };
    for actor in &actors {
        let cx = actor_x(actor);
        svg.push_str(&format!(
            "<line x1=\"{cx:.1}\" y1=\"{:.1}\" x2=\"{cx:.1}\" y2=\"{bottom:.1}\" stroke=\"#334155\" stroke-dasharray=\"5 5\" stroke-width=\"1.4\"/>\
             <rect x=\"{:.1}\" y=\"{top:.1}\" width=\"{box_w:.1}\" height=\"{box_h:.1}\" rx=\"6\" fill=\"#1b2434\" stroke=\"#60a5fa\" stroke-width=\"1.5\"/>\
             <text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#f1f5f9\" font-size=\"12.5\" font-family=\"sans-serif\">{}</text>",
            top + box_h,
            cx - box_w / 2.0,
            top + 21.0,
            html_escape(actor)
        ));
    }
    for (i, (from, to, text, dashed)) in msgs.iter().enumerate() {
        let y = top + box_h + 32.0 + i as f64 * row_h;
        let x1 = actor_x(from);
        let x2 = actor_x(to);
        let dash = if *dashed { " stroke-dasharray=\"5 4\"" } else { "" };
        svg.push_str(&format!(
            "<line x1=\"{x1:.1}\" y1=\"{y:.1}\" x2=\"{x2:.1}\" y2=\"{y:.1}\" stroke=\"#60a5fa\" stroke-width=\"1.8\"{dash} marker-end=\"url(#seq-arrow)\"/>\
             <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#cbd5e1\" font-size=\"11.5\" font-family=\"sans-serif\">{}</text>",
            (x1 + x2) / 2.0,
            y - 7.0,
            html_escape(text)
        ));
    }
    svg.push_str("</svg>");
    svg
}

fn split_mermaid_edge(line: &str) -> Option<(&str, String, &str)> {
    // Handle `A -->|label| B` and `A -.->|label| B` and `A ==>|label| B`.
    for op in ["-->", "-.->", "==>", "---"] {
        if let Some((lhs, rest)) = line.split_once(op) {
            let rest = rest.trim_start();
            if let Some(after_bar) = rest.strip_prefix('|') {
                if let Some((lbl, rhs)) = after_bar.split_once('|') {
                    return Some((lhs.trim(), lbl.trim().to_string(), rhs.trim()));
                }
            }
            return Some((lhs.trim(), String::new(), rest.trim()));
        }
    }
    // Handle `A -- label --> B`.
    if let Some((lhs, rest)) = line.split_once(" -- ") {
        if let Some((lbl, rhs)) = rest.split_once(" --> ") {
            return Some((lhs.trim(), lbl.trim().to_string(), rhs.trim()));
        }
    }
    None
}

fn parse_mermaid_node(raw: &str) -> (String, Option<(String, NodeShape)>) {
    let s = raw.trim();
    if s == "[*]" {
        return ("start_end".into(), Some(("●".into(), NodeShape::Circle)));
    }
    for (open, close, shape) in [
        ("((", "))", NodeShape::Circle),
        ("([", "])", NodeShape::Round),
        ("[", "]", NodeShape::Rect),
        ("(", ")", NodeShape::Round),
        ("{", "}", NodeShape::Diamond),
    ] {
        if let Some(pos) = s.find(open) {
            let id = s[..pos].trim();
            let rest = &s[pos + open.len()..];
            if let Some(end) = rest.rfind(close) {
                let lbl = rest[..end].trim().trim_matches('"').trim_matches('\'');
                if !id.is_empty() {
                    return (id.to_string(), Some((lbl.to_string(), shape)));
                }
            }
        }
    }
    let id: String = s.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).collect();
    (id, None)
}

/// Pure-Rust Markdown to safe HTML renderer supporting headings, fenced code
/// blocks, tables, blockquotes, lists, bold/italic/inline code, and safe URLs.
pub fn render_markdown_html(md: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = md.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if trimmed.starts_with("```") {
            i += 1;
            let mut code = String::new();
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            out.push_str(&format!("<pre><code>{}</code></pre>", html_escape(&code)));
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            out.push_str("<hr/>");
            i += 1;
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let body = inline_md(trimmed[hashes + 1..].trim());
            out.push_str(&format!("<h{hashes}>{body}</h{hashes}>"));
            i += 1;
            continue;
        }
        if let Some(q) = trimmed.strip_prefix('>') {
            let mut body = vec![inline_md(q.trim())];
            i += 1;
            while i < lines.len() {
                if let Some(next_q) = lines[i].trim().strip_prefix('>') {
                    body.push(inline_md(next_q.trim()));
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str(&format!("<blockquote>{}</blockquote>", body.join("<br/>")));
            continue;
        }
        // Markdown pipe table
        if trimmed.starts_with('|') && i + 1 < lines.len() && lines[i + 1].trim().starts_with('|') && lines[i + 1].contains("---") {
            let header = parse_md_table_row(trimmed);
            i += 2;
            out.push_str("<table><thead><tr>");
            for cell in header {
                out.push_str(&format!("<th>{}</th>", inline_md(cell)));
            }
            out.push_str("</tr></thead><tbody>");
            while i < lines.len() && lines[i].trim().starts_with('|') {
                out.push_str("<tr>");
                for cell in parse_md_table_row(lines[i].trim()) {
                    out.push_str(&format!("<td>{}</td>", inline_md(cell)));
                }
                out.push_str("</tr>");
                i += 1;
            }
            out.push_str("</tbody></table>");
            continue;
        }
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            out.push_str("<ul>");
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                    out.push_str(&format!("<li>{}</li>", inline_md(item)));
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str("</ul>");
            continue;
        }
        if is_ordered_item(trimmed).is_some() {
            out.push_str("<ol>");
            while i < lines.len() {
                if let Some(item) = is_ordered_item(lines[i].trim()) {
                    out.push_str(&format!("<li>{}</li>", inline_md(item)));
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str("</ol>");
            continue;
        }
        out.push_str(&format!("<p>{}</p>", inline_md(trimmed)));
        i += 1;
    }
    out
}

fn parse_md_table_row(line: &str) -> Vec<&str> {
    line.trim_matches('|').split('|').map(str::trim).collect()
}

fn is_ordered_item(s: &str) -> Option<&str> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && s.as_bytes().get(digits) == Some(&b'.') && s.as_bytes().get(digits + 1) == Some(&b' ') {
        Some(&s[digits + 2..])
    } else {
        None
    }
}

fn inline_md(s: &str) -> String {
    let mut out = String::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            if let Some(rel) = s[i + 1..].find('`') {
                out.push_str(&format!("<code>{}</code>", html_escape(&s[i + 1..i + 1 + rel])));
                i += rel + 2;
                continue;
            }
        }
        if s[i..].starts_with("**") {
            if let Some(rel) = s[i + 2..].find("**") {
                out.push_str(&format!("<strong>{}</strong>", html_escape(&s[i + 2..i + 2 + rel])));
                i += rel + 4;
                continue;
            }
        }
        if bytes[i] == b'[' {
            if let Some(mid) = s[i + 1..].find("](") {
                let after = i + 1 + mid + 2;
                if let Some(end) = s[after..].find(')') {
                    let label = &s[i + 1..i + 1 + mid];
                    let href = s[after..after + end].trim();
                    if href.starts_with("https://") || href.starts_with("http://") {
                        out.push_str(&format!(
                            "<a href=\"{}\" rel=\"noopener noreferrer\">{}</a>",
                            html_escape(href),
                            html_escape(label)
                        ));
                        i = after + end + 1;
                        continue;
                    }
                }
            }
        }
        let Some(ch) = s[i..].chars().next() else { break };
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
        i += ch.len_utf8();
    }
    out
}

fn render_diff_html(diff: &str) -> String {
    let mut out = String::from("<div class=\"diff\">");
    for line in diff.lines() {
        let cls = if line.starts_with("+++") || line.starts_with("---") {
            "hdr"
        } else if line.starts_with('+') {
            "add"
        } else if line.starts_with('-') {
            "del"
        } else {
            ""
        };
        if cls.is_empty() {
            out.push_str(&format!("<div>{}</div>", html_escape(line)));
        } else {
            out.push_str(&format!("<div class=\"{cls}\">{}</div>", html_escape(line)));
        }
    }
    out.push_str("</div>");
    out
}

pub fn to_json(artifacts: &[Artifact]) -> Value {
    Value::Array(
        artifacts
            .iter()
            .rev()
            .take(20)
            .map(|a| {
                json!({
                    "id": a.id,
                    "slug": a.slug,
                    "version": a.version,
                    "kind": a.kind.as_str(),
                    "title": a.title,
                    "lines": a.code.lines().count(),
                })
            })
            .collect(),
    )
}

fn parse_fenced_blocks(text: &str) -> Vec<(String, Option<String>, String)> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(info) = trimmed.strip_prefix("```") {
            let info = info.trim();
            let mut parts = info.splitn(2, char::is_whitespace);
            let lang = parts.next().unwrap_or_default().to_ascii_lowercase();
            let rest = parts.next().map(str::trim).unwrap_or_default();
            let title_hint = parse_title_attr(rest);
            let mut body = String::new();
            for inner in lines.by_ref() {
                if inner.trim_start().starts_with("```") {
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(inner);
            }
            if !body.trim().is_empty() {
                out.push((lang, title_hint, body));
            }
        }
    }
    out
}

fn parse_title_attr(info: &str) -> Option<String> {
    if let Some(rest) = info.strip_prefix("title=") {
        let cleaned = rest.trim().trim_matches('"').trim_matches('\'');
        return (!cleaned.is_empty()).then(|| cleaned.to_string());
    }
    if let Some(pos) = info.find("title=") {
        let rest = &info[pos + 6..];
        let cleaned = rest.trim().trim_matches('"').trim_matches('\'');
        return (!cleaned.is_empty()).then(|| cleaned.to_string());
    }
    None
}

fn classify_block(lang: &str, code: &str) -> Option<ArtifactKind> {
    match lang {
        "html" | "htm" | "artifact:html" if code.contains('<') && code.len() >= 24 => Some(ArtifactKind::Html),
        "svg" | "artifact:svg" if code.contains("<svg") => Some(ArtifactKind::Svg),
        "mermaid" | "artifact:mermaid" => Some(ArtifactKind::Mermaid),
        "csv" | "tsv" | "artifact:table" if code.lines().count() >= 2 => Some(ArtifactKind::DataTable),
        "jsx" | "tsx" | "react" | "artifact:react" if code.contains('<') && code.len() >= 40 => Some(ArtifactKind::React),
        "artifact:markdown" | "artifact:md" => Some(ArtifactKind::Markdown),
        _ => None,
    }
}

fn default_title(kind: &ArtifactKind, code: &str, ordinal: usize) -> String {
    if *kind == ArtifactKind::Html {
        let lower = code.to_ascii_lowercase();
        if let (Some(a), Some(b)) = (lower.find("<title>"), lower.find("</title>")) {
            if b > a + 7 {
                let t = code[a + 7..b].trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    match kind {
        ArtifactKind::Html => format!("HTML Preview {ordinal}"),
        ArtifactKind::React => format!("React Component {ordinal}"),
        ArtifactKind::Svg => format!("SVG Graphic {ordinal}"),
        ArtifactKind::Mermaid => format!("Mermaid Diagram {ordinal}"),
        ArtifactKind::DataTable => format!("Data Table {ordinal}"),
        ArtifactKind::Markdown => format!("Document {ordinal}"),
    }
}

fn render_table_html(csv: &str) -> String {
    let mut rows = csv.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = rows.next() else { return String::new() };
    let sep = if header.contains('\t') { '\t' } else { ',' };
    let mut out = String::from("<table><thead><tr>");
    for cell in header.split(sep) {
        out.push_str(&format!("<th>{}</th>", html_escape(cell.trim().trim_matches('"'))));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for cell in row.split(sep) {
            out.push_str(&format!("<td>{}</td>", html_escape(cell.trim().trim_matches('"'))));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    out
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() { "artifact".into() } else { trimmed.to_string() }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_versions_and_injects_strict_csp() {
        let items = vec![
            Item {
                id: "i1".into(),
                kind: ItemKind::Assistant {
                    text: "Here is v1:\n```html title=\"Dashboard\"\n<html><head></head><body><h1>V1</h1></body></html>\n```".into(),
                    streaming: false,
                },
            },
            Item {
                id: "i2".into(),
                kind: ItemKind::Assistant {
                    text: "Updated v2:\n```html title=\"Dashboard\"\n<html><head></head><body><h1>V2</h1></body></html>\n```\nAnd table:\n```csv title=\"Metrics\"\nname,ms\nscroll,2.1\n```".into(),
                    streaming: false,
                },
            },
        ];
        let found = extract_from_items(&items);
        assert_eq!(found.len(), 3);
        assert_eq!((found[0].slug.as_str(), found[0].version), ("dashboard", 1));
        assert_eq!((found[1].slug.as_str(), found[1].version), ("dashboard", 2));
        assert_eq!(found[2].kind, ArtifactKind::DataTable);
        assert_eq!(previous_version(&found, &found[1]), Some(&found[0]));
        let d = diff_versions(&found[0], &found[1]);
        assert!(d.contains("-<html><head></head><body><h1>V1</h1></body></html>"));
        assert!(d.contains("+<html><head></head><body><h1>V2</h1></body></html>"));

        let html = render_sandboxed_html(&found[1]);
        assert!(html.contains("Content-Security-Policy"));
        assert!(html.contains("default-src 'none'"));

        let tbl = render_sandboxed_html(&found[2]);
        assert!(tbl.contains("<table>") && tbl.contains("<th>name</th>") && tbl.contains("<td>2.1</td>"));
    }

    #[test]
    fn renders_mermaid_flowchart_and_sequence_to_inline_svg() {
        let flow = Artifact {
            id: "m1".into(),
            slug: "flow".into(),
            version: 1,
            kind: ArtifactKind::Mermaid,
            title: "Architecture".into(),
            code: "flowchart LR\n  A[Editor] -->|RPC| B(Makelar)\n  B --> C{Engine}".into(),
            item_id: "i1".into(),
        };
        let html = render_sandboxed_html(&flow);
        assert!(html.contains("<svg "));
        assert!(html.contains("Editor") && html.contains("Makelar") && html.contains("RPC"));
        assert!(html.contains("<polygon "));
        assert!(html.contains("default-src 'none'"));

        let seq = Artifact {
            id: "m2".into(),
            slug: "seq".into(),
            version: 1,
            kind: ArtifactKind::Mermaid,
            title: "Auth Flow".into(),
            code: "sequenceDiagram\n  User->>App: Sign in\n  App-->>User: Token".into(),
            item_id: "i2".into(),
        };
        let seq_html = render_sandboxed_html(&seq);
        assert!(seq_html.contains("<svg "));
        assert!(seq_html.contains("Sign in") && seq_html.contains("Token"));
    }

    #[test]
    fn renders_react_with_offline_runtime_and_markdown_elements() {
        let react_v1 = Artifact {
            id: "r1".into(),
            slug: "counter".into(),
            version: 1,
            kind: ArtifactKind::React,
            title: "Counter".into(),
            code: "export default function App(){ const [n, setN] = useState(0); return <button onClick={()=>setN(n+1)}>{n}</button>; }".into(),
            item_id: "i1".into(),
        };
        let react_v2 = Artifact {
            version: 2,
            id: "r2".into(),
            code: "export default function App(){ const [n, setN] = useState(1); return <button onClick={()=>setN(n+1)}>Count: {n}</button>; }".into(),
            ..react_v1.clone()
        };
        let html = render_sandboxed_html_with_runtime(&react_v2, Some(&react_v1), None);
        assert!(html.contains("__korupsiMountReact"));
        assert!(html.contains("data-tab=\"diff\"") && html.contains("Diff vs v1"));
        assert!(html.contains("default-src 'none'"));

        let md = Artifact {
            id: "d1".into(),
            slug: "notes".into(),
            version: 1,
            kind: ArtifactKind::Markdown,
            title: "Notes".into(),
            code: "# Title\n\n- **Bold** item with `code` and [link](https://example.com)\n- [xss](javascript:alert(1))\n\n| A | B |\n|---|---|\n| 1 | 2 |".into(),
            item_id: "i3".into(),
        };
        let md_html = render_sandboxed_html(&md);
        assert!(md_html.contains("<h1>Title</h1>"));
        assert!(md_html.contains("<strong>Bold</strong>"));
        assert!(md_html.contains("<code>code</code>"));
        assert!(md_html.contains("href=\"https://example.com\""));
        assert!(!md_html.contains("href=\"javascript:"));
        assert!(md_html.contains("<table><thead><tr><th>A</th><th>B</th></tr></thead>"));
    }
}
