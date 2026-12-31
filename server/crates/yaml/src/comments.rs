//! Comments, as far as the nodes depend on them.
//!
//! The text of a comment is not kept, but its place is: a block collection ends in front of the comments that are
//! indented as it is, and an empty value stands where the collection around it ends. Whether a comment heads what
//! follows also decides which of two problems of a text is reported (see [`Heads`]).

use std::collections::VecDeque;

use crate::error::Fault;
use crate::reader::{Mark, is_blank, is_break, is_break_or_end};
use crate::scanner::{Scanner, Token, TokenKind};

/// How many blank characters are looked over for the next comment.
const LOOK_AHEAD: usize = 512;

struct Comment {
    kind: Kind,
    /// The first token from this index on takes the comment.
    owner: usize,
    /// Where the comment begins. The column counts from one, unlike the one of every other mark.
    start: Mark,
    end: usize,
    /// Where the scan that found the comment began: what lies between is no content.
    scanned_from: usize,
}

enum Kind {
    /// It stands above what it belongs to.
    Head {
        /// Whether an empty line follows it.
        detached: bool,
    },
    /// It stands below what it belongs to.
    Foot,
}

/// Comments on successive lines, which belong together.
struct Run {
    start: Mark,
    /// Whether an empty line follows the last one.
    detached: bool,
}

#[derive(Default)]
pub(crate) struct Comments {
    /// The comments that no token has taken yet, in the order of the text.
    waiting: VecDeque<Comment>,
    pub heads: Heads,
}

/// The comments above the next event. They are why the parser looks at the token behind a `-` early.
#[derive(Default)]
pub(crate) struct Heads {
    pub count: usize,
    /// Whether an empty line follows the last one.
    pub detached: bool,
}

impl Comments {
    /// Takes the comments of the token, and counts those above it. The end of a block has no comment above it: that one
    /// waits for the next token.
    pub fn take_for(&mut self, token: &Token) {
        while let Some(comment) = self.waiting.front().filter(|comment| comment.owner <= token.start.index) {
            if let Kind::Head { detached } = comment.kind {
                if token.kind == TokenKind::BlockEnd {
                    return;
                }
                self.heads.count += 1;
                self.heads.detached = detached;
            }
            self.waiting.pop_front();
        }
    }

    /// Where a block collection of the column `indent` ends: in front of the comments at that column that directly
    /// follow its content, else at `end`.
    pub fn end_of_block(&self, indent: Option<usize>, mut end: Mark) -> Mark {
        let mut stop = end.index;
        for comment in self.waiting.iter().rev() {
            if comment.end < stop {
                break;
            }
            if Some(comment.start.column) == indent.map(|column| column + 1) {
                end = comment.start;
            }
            // Between two comments that touch there is no content.
            stop = comment.scanned_from;
        }
        end
    }

    fn push_foot(&mut self, owner: usize, start: Mark, end: usize, scanned_from: usize) {
        self.waiting.push_back(Comment { kind: Kind::Foot, owner, start, end, scanned_from });
    }
}

impl Scanner<'_> {
    /// Passes the comment that follows on this line.
    pub(crate) fn skip_line_comment(&mut self) -> Result<(), Fault> {
        if self.reader.newlines > 0 {
            return Ok(());
        }
        for ahead in 0..LOOK_AHEAD {
            if let Err(fault) = self.reader.ensure(ahead + 1) {
                self.put_aside(fault);
                break;
            }
            let character = self.reader.peek(ahead);
            if character == '#' {
                return self.skip_comment(ahead);
            }
            if !is_blank(character) {
                break;
            }
        }
        Ok(())
    }

    /// Passes the comments that begin here, up to the break of the last one, and decides for each run of them whether
    /// it belongs to what precedes it or to what follows. `scanned_from` is where the white space before them begins.
    pub(crate) fn scan_comments(&mut self, scanned_from: Mark) -> Result<(), Fault> {
        // A comma belongs to the entry before it.
        let mut last = self.tokens.iter().rev();
        let mut token = last.next();
        if token.is_some_and(|token| token.kind == TokenKind::FlowEntry) {
            token = last.next().or(token);
        }
        let follows_value = token.is_some_and(|token| token.kind == TokenKind::Value);
        let mut owner = token.map_or(0, |token| token.start.index);

        let Mark { mut line, mut column, .. } = self.reader.mark;
        // The line on which a comment still is a foot of the content above it.
        let foot_line = (scanned_from.line > 0).then(|| line + 1 - self.reader.newlines);
        let mut scanned_from = scanned_from.index;
        let indent = self.indent.unwrap_or(0);
        // Whether the next empty line is the first below the content.
        let mut first_empty = self.reader.newlines <= 1;
        let mut run: Option<Run> = None;

        // Whether the last break was not an ASCII one. The line behind it is not looked over: it counts as content.
        let mut wide_break = false;
        let mut ahead = 0;
        while ahead < LOOK_AHEAD {
            if let Err(fault) = self.reader.ensure(ahead + 1) {
                self.put_aside(fault);
                break;
            }
            let character = if wide_break { char::REPLACEMENT_CHARACTER } else { self.reader.peek(ahead) };
            let here = self.reader.mark.index + ahead;
            column += 1;
            if is_blank(character) {
                ahead += 1;
                continue;
            }

            let closes_flow = self.flow_level > 0 && matches!(character, ']' | '}');
            if closes_flow || is_break_or_end(character) {
                if let Some(Run { start, detached }) = &mut run
                    && (closes_flow || !*detached)
                {
                    let dedented = start.column <= indent;
                    let below_content = Some(start.line) == foot_line && !follows_value;
                    if closes_flow || first_empty && (below_content || dedented) {
                        // A dedented comment has nothing to do with the token before it.
                        let owner_index = if dedented { start.index } else { owner };
                        self.comments.push_foot(owner_index, *start, here, scanned_from);
                        (owner, scanned_from, run) = (here, here, None);
                    } else if character != '\0' {
                        *detached = true;
                    }
                }
                if !is_break(character) {
                    break;
                }
                (first_empty, wide_break) = (false, !character.is_ascii());
                (line, column) = (line + 1, 0);
                ahead += 1;
                continue;
            }

            // A comment further out than the ones before it separates them from what follows.
            if let Some(Run { start, .. }) = run
                && column <= indent
                && column != start.column
            {
                self.comments.push_foot(owner, start, here, scanned_from);
                (owner, scanned_from, run) = (here, here, None);
            }
            if character != '#' {
                break;
            }

            run.get_or_insert(Run { start: Mark { index: here, line, column }, detached: false }).detached = false;
            self.skip_comment(ahead)?;
            wide_break = !self.reader.current().is_ascii();
            // The break that ends the comment is looked over already.
            ahead = 1;
            (line, column) = (self.reader.mark.line, 0);
        }

        if let Some(Run { start, detached }) = run {
            let end = self.reader.mark.index + ahead - 1;
            let kind = Kind::Head { detached };
            self.comments.waiting.push_back(Comment { kind, owner: start.index, start, end, scanned_from });
        }
        Ok(())
    }

    /// Passes everything up to the comment that begins `ahead` characters from here, and the comment.
    fn skip_comment(&mut self, ahead: usize) -> Result<(), Fault> {
        let begin = self.reader.mark.index + ahead;
        loop {
            self.reader.ensure(1)?;
            if !is_break_or_end(self.reader.current()) {
                self.reader.take();
            } else if self.reader.mark.index >= begin {
                return Ok(());
            } else {
                self.reader.ensure(2)?;
                self.reader.skip_break();
            }
        }
    }
}
