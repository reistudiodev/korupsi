//! Merge conflicts in a file, as `Git/GitConflict.swift`: the text split
//! into common parts and conflict hunks (`<<<<<<<`, optional `|||||||` base,
//! `=======`, `>>>>>>>`), and the text with hunks resolved.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// 1-based lines of the `<<<<<<<` and `>>>>>>>` markers.
    pub start_line: usize,
    pub end_line: usize,
    pub current_label: String,
    pub incoming_label: String,
    pub current: Vec<String>,
    /// diff3 style only.
    pub base: Option<Vec<String>>,
    pub incoming: Vec<String>,
    /// The hunk as written, markers included.
    pub raw: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Common(Vec<String>),
    Conflict(Hunk),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Current,
    Incoming,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFile {
    pub segments: Vec<Segment>,
    pub trailing_newline: bool,
}

/// The label after a 7-character marker ("" for a bare marker); `None` if
/// `line` isn't that marker. `=======` takes no label.
fn marker(line: &str, ch: char) -> Option<String> {
    let rest = line.strip_prefix(&ch.to_string().repeat(7))?;
    if rest.is_empty() || rest == "\r" {
        return Some(String::new());
    }
    if ch == '=' {
        return None;
    }
    Some(rest.strip_prefix(' ')?.trim_end_matches(['\r', '\n']).to_owned())
}

impl ConflictFile {
    pub fn parse(text: &str) -> Self {
        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        let trailing_newline = lines.last().is_some_and(String::is_empty);
        if trailing_newline {
            lines.pop();
        }
        let mut segments = Vec::new();
        let mut common: Vec<String> = Vec::new();
        let mut i = 0;
        'outer: while i < lines.len() {
            let Some(current_label) = marker(&lines[i], '<') else {
                common.push(lines[i].clone());
                i += 1;
                continue;
            };
            let (mut current, mut base, mut incoming): (Vec<String>, Option<Vec<String>>, Vec<String>) = (vec![], None, vec![]);
            let mut section = 0; // 0 current, 1 base, 2 incoming
            let mut j = i + 1;
            while j < lines.len() {
                let line = &lines[j];
                if section == 0 && marker(line, '|').is_some() {
                    section = 1;
                    base = Some(Vec::new());
                } else if section < 2 && marker(line, '=').as_deref() == Some("") {
                    section = 2;
                } else if section == 2 && marker(line, '>').is_some() {
                    if !common.is_empty() {
                        segments.push(Segment::Common(std::mem::take(&mut common)));
                    }
                    segments.push(Segment::Conflict(Hunk {
                        start_line: i + 1,
                        end_line: j + 1,
                        current_label: current_label.clone(),
                        incoming_label: marker(line, '>').unwrap_or_default(),
                        current: std::mem::take(&mut current),
                        base: base.take(),
                        incoming: std::mem::take(&mut incoming),
                        raw: lines[i..=j].to_vec(),
                    }));
                    i = j + 1;
                    continue 'outer;
                } else {
                    match section {
                        0 => current.push(line.clone()),
                        1 => base.get_or_insert_with(Vec::new).push(line.clone()),
                        _ => incoming.push(line.clone()),
                    }
                }
                j += 1;
            }
            // Unterminated: not a conflict after all.
            common.push(lines[i].clone());
            i += 1;
        }
        if !common.is_empty() {
            segments.push(Segment::Common(common));
        }
        Self { segments, trailing_newline }
    }

    pub fn hunks(&self) -> impl Iterator<Item = &Hunk> {
        self.segments.iter().filter_map(|s| match s {
            Segment::Conflict(h) => Some(h),
            Segment::Common(_) => None,
        })
    }

    /// The text with hunk `index` resolved; the others stay as they are.
    pub fn resolving(&self, index: usize, with: Resolution) -> String {
        self.render(|i, hunk| (i == index).then(|| pick(hunk, with)))
    }

    pub fn resolving_all(&self, with: Resolution) -> String {
        self.render(|_, hunk| Some(pick(hunk, with)))
    }

    fn render(&self, replace: impl Fn(usize, &Hunk) -> Option<Vec<String>>) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut index = 0;
        for segment in &self.segments {
            match segment {
                Segment::Common(lines) => out.extend(lines.iter().cloned()),
                Segment::Conflict(hunk) => {
                    out.extend(replace(index, hunk).unwrap_or_else(|| hunk.raw.clone()));
                    index += 1;
                }
            }
        }
        out.join("\n") + if self.trailing_newline { "\n" } else { "" }
    }
}

fn pick(hunk: &Hunk, with: Resolution) -> Vec<String> {
    match with {
        Resolution::Current => hunk.current.clone(),
        Resolution::Incoming => hunk.incoming.clone(),
        Resolution::Both => hunk.current.iter().chain(&hunk.incoming).cloned().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "a\n<<<<<<< HEAD\nmine\n||||||| base\norig\n=======\ntheirs\n>>>>>>> feature\nb\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> feature\n";

    #[test]
    fn parses_and_resolves() {
        let f = ConflictFile::parse(TEXT);
        let hunks: Vec<_> = f.hunks().collect();
        assert_eq!(hunks.len(), 2);
        assert_eq!((hunks[0].start_line, hunks[0].end_line), (2, 8));
        assert_eq!(hunks[0].current_label, "HEAD");
        assert_eq!(hunks[0].incoming_label, "feature");
        assert_eq!(hunks[0].base.as_deref(), Some(&["orig".to_string()][..]));
        assert_eq!(hunks[1].base, None);
        assert_eq!(f.resolving_all(Resolution::Current), "a\nmine\nb\nx\n");
        assert_eq!(f.resolving_all(Resolution::Both), "a\nmine\ntheirs\nb\nx\ny\n");
        let one = f.resolving(1, Resolution::Incoming);
        assert!(one.starts_with("a\n<<<<<<< HEAD\nmine\n") && one.ends_with("b\ny\n"));
    }

    #[test]
    fn unterminated_markers_are_text() {
        let f = ConflictFile::parse("<<<<<<< HEAD\nx\n");
        assert_eq!(f.hunks().count(), 0);
        assert_eq!(f.resolving_all(Resolution::Current), "<<<<<<< HEAD\nx\n");
    }
}
