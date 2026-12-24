package domain

// RequestStatementPath is the virtual path that cites a request's text as a business statement. `//` cannot
// occur in a repository tree path, so this evidence never collides with, or authorizes changes to, a
// repository file.
const RequestStatementPath = "milo://request"

// RequestStatementText is the text a request statement cites: the title, a blank line, then the body.
func RequestStatementText(title, body string) string { return title + "\n\n" + body }
