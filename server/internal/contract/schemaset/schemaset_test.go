package schemaset

import (
	"fmt"
	"sync"
	"testing"
	"testing/fstest"
)

// Many requests may validate against documents no one has compiled yet at the same moment; the set compiles
// each once and never races on its compiler.
func TestCompilesDocumentsConcurrentlyForTheirFirstUse(t *testing.T) {
	documents := fstest.MapFS{}
	for i := range 40 {
		documents[fmt.Sprintf("d%d.json", i)] = &fstest.MapFile{Data: []byte(fmt.Sprintf(
			`{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"n":{"$ref":"d%d.json"}}}`,
			(i+1)%40))}
	}
	set := New(documents, nil)
	var wg sync.WaitGroup
	errs := make(chan error, 400)
	for range 10 {
		for i := range 40 {
			wg.Add(1)
			go func() {
				defer wg.Done()
				errs <- set.Validate(fmt.Sprintf("d%d", i), []byte(`{"n":{}}`))
			}()
		}
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
}
