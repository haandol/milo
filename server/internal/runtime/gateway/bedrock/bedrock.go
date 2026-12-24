// Package bedrock is the work runtime's Amazon Bedrock model backend: an OpenAI model's inference profile,
// served through Bedrock's Responses API and authenticated with the runtime's own AWS identity, so no OpenAI
// key exists anywhere in the runtime.
package bedrock

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"net/http"
	"regexp"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	v4 "github.com/aws/aws-sdk-go-v2/aws/signer/v4"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/service/bedrock"
	"github.com/aws/aws-sdk-go-v2/service/bedrock/types"

	"github.com/haandol/milo/server/internal/awssdk"
	"github.com/haandol/milo/server/internal/domain"
)

// DefaultModel is the model a local runtime uses when none is configured; an installation sets its own.
const DefaultModel = "global.openai.gpt-6.1-sol"

var (
	// openAIProfile is an inference profile of an OpenAI model, which Bedrock serves through the Responses
	// API the coding CLI calls.
	openAIProfile = regexp.MustCompile(`^[a-z]+(?:-[a-z]+)?\.openai\.[a-z0-9][a-z0-9.-]{0,99}$`)
	region        = regexp.MustCompile(`^[a-z]{2}(?:-[a-z]+)+-[0-9]$`)
)

// signingService is the SigV4 service name of Bedrock's Responses API.
const signingService = "bedrock"

// Options supplies the identity and transport a Model uses; the zero value uses the runtime's own.
type Options struct {
	// Credentials resolves the AWS identity requests are signed with; nil means the default credential chain.
	Credentials aws.CredentialsProvider
	// Transport carries the model's HTTP requests; nil means a transport that ignores proxy settings in the
	// environment.
	Transport http.RoundTripper
}

// Model is the Bedrock backend of the model gateway. AWS credentials are resolved only when the probed
// supervisor calls it, never when it is made and never in task IPC. It is safe for concurrent use.
type Model struct {
	model       string
	region      string
	endpoint    string
	credentials aws.CredentialsProvider
	client      *http.Client
	profiles    *bedrock.Client
	signer      *v4.Signer
}

// New returns the backend for an OpenAI inference profile in an AWS Region. Any other Region form or model
// is not ready; there is no fallback model.
func New(ctx context.Context, awsRegion, model string, options Options) (*Model, error) {
	if !region.MatchString(awsRegion) || !openAIProfile.MatchString(model) {
		return nil, domain.NewError(domain.NotReady)
	}
	cfg := aws.Config{Region: awsRegion, Credentials: options.Credentials}
	if options.Credentials == nil {
		loaded, err := config.LoadDefaultConfig(ctx, config.WithRegion(awsRegion))
		if err != nil {
			return nil, fmt.Errorf("load the runtime's AWS configuration: %w", errors.Join(domain.NewError(domain.NotReady), err))
		}
		cfg = loaded
	}
	transport := options.Transport
	if transport == nil {
		defaults := http.DefaultTransport.(*http.Transport).Clone()
		defaults.Proxy = nil
		transport = defaults
	}
	return &Model{
		model:       model,
		region:      awsRegion,
		endpoint:    "https://bedrock-runtime." + awsRegion + ".amazonaws.com/openai/v1/responses",
		credentials: cfg.Credentials,
		client: &http.Client{
			Transport:     transport,
			CheckRedirect: func(*http.Request, []*http.Request) error { return errRedirect },
		},
		profiles: bedrock.NewFromConfig(awssdk.With(cfg), func(o *bedrock.Options) {
			// The probe makes one attempt: a profile that cannot be confirmed now is unavailable.
			o.Retryer = aws.NopRetryer{}
			o.HTTPClient = &http.Client{Transport: transport}
		}),
		signer: v4.NewSigner(),
	}, nil
}

// errRedirect refuses every redirect the provider answers with.
var errRedirect = errors.New("redirect refused")

// Model is the inference profile this backend serves.
func (m *Model) Model() string { return m.model }

// Probe confirms, in one attempt, that the inference profile exists as the configured model and is active.
// Anything else is unavailable.
func (m *Model) Probe(ctx context.Context) error {
	profile, err := m.profiles.GetInferenceProfile(ctx, &bedrock.GetInferenceProfileInput{
		InferenceProfileIdentifier: aws.String(m.model),
	})
	if err != nil || aws.ToString(profile.InferenceProfileId) != m.model || profile.Status != types.InferenceProfileStatusActive {
		return domain.NewError(domain.ToolUnavailable)
	}
	return nil
}

// Respond signs the Responses request body for the Region's Bedrock Responses endpoint with freshly resolved
// credentials and posts it. It never follows a redirect, and sends nothing once ctx has ended.
func (m *Model) Respond(ctx context.Context, body []byte) (*http.Response, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	credentials, err := m.credentials.Retrieve(ctx)
	if err != nil {
		return nil, fmt.Errorf("resolve the runtime's AWS credentials: %w", err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, m.endpoint, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	sum := sha256.Sum256(body)
	hash := hex.EncodeToString(sum[:])
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("X-Amz-Content-Sha256", hash)
	if err := m.signer.SignHTTP(ctx, credentials, req, hash, signingService, m.region, time.Now()); err != nil {
		return nil, fmt.Errorf("sign the model request: %w", err)
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return m.client.Do(req)
}
