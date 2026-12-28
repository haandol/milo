package deploystep

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-sdk-go-v2/aws"
	idptypes "github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider/types"
)

// answered runs a step for an event as Lambda does and returns what CloudFormation receives.
func answered(t *testing.T, step Step, event cfn.Event) cfn.Response {
	t.Helper()
	var got cfn.Response
	server := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		if _, typed := r.Header["Content-Type"]; r.Method != http.MethodPut || typed {
			t.Errorf("CloudFormation's address takes a PUT without a content type, got %s %v", r.Method, r.Header)
		}
		body, _ := io.ReadAll(r.Body)
		if err := json.Unmarshal(body, &got); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	event.ResponseURL, event.StackID, event.RequestID, event.LogicalResourceID = server.URL, "stack", "request", "Step"
	if _, err := cfn.LambdaWrap(step.Handler())(t.Context(), event); err != nil {
		t.Fatal(err)
	}
	if got.StackID != "stack" || got.RequestID != "request" || got.LogicalResourceID != "Step" {
		t.Errorf("the answer names another event: %+v", got)
	}
	return got
}

func fixed(data Data, err error) Step {
	return Step{
		Title:  "Test step",
		ID:     func(event cfn.Event, p Properties) string { return "test-" + p["name"] },
		Ensure: func(context.Context, Properties) (Data, error) { return data, err },
	}
}

func TestAStepAnswersItsDataUnderAStableID(t *testing.T) {
	t.Parallel()
	step := fixed(Data{"Sub": "s"}, nil)
	created := answered(t, step, cfn.Event{RequestType: cfn.RequestCreate, ResourceProperties: map[string]any{"name": "a"}})
	if created.Status != cfn.StatusSuccess || created.Data["Sub"] != "s" || created.PhysicalResourceID != "test-a" {
		t.Errorf("answer %+v", created)
	}
	// Another name must not look like a replacement, which CloudFormation would follow with a deletion.
	updated := answered(t, step, cfn.Event{RequestType: cfn.RequestUpdate, PhysicalResourceID: "test-a", ResourceProperties: map[string]any{"name": "b"}})
	if updated.PhysicalResourceID != "test-a" {
		t.Errorf("the resource was renamed to %s", updated.PhysicalResourceID)
	}
}

func TestAFailureLeavesAsItsNameOnly(t *testing.T) {
	t.Parallel()
	private := "arn:aws:iam::123456789012:role/private"
	for want, err := range map[string]error{
		"UserNotFoundException": &idptypes.UserNotFoundException{Message: &private},
		"MissingSubject":        errMissingSubject,
		"Error":                 errors.New(private),
	} {
		got := answered(t, fixed(nil, err), cfn.Event{RequestType: cfn.RequestCreate})
		if got.Status != cfn.StatusFailed || got.Reason != "Test step failed: "+want || len(got.Data) != 0 {
			t.Errorf("%s: answer %+v", want, got)
		}
	}
}

func TestDeletingAResourceKeepsWhatItsStepMade(t *testing.T) {
	t.Parallel()
	step := fixed(nil, errors.New("must not run"))
	if got := answered(t, step, cfn.Event{RequestType: cfn.RequestDelete, PhysicalResourceID: "test-a"}); got.Status != cfn.StatusSuccess {
		t.Errorf("answer %+v", got)
	}
	removed := false
	step.Remove = func(context.Context, Properties) error { removed = true; return nil }
	if got := answered(t, step, cfn.Event{RequestType: cfn.RequestDelete}); got.Status != cfn.StatusSuccess || !removed {
		t.Errorf("answer %+v, removed %v", got, removed)
	}
}

func TestOnlyTheInstallationAgentsStepRemovesAnything(t *testing.T) {
	t.Parallel()
	for name, step := range Steps(aws.Config{Region: "ap-northeast-1"}) {
		if (step.Remove != nil) != (name == "installation-agent") {
			t.Errorf("deleting the resource of %s removes something: %v", name, step.Remove != nil)
		}
	}
}

func TestAPasswordHasEveryClassAndItsLength(t *testing.T) {
	t.Parallel()
	seen := map[string]bool{}
	for range 200 {
		password, err := newPassword(24)
		if err != nil {
			t.Fatal(err)
		}
		for _, class := range passwordClasses {
			if !strings.ContainsAny(password, class) {
				t.Errorf("no character of %q", class)
			}
		}
		if len(password) != 24 || strings.Trim(password, strings.Join(passwordClasses, "")) != "" || seen[password] {
			t.Error("a password of the wrong length or alphabet, or one given twice")
		}
		seen[password] = true
	}
}
