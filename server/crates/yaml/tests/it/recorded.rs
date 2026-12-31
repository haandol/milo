//! Texts for every rule of the scanner, the parser and the plain scalars, with the nodes each was recorded to have or
//! the problem it was recorded to be refused for.

use serde::Deserialize;
use yaml::{Content, Documents, NodeId, ScalarStyle};

/// A text, in `hex` if it is no UTF-8, with either an error or its nodes, which refer to each other by their place.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Case {
    text: String,
    hex: Option<String>,
    error: Option<String>,
    roots: Vec<usize>,
    nodes: Vec<String>,
}

#[test]
fn reads_the_recorded_texts() {
    let cases: Vec<Case> = jsjson::decode(include_bytes!("../../testdata/nodes.json")).unwrap();
    assert!(cases.len() > 1000);
    for case in cases {
        let text = case.hex.map_or(case.text.into_bytes(), |hex| hex::decode(hex).unwrap());
        let shown = String::from_utf8_lossy(&text);
        match yaml::parse(&text, 1000) {
            Err(error) => assert_eq!(Some(error.to_string()), case.error, "{shown:?}"),
            Ok(documents) => {
                assert_eq!(case.error, None, "{shown:?}");
                assert_eq!(describe(&documents), (case.roots, case.nodes), "{shown:?}");
            }
        }
    }
}

/// The places of the roots, and each node as `line:column kind tag &anchor` with its value or the nodes it holds.
/// `tagged` marks a tag that the text writes.
fn describe(documents: &Documents) -> (Vec<usize>, Vec<String>) {
    let ids: Vec<NodeId> = documents.nodes().map(|(id, _)| id).collect();
    let place = |id: &NodeId| ids.iter().position(|known| known == id).unwrap();
    let nodes = documents.nodes().map(|(_, node)| {
        let (kind, content) = match &node.content {
            Content::Scalar { value, style } => (style_name(*style).to_owned(), format!(" = {value}")),
            Content::Alias { name, target } => (format!("alias of {}", place(target)), format!(" = {name}")),
            Content::Sequence { items, flow } => (
                format!("{} sequence", form(*flow)),
                items.iter().map(|item| format!(" {}", place(item))).collect(),
            ),
            Content::Mapping { pairs, flow } => {
                let held = pairs.iter().map(|(key, value)| format!(" {} {}", place(key), place(value)));
                (format!("{} mapping", form(*flow)), held.collect())
            }
        };
        let tagged = if node.tag.is_some() { " tagged" } else { "" };
        let tag = node.resolved_tag().map(|tag| format!(" {tag}")).unwrap_or_default();
        let anchor = node.anchor.as_ref().map(|anchor| format!(" &{anchor}")).unwrap_or_default();
        format!("{}:{} {kind}{tagged}{tag}{anchor}{content}", node.line, node.column)
    });
    (documents.roots.iter().map(place).collect(), nodes.collect())
}

fn style_name(style: ScalarStyle) -> &'static str {
    match style {
        ScalarStyle::Plain => "plain",
        ScalarStyle::SingleQuoted => "single-quoted",
        ScalarStyle::DoubleQuoted => "double-quoted",
        ScalarStyle::Literal => "literal",
        ScalarStyle::Folded => "folded",
    }
}

fn form(flow: bool) -> &'static str {
    if flow { "flow" } else { "block" }
}
