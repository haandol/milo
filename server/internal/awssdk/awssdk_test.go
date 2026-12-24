package awssdk

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/credentials"
	"github.com/aws/aws-sdk-go-v2/service/sts"
)

// closedEarly sends each request as net/http may when the answer arrives before it has finished with the
// body: the body is read to its length, the SDK closes it, and net/http then checks it for further bytes. A
// failed check makes net/http close the connection the answer is being read from.
type closedEarly struct {
	mu     sync.Mutex
	bodies int
	failed []string
}

func (c *closedEarly) Do(req *http.Request) (*http.Response, error) {
	if req.Body != nil && req.ContentLength > 0 {
		var sent bytes.Buffer
		_, _ = io.Copy(&sent, io.LimitReader(req.Body, req.ContentLength))
		_ = req.Body.Close()
		_, err := io.Copy(io.Discard, req.Body)
		c.mu.Lock()
		c.bodies++
		if err != nil {
			c.failed = append(c.failed, err.Error())
		}
		c.mu.Unlock()
		req = req.Clone(req.Context())
		req.Body = io.NopCloser(&sent)
	}
	return http.DefaultClient.Do(req)
}

func TestAClientOfTheConfigSendsItsBodyOnlyThroughRead(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/xml")
		_, _ = io.WriteString(w, `<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>`)
	}))
	defer server.Close()
	for _, protected := range []bool{false, true} {
		client := &closedEarly{}
		cfg := aws.Config{
			Region:      "us-east-1",
			Credentials: credentials.NewStaticCredentialsProvider("AKID", "secret", ""),
			HTTPClient:  client,
		}
		if protected {
			cfg = With(cfg)
		}
		_, err := sts.NewFromConfig(cfg, func(o *sts.Options) { o.BaseEndpoint = aws.String(server.URL) }).
			GetCallerIdentity(context.Background(), &sts.GetCallerIdentityInput{})
		if err != nil {
			t.Fatal(err)
		}
		if client.bodies == 0 {
			t.Fatal("no request body was sent")
		}
		// Without the option the closed body fails net/http's check; with it the body ends cleanly.
		if failed := len(client.failed) != 0; failed == protected {
			t.Fatalf("protected = %v, failed checks = %v", protected, client.failed)
		}
	}
}
