package runtime

import "github.com/haandol/milo/server/internal/contract/schemaset"

// Record is a contract object whose keys are data, kept in the order its JSON states them (see
// schemaset.Record).
type Record[V any] = schemaset.Record[V]

// Entry is one key and its value in a Record.
type Entry[V any] = schemaset.Entry[V]
