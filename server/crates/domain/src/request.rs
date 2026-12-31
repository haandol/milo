/// The virtual path that cites a request's text as a business statement. `//` cannot occur in a repository tree path,
/// so this evidence never collides with, or authorizes changes to, a repository file.
pub const REQUEST_STATEMENT_PATH: &str = "milo://request";

/// The text a request statement cites: the title, a blank line, then the body.
pub fn request_statement_text(title: &str, body: &str) -> String {
    format!("{title}\n\n{body}")
}
