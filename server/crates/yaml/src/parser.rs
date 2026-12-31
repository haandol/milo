//! The events of a text: its tokens by the grammar of YAML.
//!
//! The grammar is a machine of states, so nesting takes no stack of the thread.

use std::mem;

use crate::comments::Heads;
use crate::error::Fault;
use crate::reader::Mark;
use crate::scanner::{ScalarStyle, Scanner, Token, TokenKind};

pub(crate) enum Event {
    DocumentStart,
    DocumentEnd,
    StreamEnd,
    Alias { name: String, start: Mark },
    Scalar { value: String, style: ScalarStyle, properties: Properties, start: Mark },
    SequenceStart { flow: bool, properties: Properties, start: Mark },
    SequenceEnd,
    MappingStart { flow: bool, properties: Properties, start: Mark },
    MappingEnd,
}

impl Event {
    fn empty_scalar(properties: Properties, start: Mark) -> Event {
        Event::Scalar { value: String::new(), style: ScalarStyle::Plain, properties, start }
    }
}

/// What stands in front of a node's content.
#[derive(Default)]
pub(crate) struct Properties {
    pub anchor: Option<String>,
    /// The tag with its handle replaced, `!` for the non-specific one.
    pub tag: Option<String>,
}

/// What the parser expects next.
#[derive(Clone, Copy)]
enum State {
    /// The first document, which needs no `---`.
    FirstDocument,
    Document,
    DocumentContent,
    DocumentEnd,
    BlockNode,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceEntry {
        first: bool,
    },
    /// The key, the value and the end of a pair that stands in a flow sequence without braces.
    FlowPairKey,
    FlowPairValue,
    FlowPairEnd,
    FlowMappingKey {
        first: bool,
    },
    FlowMappingValue,
    /// The value of a key without a `:`.
    FlowMappingNoValue,
}

/// Where a node stands, which decides how a collection may be written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Block,
    /// In a pair of a block mapping, where a block sequence need not be indented.
    BlockPair,
    Flow,
}

const DEFAULT_TAG_DIRECTIVES: [(&str, &str); 2] = [("!", "!"), ("!!", "tag:yaml.org,2002:")];

pub(crate) struct Parser<'t> {
    scanner: Scanner<'t>,
    state: State,
    /// The states to return to when the open productions end.
    states: Vec<State>,
    /// Where the open collections begin.
    collections: Vec<Mark>,
    /// The handles of tags in the document and what they stand for.
    tag_directives: Vec<(String, String)>,
}

impl<'t> Parser<'t> {
    pub fn new(text: &'t [u8]) -> Parser<'t> {
        Parser {
            scanner: Scanner::new(text),
            state: State::FirstDocument,
            states: Vec::new(),
            collections: Vec::new(),
            tag_directives: Vec::new(),
        }
    }

    /// The next event. After [`Event::StreamEnd`] or a fault there is none.
    pub fn next(&mut self) -> Result<Event, Fault> {
        let event = self.parse();
        match (event, self.scanner.put_aside.take()) {
            (Ok(event), None) => Ok(event),
            (Ok(_), Some(fault)) => Err(fault),
            (Err(fault), earlier) => Err(fault.after(earlier)),
        }
    }

    fn parse(&mut self) -> Result<Event, Fault> {
        match self.state {
            State::FirstDocument => self.first_document(),
            State::Document => self.document(),
            State::DocumentContent => self.document_content(),
            State::DocumentEnd => self.document_end(),
            State::BlockNode => self.node(Context::Block),
            State::BlockSequenceEntry => self.block_sequence_entry(),
            State::IndentlessSequenceEntry => self.indentless_sequence_entry(),
            State::BlockMappingKey => self.block_mapping_key(),
            State::BlockMappingValue => self.block_mapping_value(),
            State::FlowSequenceEntry { first } => self.flow_sequence_entry(first),
            State::FlowPairKey => self.flow_pair_key(),
            State::FlowPairValue => self.flow_pair_value(),
            State::FlowPairEnd => {
                // A problem in what follows is reported before a missing comma.
                self.scanner.peek()?;
                self.state = State::FlowSequenceEntry { first: false };
                Ok(Event::MappingEnd)
            }
            State::FlowMappingKey { first } => self.flow_mapping_key(first),
            State::FlowMappingValue => self.flow_mapping_value(),
            State::FlowMappingNoValue => {
                let at = self.scanner.peek()?.start;
                self.empty_scalar(at, State::FlowMappingKey { first: false })
            }
        }
    }

    /// Returns to the state around the production that ends.
    fn leave(&mut self) {
        self.state = self.states.pop().expect("a state is kept for every open production");
    }

    /// The node that stands here, after which the parser is in state `next`.
    fn node_then(&mut self, context: Context, next: State) -> Result<Event, Fault> {
        self.states.push(next);
        self.node(context)
    }

    /// A node that is left empty, after which the parser is in state `next`.
    fn empty_scalar(&mut self, start: Mark, next: State) -> Result<Event, Fault> {
        self.state = next;
        Ok(Event::empty_scalar(Properties::default(), start))
    }

    fn first_document(&mut self) -> Result<Event, Fault> {
        self.scanner.peek()?;
        self.scanner.take();
        // A problem among the first tokens is reported before the document is looked at.
        if let Some(fault) = self.scanner.put_aside.take() {
            return Err(fault);
        }
        match self.scanner.peek()?.kind {
            TokenKind::VersionDirective { .. }
            | TokenKind::TagDirective { .. }
            | TokenKind::DocumentStart
            | TokenKind::StreamEnd => self.document(),
            _ => {
                self.directives()?;
                // The comments up to an empty line are the document's.
                if self.scanner.comments.heads.detached {
                    self.scanner.comments.heads = Heads::default();
                }
                self.states.push(State::DocumentEnd);
                self.state = State::BlockNode;
                Ok(Event::DocumentStart)
            }
        }
    }

    /// A document that begins with directives or `---`, or the end of the text.
    fn document(&mut self) -> Result<Event, Fault> {
        while self.scanner.peek()?.kind == TokenKind::DocumentEnd {
            self.scanner.take();
        }
        if self.scanner.peek()?.kind == TokenKind::StreamEnd {
            return Ok(Event::StreamEnd);
        }
        self.directives()?;
        let token = self.scanner.peek()?;
        if token.kind != TokenKind::DocumentStart {
            return Err(Fault::of_grammar("did not find expected <document start>", None, token.start));
        }
        self.scanner.take();
        self.states.push(State::DocumentEnd);
        self.state = State::DocumentContent;
        Ok(Event::DocumentStart)
    }

    fn directives(&mut self) -> Result<(), Fault> {
        let mut has_version = false;
        loop {
            let token = self.scanner.peek()?;
            let at = token.start;
            match &mut token.kind {
                TokenKind::VersionDirective { .. } if has_version => {
                    return Err(Fault::of_grammar("found duplicate %YAML directive", None, at));
                }
                TokenKind::VersionDirective { major: 1, minor: 1 } => has_version = true,
                TokenKind::VersionDirective { .. } => {
                    return Err(Fault::of_grammar("found incompatible YAML document", None, at));
                }
                TokenKind::TagDirective { handle, prefix } => {
                    if self.tag_directives.iter().any(|(known, _)| known == handle) {
                        return Err(Fault::of_grammar("found duplicate %TAG directive", None, at));
                    }
                    self.tag_directives.push((mem::take(handle), mem::take(prefix)));
                }
                _ => break,
            }
            self.scanner.take();
        }
        for (handle, prefix) in DEFAULT_TAG_DIRECTIVES {
            if self.tag_directives.iter().all(|(known, _)| known != handle) {
                self.tag_directives.push((handle.to_owned(), prefix.to_owned()));
            }
        }
        Ok(())
    }

    fn document_content(&mut self) -> Result<Event, Fault> {
        let token = self.scanner.peek()?;
        match token.kind {
            TokenKind::VersionDirective { .. }
            | TokenKind::TagDirective { .. }
            | TokenKind::DocumentStart
            | TokenKind::DocumentEnd
            | TokenKind::StreamEnd => {
                let at = token.start;
                self.empty_scalar(at, State::DocumentEnd)
            }
            _ => self.node(Context::Block),
        }
    }

    fn document_end(&mut self) -> Result<Event, Fault> {
        if self.scanner.peek()?.kind == TokenKind::DocumentEnd {
            self.scanner.take();
        }
        self.tag_directives.clear();
        self.scanner.comments.heads = Heads::default();
        self.state = State::Document;
        Ok(Event::DocumentEnd)
    }

    fn node(&mut self, context: Context) -> Result<Event, Fault> {
        let token = self.scanner.peek()?;
        let start = token.start;
        if let TokenKind::Alias(name) = &mut token.kind {
            let name = mem::take(name);
            self.take_content();
            self.leave();
            return Ok(Event::Alias { name, start });
        }

        let properties = self.properties(start)?;
        let token = self.scanner.peek()?;
        let at = token.start;
        match &mut token.kind {
            TokenKind::Scalar { value, style } => {
                let (value, style) = (mem::take(value), *style);
                self.take_content();
                self.leave();
                Ok(Event::Scalar { value, style, properties, start })
            }
            TokenKind::FlowSequenceStart => {
                self.take_content();
                self.collections.push(at);
                self.state = State::FlowSequenceEntry { first: true };
                Ok(Event::SequenceStart { flow: true, properties, start })
            }
            TokenKind::FlowMappingStart => {
                self.take_content();
                self.collections.push(at);
                self.state = State::FlowMappingKey { first: true };
                Ok(Event::MappingStart { flow: true, properties, start })
            }
            TokenKind::BlockEntry if context == Context::BlockPair => {
                self.state = State::IndentlessSequenceEntry;
                Ok(Event::SequenceStart { flow: false, properties, start })
            }
            TokenKind::BlockSequenceStart if context != Context::Flow => {
                self.scanner.take();
                self.collections.push(at);
                self.state = State::BlockSequenceEntry;
                Ok(Event::SequenceStart { flow: false, properties, start })
            }
            TokenKind::BlockMappingStart if context != Context::Flow => {
                self.scanner.take();
                self.collections.push(at);
                self.state = State::BlockMappingKey;
                Ok(Event::MappingStart { flow: false, properties, start })
            }
            _ if properties.anchor.is_some() || properties.tag.is_some() => {
                self.leave();
                Ok(Event::empty_scalar(properties, start))
            }
            _ => Err(Fault::of_grammar("did not find expected node content", Some(start), at)),
        }
    }

    /// Takes the token of a node, and the comments above it with it.
    fn take_content(&mut self) {
        self.scanner.take();
        self.scanner.comments.heads = Heads::default();
    }

    /// Takes an anchor and a tag, in either order, in front of the node that begins at `start`.
    fn properties(&mut self, start: Mark) -> Result<Properties, Fault> {
        let mut anchor = self.anchor()?;
        let mut written_tag = None;
        let token = self.scanner.peek()?;
        if let TokenKind::Tag { handle, suffix } = &mut token.kind {
            written_tag = Some((handle.take(), mem::take(suffix), token.start));
            self.scanner.take();
        }
        if anchor.is_none() {
            anchor = self.anchor()?;
        }
        // What follows is scanned before the handle is looked up: of two problems, that one is reported.
        self.scanner.peek()?;
        let tag = match written_tag {
            Some((Some(handle), suffix, at)) => {
                let Some((_, prefix)) = self.tag_directives.iter().find(|(known, _)| *known == handle) else {
                    return Err(Fault::of_grammar("found undefined tag handle", Some(start), at));
                };
                Some(format!("{prefix}{suffix}"))
            }
            Some((None, tag, _)) => Some(tag),
            None => None,
        };
        Ok(Properties { anchor, tag })
    }

    fn anchor(&mut self) -> Result<Option<String>, Fault> {
        let TokenKind::Anchor(name) = &mut self.scanner.peek()?.kind else { return Ok(None) };
        let name = mem::take(name);
        self.scanner.take();
        Ok(Some(name))
    }

    fn block_sequence_entry(&mut self) -> Result<Event, Fault> {
        let &mut Token { ref kind, start, end } = self.scanner.peek()?;
        match kind {
            TokenKind::BlockEntry => {
                self.take_block_entry();
                match self.scanner.peek()?.kind {
                    TokenKind::BlockEntry | TokenKind::BlockEnd => {
                        self.empty_scalar(end, State::BlockSequenceEntry)
                    }
                    _ => self.node_then(Context::Block, State::BlockSequenceEntry),
                }
            }
            TokenKind::BlockEnd => {
                self.scanner.take();
                self.collections.pop();
                self.leave();
                Ok(Event::SequenceEnd)
            }
            _ => Err(Fault::of_grammar("did not find expected '-' indicator", self.collections.pop(), start)),
        }
    }

    /// An entry of a block sequence that is not indented past the key it belongs to. Its tokens have no end of their
    /// own: any other token ends it.
    fn indentless_sequence_entry(&mut self) -> Result<Event, Fault> {
        let &mut Token { ref kind, end, .. } = self.scanner.peek()?;
        if *kind != TokenKind::BlockEntry {
            self.leave();
            return Ok(Event::SequenceEnd);
        }
        self.take_block_entry();
        match self.scanner.peek()?.kind {
            TokenKind::BlockEntry | TokenKind::Key | TokenKind::Value | TokenKind::BlockEnd => {
                self.empty_scalar(end, State::IndentlessSequenceEntry)
            }
            _ => self.node_then(Context::Block, State::IndentlessSequenceEntry),
        }
    }

    /// Takes a `-`. When a block collection begins right behind it, the comments above the `-` are that collection's
    /// and not its first entry's, so with such comments the next token is looked at here already. If it cannot be
    /// scanned, the scanner goes on from there when it is needed, and the problem it meets then is reported.
    fn take_block_entry(&mut self) {
        let above = self.scanner.comments.heads.count;
        self.scanner.take();
        if above == 0 {
            return;
        }
        match self.scanner.peek() {
            Ok(Token { kind: TokenKind::BlockSequenceStart | TokenKind::BlockMappingStart, .. }) => {
                self.scanner.comments.heads.count -= above;
            }
            Ok(_) => {}
            Err(fault) => self.scanner.put_aside(fault),
        }
    }

    fn block_mapping_key(&mut self) -> Result<Event, Fault> {
        let &mut Token { ref kind, start, end } = self.scanner.peek()?;
        match kind {
            TokenKind::Key => {
                self.scanner.take();
                self.block_mapping_node(end, State::BlockMappingValue)
            }
            TokenKind::BlockEnd => {
                self.take_content();
                self.collections.pop();
                self.leave();
                Ok(Event::MappingEnd)
            }
            _ => Err(Fault::of_grammar("did not find expected key", self.collections.pop(), start)),
        }
    }

    fn block_mapping_value(&mut self) -> Result<Event, Fault> {
        let &mut Token { ref kind, start, end } = self.scanner.peek()?;
        if *kind != TokenKind::Value {
            return self.empty_scalar(start, State::BlockMappingKey);
        }
        self.scanner.take();
        self.block_mapping_node(end, State::BlockMappingKey)
    }

    /// The key or the value behind an indicator that ends at `indicator`.
    fn block_mapping_node(&mut self, indicator: Mark, next: State) -> Result<Event, Fault> {
        match self.scanner.peek()?.kind {
            TokenKind::Key | TokenKind::Value | TokenKind::BlockEnd => self.empty_scalar(indicator, next),
            _ => self.node_then(Context::BlockPair, next),
        }
    }

    fn flow_sequence_entry(&mut self, first: bool) -> Result<Event, Fault> {
        self.flow_separator(first, TokenKind::FlowSequenceEnd, "did not find expected ',' or ']'")?;
        let token = self.scanner.peek()?;
        match token.kind {
            TokenKind::Key => {
                let start = token.start;
                self.scanner.take();
                self.state = State::FlowPairKey;
                Ok(Event::MappingStart { flow: true, properties: Properties::default(), start })
            }
            TokenKind::FlowSequenceEnd => {
                self.take_content();
                self.collections.pop();
                self.leave();
                Ok(Event::SequenceEnd)
            }
            _ => self.node_then(Context::Flow, State::FlowSequenceEntry { first: false }),
        }
    }

    /// Passes the comma in front of an entry of a flow collection that is not its first; none is needed before `end`.
    fn flow_separator(&mut self, first: bool, end: TokenKind, problem: &'static str) -> Result<(), Fault> {
        let token = self.scanner.peek()?;
        if first || token.kind == end {
            return Ok(());
        }
        if token.kind != TokenKind::FlowEntry {
            return Err(Fault::of_grammar(problem, self.collections.pop(), token.start));
        }
        self.scanner.take();
        Ok(())
    }

    fn flow_pair_key(&mut self) -> Result<Event, Fault> {
        let &mut Token { ref kind, end, .. } = self.scanner.peek()?;
        match kind {
            TokenKind::Value | TokenKind::FlowEntry | TokenKind::FlowSequenceEnd => {
                // The token is passed although it is not the key's: the `:` of `[? : value]` is lost, and a sequence
                // that ends here is refused for want of its end.
                self.scanner.take();
                self.empty_scalar(end, State::FlowPairValue)
            }
            _ => self.node_then(Context::Flow, State::FlowPairValue),
        }
    }

    fn flow_pair_value(&mut self) -> Result<Event, Fault> {
        let &mut Token { ref kind, start, .. } = self.scanner.peek()?;
        if *kind == TokenKind::Value {
            self.scanner.take();
            if !matches!(self.scanner.peek()?.kind, TokenKind::FlowEntry | TokenKind::FlowSequenceEnd) {
                return self.node_then(Context::Flow, State::FlowPairEnd);
            }
        }
        self.empty_scalar(start, State::FlowPairEnd)
    }

    fn flow_mapping_key(&mut self, first: bool) -> Result<Event, Fault> {
        self.flow_separator(first, TokenKind::FlowMappingEnd, "did not find expected ',' or '}'")?;
        match self.scanner.peek()?.kind {
            TokenKind::Key => {
                self.scanner.take();
                let token = self.scanner.peek()?;
                match token.kind {
                    TokenKind::Value | TokenKind::FlowEntry | TokenKind::FlowMappingEnd => {
                        let at = token.start;
                        self.empty_scalar(at, State::FlowMappingValue)
                    }
                    _ => self.node_then(Context::Flow, State::FlowMappingValue),
                }
            }
            TokenKind::FlowMappingEnd => {
                self.take_content();
                self.collections.pop();
                self.leave();
                Ok(Event::MappingEnd)
            }
            _ => self.node_then(Context::Flow, State::FlowMappingNoValue),
        }
    }

    fn flow_mapping_value(&mut self) -> Result<Event, Fault> {
        let next = State::FlowMappingKey { first: false };
        if self.scanner.peek()?.kind == TokenKind::Value {
            self.scanner.take();
            if !matches!(self.scanner.peek()?.kind, TokenKind::FlowEntry | TokenKind::FlowMappingEnd) {
                return self.node_then(Context::Flow, next);
            }
        }
        let at = self.scanner.peek()?.start;
        self.empty_scalar(at, next)
    }
}
