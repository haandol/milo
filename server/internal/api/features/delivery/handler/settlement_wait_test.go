package deliveryhandler

import (
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// specs/external-write write-finding-late-landing: the request of a write whose answer was lost may land after a
// read that shows nothing of it. So an administrator settles it as not applied only once it was last recorded
// ports.StoppedAdmissionMS ago, and a refusal leaves every record as it was.
func TestAWriteWhoseAnswerWasLostIsNotSettledAsNotAppliedWhileItMayStillLand(t *testing.T) {
	kinds := map[string]bool{}
	for _, value := range list(services, "cases") {
		item := value.(*jsjson.Object)
		edit := agedForSettlement(item)
		if edit == nil {
			continue
		}
		kind := ""
		now, _ := item.Number("now")
		// The receipt as the settlement finds it, last recorded one millisecond too recently.
		early := func(recordKind string, record *jsjson.Object) {
			if recordKind == "operations" && text(record, "id") == text(item, "args", "operationId") && text(record, "state") == "unknown" {
				kind = text(record, "kind")
				record.Set("updatedAt", now-ports.StoppedAdmissionMS+1)
			}
		}
		for recordKind, texts := range state(at(item, "before")) {
			for _, body := range texts {
				record, _ := jsjson.Parse(body)
				early(recordKind, record.(*jsjson.Object))
			}
		}
		if kind == "" || kinds[kind] {
			continue
		}
		kinds[kind] = true
		t.Run(kind, func(t *testing.T) {
			r := newEditedReplay(t, item, early)
			before := r.records(t)
			if _, err := r.call(t, item); codeOf(err) != domain.NotReady {
				t.Fatalf("settling answered %v, want %s", err, domain.NotReady)
			}
			if after := r.records(t); !reflect.DeepEqual(after, before) {
				t.Errorf("the refused settlement changed the records to\n%v\nfrom\n%v", after, before)
			}
			if len(r.hooks) != 0 {
				t.Errorf("the refused settlement called %d hooks", len(r.hooks))
			}
			// The same settlement passes once the wait is over.
			r = newEditedReplay(t, item, edit)
			if _, err := r.call(t, item); err != nil {
				t.Errorf("settling after the wait answered %v", err)
			}
		})
	}
	if !kinds["publish"] {
		t.Fatal("no recorded settlement of a publication whose answer was lost")
	}
}
