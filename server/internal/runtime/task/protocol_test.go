package task

import (
	"encoding/json"
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// TestTheWorkerBuildsTheSandboxTheTaskWasGiven sends every sandbox option through the channel: one the launch
// leaves out would silently fall back to a default in the worker.
func TestTheWorkerBuildsTheSandboxTheTaskWasGiven(t *testing.T) {
	var opts sandbox.Options
	value := reflect.ValueOf(&opts).Elem()
	for i := range value.NumField() {
		switch field := value.Field(i); field.Kind() {
		case reflect.String:
			field.SetString("/fixture/" + value.Type().Field(i).Name)
		case reflect.Slice:
			field.Set(reflect.ValueOf([]string{"/fixture/a", "/fixture/b"}))
		default:
			t.Fatalf("give %s a value", value.Type().Field(i).Name)
		}
	}
	line, err := json.Marshal(NewLaunchSandbox(opts))
	if err != nil {
		t.Fatal(err)
	}
	var received LaunchSandbox
	if err := json.Unmarshal(line, &received); err != nil {
		t.Fatal(err)
	}
	if got := received.Options(); !reflect.DeepEqual(got, opts) {
		t.Fatalf("options = %+v\nwant %+v", got, opts)
	}
}
