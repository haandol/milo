// Package runrecords holds rules over the records a run keeps of its rounds.
package runrecords

import "github.com/haandol/milo/server/internal/jsjson"

// ChangeStart is what a change run's next round starts from, applied on the base commit, read from run's
// record: its checkpoint's round and changes, as the record holds them, or a nil round and no changes (the base
// commit itself) while the run has no checkpoint — absent, null or any other falsy value.
func ChangeStart(run *jsjson.Object) (round any, changes any) {
	value, _ := run.Get("checkpoint")
	checkpoint, ok := value.(*jsjson.Object)
	if !ok || !jsjson.Truthy(checkpoint) {
		return nil, []any{}
	}
	return member(checkpoint, "round"), member(checkpoint, "changes")
}

// member is an object's member, jsjson.Undefined when it has none.
func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}
