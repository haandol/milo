package jsjson

import (
	"crypto/sha256"
	"sync"
)

// canonicalMin is the size from which a raw JSON value's verdict is remembered: a smaller one costs less to
// parse and write again than to digest and look up.
const canonicalMin = 512

// canonicalLimit is how many verdicts canonical remembers at most.
const canonicalLimit = 16_384

// canonical are the raw JSON values, by SHA-256, that Stringify writes back byte for byte. Writing a value
// depends on nothing but its bytes, so the verdict holds for the process; responses write the same stored
// records again and again, and parsing them is what costs. A value written differently is not remembered, so
// it is parsed and written again every time.
//
// It keeps two generations of at most half of canonicalLimit each: once the current one is full it becomes the
// previous one, and a value written again from the previous one moves to the current.
var canonical = newDigests()

type digests struct {
	mu                sync.Mutex
	current, previous map[[sha256.Size]byte]struct{}
}

func newDigests() *digests {
	return &digests{current: map[[sha256.Size]byte]struct{}{}, previous: map[[sha256.Size]byte]struct{}{}}
}

func (d *digests) has(key [sha256.Size]byte) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	if _, ok := d.current[key]; ok {
		return true
	}
	if _, ok := d.previous[key]; ok {
		d.keep(key)
		return true
	}
	return false
}

func (d *digests) add(key [sha256.Size]byte) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.keep(key)
}

func (d *digests) keep(key [sha256.Size]byte) {
	if len(d.current) >= canonicalLimit/2 {
		d.previous, d.current = d.current, map[[sha256.Size]byte]struct{}{}
	}
	d.current[key] = struct{}{}
}
