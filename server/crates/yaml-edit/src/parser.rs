//! Puts lexemes together to the values of a document, each with the comments, line breaks and white space around it.

use crate::Unsupported;
use crate::lexer::{Brackets, Kind, lex};

/// How many values may be open at once, each inside the one before it. The composer and the printer call themselves for
/// each level; this keeps them within half of the smallest stack they run on.
pub(crate) const MAX_DEPTH: usize = 100;

/// A lexeme between the values, with the indentation of its place in the line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mark<'s> {
    pub kind: Kind,
    pub text: &'s str,
    pub indent: usize,
}

impl<'s> Mark<'s> {
    fn is_blank(&self) -> bool {
        matches!(self.kind, Kind::Space | Kind::LineBreak | Kind::Comment)
    }

    /// The text of a comment, of which an empty one is a space; None for any other mark.
    pub fn comment(&self) -> Option<&'s str> {
        let text = self.text.strip_prefix('#').filter(|_| self.kind == Kind::Comment)?;
        Some(if text.is_empty() { " " } else { text })
    }
}

/// A value as it is written.
#[derive(Debug)]
pub(crate) struct Token<'s> {
    pub indent: usize,
    pub form: Form<'s>,
    /// What stands behind it on its line, and for brackets first the closing one.
    pub end: Vec<Mark<'s>>,
}

#[derive(Debug)]
pub(crate) enum Form<'s> {
    /// A plain or quoted scalar, its quotes included.
    Flow {
        kind: Kind,
        text: &'s str,
    },
    /// A block scalar. An empty comment behind its header is none.
    Block {
        header: &'s str,
        comment: &'s str,
        text: &'s str,
    },
    BlockMap(Vec<Item<'s>>),
    BlockSequence(Vec<Item<'s>>),
    FlowCollection {
        brackets: Brackets,
        items: Vec<Item<'s>>,
    },
}

/// An entry of a collection, or the comments and blank lines after its last one.
#[derive(Debug, Default)]
pub(crate) struct Item<'s> {
    /// What stands before the key, or before the value of a sequence.
    pub start: Vec<Mark<'s>>,
    pub key: Option<Token<'s>>,
    /// What stands between the key and the value; None as long as there is neither a key nor a colon.
    pub separator: Option<Vec<Mark<'s>>>,
    pub value: Option<Token<'s>>,
}

impl<'s> Item<'s> {
    fn starting(start: Vec<Mark<'s>>) -> Item<'s> {
        Item { start, ..Item::default() }
    }

    fn keyed(start: Vec<Mark<'s>>, key: Token<'s>) -> Item<'s> {
        Item { start, key: Some(key), separator: Some(Vec::new()), value: None }
    }

    /// A value whose colon is the first thing written of it.
    fn without_key(start: Vec<Mark<'s>>, colon: Mark<'s>) -> Item<'s> {
        Item { start, separator: Some(vec![colon]), ..Item::default() }
    }

    /// Where the next mark goes as long as the item has no value.
    fn marks(&mut self) -> &mut Vec<Mark<'s>> {
        self.separator.as_mut().unwrap_or(&mut self.start)
    }
}

/// A text of one document, or of comments alone.
#[derive(Debug, Default)]
pub(crate) struct Source<'s> {
    /// The lines before the content.
    pub before: Vec<Mark<'s>>,
    /// What stands between the start of the content's first line and the root.
    pub start: Vec<Mark<'s>>,
    pub root: Option<Token<'s>>,
    pub end: Vec<Mark<'s>>,
    /// The lines after the content.
    pub after: Vec<Mark<'s>>,
}

pub(crate) fn parse(text: &str) -> Result<Source<'_>, Unsupported> {
    let mut parser = Parser::default();
    for lexeme in lex(text)? {
        parser.read(Mark { kind: lexeme.kind, text: lexeme.text, indent: parser.indent })?;
    }
    while !parser.open.is_empty() {
        parser.close()?;
    }
    let is_complete = parser.place == Place::Before || parser.source.root.is_some();
    if is_complete { Ok(parser.source) } else { Err(Unsupported) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Place {
    #[default]
    Before,
    Inside,
    After,
}

#[derive(Debug, Default)]
struct Parser<'s> {
    source: Source<'s>,
    place: Place,
    /// The values that are not complete, each inside the one before it.
    open: Vec<Token<'s>>,
    /// The indentation of the next lexeme, the first `-` and `:` of its line included.
    indent: usize,
    is_in_line: bool,
    /// Whether the line has a key of a block map, so that what follows it is no key of the same map.
    is_key_line: bool,
}

/// What a mark means for the innermost value.
enum Next<'s> {
    /// The value took it and goes on.
    Taken,
    /// It starts a value inside.
    Open(Token<'s>),
    /// The value ends with it.
    Ends,
    /// The value ended before it; the value around takes it.
    Ended,
    /// The value is the first key of a block map.
    IsKey,
}

impl<'s> Parser<'s> {
    fn read(&mut self, mark: Mark<'s>) -> Result<(), Unsupported> {
        if mark.kind == Kind::Scalar {
            self.is_in_line = true;
        }
        self.place_mark(mark)?;
        match mark.kind {
            // What follows the text of a block scalar starts a line.
            Kind::Scalar | Kind::ContentStart => {}
            Kind::LineBreak => {
                self.is_in_line = false;
                self.indent = 0;
            }
            Kind::Space if mark.text.starts_with('\t') => {}
            Kind::Space | Kind::MapValue | Kind::SequenceEntry => {
                if !self.is_in_line {
                    self.indent += mark.text.len();
                }
            }
            _ => self.is_in_line = true,
        }
        Ok(())
    }

    /// Gives a mark to the innermost value that takes it, ending those that do not.
    fn place_mark(&mut self, mark: Mark<'s>) -> Result<(), Unsupported> {
        loop {
            let next = match self.open.last_mut() {
                None => self.outside(mark)?,
                Some(Token { indent, form, end }) => match form {
                    Form::Flow { .. } if mark.kind == Kind::MapValue => Next::IsKey,
                    Form::Flow { .. } => line_end(end, mark, &mut self.is_key_line)?,
                    Form::Block { .. } => self.block_scalar(mark)?,
                    Form::BlockMap(items) => block_map(items, *indent, mark, &mut self.is_key_line)?,
                    Form::BlockSequence(items) => block_sequence(items, *indent, mark, &mut self.is_key_line)?,
                    Form::FlowCollection { brackets, items } if end.is_empty() => {
                        flow_collection(*brackets, items, end, mark)?
                    }
                    Form::FlowCollection { .. } => self.after_brackets(mark)?,
                },
            };
            match next {
                Next::Taken => return Ok(()),
                Next::Open(_) if self.open.len() == MAX_DEPTH => return Err(Unsupported),
                Next::Open(token) => {
                    self.open.push(token);
                    return Ok(());
                }
                Next::Ends => return self.close(),
                Next::Ended => self.close()?,
                Next::IsKey => return self.start_map(mark),
            }
        }
    }

    /// Takes what stands outside every collection: the lines around the content, and what is around the root.
    fn outside(&mut self, mark: Mark<'s>) -> Result<Next<'s>, Unsupported> {
        let source = &mut self.source;
        let lines = match self.place {
            Place::Inside if source.root.is_some() => {
                return line_end(&mut source.end, mark, &mut self.is_key_line);
            }
            Place::Inside if mark.is_blank() => &mut source.start,
            Place::Inside => return value_start(mark, &mut source.start, &mut self.is_key_line).map(Next::Open),
            Place::Before if mark.kind == Kind::ContentStart => {
                self.place = Place::Inside;
                return Ok(Next::Taken);
            }
            Place::Before => &mut source.before,
            Place::After => &mut source.after,
        };
        match mark.kind {
            Kind::ByteOrderMark => {}
            _ if mark.is_blank() => lines.push(mark),
            _ => return Err(Unsupported),
        }
        Ok(Next::Taken)
    }

    /// Takes what follows a block scalar's header: the rest of its line, then the text.
    fn block_scalar(&mut self, mark: Mark<'s>) -> Result<Next<'s>, Unsupported> {
        let Some(Token { form: Form::Block { comment, text, .. }, .. }) = self.open.last_mut() else {
            return Err(Unsupported);
        };
        match mark.kind {
            Kind::Space | Kind::LineBreak => Ok(Next::Taken),
            Kind::Comment => {
                *comment = &mark.text[1..];
                Ok(Next::Taken)
            }
            Kind::Scalar => {
                *text = mark.text;
                self.is_in_line = false;
                self.indent = 0;
                Ok(Next::Ends)
            }
            _ => Err(Unsupported),
        }
    }

    /// Takes what follows the closing bracket of the innermost value.
    fn after_brackets(&mut self, mark: Mark<'s>) -> Result<Next<'s>, Unsupported> {
        let Some((token, around)) = self.open.split_last_mut() else { return Err(Unsupported) };
        match around.last() {
            Some(Token { indent, form: Form::BlockMap(items), .. })
                if mark.kind == Kind::MapValue && *indent == token.indent
                    || mark.kind == Kind::LineBreak
                        && items.last().is_some_and(|item| item.separator.is_none()) =>
            {
                Ok(Next::Ended)
            }
            Some(Token { form: Form::FlowCollection { .. }, .. }) => {
                line_end(&mut token.end, mark, &mut self.is_key_line)
            }
            _ if mark.kind == Kind::MapValue => Ok(Next::IsKey),
            _ => line_end(&mut token.end, mark, &mut self.is_key_line),
        }
    }

    /// Makes the innermost value, which a colon follows, the first key of a block map. What stands before the key on
    /// its line belongs to the map.
    fn start_map(&mut self, colon: Mark<'s>) -> Result<(), Unsupported> {
        let mut key = self.open.pop().ok_or(Unsupported)?;
        let marks = match self.open.last_mut().map(|around| &mut around.form) {
            None => &mut self.source.start,
            Some(Form::BlockMap(items) | Form::BlockSequence(items)) => last(items)?.marks(),
            Some(_) => return Err(Unsupported),
        };
        let start = take_line_start(marks);
        let indent = key.indent;
        let bracket = usize::from(matches!(key.form, Form::FlowCollection { .. }));
        let mut separator = key.end.split_off(bracket);
        separator.push(colon);
        let item = Item { separator: Some(separator), ..Item::keyed(start, key) };
        self.open.push(Token { indent, form: Form::BlockMap(vec![item]), end: Vec::new() });
        self.is_key_line = true;
        Ok(())
    }

    /// Ends the innermost value and puts it in its place. The lines after its last entry go to what is around it.
    fn close(&mut self) -> Result<(), Unsupported> {
        let Some(mut token) = self.open.pop() else {
            self.place = Place::After;
            return Ok(());
        };
        let around = self.open.last_mut();
        match &token.form {
            // The text of a block scalar is indented against the collection it is in.
            Form::Block { .. } => token.indent = around.as_ref().map_or(0, |around| around.indent),
            Form::FlowCollection { .. } if token.end.is_empty() => return Err(Unsupported),
            _ => {}
        }
        let Some(around) = around else {
            self.source.end = token.take_trailing_lines().unwrap_or_default();
            self.source.root = Some(token);
            return Ok(());
        };
        match &mut around.form {
            Form::BlockMap(items) => {
                let item = last(items)?;
                if item.value.is_some() {
                    items.push(Item::keyed(Vec::new(), token));
                    self.is_key_line = true;
                } else if item.separator.is_some() {
                    let trailing = token.take_trailing_lines();
                    item.value = Some(token);
                    items.extend(trailing.map(Item::starting));
                } else {
                    item.key = Some(token);
                    item.separator = Some(Vec::new());
                    self.is_key_line = true;
                }
            }
            Form::BlockSequence(items) => {
                let trailing = token.take_trailing_lines();
                let item = last(items)?;
                if item.value.replace(token).is_some() {
                    return Err(Unsupported);
                }
                items.extend(trailing.map(Item::starting));
            }
            Form::FlowCollection { items, .. } => place_in_brackets(items, token),
            Form::Flow { .. } | Form::Block { .. } => return Err(Unsupported),
        }
        Ok(())
    }
}

impl<'s> Token<'s> {
    fn new(mark: Mark<'s>, form: Form<'s>) -> Token<'s> {
        Token { indent: mark.indent, form, end: Vec::new() }
    }

    /// Takes the blank lines and comments after the last entry of a block collection, unless a comment is indented as
    /// far as the collection.
    fn take_trailing_lines(&mut self) -> Option<Vec<Mark<'s>>> {
        let (Form::BlockMap(items) | Form::BlockSequence(items)) = &mut self.form else { return None };
        let item = items.last()?;
        let is_trailing = item.separator.is_none()
            && item.value.is_none()
            && !item.start.is_empty()
            && item.start.iter().all(Mark::is_blank)
            && (self.indent == 0
                || item.start.iter().all(|mark| mark.kind != Kind::Comment || mark.indent < self.indent));
        if is_trailing { items.pop().map(|item| item.start) } else { None }
    }
}

/// The item of a block collection that is being read; it has one from its start.
fn last<'i, 's>(items: &'i mut [Item<'s>]) -> Result<&'i mut Item<'s>, Unsupported> {
    items.last_mut().ok_or(Unsupported)
}

fn has(marks: &[Mark], kind: Kind) -> bool {
    marks.iter().any(|mark| mark.kind == kind)
}

/// Takes from the marks before a key those of its own line, behind its indicators and indentation.
fn take_line_start<'s>(marks: &mut Vec<Mark<'s>>) -> Vec<Mark<'s>> {
    let is_before = |mark: &Mark| matches!(mark.kind, Kind::LineBreak | Kind::MapValue | Kind::SequenceEntry);
    let line = marks.iter().rposition(is_before).map_or(0, |index| index + 1);
    let spaces = marks.iter().skip(line).take_while(|mark| mark.kind == Kind::Space).count();
    marks.split_off(line + spaces)
}

/// Takes what follows a complete value on its line.
fn line_end<'s>(end: &mut Vec<Mark<'s>>, mark: Mark<'s>, is_key_line: &mut bool) -> Result<Next<'s>, Unsupported> {
    match mark.kind {
        Kind::Comma | Kind::Close(_) | Kind::MapValue => return Ok(Next::Ended),
        _ if !mark.is_blank() => return Err(Unsupported),
        _ => end.push(mark),
    }
    if mark.kind != Kind::LineBreak {
        return Ok(Next::Taken);
    }
    *is_key_line = false;
    Ok(Next::Ends)
}

/// The value a mark starts. `before` is what stands before it.
fn value_start<'s>(
    mark: Mark<'s>,
    before: &mut Vec<Mark<'s>>,
    is_key_line: &mut bool,
) -> Result<Token<'s>, Unsupported> {
    let form = match mark.kind {
        Kind::Scalar | Kind::SingleQuoted | Kind::DoubleQuoted => Form::Flow { kind: mark.kind, text: mark.text },
        Kind::BlockHeader => Form::Block { header: mark.text, comment: "", text: "" },
        Kind::Open(brackets) => Form::FlowCollection { brackets, items: Vec::new() },
        Kind::SequenceEntry => Form::BlockSequence(vec![Item::starting(vec![mark])]),
        Kind::MapValue => {
            *is_key_line = true;
            Form::BlockMap(vec![Item::without_key(take_line_start(before), mark)])
        }
        _ => return Err(Unsupported),
    };
    Ok(Token::new(mark, form))
}

/// Takes a space, comment or line break in a block collection of an indentation. A comment indented further than the
/// collection that follows an entry belongs to that entry's end, with the blank lines before it.
fn blank_in_block<'s>(items: &mut Vec<Item<'s>>, indent: usize, mark: Mark<'s>) -> Result<(), Unsupported> {
    if let [.., Item { value: Some(value), .. }, item] = items.as_mut_slice()
        && !value.end.is_empty()
        && mark.kind == Kind::Comment
        && mark.indent > indent
        && item.value.is_none()
        && item.separator.is_none()
        && item.start.iter().all(|mark| matches!(mark.kind, Kind::LineBreak | Kind::Space))
    {
        value.end.append(&mut item.start);
        value.end.push(mark);
        items.pop();
        return Ok(());
    }
    let item = last(items)?;
    match &mut item.value {
        None => item.marks().push(mark),
        Some(value)
            if mark.kind == Kind::LineBreak && value.end.last().is_some_and(|last| last.kind == Kind::Comment) =>
        {
            value.end.push(mark);
        }
        Some(_) => items.push(Item::starting(vec![mark])),
    }
    Ok(())
}

/// Takes the blank lines behind a key without a value, which belong to the next key, from the key's separator.
fn take_blank_lines<'s>(separator: &mut Vec<Mark<'s>>, indent: usize) -> Vec<Mark<'s>> {
    let mut line_breaks = Vec::new();
    for (index, mark) in separator.iter().enumerate() {
        match mark.kind {
            Kind::LineBreak => line_breaks.push(index),
            Kind::Space => {}
            Kind::Comment if mark.indent <= indent => {}
            _ => line_breaks.clear(),
        }
    }
    line_breaks.get(1).map_or_else(Vec::new, |second| separator.split_off(*second))
}

fn block_map<'s>(
    items: &mut Vec<Item<'s>>,
    indent: usize,
    mark: Mark<'s>,
    is_key_line: &mut bool,
) -> Result<Next<'s>, Unsupported> {
    if mark.is_blank() {
        if mark.kind == Kind::LineBreak {
            *is_key_line = false;
        }
        return blank_in_block(items, indent, mark).map(|()| Next::Taken);
    }
    if mark.indent < indent {
        return Ok(Next::Ended);
    }
    let is_at_key = !*is_key_line && mark.indent == indent;
    let item = last(items)?;
    let has_value = item.value.is_some();
    let is_next = has_value || is_at_key && item.separator.is_some() && mark.kind != Kind::SequenceEntry;
    let start = match &mut item.separator {
        Some(separator) if is_next && !has_value => take_blank_lines(separator, indent),
        _ => Vec::new(),
    };
    match mark.kind {
        Kind::MapValue => {
            *is_key_line = true;
            if is_next {
                items.push(Item::without_key(start, mark));
            } else if item.separator.as_ref().is_some_and(|separator| has(separator, Kind::MapValue)) {
                let inner = vec![Item::without_key(Vec::new(), mark)];
                return Ok(Next::Open(Token::new(mark, Form::BlockMap(inner))));
            } else {
                item.separator.get_or_insert_default().push(mark);
            }
        }
        Kind::Scalar | Kind::SingleQuoted | Kind::DoubleQuoted => {
            let scalar = Token::new(mark, Form::Flow { kind: mark.kind, text: mark.text });
            if is_next {
                items.push(Item::keyed(start, scalar));
            } else if item.separator.is_some() {
                return Ok(Next::Open(scalar));
            } else {
                item.key = Some(scalar);
                item.separator = Some(Vec::new());
            }
            *is_key_line = true;
        }
        Kind::SequenceEntry | Kind::BlockHeader | Kind::Open(_) => {
            let is_sequence = mark.kind == Kind::SequenceEntry;
            if is_sequence && item.separator.as_ref().is_some_and(|marks| !has(marks, Kind::LineBreak)) {
                return Err(Unsupported);
            }
            if !is_sequence && is_at_key {
                items.push(Item::starting(start));
            }
            return value_start(mark, &mut Vec::new(), is_key_line).map(Next::Open);
        }
        _ => return Err(Unsupported),
    }
    Ok(Next::Taken)
}

fn block_sequence<'s>(
    items: &mut Vec<Item<'s>>,
    indent: usize,
    mark: Mark<'s>,
    is_key_line: &mut bool,
) -> Result<Next<'s>, Unsupported> {
    if mark.is_blank() {
        return blank_in_block(items, indent, mark).map(|()| Next::Taken);
    }
    let item = last(items)?;
    if mark.kind == Kind::SequenceEntry && mark.indent == indent {
        if item.value.is_some() || has(&item.start, Kind::SequenceEntry) {
            items.push(Item::starting(vec![mark]));
        } else {
            item.start.push(mark);
        }
        return Ok(Next::Taken);
    }
    if mark.indent <= indent {
        return Ok(Next::Ended);
    }
    value_start(mark, &mut item.start, is_key_line).map(Next::Open)
}

fn flow_collection<'s>(
    brackets: Brackets,
    items: &mut Vec<Item<'s>>,
    end: &mut Vec<Mark<'s>>,
    mark: Mark<'s>,
) -> Result<Next<'s>, Unsupported> {
    let item = items.last_mut().filter(|item| item.value.is_none());
    match mark.kind {
        Kind::Close(closing) if closing == brackets => {
            if brackets == Brackets::Square {
                items.iter_mut().for_each(Item::use_key_as_value);
            }
            end.push(mark);
        }
        Kind::Comma => match item {
            Some(item) if item.separator.is_none() => item.start.push(mark),
            _ => items.push(Item::starting(vec![mark])),
        },
        Kind::MapValue => match item {
            Some(item) => item.separator.get_or_insert_default().push(mark),
            None => items.push(Item::without_key(Vec::new(), mark)),
        },
        Kind::Space | Kind::Comment | Kind::LineBreak => match item {
            Some(item) => item.marks().push(mark),
            None => items.push(Item::starting(vec![mark])),
        },
        Kind::Scalar | Kind::SingleQuoted | Kind::DoubleQuoted => {
            let scalar = Token::new(mark, Form::Flow { kind: mark.kind, text: mark.text });
            if item.is_some_and(|item| item.separator.is_some()) {
                return Ok(Next::Open(scalar));
            }
            place_in_brackets(items, scalar);
        }
        Kind::Open(brackets) => {
            let form = Form::FlowCollection { brackets, items: Vec::new() };
            return Ok(Next::Open(Token::new(mark, form)));
        }
        _ => return Err(Unsupported),
    }
    Ok(Next::Taken)
}

/// Puts a value into brackets: behind the colon of the last entry, or as a key until it shows whether a colon follows.
fn place_in_brackets<'s>(items: &mut Vec<Item<'s>>, token: Token<'s>) {
    match items.last_mut().filter(|item| item.value.is_none()) {
        Some(item) if item.separator.is_some() => item.value = Some(token),
        Some(item) => {
            item.key = Some(token);
            item.separator = Some(Vec::new());
        }
        None => items.push(Item::keyed(Vec::new(), token)),
    }
}

impl Item<'_> {
    /// Makes what was read as a key in a sequence its value when no colon follows.
    fn use_key_as_value(&mut self) {
        let has_colon = self.separator.as_ref().is_some_and(|marks| has(marks, Kind::MapValue));
        if self.value.is_none()
            && !has_colon
            && let Some(mut value) = self.key.take()
        {
            value.end.extend(self.separator.take().unwrap_or_default());
            self.value = Some(value);
        }
    }
}
