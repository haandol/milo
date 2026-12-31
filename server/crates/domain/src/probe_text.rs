//! Keeps the text of the fixed probes from the build and the plan. Positions, lengths and white space are JavaScript's,
//! in UTF-16 code units.

use std::collections::HashSet;

use jsjson::{JsStr, JsString, Value, from_utf16, is_space};

use crate::EVALUATION_DIRECTORY;
use crate::probes::{items, text};

/// What stands in an evaluator's text where it quoted a fixed probe.
pub const PROBE_TEXT_WITHHELD: &str = "[probe text withheld]";

/// A probe file's line or command argument at least this long is the probe's own text wherever it is quoted whole.
const QUOTED_LINE_UNITS: usize = 8;

/// Any run of at least this many code units of a probe's file or command is its text, also inside a line.
const QUOTED_RUN_UNITS: usize = 24;

/// The text, written by an evaluator that held the fixed probes, without anything it quotes of them, so that the build and
/// the plan that receive it never learn the tests: every path under the evaluation directory (up to white space or one of
/// ``'"`<>()[]{},;``), each probe's command and every argument of it, each probe file's path, content and each of its
/// lines quoted whole, and any run of 24 code units or more of a probe's file or command quoted inside a longer line; a
/// literal shorter than 8 code units (after trimming) counts only inside such a run. Each quoted part, with the white
/// space between two of them, becomes one [`PROBE_TEXT_WITHHELD`]; the rest stays as it is, and the result is never longer
/// than the text (a longer one is cut to one unit less and ends in `…`).
///
/// `probes` are the evaluation probes as the run keeps them; a member that is not of its type reads as empty.
pub fn without_probe_text<'a>(text: impl AsRef<JsStr>, probes: impl IntoIterator<Item = &'a Value>) -> JsString {
    let units = text.as_ref().to_utf16();
    let mut quoted = Quoted { units: &units, covered: vec![false; units.len()] };
    let texts = ProbeTexts::of(probes);
    for literal in &texts.literals {
        quoted.cover_literal(literal);
    }
    quoted.cover_runs(&texts.sources);
    quoted.cover_evaluation_paths();
    quoted.cover_space_between();
    from_utf16(&quoted.withheld())
}

/// The probes' own texts.
#[derive(Default)]
struct ProbeTexts {
    /// What counts where it is quoted whole: trimmed and long enough.
    literals: HashSet<Vec<u16>>,
    /// What counts by any long enough run of it.
    sources: Vec<Vec<u16>>,
}

impl ProbeTexts {
    fn of<'a>(probes: impl IntoIterator<Item = &'a Value>) -> ProbeTexts {
        let mut texts = ProbeTexts::default();
        for probe in probes {
            let mut command = JsString::new();
            for (index, part) in items(probe.member("command")).iter().map(text).enumerate() {
                if index > 0 {
                    command.push_str(" ");
                }
                command.push_str(part);
                texts.add_literal(part);
            }
            texts.add_literal(&command);
            texts.sources.push(command.to_utf16());
            for file in items(probe.member("files")) {
                let content = text(file.member("content"));
                texts.add_literal(text(file.member("path")));
                texts.add_literal(content);
                let content = content.to_utf16();
                for line in content.split(|unit| *unit == u16::from(b'\n')) {
                    texts.add_literal(&from_utf16(line));
                }
                texts.sources.push(content);
            }
        }
        texts
    }

    fn add_literal(&mut self, literal: &JsStr) {
        let units = literal.trim().to_utf16();
        if units.len() >= QUOTED_LINE_UNITS {
            self.literals.insert(units);
        }
    }
}

/// A text and which of its code units quote a probe.
struct Quoted<'a> {
    units: &'a [u16],
    covered: Vec<bool>,
}

impl Quoted<'_> {
    fn cover_literal(&mut self, literal: &[u16]) {
        let mut from = 0;
        while let Some(at) = find(self.units, literal, from) {
            self.covered[at..at + literal.len()].fill(true);
            from = at + 1;
        }
    }

    fn cover_runs(&mut self, sources: &[Vec<u16>]) {
        let runs: HashSet<&[u16]> = sources.iter().flat_map(|source| source.windows(QUOTED_RUN_UNITS)).collect();
        for (at, run) in self.units.windows(QUOTED_RUN_UNITS).enumerate() {
            if runs.contains(run) {
                self.covered[at..at + QUOTED_RUN_UNITS].fill(true);
            }
        }
    }

    /// Covers the evaluation directory and the paths under it, as the global expression
    /// ``\.milo-evaluation(?:/[^\s'"`<>()[\]{},;]*)?`` matches them from left to right.
    fn cover_evaluation_paths(&mut self) {
        let directory: Vec<u16> = EVALUATION_DIRECTORY.trim_end_matches('/').encode_utf16().collect();
        let mut from = 0;
        while let Some(at) = find(self.units, &directory, from) {
            let mut end = at + directory.len();
            if self.units.get(end) == Some(&u16::from(b'/')) {
                end += 1;
                end += self.units[end..].iter().take_while(|unit| !ends_path(**unit)).count();
            }
            self.covered[at..end].fill(true);
            from = end;
        }
    }

    /// White space between two quotes goes with them, so they leave one marker.
    fn cover_space_between(&mut self) {
        let mut at = 0;
        while at < self.units.len() {
            let space = |at: usize| !self.covered[at] && is_space(u32::from(self.units[at]));
            let end = (at..self.units.len()).find(|at| !space(*at)).unwrap_or(self.units.len());
            if at > 0 && self.covered[at - 1] && self.covered.get(end) == Some(&true) {
                self.covered[at..end].fill(true);
            }
            at = end + 1;
        }
    }

    /// The text with a marker for each covered part. A marker may be longer than the short quote it replaces; the text
    /// never outgrows what was written.
    fn withheld(&self) -> Vec<u16> {
        let mut out = Vec::with_capacity(self.units.len());
        let mut at = 0;
        for part in self.covered.chunk_by(|a, b| a == b) {
            if part[0] {
                out.extend(PROBE_TEXT_WITHHELD.encode_utf16());
            } else {
                out.extend_from_slice(&self.units[at..at + part.len()]);
            }
            at += part.len();
        }
        if out.len() > self.units.len() {
            out.truncate(self.units.len() - 1);
            out.extend("…".encode_utf16());
        }
        out
    }
}

/// `text.indexOf(needle, from)` over code units.
fn find(text: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    text.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|at| from + at)
}

/// Whether a code unit ends a path under the evaluation directory.
fn ends_path(unit: u16) -> bool {
    is_space(u32::from(unit)) || "'\"`<>()[]{},;".encode_utf16().any(|end| end == unit)
}
