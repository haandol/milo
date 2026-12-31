//! The bytes of a provider's answer as text and as server-sent events, in whatever pieces they arrive.

/// Decodes UTF-8 that arrives in pieces: an incomplete character waits for its next bytes, and what is no UTF-8 is
/// U+FFFD.
#[derive(Default)]
pub(crate) struct Decoder {
    held: Vec<u8>,
}

impl Decoder {
    pub fn read(&mut self, piece: &[u8]) -> String {
        self.held.extend_from_slice(piece);
        let bytes = std::mem::take(&mut self.held);
        let mut text = String::with_capacity(bytes.len());
        let mut rest = &bytes[..];
        loop {
            let error = match str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    return text;
                }
                Err(error) => error,
            };
            let (valid, after) = rest.split_at(error.valid_up_to());
            text.push_str(&String::from_utf8_lossy(valid));
            let Some(invalid) = error.error_len() else {
                self.held = after.to_vec();
                return text;
            };
            text.push(char::REPLACEMENT_CHARACTER);
            rest = &after[invalid..];
        }
    }

    /// What is left once no byte follows.
    pub fn end(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.held)).into_owned()
    }
}

/// Splits a stream of server-sent events at the blank lines between them. A line ends with a line feed, a carriage
/// return or both.
#[derive(Default)]
pub(crate) struct Events {
    /// The text of no complete event yet, its line ends as line feeds. A carriage return at its end is kept until it is
    /// known whether its line feed follows.
    pending: String,
}

impl Events {
    /// Adds the next text and answers the events it completes, in order.
    pub fn read(&mut self, text: &str) -> Vec<String> {
        // The text had no blank line, so one can only begin at its last characters.
        let mut searched = self.pending.len().saturating_sub(2);
        self.push(text);
        let mut events = Vec::new();
        let mut start = 0;
        while let Some(blank) = find_blank_line(self.pending.as_bytes(), searched) {
            events.push(self.pending[start..blank].to_owned());
            start = blank + 2;
            searched = start;
        }
        self.pending.drain(..start);
        events
    }

    fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.pending.ends_with('\r') {
            self.pending.pop();
            if !text.starts_with('\n') {
                self.pending.push('\n');
            }
        }
        let (lines, open) = text.strip_suffix('\r').map_or((text, ""), |lines| (lines, "\r"));
        self.pending.push_str(&lines.replace("\r\n", "\n").replace('\r', "\n"));
        self.pending.push_str(open);
    }
}

/// Where the first two line feeds in a row at or after `from` begin.
fn find_blank_line(text: &[u8], from: usize) -> Option<usize> {
    text[from..].windows(2).position(|two| two == b"\n\n").map(|at| from + at)
}
