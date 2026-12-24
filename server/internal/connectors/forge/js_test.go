package forge

import "testing"

func TestOrderedKeepsTheFirstPlaceOfARepeatedKey(t *testing.T) {
	m := newOrdered[int]()
	m.set("a", 1)
	m.set("b", 2)
	m.set("a", 3)
	if list := m.list(); len(list) != 2 || list[0] != 3 || list[1] != 2 || m.keys[0] != "a" {
		t.Fatalf("map %v %v", m.keys, list)
	}
}
