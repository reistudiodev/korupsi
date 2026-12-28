//! Lanes for the commit graph, as `Git/GitGraphLayout.swift`: each commit
//! sits in a lane; lines run between a row's top (`IntoNode`), its node
//! (`OutOfNode`, toward the parents) and straight through (`Through`).
//! Colors are indexes the UI maps to a palette.

use crate::Commit;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SegmentKind {
    /// From the row's top to the node: a child coming in.
    IntoNode,
    /// From the node to the row's bottom: toward a parent.
    OutOfNode,
    /// Top to bottom in this lane: another branch passing by.
    Through,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Segment {
    pub kind: SegmentKind,
    pub lane: usize,
    pub color: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRow {
    pub lane: usize,
    pub color: usize,
    pub segments: Vec<Segment>,
    pub lane_count: usize,
}

/// One row per commit, for commits in `git log --topo-order` order.
pub fn layout(commits: &[Commit]) -> Vec<GraphRow> {
    let mut lanes: Vec<Option<&str>> = Vec::new();
    let mut colors: Vec<usize> = Vec::new();
    let mut next_color = 0;
    let mut rows = Vec::with_capacity(commits.len());

    fn free_lane(lanes: &mut Vec<Option<&str>>, colors: &mut Vec<usize>) -> usize {
        if let Some(i) = lanes.iter().position(Option::is_none) {
            return i;
        }
        lanes.push(None);
        colors.push(0);
        lanes.len() - 1
    }

    for commit in commits {
        let hash = commit.hash.as_str();
        let before = lanes.clone();
        let mut segments = Vec::new();
        for (i, h) in before.iter().enumerate() {
            if *h == Some(hash) {
                segments.push(Segment { kind: SegmentKind::IntoNode, lane: i, color: colors[i] });
            }
        }
        let lane = match before.iter().position(|h| *h == Some(hash)) {
            Some(existing) => existing,
            None => {
                let l = free_lane(&mut lanes, &mut colors);
                colors[l] = next_color;
                next_color += 1;
                l
            }
        };
        let color = colors[lane];
        for slot in lanes.iter_mut().filter(|h| **h == Some(hash)) {
            *slot = None;
        }
        if let Some(first) = commit.parents.first() {
            match lanes.iter().position(|h| *h == Some(first.as_str())) {
                Some(j) => segments.push(Segment { kind: SegmentKind::OutOfNode, lane: j, color: colors[j] }),
                None => {
                    lanes[lane] = Some(first.as_str());
                    segments.push(Segment { kind: SegmentKind::OutOfNode, lane, color });
                }
            }
            for parent in &commit.parents[1..] {
                let j = match lanes.iter().position(|h| *h == Some(parent.as_str())) {
                    Some(j) => j,
                    None => {
                        let j = free_lane(&mut lanes, &mut colors);
                        lanes[j] = Some(parent.as_str());
                        colors[j] = next_color;
                        next_color += 1;
                        j
                    }
                };
                segments.push(Segment { kind: SegmentKind::OutOfNode, lane: j, color: colors[j] });
            }
        }
        for (i, h) in before.iter().enumerate() {
            if h.is_some() && *h != Some(hash) && i < lanes.len() && lanes[i] == *h {
                segments.push(Segment { kind: SegmentKind::Through, lane: i, color: colors[i] });
            }
        }
        let width = before.len().max(lanes.len()).max(lane + 1);
        while lanes.last() == Some(&None) {
            lanes.pop();
            colors.pop();
        }
        rows.push(GraphRow { lane, color, segments, lane_count: width });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            author: String::new(),
            time: 0,
            subject: String::new(),
            refs: Vec::new(),
            is_head: false,
        }
    }

    #[test]
    fn a_merge_opens_and_closes_a_lane() {
        // m merges b into a; both come from root.
        let rows = layout(&[c("m", &["a", "b"]), c("a", &["root"]), c("b", &["root"]), c("root", &[])]);
        assert_eq!(rows.iter().map(|r| r.lane).collect::<Vec<_>>(), [0, 0, 1, 0]);
        assert_eq!(rows[0].lane_count, 2);
        assert!(rows[1].segments.iter().any(|s| s.kind == SegmentKind::Through && s.lane == 1));
        // b's lane joins root's lane.
        assert!(rows[2].segments.contains(&Segment { kind: SegmentKind::OutOfNode, lane: 0, color: rows[0].color }));
        assert_ne!(rows[0].color, rows[2].color);
        // b's lane closed once it joined root's.
        assert_eq!(rows[3].lane_count, 1);
    }

    #[test]
    fn a_straight_history_stays_in_one_lane() {
        let rows = layout(&[c("3", &["2"]), c("2", &["1"]), c("1", &[])]);
        assert!(rows.iter().all(|r| r.lane == 0 && r.lane_count == 1 && r.color == 0));
    }
}
