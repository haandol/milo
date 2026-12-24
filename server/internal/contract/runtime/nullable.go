package runtime

import "github.com/haandol/milo/server/internal/contract/schemaset"

// Nullable is a contract field that may be absent and may be null (see schemaset.Nullable).
type Nullable[T any] = schemaset.Nullable[T]

// Of is a present, non-null value.
func Of[T any](value T) Nullable[T] { return schemaset.Of(value) }

// Null is a present null.
func Null[T any]() Nullable[T] { return schemaset.Null[T]() }
