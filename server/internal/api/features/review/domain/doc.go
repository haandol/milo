// Package reviewdomain holds the review feature's pure rules: the test code a file holds by its language's
// markers, the registered dependency declaration formats and what a change brings in through them, the Milo
// tier comments, the rubric rules (content, activation, revalidation, drafting), the business verification
// of a change and of a run's proof, and the facts a review tier judgement reads from a pull request's diff
// (dependencies, weakening signals, units and boundaries, cited locations). It performs no I/O; the YAML and
// factory definition parsers those facts need are passed in (Readers). Values whose digests the TypeScript
// computes over JSON in its stored key order are taken as that JSON, so a Go digest equals the TypeScript's.
package reviewdomain
