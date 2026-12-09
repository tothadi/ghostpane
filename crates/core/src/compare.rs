//! Compare mode: two tabs (A and B) driven with the same actions. This module pairs their page
//! outlines (see [`crate::snapshot`]): lines both pages have become one line with one reference that
//! means the element in each page, lines only one page has are marked, and lines that differ only in
//! their name, value or state are shown as changed. The pairing is a patience diff of the outlines'
//! lines, so it works on the accessibility tree, not on the HTML: two builds of a UI that produce
//! different markup (a template engine and React) still pair up.

use std::collections::HashMap;

/// One line of an outline.
struct Line<'a> {
    depth: usize,
    /// The line without its indent, its leading `- ` and its reference, e.g. `button "Save"`.
    body: &'a str,
    /// The line's reference number (`e12` is 12), if it has one.
    reference: Option<usize>,
}

impl Line<'_> {
    /// The role, e.g. `button`, or `text:` for visible text.
    fn role(&self) -> &str {
        self.body.split(' ').next().unwrap_or("")
    }
}

fn parse(outline: &str) -> Vec<Line<'_>> {
    outline
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let trimmed = line.trim_start_matches(' ');
            let depth = (line.len() - trimmed.len()) / 2;
            let mut body = trimmed.strip_prefix("- ").unwrap_or(trimmed);
            let mut reference = None;
            if let Some(start) = body.rfind(" [ref=e")
                && body.ends_with(']')
                && let Ok(n) = body[start + 7..body.len() - 1].parse::<usize>()
            {
                reference = Some(n);
                body = &body[..start];
            }
            Line { depth, body, reference }
        })
        .collect()
}

/// How a line of the paired outline came about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pairing {
    /// The same in both pages.
    Same { a: usize, b: usize },
    /// The same role in the same place, with a different name, value or state.
    Changed { a: usize, b: usize },
    OnlyA(usize),
    OnlyB(usize),
}

/// Two outlines paired up.
#[derive(Debug, Default)]
pub struct PairOutline {
    /// The paired outline, with references `e1..` that mean the element in each page.
    pub text: String,
    /// `refs[n - 1]` is what pair reference `e{n}` means: the reference in A and the one in B (as
    /// numbers, `e12` is 12). One of them is `None` for an element only one page has.
    pub refs: Vec<(Option<usize>, Option<usize>)>,
    pub same: usize,
    pub changed: usize,
    pub only_a: usize,
    pub only_b: usize,
    /// What differs, line by line: changed lines and lines only one page has, in outline order, with
    /// their depth and a short description (for reports).
    pub differences: Vec<String>,
}

/// Pairs the outlines of page A and page B (as [`crate::snapshot::format`] writes them).
pub fn pair_outlines(a: &str, b: &str) -> PairOutline {
    let la = parse(a);
    let lb = parse(b);
    let ka: Vec<&str> = la.iter().map(|l| l.body).collect();
    let kb: Vec<&str> = lb.iter().map(|l| l.body).collect();
    let roles_a: Vec<&str> = la.iter().map(Line::role).collect();
    let roles_b: Vec<&str> = lb.iter().map(Line::role).collect();
    let pairing = pair(&ka, &kb, &roles_a, &roles_b);

    let mut out = PairOutline::default();
    for p in pairing {
        let (depth, marker, body, refs) = match p {
            Pairing::Same { a, b } => {
                out.same += 1;
                (la[a].depth, "- ", la[a].body.to_string(), (la[a].reference, lb[b].reference))
            }
            Pairing::Changed { a, b } => {
                out.changed += 1;
                out.differences.push(format!("changed: {} → {}", la[a].body, lb[b].body));
                (la[a].depth, "~ ", format!("{} → {}", la[a].body, lb[b].body), (la[a].reference, lb[b].reference))
            }
            Pairing::OnlyA(a) => {
                out.only_a += 1;
                out.differences.push(format!("only in A: {}", la[a].body));
                (la[a].depth, "- [A only] ", la[a].body.to_string(), (la[a].reference, None))
            }
            Pairing::OnlyB(b) => {
                out.only_b += 1;
                out.differences.push(format!("only in B: {}", lb[b].body));
                (lb[b].depth, "- [B only] ", lb[b].body.to_string(), (None, lb[b].reference))
            }
        };
        out.text.push_str(&"  ".repeat(depth));
        out.text.push_str(marker);
        out.text.push_str(&body);
        if refs.0.is_some() || refs.1.is_some() {
            out.refs.push(refs);
            out.text.push_str(&format!(" [ref=e{}]", out.refs.len()));
        }
        out.text.push('\n');
    }
    out
}

/// Pairs two sequences of keys: equal keys pair up (patience diff), and in each stretch between
/// them, keys of the same role pair up in order as changed.
pub fn pair(a: &[&str], b: &[&str], roles_a: &[&str], roles_b: &[&str]) -> Vec<Pairing> {
    let mut ops = Vec::new();
    diff(a, b, 0, a.len(), 0, b.len(), &mut ops);
    // `ops`: equal pairs in order. Between two of them lies a stretch of A lines and B lines.
    let mut out = Vec::new();
    let (mut ia, mut ib) = (0, 0);
    for (ea, eb) in ops.into_iter().chain([(a.len(), b.len())]) {
        stretch(ia..ea, ib..eb, roles_a, roles_b, &mut out);
        if ea < a.len() {
            out.push(Pairing::Same { a: ea, b: eb });
        }
        ia = ea + 1;
        ib = eb + 1;
    }
    out
}

/// Lines between two equal pairs: same roles pair up in order (changed), the rest is one-sided.
fn stretch(
    ra: std::ops::Range<usize>,
    rb: std::ops::Range<usize>,
    roles_a: &[&str],
    roles_b: &[&str],
    out: &mut Vec<Pairing>,
) {
    // Greedy, in order: each A line takes the first unused B line of its role after the last one taken.
    let mut partner: Vec<Option<usize>> = vec![None; ra.len()];
    let mut next_b = rb.start;
    for (k, i) in ra.clone().enumerate() {
        if let Some(j) = (next_b..rb.end).find(|&j| roles_b[j] == roles_a[i]) {
            partner[k] = Some(j);
            next_b = j + 1;
        }
    }
    let mut jb = rb.start;
    for (k, i) in ra.clone().enumerate() {
        match partner[k] {
            Some(j) => {
                while jb < j {
                    out.push(Pairing::OnlyB(jb));
                    jb += 1;
                }
                out.push(Pairing::Changed { a: i, b: j });
                jb = j + 1;
            }
            None => out.push(Pairing::OnlyA(i)),
        }
    }
    while jb < rb.end {
        out.push(Pairing::OnlyB(jb));
        jb += 1;
    }
}

/// Above this many cells, a stretch without unique anchors isn't searched for a longest common
/// subsequence: its lines count as different.
const LCS_MAX_CELLS: usize = 4_000_000;

/// Patience diff of `a[a0..a1]` and `b[b0..b1]`: appends the equal pairs, in order.
fn diff(a: &[&str], b: &[&str], mut a0: usize, mut a1: usize, mut b0: usize, mut b1: usize, out: &mut Vec<(usize, usize)>) {
    // Common prefix and suffix.
    while a0 < a1 && b0 < b1 && a[a0] == b[b0] {
        out.push((a0, b0));
        a0 += 1;
        b0 += 1;
    }
    let mut tail = Vec::new();
    while a0 < a1 && b0 < b1 && a[a1 - 1] == b[b1 - 1] {
        a1 -= 1;
        b1 -= 1;
        tail.push((a1, b1));
    }
    if a0 < a1 && b0 < b1 {
        // Keys that occur once in each side are anchors; the longest chain of them in order splits the rest.
        let mut seen: HashMap<&str, (usize, usize, usize, usize)> = HashMap::new();
        for (i, k) in a.iter().enumerate().take(a1).skip(a0) {
            let e = seen.entry(k).or_insert((0, 0, 0, 0));
            e.0 += 1;
            e.1 = i;
        }
        for (j, k) in b.iter().enumerate().take(b1).skip(b0) {
            if let Some(e) = seen.get_mut(k) {
                e.2 += 1;
                e.3 = j;
            }
        }
        let mut unique: Vec<(usize, usize)> =
            seen.values().filter(|e| e.0 == 1 && e.2 == 1).map(|e| (e.1, e.3)).collect();
        unique.sort_unstable();
        let anchors = longest_increasing(&unique);
        if anchors.is_empty() {
            lcs(a, b, a0, a1, b0, b1, out);
        } else {
            let (mut pa, mut pb) = (a0, b0);
            for (i, j) in anchors {
                diff(a, b, pa, i, pb, j, out);
                out.push((i, j));
                pa = i + 1;
                pb = j + 1;
            }
            diff(a, b, pa, a1, pb, b1, out);
        }
    }
    out.extend(tail.into_iter().rev());
}

/// The longest chain of pairs whose second elements increase (the pairs come sorted by the first).
fn longest_increasing(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    // Patience sorting: `tops[k]` is the index of the smallest last element of a chain of length k + 1.
    let mut tops: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];
    for (i, &(_, j)) in pairs.iter().enumerate() {
        let k = tops.partition_point(|&t| pairs[t].1 < j);
        prev[i] = k.checked_sub(1).map(|p| tops[p]);
        if k == tops.len() {
            tops.push(i);
        } else {
            tops[k] = i;
        }
    }
    let mut chain = Vec::new();
    let mut at = tops.last().copied();
    while let Some(i) = at {
        chain.push(pairs[i]);
        at = prev[i];
    }
    chain.reverse();
    chain
}

/// Longest common subsequence of a stretch without anchors (dynamic programming), if it's small enough.
fn lcs(a: &[&str], b: &[&str], a0: usize, a1: usize, b0: usize, b1: usize, out: &mut Vec<(usize, usize)>) {
    let (n, m) = (a1 - a0, b1 - b0);
    if n * m > LCS_MAX_CELLS {
        return;
    }
    // `len[i][j]`: LCS length of a[a0 + i..a1] and b[b0 + j..b1].
    let w = m + 1;
    let mut len = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            len[i * w + j] = if a[a0 + i] == b[b0 + j] {
                len[(i + 1) * w + j + 1] + 1
            } else {
                len[(i + 1) * w + j].max(len[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[a0 + i] == b[b0 + j] {
            out.push((a0 + i, b0 + j));
            i += 1;
            j += 1;
        } else if len[(i + 1) * w + j] >= len[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "\
- banner
  - link \"Home\" [ref=e1]
  - link \"Docs\" [ref=e2]
- main
  - heading \"Orders\" [level=1]
  - button \"Save\" [ref=e3]
  - text: Beta [ref=e4]
  - list
    - listitem
      - text: Order 1 [ref=e5]
";

    const B: &str = "\
- banner
  - link \"Home\" [ref=e1]
  - link \"Documentation\" [ref=e2]
- main
  - heading \"Orders\" [level=1]
  - button \"Save\" [ref=e3]
  - button \"Export\" [ref=e4]
  - list
    - listitem
      - text: Order 1 [ref=e5]
";

    #[test]
    fn pairs_outlines() {
        let p = pair_outlines(A, B);
        assert_eq!(
            p.text,
            "\
- banner
  - link \"Home\" [ref=e1]
  ~ link \"Docs\" → link \"Documentation\" [ref=e2]
- main
  - heading \"Orders\" [level=1]
  - button \"Save\" [ref=e3]
  - [A only] text: Beta [ref=e4]
  - [B only] button \"Export\" [ref=e5]
  - list
    - listitem
      - text: Order 1 [ref=e6]
"
        );
        assert_eq!(
            p.refs,
            vec![(Some(1), Some(1)), (Some(2), Some(2)), (Some(3), Some(3)), (Some(4), None), (None, Some(4)), (Some(5), Some(5))]
        );
        assert_eq!((p.same, p.changed, p.only_a, p.only_b), (8, 1, 1, 1));
        assert_eq!(
            p.differences,
            vec!["changed: link \"Docs\" → link \"Documentation\"", "only in A: text: Beta", "only in B: button \"Export\""]
        );
    }

    #[test]
    fn identical_outlines_pair_line_by_line() {
        let p = pair_outlines(A, A);
        assert_eq!((p.same, p.changed, p.only_a, p.only_b), (10, 0, 0, 0));
        assert_eq!(p.refs.len(), 5);
        assert!(p.refs.iter().enumerate().all(|(i, r)| *r == (Some(i + 1), Some(i + 1))));
    }

    #[test]
    fn repeated_lines_pair_in_order() {
        // No unique anchors: the longest common subsequence decides.
        let a = ["x", "y", "x", "y"];
        let b = ["x", "x", "y"];
        let roles = ["r"; 4];
        let p = pair(&a, &b, &roles, &roles[..3]);
        let same = p.iter().filter(|p| matches!(p, Pairing::Same { .. })).count();
        assert_eq!(same, 3);
    }

    #[test]
    fn moved_block() {
        let a = ["h1", "p1", "h2", "p2"];
        let b = ["h2", "p2", "h1", "p1"];
        let roles = ["r"; 4];
        let p = pair(&a, &b, &roles, &roles);
        // One block pairs up; the other shows as gone from one place and new in the other.
        let same = p.iter().filter(|p| matches!(p, Pairing::Same { .. })).count();
        let one_sided = p.iter().filter(|p| matches!(p, Pairing::OnlyA(_) | Pairing::OnlyB(_))).count();
        assert_eq!((same, one_sided, p.len()), (2, 4, 6), "{p:?}");
    }
}
