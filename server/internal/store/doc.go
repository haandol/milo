// Package store is Milo's canonical store on PostgreSQL and Aurora DSQL: entity documents with their revision
// history, the project audit log, sealed credentials, session tokens and controller leases.
//
// Entity bodies are JSON the caller encodes; the store adds the revision, stores the bytes it was given and
// returns them as stored. With a record contract (Options.Records), as an installation's store has, it writes
// only a body the contract accepts whole and returns each body without the members the contract does not know,
// so a release reads, and rewrites without them, the records the next release wrote.
//
// Every write runs in a transaction that first advances the installation fence's epoch, so concurrent writers on
// different rows still serialize (DSQL only detects conflicts on rows both transactions write). A transaction
// that loses a serialization conflict is retried a fixed number of times, after a randomized backoff so
// writers that lost to each other do not retry in step, and then fails with a conflict.
package store
