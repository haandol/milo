package codecommit

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"sync"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
)

// closedEarly sends each request as net/http may when the answer arrives before it has finished with the
// body: the body is read to its length, the SDK closes it, and net/http then checks it for further bytes.
// A failed check makes net/http close the connection the answer is being read from.
type closedEarly struct {
	next   aws.HTTPClient
	mu     sync.Mutex
	bodies int
	failed []string
}

func (c *closedEarly) Do(req *http.Request) (*http.Response, error) {
	if req.Body == nil || req.ContentLength <= 0 {
		return c.next.Do(req)
	}
	var sent bytes.Buffer
	_, _ = io.Copy(&sent, io.LimitReader(req.Body, req.ContentLength))
	_ = req.Body.Close()
	_, err := io.Copy(io.Discard, req.Body)
	c.mu.Lock()
	c.bodies++
	if err != nil {
		c.failed = append(c.failed, req.URL.Path+": "+err.Error())
	}
	c.mu.Unlock()
	out := req.Clone(req.Context())
	out.Body = io.NopCloser(&sent)
	return c.next.Do(out)
}

func TestARequestBodyClosedOnceTheAnswerArrivesEndsWithoutFailingTheSend(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	client := &closedEarly{next: h.client}
	a := h.adapter()
	a.HTTPClient = client
	// The read assumes the role (STS), reads the pull request (CodeCommit) and its builds (CodeBuild).
	read, err := a.Pull(context.Background(), withCI(connection()), credential, pull.RemoteID)
	if err != nil {
		t.Fatal(err)
	}
	if read.Checks[0].Status != "passed" {
		t.Fatalf("checks = %+v", read.Checks)
	}
	if client.bodies == 0 || len(client.failed) != 0 {
		t.Fatalf("bodies = %d, failed = %v", client.bodies, client.failed)
	}
}
