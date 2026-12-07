//! Text outline of a page from its accessibility tree (`Accessibility.getFullAXTree`), with short
//! references (`e1`, `e2`, ...) on the elements an agent can act on and on visible text (many sites
//! make plain `div`s clickable, which the accessibility tree can't tell). A reference maps to the
//! node's `backendDOMNodeId`, which DevTools DOM methods accept directly.

use serde_json::Value;
use std::collections::HashMap;

/// Roles an agent clicks, types into or picks from: these get a reference.
const INTERACTIVE: &[&str] = &[
    "button",
    "checkbox",
    "combobox",
    "link",
    "listbox",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "PopUpButton",
    "radio",
    "searchbox",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textbox",
    "treeitem",
];

/// Containers that only group other nodes: not printed, their children move up a level.
const TRANSPARENT: &[&str] = &["generic", "none", "presentation", "InlineTextBox", "LineBreak", "RootWebArea"];

/// Roles whose name (or, for fields, value) is their text: their text children would only repeat it.
const NAMED_BY_CONTENT: &[&str] = &[
    "button",
    "cell",
    "columnheader",
    "combobox",
    "heading",
    "label",
    "link",
    "menuitem",
    "option",
    "rowheader",
    "searchbox",
    "tab",
    "textbox",
    "treeitem",
];

const MAX_NAME: usize = 160;
const MAX_LINES: usize = 5000;

pub struct Snapshot {
    /// One line per printed node, indented by depth.
    pub text: String,
    /// `refs[n - 1]` is the backend DOM node id of reference `e{n}`.
    pub refs: Vec<i64>,
    /// `labels[n - 1]` names reference `e{n}` for people, e.g. `button "Load data"`.
    pub labels: Vec<String>,
    /// True when the outline was cut at [`MAX_LINES`].
    pub truncated: bool,
}

struct Node<'a> {
    raw: &'a Value,
    children: Vec<&'a str>,
}

pub fn format(tree: &Value) -> Snapshot {
    let nodes: Vec<&Value> = tree["nodes"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let mut by_id: HashMap<&str, Node> = HashMap::new();
    for n in &nodes {
        let Some(id) = n["nodeId"].as_str() else { continue };
        let children = n["childIds"]
            .as_array()
            .map(|c| c.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        by_id.insert(id, Node { raw: n, children });
    }
    let mut out = Snapshot { text: String::new(), refs: Vec::new(), labels: Vec::new(), truncated: false };
    let mut lines = 0;
    // The root is the node without a parent (the first one in Chrome's output).
    if let Some(root) = nodes.iter().find(|n| n.get("parentId").is_none()).and_then(|n| n["nodeId"].as_str()) {
        walk(&by_id, root, 0, false, &mut out, &mut lines);
    }
    out
}

fn text_of(v: &Value) -> String {
    match &v["value"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn clip(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > MAX_NAME {
        format!("{}…", s.chars().take(MAX_NAME).collect::<String>())
    } else {
        s
    }
}

fn property<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node["properties"]
        .as_array()?
        .iter()
        .find(|p| p["name"] == name)
        .map(|p| &p["value"]["value"])
}

fn walk(
    by_id: &HashMap<&str, Node>,
    id: &str,
    depth: usize,
    skip_text: bool,
    out: &mut Snapshot,
    lines: &mut usize,
) {
    let Some(node) = by_id.get(id) else { return };
    let raw = node.raw;
    let role = text_of(&raw["role"]);
    let name = clip(&text_of(&raw["name"]));
    let ignored = raw["ignored"].as_bool().unwrap_or(false);

    let mut child_depth = depth;
    let mut child_skip_text = false;
    let printable = !ignored && !TRANSPARENT.contains(&role.as_str());
    let is_text = role == "StaticText";
    let is_image = role == "image" || role == "img";
    // Text and images that only repeat their parent's name, and unnamed images, add nothing.
    let redundant = (is_text || is_image) && (skip_text || name.is_empty());
    if printable && !redundant {
        if *lines >= MAX_LINES {
            out.truncated = true;
            return;
        }
        *lines += 1;
        let indent = "  ".repeat(depth);
        if is_text {
            let mut line = format!("{indent}- text: {name}");
            if let Some(backend) = raw["backendDOMNodeId"].as_i64() {
                out.refs.push(backend);
                out.labels.push(format!("\"{name}\""));
                line.push_str(&format!(" [ref=e{}]", out.refs.len()));
            }
            out.text.push_str(&line);
            out.text.push('\n');
        } else {
            let mut line = format!("{indent}- {role}");
            if !name.is_empty() {
                line.push_str(&format!(" \"{}\"", name.replace('"', "'")));
            }
            let value = clip(&text_of(&raw["value"]));
            if !value.is_empty() && value != name {
                line.push_str(&format!(" value=\"{}\"", value.replace('"', "'")));
            }
            if let Some(level) = property(raw, "level") {
                line.push_str(&format!(" [level={level}]"));
            }
            for flag in ["checked", "selected", "expanded", "pressed"] {
                if let Some(v) = property(raw, flag) {
                    let v = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                    if v != "false" {
                        line.push_str(&format!(" [{flag}={v}]"));
                    }
                }
            }
            if property(raw, "disabled").and_then(Value::as_bool) == Some(true) {
                line.push_str(" [disabled]");
            }
            if INTERACTIVE.contains(&role.as_str())
                && let Some(backend) = raw["backendDOMNodeId"].as_i64()
            {
                out.refs.push(backend);
                out.labels.push(if name.is_empty() { role.clone() } else { format!("{role} \"{name}\"") });
                line.push_str(&format!(" [ref=e{}]", out.refs.len()));
            }
            out.text.push_str(&line);
            out.text.push('\n');
            child_depth = depth + 1;
            let has_text = !name.is_empty() || !value.is_empty();
            child_skip_text = has_text && (NAMED_BY_CONTENT.contains(&role.as_str()) || INTERACTIVE.contains(&role.as_str()));
        }
    } else if !printable {
        child_skip_text = skip_text;
    }
    for child in &node.children {
        walk(by_id, child, child_depth, child_skip_text, out, lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, parent: Option<&str>, role: &str, name: &str, children: &[&str], backend: i64) -> Value {
        let mut n = json!({
            "nodeId": id,
            "ignored": false,
            "role": {"type": "role", "value": role},
            "name": {"type": "computedString", "value": name},
            "childIds": children,
            "backendDOMNodeId": backend,
        });
        if let Some(p) = parent {
            n["parentId"] = json!(p);
        }
        n
    }

    #[test]
    fn outline_with_refs() {
        let mut heading = node("3", Some("2"), "heading", "Liverpool 2-1 Sunderland", &["4"], 30);
        heading["properties"] = json!([{"name": "level", "value": {"type": "integer", "value": 1}}]);
        let tree = json!({"nodes": [
            node("1", None, "RootWebArea", "Match", &["2"], 10),
            node("2", Some("1"), "generic", "", &["3", "5", "7", "8", "9"], 20),
            heading,
            node("4", Some("3"), "StaticText", "Liverpool 2-1 Sunderland", &[], 40),
            node("5", Some("2"), "link", "Lineups", &["6"], 50),
            node("6", Some("5"), "StaticText", "Lineups", &[], 60),
            node("7", Some("2"), "textbox", "Search", &[], 70),
            node("8", Some("2"), "StaticText", "D. Szoboszlai", &[], 80),
            node("9", Some("2"), "image", "", &[], 90),
        ]});
        let snap = format(&tree);
        assert_eq!(
            snap.text,
            "- heading \"Liverpool 2-1 Sunderland\" [level=1]\n- link \"Lineups\" [ref=e1]\n- textbox \"Search\" [ref=e2]\n- text: D. Szoboszlai [ref=e3]\n"
        );
        assert_eq!(snap.refs, vec![50, 70, 80]);
        assert_eq!(snap.labels, vec!["link \"Lineups\"", "textbox \"Search\"", "\"D. Szoboszlai\""]);
        assert!(!snap.truncated);
    }
}
