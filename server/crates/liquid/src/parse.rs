//! Parses a body into nodes: one per text, output and tag, as the engine builds them. The engine skips what it
//! cannot read of a tag's arguments and drops what a block has no place for; a work template that would lose
//! something that way is refused here instead.

use std::mem;
use std::ops::Range;
use std::rc::Rc;
use std::vec;

use jsjson::{JsStr, JsString, from_utf16, is_space};

use crate::pieces::{self, Piece, Tag};
use crate::tokenizer::{FilteredValue, MAX_NESTING, Operand, SyntaxError, Tokenizer};
use crate::value::Text;

/// The longest body, in code units.
pub const MAX_LENGTH: usize = 200_000;

pub enum Node {
    Text(JsString),
    /// A comment, or an `echo` of nothing.
    Nothing,
    Output(FilteredValue),
    Assign {
        name: JsString,
        value: FilteredValue,
    },
    Capture {
        name: JsString,
        body: Vec<Node>,
    },
    Increment(JsString),
    Decrement(JsString),
    Cycle(Cycle),
    If(Conditional),
    /// Its first branch runs when the condition fails, the others when theirs holds.
    Unless(Conditional),
    Case(Case),
    For {
        each: Loop,
        body: Vec<Node>,
        otherwise: Vec<Node>,
    },
    TableRow {
        each: Loop,
        body: Vec<Node>,
    },
    Liquid(Vec<Node>),
    Break,
    Continue,
}

pub struct Cycle {
    pub group: Option<Operand>,
    pub candidates: Vec<Candidate>,
}

pub struct Candidate {
    /// The candidate as written.
    pub text: JsString,
    pub value: FilteredValue,
}

pub struct Conditional {
    pub branches: Vec<Branch>,
    /// The body of its `else`.
    pub otherwise: Option<Vec<Node>>,
}

pub struct Branch {
    pub condition: FilteredValue,
    pub body: Vec<Node>,
}

pub struct Case {
    pub value: FilteredValue,
    pub branches: Vec<When>,
    pub otherwise: Vec<Node>,
}

pub struct When {
    pub values: Vec<Operand>,
    pub body: Vec<Node>,
}

pub struct Loop {
    pub variable: JsString,
    pub collection: Operand,
    /// The variable and the collection as written, which the loop's record and its `continue` offset go by.
    pub name: Text,
    pub limit: Option<Operand>,
    pub offset: Option<Operand>,
    pub columns: Option<Operand>,
    pub reversed: bool,
}

/// Parses a body of at most [`MAX_LENGTH`] code units.
pub fn parse(body: &JsStr) -> Result<Vec<Node>, SyntaxError> {
    let units = body.to_utf16();
    if units.len() > MAX_LENGTH {
        return Err(SyntaxError);
    }
    let pieces = pieces::of_body(&units)?.into_iter();
    Parser { units: &units, sources: vec![pieces], open: Vec::new(), body: Vec::new() }.run()
}

struct Parser<'t> {
    units: &'t [u16],
    /// The pieces still to read: the body's, and above them the lines of each `liquid` tag being read.
    sources: Vec<vec::IntoIter<Piece>>,
    /// The blocks whose end is not read yet, the innermost last.
    open: Vec<Open>,
    /// The nodes read so far of the innermost open block's current part, or of the whole body.
    body: Vec<Node>,
}

struct Open {
    block: Block,
    /// The nodes before the block in the part that holds it.
    before: Vec<Node>,
}

enum Block {
    Liquid,
    Capture {
        name: JsString,
    },
    Conditional {
        unless: bool,
        branches: Vec<Branch>,
        /// The condition of the branch being read; None in the `else` one.
        condition: Option<FilteredValue>,
    },
    Case {
        value: FilteredValue,
        branches: Vec<When>,
        part: CasePart,
    },
    For {
        each: Loop,
        /// The loop's body, once its `else` began.
        body: Option<Vec<Node>>,
    },
    TableRow {
        each: Loop,
    },
}

enum CasePart {
    /// Before the first `when` or `else`, where only blank text and comments may stand.
    Start,
    When(Vec<Operand>),
    Else,
}

impl Parser<'_> {
    fn run(mut self) -> Result<Vec<Node>, SyntaxError> {
        loop {
            if let Some(piece) = self.next() {
                self.piece(piece)?;
                continue;
            }
            self.sources.pop();
            match self.open.last().map(|open| &open.block) {
                None => return Ok(self.body),
                Some(Block::Liquid) => self.close(),
                Some(_) => return Err(SyntaxError),
            }
        }
    }

    fn next(&mut self) -> Option<Piece> {
        self.sources.last_mut()?.next()
    }

    fn text(&self, span: Range<usize>) -> JsString {
        from_utf16(&self.units[span])
    }

    fn piece(&mut self, piece: Piece) -> Result<(), SyntaxError> {
        match piece {
            Piece::Tag(tag) => return self.tag(&tag),
            Piece::Text(text) if self.awaits_when() => {
                let blank = self.text(text.whole).trim().is_empty();
                return if blank { Ok(()) } else { Err(SyntaxError) };
            }
            Piece::Text(text) => self.body.push(Node::Text(self.text(text.shown))),
            Piece::Output(_) if self.awaits_when() => return Err(SyntaxError),
            Piece::Output(markup) => {
                let mut content = self.reader(markup.content);
                let value = content.filtered_value()?.with_known_filters()?;
                content.finish()?;
                self.body.push(Node::Output(value));
            }
        }
        Ok(())
    }

    fn reader(&self, span: Range<usize>) -> Tokenizer<'_> {
        Tokenizer::new(self.units, span, self.open.len())
    }

    fn awaits_when(&self) -> bool {
        matches!(self.open.last(), Some(Open { block: Block::Case { part: CasePart::Start, .. }, .. }))
    }

    fn tag(&mut self, tag: &Tag) -> Result<(), SyntaxError> {
        let name = tag.name.to_str().unwrap_or_default();
        if self.awaits_when() && !matches!(name, "when" | "else" | "endcase" | "comment" | "#") {
            return Err(SyntaxError);
        }
        let mut arguments = Tokenizer::new(self.units, tag.arguments.clone(), self.open.len());
        match name {
            "assign" => {
                let name = arguments.identifier().ok_or(SyntaxError)?;
                arguments.skip_blank();
                if !arguments.eat(b'=') {
                    return Err(SyntaxError);
                }
                let value = arguments.filtered_value()?.with_known_filters()?;
                self.body.push(Node::Assign { name, value });
            }
            "echo" if arguments.ended() => self.body.push(Node::Nothing),
            "echo" => self.body.push(Node::Output(arguments.filtered_value()?.with_known_filters()?)),
            "increment" => self.body.push(Node::Increment(arguments.identifier().ok_or(SyntaxError)?)),
            "decrement" => self.body.push(Node::Decrement(arguments.identifier().ok_or(SyntaxError)?)),
            "cycle" => self.body.push(Node::Cycle(self.cycle(&mut arguments)?)),
            "break" => self.body.push(Node::Break),
            "continue" => self.body.push(Node::Continue),
            "comment" => {
                self.pieces_to("endcomment")?;
                self.body.push(Node::Nothing);
            }
            "raw" => {
                let mut text = JsString::new();
                for piece in self.pieces_to("endraw")? {
                    text.push_str(self.text(piece.whole()));
                }
                self.body.push(Node::Text(text));
            }
            "#" => {
                if starts_a_line_without_hash(&self.units[arguments.rest()]) {
                    return Err(SyntaxError);
                }
                self.body.push(Node::Nothing);
                return Ok(());
            }
            "liquid" => {
                self.sources.push(pieces::of_lines(self.units, arguments.rest())?.into_iter());
                return self.open(Block::Liquid);
            }
            "capture" => {
                let name = match arguments.identifier() {
                    Some(name) => name,
                    None if arguments.is_at_quote() => arguments.quoted()?,
                    None => return Err(SyntaxError),
                };
                self.open(Block::Capture { name })?;
            }
            "if" | "unless" => {
                let condition = Some(arguments.filtered_value()?.with_known_filters()?);
                self.open(Block::Conditional { unless: name == "unless", branches: Vec::new(), condition })?;
            }
            "case" => {
                let value = arguments.filtered_value()?.with_known_filters()?;
                self.open(Block::Case { value, branches: Vec::new(), part: CasePart::Start })?;
            }
            "for" => {
                let each = self.each(&mut arguments, false)?;
                self.open(Block::For { each, body: None })?;
            }
            "tablerow" => {
                let each = self.each(&mut arguments, true)?;
                self.open(Block::TableRow { each })?;
            }
            "elsif" => {
                let condition = arguments.filtered_value()?.with_known_filters()?;
                self.next_branch(Some(condition))?;
            }
            "when" => {
                let mut values = vec![arguments.required_value()?];
                arguments.skip_blank();
                while arguments.eat(b',') || arguments.eat_or() {
                    values.push(arguments.required_value()?);
                    arguments.skip_blank();
                }
                self.next_part(CasePart::When(values))?;
            }
            "else" => match self.open.last_mut().map(|open| &mut open.block) {
                Some(Block::Conditional { .. }) => self.next_branch(None)?,
                Some(Block::Case { .. }) => self.next_part(CasePart::Else)?,
                Some(Block::For { body: body @ None, .. }) => *body = Some(mem::take(&mut self.body)),
                _ => return Err(SyntaxError),
            },
            _ if self.open.last().is_some_and(|open| open.block.end() == Some(name)) => self.close(),
            // Any other tag, among them those that read a file: `include`, `render`, `layout` and `block`.
            _ => return Err(SyntaxError),
        }
        arguments.finish()
    }

    /// Takes the pieces up to the end tag of a block whose content is no template.
    fn pieces_to(&mut self, end: &str) -> Result<Vec<Piece>, SyntaxError> {
        let mut pieces = Vec::new();
        loop {
            match self.next().ok_or(SyntaxError)? {
                Piece::Tag(tag) if tag.name == end => {
                    self.reader(tag.arguments).finish()?;
                    return Ok(pieces);
                }
                piece => pieces.push(piece),
            }
        }
    }

    fn cycle(&self, arguments: &mut Tokenizer<'_>) -> Result<Cycle, SyntaxError> {
        let start = arguments.position();
        let mut group = arguments.value()?;
        arguments.skip_blank();
        if group.is_none() || !arguments.eat(b':') {
            // What was read is the first candidate.
            group = None;
            arguments.go_to(start);
        }
        let mut candidates = Vec::new();
        loop {
            let start = arguments.position();
            let value = arguments.filtered_value()?;
            candidates.push(Candidate { text: self.text(start..arguments.position()), value });
            if !arguments.eat(b',') {
                return Ok(Cycle { group, candidates });
            }
        }
    }

    /// Reads what a loop goes over and how.
    fn each(&self, arguments: &mut Tokenizer<'_>, table_row: bool) -> Result<Loop, SyntaxError> {
        let variable = arguments.identifier().ok_or(SyntaxError)?;
        if arguments.identifier().is_none_or(|word| word != "in") {
            return Err(SyntaxError);
        }
        let (collection, written) = arguments.written_value()?;
        let mut name = variable.clone();
        name.push_str("-");
        name.push_str(written);
        let mut each = Loop {
            variable,
            collection,
            name: Rc::new(name),
            limit: None,
            offset: None,
            columns: None,
            reversed: false,
        };
        each.read_options(arguments, table_row)?;
        Ok(each)
    }

    fn open(&mut self, block: Block) -> Result<(), SyntaxError> {
        if self.open.len() == MAX_NESTING {
            return Err(SyntaxError);
        }
        self.open.push(Open { block, before: mem::take(&mut self.body) });
        Ok(())
    }

    /// Ends the current branch of an `if` or `unless` that has no `else` yet, and begins the one of `next`.
    fn next_branch(&mut self, next: Option<FilteredValue>) -> Result<(), SyntaxError> {
        let Some(Open { block: Block::Conditional { branches, condition, .. }, .. }) = self.open.last_mut() else {
            return Err(SyntaxError);
        };
        let condition = mem::replace(condition, next).ok_or(SyntaxError)?;
        branches.push(Branch { condition, body: mem::take(&mut self.body) });
        Ok(())
    }

    /// Ends the current part of a `case` that has no `else` yet, and begins the next one.
    fn next_part(&mut self, next: CasePart) -> Result<(), SyntaxError> {
        let Some(Open { block: Block::Case { branches, part, .. }, .. }) = self.open.last_mut() else {
            return Err(SyntaxError);
        };
        let body = mem::take(&mut self.body);
        match mem::replace(part, next) {
            CasePart::Start => {}
            CasePart::When(values) => branches.push(When { values, body }),
            CasePart::Else => return Err(SyntaxError),
        }
        Ok(())
    }

    /// Ends the innermost open block.
    fn close(&mut self) {
        if let Some(Open { block, before }) = self.open.pop() {
            let body = mem::replace(&mut self.body, before);
            self.body.push(block.finish(body));
        }
    }
}

impl Loop {
    fn read_options(&mut self, arguments: &mut Tokenizer<'_>, table_row: bool) -> Result<(), SyntaxError> {
        loop {
            arguments.skip_blank();
            if arguments.ended() {
                return Ok(());
            }
            arguments.eat(b',');
            let name = arguments.identifier().ok_or(SyntaxError)?;
            arguments.skip_blank();
            let value = if arguments.eat(b':') { Some(arguments.required_value()?) } else { None };
            // An option given twice counts as given last.
            match (name.to_str(), value.is_some()) {
                (Some("limit"), true) => self.limit = value,
                (Some("offset"), true) => self.offset = value,
                (Some("cols"), true) if table_row => self.columns = value,
                (Some("reversed"), false) if !table_row => self.reversed = true,
                _ => return Err(SyntaxError),
            }
        }
    }
}

impl Block {
    /// The tag that ends the block; a `liquid` tag ends with its own text.
    fn end(&self) -> Option<&'static str> {
        Some(match self {
            Block::Liquid => return None,
            Block::Capture { .. } => "endcapture",
            Block::Conditional { unless: false, .. } => "endif",
            Block::Conditional { unless: true, .. } => "endunless",
            Block::Case { .. } => "endcase",
            Block::For { .. } => "endfor",
            Block::TableRow { .. } => "endtablerow",
        })
    }

    /// The node of the block, `last` being the nodes of its last part.
    fn finish(self, last: Vec<Node>) -> Node {
        match self {
            Block::Liquid => Node::Liquid(last),
            Block::Capture { name } => Node::Capture { name, body: last },
            Block::Conditional { unless, mut branches, condition } => {
                let otherwise = match condition {
                    Some(condition) => {
                        branches.push(Branch { condition, body: last });
                        None
                    }
                    None => Some(last),
                };
                let conditional = Conditional { branches, otherwise };
                if unless { Node::Unless(conditional) } else { Node::If(conditional) }
            }
            Block::Case { value, mut branches, part } => {
                let mut otherwise = Vec::new();
                match part {
                    CasePart::Start => {}
                    CasePart::When(values) => branches.push(When { values, body: last }),
                    CasePart::Else => otherwise = last,
                }
                Node::Case(Case { value, branches, otherwise })
            }
            Block::For { each, body: None } => Node::For { each, body: last, otherwise: Vec::new() },
            Block::For { each, body: Some(body) } => Node::For { each, body, otherwise: last },
            Block::TableRow { each } => Node::TableRow { each, body: last },
        }
    }
}

/// Whether a later line of an inline comment starts with something else than `#`.
fn starts_a_line_without_hash(comment: &[u16]) -> bool {
    let newline = u16::from(b'\n');
    let mut lines = comment.split(|unit| *unit == newline).skip(1);
    lines.any(|line| {
        let first = line.iter().find(|unit| !is_space(u32::from(**unit)));
        first.is_some_and(|unit| *unit != u16::from(b'#'))
    })
}
