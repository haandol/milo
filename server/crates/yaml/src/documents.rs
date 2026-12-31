//! The nodes of a text.

use std::collections::HashMap;
use std::ops::Index;

use crate::error::Error;
use crate::parser::{Event, Parser, Properties};
use crate::reader::Mark;
use crate::resolve;
use crate::scanner::ScalarStyle;

/// The documents of a text, with their nodes in one arena: an alias may name an anchor of an earlier document.
#[derive(Debug, Default)]
pub struct Documents {
    nodes: Vec<Node>,
    /// The outermost node of each document. A document without content has an empty scalar.
    pub roots: Vec<NodeId>,
}

/// A node of the [`Documents`] that gave the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(usize);

#[derive(Debug)]
pub struct Node {
    pub content: Content,
    /// The tag written before the node, a tag of YAML's own as `!!str` however it is written. The non-specific tag `!`
    /// is not kept.
    pub tag: Option<String>,
    pub anchor: Option<String>,
    /// Where the node begins, with its anchor and tag, in lines and characters from one. A node that is left empty
    /// stands behind the indicator that calls for it or in front of what follows.
    pub line: usize,
    pub column: usize,
}

#[derive(Debug)]
pub enum Content {
    Scalar {
        value: String,
        style: ScalarStyle,
    },
    Sequence {
        items: Vec<NodeId>,
        /// Whether it is written in brackets.
        flow: bool,
    },
    Mapping {
        /// Each key and its value, in the order of the text, repeated keys too.
        pairs: Vec<(NodeId, NodeId)>,
        /// Whether it is written in braces, or is a single pair in the brackets of a sequence.
        flow: bool,
    },
    Alias {
        name: String,
        /// The node of that anchor. It may be a collection that holds the alias.
        target: NodeId,
    },
}

impl Node {
    /// The tag of the node: the one written before it, or the one its content implies, in YAML 1.1's understanding of
    /// plain scalars. An alias has none.
    pub fn resolved_tag(&self) -> Option<&str> {
        if self.tag.is_some() {
            return self.tag.as_deref();
        }
        match &self.content {
            Content::Scalar { value, style: ScalarStyle::Plain } => Some(resolve::plain_tag(value)),
            Content::Scalar { .. } => Some("!!str"),
            Content::Sequence { .. } => Some("!!seq"),
            Content::Mapping { .. } => Some("!!map"),
            Content::Alias { .. } => None,
        }
    }
}

impl Documents {
    /// All nodes, each before those it holds, in the order of the text.
    pub fn nodes(&self) -> impl Iterator<Item = (NodeId, &Node)> {
        self.nodes.iter().enumerate().map(|(index, node)| (NodeId(index), node))
    }
}

impl Index<NodeId> for Documents {
    type Output = Node;

    fn index(&self, id: NodeId) -> &Node {
        &self.nodes[id.0]
    }
}

/// Reads all documents of a text, which is UTF-8, or UTF-16 with a byte order mark. A text in which a node stands
/// inside more than `max_depth` collections is refused, so that the caller may follow the nodes by recursion.
pub fn parse(text: &[u8], max_depth: usize) -> Result<Documents, Error> {
    let mut composer =
        Composer { documents: Documents::default(), anchors: HashMap::new(), open: Vec::new(), max_depth };
    let mut parser = Parser::new(text);
    loop {
        match parser.next()? {
            Event::DocumentStart | Event::DocumentEnd => {}
            Event::StreamEnd => return Ok(composer.documents),
            Event::SequenceEnd | Event::MappingEnd => {
                composer.open.pop();
            }
            Event::Alias { name, start } => {
                let Some(&target) = composer.anchors.get(&name) else {
                    return Err(Error { line: None, problem: format!("unknown anchor '{name}' referenced") });
                };
                composer.add(Content::Alias { name, target }, Properties::default(), start)?;
            }
            Event::Scalar { value, style, properties, start } => {
                composer.add(Content::Scalar { value, style }, properties, start)?;
            }
            Event::SequenceStart { flow, properties, start } => {
                composer.open(Content::Sequence { items: Vec::new(), flow }, properties, start)?;
            }
            Event::MappingStart { flow, properties, start } => {
                composer.open(Content::Mapping { pairs: Vec::new(), flow }, properties, start)?;
            }
        }
    }
}

struct Composer {
    documents: Documents,
    /// The last node of each anchor.
    anchors: HashMap<String, NodeId>,
    /// The collections that are not complete, outermost first.
    open: Vec<OpenCollection>,
    max_depth: usize,
}

struct OpenCollection {
    id: NodeId,
    /// The key of a mapping whose value is still to come.
    key: Option<NodeId>,
}

impl Composer {
    /// Adds a node to the innermost open collection, or as the root of a document.
    fn add(&mut self, content: Content, properties: Properties, start: Mark) -> Result<NodeId, Error> {
        let line = start.line + 1;
        if self.open.len() > self.max_depth {
            let problem = format!("exceeded max depth of {}", self.max_depth);
            return Err(Error { line: Some(line), problem });
        }
        let id = NodeId(self.documents.nodes.len());
        let Properties { anchor, tag } = properties;
        if let Some(anchor) = &anchor {
            self.anchors.insert(anchor.clone(), id);
        }
        let tag = tag.filter(|tag| tag != "!").map(resolve::short_tag);
        self.documents.nodes.push(Node { content, tag, anchor, line, column: start.column + 1 });

        let Some(OpenCollection { id: parent, key }) = self.open.last_mut() else {
            self.documents.roots.push(id);
            return Ok(id);
        };
        match (&mut self.documents.nodes[parent.0].content, key.take()) {
            (Content::Mapping { pairs, .. }, Some(key)) => pairs.push((key, id)),
            (Content::Mapping { .. }, None) => *key = Some(id),
            (Content::Sequence { items, .. }, _) => items.push(id),
            (Content::Scalar { .. } | Content::Alias { .. }, _) => unreachable!("only collections are opened"),
        }
        Ok(id)
    }

    /// Adds a collection that holds the nodes to come until it is complete.
    fn open(&mut self, content: Content, properties: Properties, start: Mark) -> Result<(), Error> {
        let id = self.add(content, properties, start)?;
        self.open.push(OpenCollection { id, key: None });
        Ok(())
    }
}
