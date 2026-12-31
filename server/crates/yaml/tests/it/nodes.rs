use std::thread;

use yaml::{Content, Documents, Error, Node, parse};

fn problem(text: &str, max_depth: usize) -> String {
    parse(text.as_bytes(), max_depth).unwrap_err().to_string()
}

fn read(text: &str) -> Documents {
    parse(text.as_bytes(), 10).unwrap()
}

fn nodes(documents: &Documents) -> impl Iterator<Item = &Node> {
    documents.nodes().map(|(_, node)| node)
}

#[test]
fn a_text_is_refused_past_the_depth_the_caller_reads() {
    assert!(parse(b"a", 0).is_ok());
    assert!(parse(b"[a, {b: [c]}]", 3).is_ok());
    assert!(parse(b"- - []\n- {}", 2).is_ok());
    let expected = Error { line: Some(2), problem: "exceeded max depth of 2".to_owned() };
    assert_eq!(parse(b"[a,\n {b: [c]}]", 2).unwrap_err(), expected);
    assert_eq!(parse(b"a:\n  b: {c: d}", 2).unwrap_err(), expected);
    assert_eq!(problem("[]\n--- []\n--- [[]]", 0), "yaml: line 3: exceeded max depth of 0");
}

#[test]
fn collections_nest_ten_thousand_levels_at_most() {
    let flow = |levels| "[".repeat(levels) + &"]".repeat(levels);
    let block = |levels| "- ".repeat(levels) + "a";
    for text in [flow(10_000), block(10_000), "{a: ".repeat(10_000) + "b" + &"}".repeat(10_000)] {
        assert_eq!(parse(text.as_bytes(), usize::MAX).unwrap().roots.len(), 1);
    }
    for text in [flow(10_001), block(10_001), "{a: ".repeat(10_001), format!("a: {}", flow(1_000_000))] {
        assert_eq!(problem(&text, usize::MAX), "yaml: exceeded max depth of 10000");
    }
}

#[test]
fn nesting_takes_no_stack() {
    let read = || {
        let text = "- ".repeat(5_000) + &"[".repeat(5_000) + &"]".repeat(5_000);
        assert_eq!(parse(text.as_bytes(), usize::MAX).unwrap().nodes().count(), 10_000);
    };
    thread::Builder::new().stack_size(64 << 10).spawn(read).unwrap().join().unwrap();
}

#[test]
fn an_alias_names_the_last_node_of_its_anchor() {
    let documents = read("- &a 1\n- &a [*a, *a]\n---\n- *a");
    let ids: Vec<_> = documents.nodes().map(|(id, _)| id).collect();
    let targets = nodes(&documents).filter_map(|node| match node.content {
        Content::Alias { target, .. } => Some(target),
        _ => None,
    });
    // The list holds aliases of itself, and the second document one of the first document's node.
    assert_eq!(targets.collect::<Vec<_>>(), [ids[2]; 3]);
    assert_eq!(documents.roots, [ids[0], ids[5]]);
    assert_eq!(problem("a: *b\nc: &b d", 10), "yaml: unknown anchor 'b' referenced");
}

#[test]
fn a_node_tells_its_written_tag_from_the_implied_one() {
    let documents = read("- 1\n- !!str 1\n- !<tag:yaml.org,2002:int> 1\n- !mine 1\n- ! 1\n- '1'");
    let tags: Vec<_> = nodes(&documents).map(|node| (node.tag.as_deref(), node.resolved_tag())).collect();
    let expected = [
        (None, Some("!!seq")),
        (None, Some("!!int")),
        (Some("!!str"), Some("!!str")),
        (Some("!!int"), Some("!!int")),
        (Some("!mine"), Some("!mine")),
        (None, Some("!!int")),
        (None, Some("!!str")),
    ];
    assert_eq!(tags, expected);
}

#[test]
fn an_empty_value_of_a_pair_in_brackets_stands_at_its_colon() {
    for text in ["[a: ]", "[a: , b]", "[[a: ], [b, c: ]]", "[\n  a: # b\n]", "[\n# a\n   \n      \\b    c: ]"] {
        let colon = text.lines().enumerate().find_map(|(line, content)| Some((line + 1, content.find(':')? + 1)));
        let documents = read(text);
        let empty = nodes(&documents)
            .find(|node| matches!(&node.content, Content::Scalar { value, .. } if value.is_empty()));
        assert_eq!(empty.map(|node| (node.line, node.column)), colon, "{text:?}");
    }
}
