//! Compare mode's report: what a pair's steps found, as `report.json` and a self-contained
//! `report.html` next to the step images (no scripts or files from elsewhere: it opens from disk).

use serde::Serialize;
use std::fmt::Write as _;

/// One step on a pair, as the report shows it.
#[derive(Clone, Debug, Serialize)]
pub struct StepRecord {
    /// 1, 2, ...
    pub n: usize,
    /// Milliseconds since the pair was opened.
    pub at_ms: u64,
    pub tool: String,
    pub detail: String,
    pub reason: Option<String>,
    pub url_a: String,
    pub url_b: String,
    pub title_a: String,
    pub title_b: String,
    /// What differs, one line each (empty: nothing).
    pub differences: Vec<String>,
    /// The share of differing pixels (0 to 1) when the pixels were compared.
    pub pixels: Option<f64>,
    /// Regions of differing pixels (x, y, width, height; CSS pixels).
    pub regions: Vec<[u32; 4]>,
    /// File names of the step's images next to the report: page A, page B and the difference.
    pub image_a: Option<String>,
    pub image_b: Option<String>,
    pub image_diff: Option<String>,
}

/// A pair's report.
#[derive(Debug, Serialize)]
pub struct Report<'a> {
    pub pair: u32,
    /// When the pair was opened (UTC, `2026-12-09T13-30-00Z`).
    pub opened: &'a str,
    pub url_a: &'a str,
    pub url_b: &'a str,
    pub steps: &'a [StepRecord],
    /// Steps recorded but left out (a pair keeps its first steps only).
    pub steps_dropped: usize,
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A file name the report links to: only what the step writer makes.
fn file(name: &Option<String>) -> Option<&str> {
    name.as_deref().filter(|n| n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'))
}

pub fn html(r: &Report) -> String {
    let differing = r.steps.iter().filter(|s| !s.differences.is_empty()).count();
    let mut h = String::new();
    let _ = write!(
        h,
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>GhostPane compare report: pair {pair}</title>
<style>
:root {{ color-scheme: light dark; --line: #8884; --muted: #888; --accent: #10b981; --bad: #e11d48; }}
body {{ font: 14px/1.45 system-ui, sans-serif; margin: 0 auto; padding: 24px; max-width: 1600px; }}
h1 {{ font-size: 20px; font-weight: 600; margin: 0 0 4px; }}
.meta {{ color: var(--muted); margin-bottom: 20px; }}
.meta code {{ font-size: 13px; }}
.summary {{ display: flex; gap: 24px; margin: 0 0 24px; }}
.summary div {{ border: 1px solid var(--line); border-radius: 10px; padding: 10px 14px; }}
.summary b {{ display: block; font-size: 22px; font-weight: 600; font-variant-numeric: tabular-nums; }}
.step {{ border: 1px solid var(--line); border-radius: 12px; padding: 14px 16px; margin: 0 0 16px; }}
.step h2 {{ font-size: 15px; font-weight: 600; margin: 0; display: flex; gap: 10px; align-items: baseline; }}
.step h2 .n {{ color: var(--muted); font-variant-numeric: tabular-nums; }}
.step h2 .t {{ margin-left: auto; color: var(--muted); font-weight: 400; font-size: 13px; }}
.status {{ font-size: 12px; font-weight: 500; padding: 1px 8px; border-radius: 99px; }}
.same {{ color: var(--accent); border: 1px solid var(--accent); }}
.differs {{ color: var(--bad); border: 1px solid var(--bad); }}
.reason {{ color: var(--muted); margin: 2px 0 8px; }}
ul {{ margin: 6px 0 10px; padding-left: 18px; }}
li {{ font-family: ui-monospace, monospace; font-size: 12.5px; white-space: pre-wrap; word-break: break-word; }}
.shots {{ display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; }}
.shots figure {{ margin: 0; }}
.shots img {{ width: 100%; border: 1px solid var(--line); border-radius: 6px; display: block; }}
.shots figcaption {{ color: var(--muted); font-size: 12px; margin-top: 4px; word-break: break-all; }}
</style></head><body>
<h1>Compare report: pair {pair}</h1>
<div class="meta">Opened {opened} UTC · A <code>{url_a}</code> · B <code>{url_b}</code></div>
<div class="summary"><div><b>{steps}</b>steps</div><div><b>{differing}</b>with differences</div>{dropped}</div>
"#,
        pair = r.pair,
        opened = esc(r.opened),
        url_a = esc(r.url_a),
        url_b = esc(r.url_b),
        steps = r.steps.len(),
        dropped = if r.steps_dropped > 0 {
            format!("<div><b>{}</b>more steps not kept</div>", r.steps_dropped)
        } else {
            String::new()
        },
    );
    for s in r.steps {
        let status = if s.differences.is_empty() {
            r#"<span class="status same">same</span>"#
        } else {
            r#"<span class="status differs">differs</span>"#
        };
        let _ = write!(
            h,
            r#"<section class="step" id="step-{n}"><h2><span class="n">{n}</span>{tool} {detail} {status}<span class="t">{at:.1} s</span></h2>"#,
            n = s.n,
            tool = esc(&s.tool),
            detail = esc(&s.detail),
            at = s.at_ms as f64 / 1000.0,
        );
        if let Some(reason) = &s.reason {
            let _ = write!(h, r#"<div class="reason">{}</div>"#, esc(reason));
        }
        if !s.differences.is_empty() {
            h.push_str("<ul>");
            for d in &s.differences {
                let _ = write!(h, "<li>{}</li>", esc(d.trim_start()));
            }
            h.push_str("</ul>");
        }
        let shots = [(&s.image_a, "A", &s.url_a), (&s.image_b, "B", &s.url_b), (&s.image_diff, "Difference", &String::new())];
        if shots.iter().any(|(f, ..)| file(f).is_some()) {
            h.push_str(r#"<div class="shots">"#);
            for (f, label, url) in shots {
                if let Some(f) = file(f) {
                    let caption = if url.is_empty() { label.to_string() } else { format!("{label} · {}", esc(url)) };
                    let _ = write!(h, r#"<figure><img loading="lazy" src="{f}" alt="{label}"><figcaption>{caption}</figcaption></figure>"#);
                }
            }
            h.push_str("</div>");
        }
        h.push_str("</section>\n");
    }
    h.push_str("</body></html>\n");
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(n: usize, differences: Vec<String>) -> StepRecord {
        StepRecord {
            n,
            at_ms: 1500,
            tool: "click".into(),
            detail: "e4".into(),
            reason: Some("Load <data>".into()),
            url_a: "http://a/".into(),
            url_b: "http://b/".into(),
            title_a: "T".into(),
            title_b: "T".into(),
            differences,
            pixels: None,
            regions: vec![],
            image_a: Some("step-001-a.jpg".into()),
            image_b: Some("../../etc/passwd".into()),
            image_diff: None,
        }
    }

    #[test]
    fn report_escapes_page_text_and_links_only_its_files() {
        let steps = vec![step(1, vec![]), step(2, vec!["only in B: button \"<script>\"".into()])];
        let r = Report { pair: 1, opened: "2026-12-09T13-30-00Z", url_a: "http://a/", url_b: "http://b/", steps: &steps, steps_dropped: 0 };
        let h = html(&r);
        assert!(h.contains("<b>2</b>steps") && h.contains("<b>1</b>with differences"));
        assert!(h.contains("Load &lt;data&gt;") && h.contains("&quot;&lt;script&gt;&quot;"));
        assert!(!h.contains("<script>"));
        assert!(h.contains(r#"src="step-001-a.jpg""#) && !h.contains("passwd"));
    }
}
