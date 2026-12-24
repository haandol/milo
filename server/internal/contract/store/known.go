package store

import (
	"crypto/sha256"
	"encoding/json"
	"io/fs"
	"path"
	"slices"
	"sync"

	"github.com/haandol/milo/server/internal/jsjson"
)

// Records is the record contract as the canonical store keeps it: a stored body is read as the contract knows
// it (Known) and written only when the contract accepts it whole (Check).
var Records records

type records struct{}

// Known is a stored body of the record kind as the current contract knows it: without the members the contract
// does not know, at any depth, and otherwise as stored. A body the contract accepts, a body that is not JSON,
// and a body of no record kind are returned as they are; a body that breaks the contract in another way (a
// missing required field, a wrong type) keeps that fault for the reader to refuse.
//
// This is what lets the release before this one read what this one wrote: a field a later release added is
// ignored, and a record rewritten from it carries only the fields of the writer's contract.
//
// A body with nothing to prune is returned without validating it: the reader validates what it decodes, so the
// contract is checked once on read. Only a body pruning changed is validated here, to keep one the contract
// already accepts as stored.
//
// Reads repeat the same bodies — a pass lists the same records again and again — so a body Known returned as
// stored is remembered by its digest and returned again without parsing it (see asStored).
func (records) Known(kind string, body []byte) []byte {
	if !isKind(kind) {
		return body
	}
	key := storedKey(kind, body)
	if asStored.has(key) {
		return body
	}
	value, err := jsjson.ParseBytes(body)
	if err != nil {
		return body
	}
	shapes, err := loadShapes()
	if err != nil {
		return body
	}
	if !shapes.prune(kind+".json", value) || validate(kind, body) == nil {
		asStored.add(key)
		return body
	}
	known, err := jsjson.Stringify(value)
	if err != nil {
		return body
	}
	return known
}

// storedKey names a stored body of a record kind by the digest of both.
func storedKey(kind string, body []byte) [sha256.Size]byte {
	hash := sha256.New()
	hash.Write([]byte(kind))
	hash.Write([]byte{0})
	hash.Write(body)
	var key [sha256.Size]byte
	hash.Sum(key[:0])
	return key
}

// asStoredLimit is how many bodies asStored remembers at most.
const asStoredLimit = 16_384

// asStored are the bodies, by storedKey, the contract knows whole as stored: Known depends on nothing but the
// kind and the bytes, so the verdict holds for the process. It keeps two generations of at most half of
// asStoredLimit each: once the current one is full it becomes the previous one, and a body read again from
// the previous one moves to the current, so the bodies a process keeps reading stay remembered while its
// memory stays bounded.
var asStored = newStoredBodies()

type storedBodies struct {
	mu                sync.Mutex
	current, previous map[[sha256.Size]byte]struct{}
}

func newStoredBodies() *storedBodies {
	return &storedBodies{current: map[[sha256.Size]byte]struct{}{}, previous: map[[sha256.Size]byte]struct{}{}}
}

func (s *storedBodies) has(key [sha256.Size]byte) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.current[key]; ok {
		return true
	}
	if _, ok := s.previous[key]; ok {
		s.keep(key)
		return true
	}
	return false
}

func (s *storedBodies) add(key [sha256.Size]byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.keep(key)
}

// keep remembers key in the current generation, starting a new one first when it is full.
func (s *storedBodies) keep(key [sha256.Size]byte) {
	if len(s.current) >= asStoredLimit/2 {
		s.previous, s.current = s.current, map[[sha256.Size]byte]struct{}{}
	}
	s.current[key] = struct{}{}
}

// Check reports whether body is a valid body of the record kind under the current contract, unknown members
// included: the store writes no other.
func (records) Check(kind string, body []byte) error { return Validate(kind, body) }

// shapes are the contract's documents as plain JSON, by path within schema/, for finding the members a body
// holds that the contract does not know.
type shapes map[string]map[string]any

var loadShapes = sync.OnceValues(func() (shapes, error) {
	sub, err := fs.Sub(documents, "schema")
	if err != nil {
		return nil, err
	}
	out := shapes{}
	err = fs.WalkDir(sub, ".", func(name string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() || path.Ext(name) != ".json" {
			return err
		}
		raw, err := fs.ReadFile(sub, name)
		if err != nil {
			return err
		}
		var document map[string]any
		if err := json.Unmarshal(raw, &document); err != nil {
			return err
		}
		out[name] = document
		return nil
	})
	return out, err
})

// prune removes from value, in place, the members the document at name does not know, and reports whether it
// removed any.
func (s shapes) prune(name string, value any) bool {
	document, ok := s[name]
	return ok && s.walk(document, path.Dir(name), value)
}

// walk prunes value against schema, a node of a document in directory dir (where its references resolve). The
// contract's documents use $ref (a document path), anyOf, properties, additionalProperties and items; an
// object member the schema states no rule for is unknown only where additionalProperties is false.
func (s shapes) walk(schema map[string]any, dir string, value any) bool {
	if ref, ok := schema["$ref"].(string); ok {
		return s.prune(path.Join(dir, ref), value)
	}
	if branches, ok := schema["anyOf"].([]any); ok {
		branch, at, ok := s.branch(branches, dir, value)
		return ok && s.walk(branch, at, value)
	}
	changed := false
	switch v := value.(type) {
	case *jsjson.Object:
		properties, _ := schema["properties"].(map[string]any)
		for _, key := range v.Keys() {
			member, _ := v.Get(key)
			if rule, ok := properties[key].(map[string]any); ok {
				changed = s.walk(rule, dir, member) || changed
				continue
			}
			switch rest := schema["additionalProperties"].(type) {
			case bool:
				if !rest {
					v.Delete(key)
					changed = true
				}
			case map[string]any:
				changed = s.walk(rest, dir, member) || changed
			}
		}
	case []any:
		if items, ok := schema["items"].(map[string]any); ok {
			for _, item := range v {
				changed = s.walk(items, dir, item) || changed
			}
		}
	}
	return changed
}

// branch is the first of an anyOf's branches value can be: of its type and, for an object, holding every
// constant member the branch names (a discriminator such as kind) with that value. No branch is false.
func (s shapes) branch(branches []any, dir string, value any) (map[string]any, string, bool) {
	for _, candidate := range branches {
		branch, ok := candidate.(map[string]any)
		if !ok {
			continue
		}
		at := dir
		for {
			ref, ok := branch["$ref"].(string)
			if !ok {
				break
			}
			name := path.Join(at, ref)
			if branch, ok = s[name]; !ok {
				return nil, "", false
			}
			at = path.Dir(name)
		}
		if admits(branch, value) {
			return branch, at, true
		}
	}
	return nil, "", false
}

// admits reports whether value is of the schema node's type and, for an object, holds its constant members.
// A node without a type (a nested anyOf) admits any value.
func admits(schema map[string]any, value any) bool {
	switch v := value.(type) {
	case nil:
		return typed(schema, "null")
	case bool:
		return typed(schema, "boolean")
	case float64:
		return typed(schema, "number", "integer")
	case string:
		return typed(schema, "string")
	case []any:
		return typed(schema, "array")
	case *jsjson.Object:
		if !typed(schema, "object") {
			return false
		}
		properties, _ := schema["properties"].(map[string]any)
		for key, rule := range properties {
			constant, ok := rule.(map[string]any)["const"]
			if !ok {
				continue
			}
			member, present := v.Get(key)
			if !present || member != constant {
				return false
			}
		}
		return true
	}
	return false
}

// typed reports whether the schema node's type, one name or a list of them, allows one of names; a node
// without a type allows every one.
func typed(schema map[string]any, names ...string) bool {
	var allowed []any
	switch t := schema["type"].(type) {
	case nil:
		return true
	case string:
		allowed = []any{t}
	case []any:
		allowed = t
	}
	for _, name := range names {
		if slices.Contains(allowed, any(name)) {
			return true
		}
	}
	return false
}
