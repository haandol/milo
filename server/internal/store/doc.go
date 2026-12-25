// Package store is Milo's canonical store, one DynamoDB table: entity documents with their revision
// history, the project audit log, sealed credentials, session tokens and controller leases.
//
// Entity bodies are JSON the caller encodes; the store adds the revision, stores the bytes it was given and
// returns them as stored. With a record contract (Options.Records), as an installation's store has, it writes
// only a body the contract accepts whole and returns each body without the members the contract does not know,
// so a release reads, and rewrites without them, the records the next release wrote.
//
// Every write runs in a transaction. It begins on the installation's epoch, keeps its writes until the end, shows
// them to its own reads, and commits them together on the condition that the epoch has not moved, advancing it; so
// concurrent writers of different records still serialize. A transaction that loses to another is retried a fixed
// number of times, after a randomized backoff so writers that lost to each other do not retry in step, and then
// fails with a conflict. More writes than one DynamoDB transaction holds are first recorded as a pending commit,
// which one conditional write decides and the next transaction finishes if this process cannot (commit.go).
package store
