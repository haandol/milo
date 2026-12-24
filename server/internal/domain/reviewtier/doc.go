// Package reviewtier judges how much human review a Milo pull request needs before it is merged. It
// synthesizes a tier from the control service's own facts of the actual diff and the review task's validated
// output under the active rubric, reads rubrics and review output strictly, and classifies repository paths
// into the fixed categories that always make a pull request high. The path, run and check rules it shares with
// other packages are the domain package's. A tier is never itself an approval; the package performs no I/O.
package reviewtier
