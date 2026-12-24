// Package ticket holds Milo's pure rules for tracker tickets: which tickets a profile selects and in what order
// their work is dispatched, how long infrastructure retries wait, whether a ticket's state is Milo's own write,
// and the ticket review — its items and verdict, the lines and section Milo writes on a ticket, and reading that
// section back to recover a lost review.
//
// Text is read as JavaScript reads it, so the Go server writes and recognizes the same bytes the TypeScript
// server does: lengths count UTF-16 code units, white space is what JavaScript's `\s` matches, and names
// compare as `trim().toLowerCase()` makes them.
package ticket
