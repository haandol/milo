// Package runtimeplatform is the control side's client of the Code Runtime: the transports that start, observe,
// cancel and stop work on AgentCore Runtime sessions, the rules the runner adapter shares, how the API finds the
// Code Runtime, the projection of the control service's inputs onto the runtime contract, the Step Functions
// conductors and the change announcement.
package runtimeplatform

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/aws/aws-sdk-go-v2/aws"
	awsmiddleware "github.com/aws/aws-sdk-go-v2/aws/middleware"
	"github.com/aws/aws-sdk-go-v2/service/bedrockagentcore"
	"github.com/aws/smithy-go"
	"github.com/aws/smithy-go/middleware"
	smithyhttp "github.com/aws/smithy-go/transport/http"

	"github.com/haandol/milo/server/internal/awssdk"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	// PollTimeoutMS bounds a status, start or stall control.
	PollTimeoutMS = 10_000
	// ProbeTimeoutMS bounds a probe, which may wait for a new compute to start.
	ProbeTimeoutMS = 90_000
	// TerminationMS bounds a cancel control and a session stop: the runtime's termination grace. It is the
	// runner contract's termination time, which the runtime contract package does not state.
	TerminationMS = 30_000
	// ControlMaxBytes bounds a control request's body and its answer, as the runtime's control surface does.
	ControlMaxBytes = 64 * 1024
	// SessionHeader carries the AgentCore session a control belongs to.
	SessionHeader = "x-amzn-bedrock-agentcore-runtime-session-id"
)

// Target is the Code Runtime a transport calls: the runtime's ARN, its endpoint qualifier and the image revision
// the runtime runs. A transport's target never changes.
type Target struct {
	ARN       string
	Qualifier string
	Revision  string
}

// Reply is the runtime's answer to one control: Probe for a probe, Discard for a discard and Observation for
// every other operation. Exactly one is set.
type Reply struct {
	Probe       *rt.RuntimeProbe
	Discard     *rt.RuntimeDiscard
	Observation *rt.RuntimeObservation
}

// Transport sends controls to the Code Runtime.
type Transport interface {
	Target() Target
	// Invoke sends one control in the session and answers the runtime's validated reply. Each operation is
	// bounded in time; a cancelled ctx fails with a cancelled TransportFailure.
	Invoke(ctx context.Context, sessionID string, control rt.RuntimeControl) (Reply, error)
	// Stop asks for the session's compute to stop. An accepted stop request is not evidence of task termination
	// or usage. use names which use of a shared session ends (see stopUse), empty for a session used once:
	// repeating the stop of one use is the same request, and the stop of the session's next use is another.
	Stop(ctx context.Context, sessionID, use string) error
}

// TransportFailure is a failed control call. Only an explicit pre-execution rejection (RejectionConfirmed)
// establishes that a lost start did not run. It wraps the public failure of its code.
type TransportFailure struct {
	Code               domain.Code
	RejectionConfirmed bool
}

func (f *TransportFailure) Error() string { return f.Code.Message() }

// Unwrap returns the public failure of the code, so errors.As finds a *domain.Error.
func (f *TransportFailure) Unwrap() error { return domain.NewError(f.Code) }

func failure(code domain.Code, confirmed bool) error {
	return &TransportFailure{Code: code, RejectionConfirmed: confirmed}
}

// Abortable runs operation and answers its result, or a cancelled failure as soon as ctx ends, even when the
// operation ignores ctx (it then goes on in the background and its result is discarded). An operation is not
// started when ctx has already ended, and one that ends after ctx did answers the cancellation too, with its value
// so the caller can release it.
func Abortable[T any](ctx context.Context, operation func(ctx context.Context) (T, error)) (T, error) {
	var zero T
	if ctx.Err() != nil {
		return zero, domain.NewError(domain.Cancelled)
	}
	type result struct {
		value T
		err   error
	}
	done := make(chan result, 1)
	go func() {
		value, err := operation(ctx)
		done <- result{value, err}
	}()
	select {
	case r := <-done:
		// A cancellation that came while the operation ran wins over whatever it returned, as the TypeScript
		// checks its signal after every await: a body the cancellation cut short is not the provider's answer.
		// The value comes back with the cancellation, so a caller can release what it holds (a response body).
		if ctx.Err() != nil {
			return r.value, domain.NewError(domain.Cancelled)
		}
		return r.value, r.err
	case <-ctx.Done():
		return zero, domain.NewError(domain.Cancelled)
	}
}

// controlTimeout is how long one operation may take: a probe may wait for a new compute, a cancel or stop the
// termination grace, anything else a poll's time.
func controlTimeout(operation rt.RuntimeControlOperation, stop bool) time.Duration {
	switch {
	case stop || operation == rt.Cancel:
		return TerminationMS * time.Millisecond
	case operation == rt.Probe:
		return ProbeTimeoutMS * time.Millisecond
	}
	return PollTimeoutMS * time.Millisecond
}

var sessionPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:-]{0,255}$`)

// requestBytes is the control's body, refused before anything is sent when it cannot be the target's control.
func requestBytes(ctx context.Context, sessionID string, control rt.RuntimeControl, target Target) ([]byte, error) {
	if ctx.Err() != nil {
		return nil, failure(domain.Cancelled, true)
	}
	if !sessionPattern.MatchString(sessionID) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	payload, err := jsjson.Stringify(controlValue(control))
	if err != nil {
		return nil, failure(domain.InvalidInput, true)
	}
	if rt.Validate("runtimeControl", payload) != nil {
		return nil, failure(domain.InvalidInput, true)
	}
	if control.ExpectedRevision != target.Revision {
		return nil, failure(domain.NotReady, true)
	}
	if len(payload) > ControlMaxBytes {
		return nil, failure(domain.InvalidInput, true)
	}
	return payload, nil
}

// controlValue is the control as the TypeScript client writes it, JSON.stringify of the control the runtime
// control schema parsed: the keys in the order of the schema's shapes (version, operation, workId, inputDigest,
// expectedRevision, then input, output, hook and quietMs, which no two operations order differently) and a
// record's entries in their order, array-index keys first. A control with keys its operation does not have
// keeps them, so the schema refuses it.
func controlValue(control rt.RuntimeControl) *jsjson.Object {
	value := jsjson.Obj("version", control.Version, "operation", string(control.Operation))
	if control.WorkID != nil {
		value.Set("workId", *control.WorkID)
	}
	if control.InputDigest != nil {
		value.Set("inputDigest", *control.InputDigest)
	}
	value.Set("expectedRevision", control.ExpectedRevision)
	if input := control.Input; input != nil {
		value.Set("input", jsjson.Obj("url", input.URL, "sha256", input.Sha256, "bytes", input.Bytes, "expiresAt", input.ExpiresAt))
	}
	if output := control.Output; output != nil {
		value.Set("output", jsjson.Obj("url", output.URL, "fields", recordValue(output.Fields), "expiresAt", output.ExpiresAt,
			"maxBytes", output.MaxBytes))
	}
	if control.Hook.Present {
		if hook, ok := control.Hook.Get(); ok {
			written := jsjson.Obj("script", hook.Script, "timeoutMs", hook.TimeoutMS)
			if hook.Tools != nil {
				written.Set("tools", recordValue(hook.Tools))
			}
			value.Set("hook", written)
		} else {
			value.Set("hook", nil)
		}
	}
	if control.QuietMS != nil {
		value.Set("quietMs", *control.QuietMS)
	}
	return value
}

// recordValue is a record as a JavaScript object of its entries.
func recordValue(record rt.Record[string]) *jsjson.Object {
	value := jsjson.NewObject()
	for _, entry := range record {
		value.Set(entry.Key, entry.Value)
	}
	return value
}

// readJSON reads a reply body of at most ControlMaxBytes, as strict UTF-8 JSON. The read ends when ctx does,
// closing the body. It answers the parsed value and the bytes it was parsed from.
func readJSON(ctx context.Context, body io.ReadCloser) (any, []byte, error) {
	if body == nil {
		return nil, nil, domain.NewError(domain.ProviderUnavailable)
	}
	defer body.Close()
	raw, err := Abortable(ctx, func(context.Context) ([]byte, error) {
		return io.ReadAll(io.LimitReader(body, ControlMaxBytes+1))
	})
	if err != nil {
		return nil, nil, err
	}
	if len(raw) > ControlMaxBytes || !utf8.Valid(raw) {
		return nil, nil, domain.NewError(domain.ProviderUnavailable)
	}
	// A UTF-8 decoder drops a leading byte order mark before the text is parsed.
	raw = bytes.TrimPrefix(raw, []byte("\xEF\xBB\xBF"))
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil, nil, domain.NewError(domain.ProviderUnavailable)
	}
	return value, raw, nil
}

// confirmedRejections are the runtime errors that, answered below 500, establish the control was refused before
// anything ran.
var confirmedRejections = map[domain.Code]bool{
	domain.Unauthenticated: true, domain.InvalidInput: true, domain.Conflict: true, domain.NotReady: true,
}

// reply validates the runtime's answer to control: a failure status answers the runtime's error code, and an
// answer for another session, work, revision or input is a conflict.
func reply(sessionID string, control rt.RuntimeControl, status int, value any, raw []byte) (Reply, error) {
	if status < 200 || status >= 300 {
		code := domain.ProviderUnavailable
		if object, ok := value.(*jsjson.Object); ok {
			version, hasVersion := object.Get("version")
			reported, hasError := object.Get("error")
			if hasVersion && version == float64(1) && hasError {
				if text, ok := reported.(string); ok && rt.Validate("runtimeError", jsjson.MustStringify(text)) == nil {
					code = domain.Code(text)
				}
			}
		}
		return Reply{}, failure(code, status < 500 && confirmedRejections[code])
	}
	switch control.Operation {
	case rt.Probe:
		var probe rt.RuntimeProbe
		if rt.Decode("runtimeProbe", raw, &probe) != nil || probe.Revision != control.ExpectedRevision {
			return Reply{}, domain.NewError(domain.Conflict)
		}
		return Reply{Probe: &probe}, nil
	case rt.Discard:
		var discard rt.RuntimeDiscard
		if rt.Decode("runtimeDiscard", raw, &discard) != nil {
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		}
		if discard.SessionID != sessionID || discard.Revision != control.ExpectedRevision {
			return Reply{}, domain.NewError(domain.Conflict)
		}
		return Reply{Discard: &discard}, nil
	}
	var observed rt.RuntimeObservation
	if rt.Decode("runtimeObservation", raw, &observed) != nil {
		return Reply{}, domain.NewError(domain.ProviderUnavailable)
	}
	digest := ""
	if control.Operation == rt.PurpleStart && control.Input != nil {
		digest = control.Input.Sha256
	} else if control.InputDigest != nil {
		digest = *control.InputDigest
	}
	if observed.SessionID != sessionID || control.WorkID == nil || observed.WorkID != *control.WorkID ||
		observed.Revision != control.ExpectedRevision || observed.InputDigest != digest {
		return Reply{}, domain.NewError(domain.Conflict)
	}
	return Reply{Observation: &observed}, nil
}

// transportFailure classifies a failed call: the caller's end is a cancellation, the operation's own bound an
// unavailable provider, and an AWS error its fixed category, never its text.
func transportFailure(err error, bounded, caller context.Context) error {
	if caller.Err() != nil {
		return failure(domain.Cancelled, false)
	}
	if bounded.Err() != nil {
		return failure(domain.ProviderUnavailable, false)
	}
	var public *domain.Error
	if errors.As(err, &public) {
		return err
	}
	var api smithy.APIError
	if errors.As(err, &api) {
		switch api.ErrorCode() {
		case "AccessDeniedException":
			return failure(domain.ProviderDenied, true)
		case "ValidationException":
			return failure(domain.InvalidInput, true)
		case "ResourceNotFoundException":
			return failure(domain.NotFound, true)
		case "ThrottlingException", "ServiceQuotaExceededException":
			return failure(domain.ProviderUnavailable, true)
		}
	}
	return failure(domain.ProviderUnavailable, false)
}

// isJSON reports whether a Content-Type names JSON: its media type, trimmed and lowercased, is application/json.
func isJSON(contentType string) bool {
	media, _, _ := strings.Cut(contentType, ";")
	// JavaScript lowercases U+0130 to two code points, which never spell the ASCII media type.
	if strings.ContainsRune(media, 'İ') {
		return false
	}
	return strings.ToLower(jsjson.Trim(media)) == "application/json"
}

var runtimeARN = regexp.MustCompile(`^arn:aws(?:-cn|-us-gov)?:bedrock-agentcore:[a-z0-9-]+:\d{12}:runtime/[A-Za-z0-9_-]+$`)
var revisionPattern = regexp.MustCompile(`^[a-f0-9]{40}$`)

// agentCore is the part of the AgentCore data plane client a transport uses.
type agentCore interface {
	InvokeAgentRuntime(ctx context.Context, input *bedrockagentcore.InvokeAgentRuntimeInput,
		optFns ...func(*bedrockagentcore.Options)) (*bedrockagentcore.InvokeAgentRuntimeOutput, error)
	StopRuntimeSession(ctx context.Context, input *bedrockagentcore.StopRuntimeSessionInput,
		optFns ...func(*bedrockagentcore.Options)) (*bedrockagentcore.StopRuntimeSessionOutput, error)
}

// AWSTransport calls a Code Runtime on AgentCore with the AWS SDK. Its client makes one attempt per call: a
// control may change the runtime, so it is never repeated by the SDK.
type AWSTransport struct {
	client *bedrockagentcore.Client
	target Target
}

// NewAWSTransport returns the transport of the target, which must name an AgentCore runtime, a qualifier and a
// 40-digit image revision (not_ready otherwise). optFns adjust the client (an endpoint, say); the client always
// makes a single attempt per call and sends request bodies as awssdk.SendByRead does.
func NewAWSTransport(target Target, cfg aws.Config, optFns ...func(*bedrockagentcore.Options)) (*AWSTransport, error) {
	if !runtimeARN.MatchString(target.ARN) || target.Qualifier == "" || !revisionPattern.MatchString(target.Revision) {
		return nil, domain.NewError(domain.NotReady)
	}
	options := append(append([]func(*bedrockagentcore.Options){}, optFns...), func(o *bedrockagentcore.Options) {
		o.RetryMaxAttempts = 1
	})
	return &AWSTransport{client: bedrockagentcore.NewFromConfig(awssdk.With(cfg), options...), target: target}, nil
}

// Target is the runtime the transport calls.
func (t *AWSTransport) Target() Target { return t.target }

// Client is the transport's AgentCore client.
func (t *AWSTransport) Client() *bedrockagentcore.Client { return t.client }

func httpStatus(code *int32, metadata middleware.Metadata) (int, bool) {
	if code != nil {
		return int(*code), true
	}
	if raw, ok := awsmiddleware.GetRawResponse(metadata).(*smithyhttp.Response); ok && raw != nil {
		return raw.StatusCode, true
	}
	return 0, false
}

// Invoke sends the control with InvokeAgentRuntime.
func (t *AWSTransport) Invoke(ctx context.Context, sessionID string, control rt.RuntimeControl) (Reply, error) {
	payload, err := requestBytes(ctx, sessionID, control, t.target)
	if err != nil {
		return Reply{}, err
	}
	bounded, cancel := context.WithTimeout(ctx, controlTimeout(control.Operation, false))
	defer cancel()
	answer, err := t.invoke(bounded, sessionID, control, payload)
	if err != nil {
		return Reply{}, transportFailure(err, bounded, ctx)
	}
	return answer, nil
}

func (t *AWSTransport) invoke(ctx context.Context, sessionID string, control rt.RuntimeControl, payload []byte) (Reply, error) {
	out, err := Abortable(ctx, func(ctx context.Context) (*bedrockagentcore.InvokeAgentRuntimeOutput, error) {
		out, err := t.client.InvokeAgentRuntime(ctx, &bedrockagentcore.InvokeAgentRuntimeInput{
			AgentRuntimeArn:  aws.String(t.target.ARN),
			Qualifier:        aws.String(t.target.Qualifier),
			RuntimeSessionId: aws.String(sessionID),
			ContentType:      aws.String("application/json"),
			Accept:           aws.String("application/json"),
			Payload:          payload,
		})
		if err == nil && ctx.Err() != nil && out.Response != nil {
			out.Response.Close()
		}
		return out, err
	})
	if err != nil {
		if out != nil {
			closeBody(out.Response)
		}
		return Reply{}, err
	}
	if out.RuntimeSessionId != nil && *out.RuntimeSessionId != sessionID {
		closeBody(out.Response)
		return Reply{}, domain.NewError(domain.Conflict)
	}
	if out.ContentType == nil || !isJSON(*out.ContentType) {
		closeBody(out.Response)
		return Reply{}, domain.NewError(domain.ProviderUnavailable)
	}
	status, ok := httpStatus(out.StatusCode, out.ResultMetadata)
	if !ok {
		status = 200
	}
	value, raw, err := readJSON(ctx, out.Response)
	if err != nil {
		return Reply{}, err
	}
	return reply(sessionID, control, status, value, raw)
}

func closeBody(body io.ReadCloser) {
	if body != nil {
		body.Close()
	}
}

// stopToken is the idempotency token of the stop of one use of a session: the same target, session and use always
// send the same one. AgentCore answers a token it already processed without stopping anything, so a session that
// runs again needs another token for its next stop.
func stopToken(target Target, sessionID, use string) string {
	parts := []string{target.ARN, target.Qualifier, sessionID}
	if use != "" {
		parts = append(parts, use)
	}
	digest := sha256.Sum256(jsjson.MustStringify(parts))
	return hex.EncodeToString(digest[:])
}

// Stop asks AgentCore to stop the session with StopRuntimeSession.
func (t *AWSTransport) Stop(ctx context.Context, sessionID, use string) error {
	bounded, cancel := context.WithTimeout(ctx, controlTimeout("", true))
	defer cancel()
	out, err := Abortable(bounded, func(ctx context.Context) (*bedrockagentcore.StopRuntimeSessionOutput, error) {
		return t.client.StopRuntimeSession(ctx, &bedrockagentcore.StopRuntimeSessionInput{
			AgentRuntimeArn:  aws.String(t.target.ARN),
			Qualifier:        aws.String(t.target.Qualifier),
			RuntimeSessionId: aws.String(sessionID),
			ClientToken:      aws.String(stopToken(t.target, sessionID, use)),
		})
	})
	if err == nil && out.RuntimeSessionId != nil && *out.RuntimeSessionId != sessionID {
		err = domain.NewError(domain.Conflict)
	}
	if err == nil {
		if status, ok := httpStatus(out.StatusCode, out.ResultMetadata); !ok || status < 200 || status >= 300 {
			err = domain.NewError(domain.ProviderUnavailable)
		}
	}
	if err != nil {
		return transportFailure(err, bounded, ctx)
	}
	return nil
}

// LocalTransport is the explicit development transport: one HTTP host serves every session, authenticated with
// a bearer token. Stopping one task never shuts down the shared host.
type LocalTransport struct {
	target   Target
	endpoint string
	token    string
	client   *http.Client
}

var errRedirect = errors.New("a control is never redirected")

// NewLocalTransport returns the transport of the development host at rawURL, an http URL of a host with no
// credentials, query, fragment or path; token is 32 to 1024 characters without whitespace and revision the
// host's 40-digit image revision (not_ready otherwise). Its target names the host, never the URL.
func NewLocalTransport(rawURL, token, revision string) (*LocalTransport, error) {
	base, err := url.Parse(rawURL)
	if err != nil || base.Scheme != "http" || base.Host == "" || base.Opaque != "" ||
		(base.User != nil && (base.User.Username() != "" || hasPassword(base.User))) ||
		base.RawQuery != "" || base.Fragment != "" || (base.Path != "" && base.Path != "/") ||
		jsjson.Length(token) < 32 || jsjson.Length(token) > 1024 || strings.IndexFunc(token, jsjson.IsSpace) >= 0 ||
		!revisionPattern.MatchString(revision) {
		return nil, domain.NewError(domain.NotReady)
	}
	host := strings.TrimSuffix(strings.ToLower(base.Host), ":80")
	return &LocalTransport{
		target:   Target{ARN: "local:" + host, Qualifier: "local", Revision: revision},
		endpoint: "http://" + host + "/invocations",
		token:    token,
		client: &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error {
			return errRedirect
		}},
	}, nil
}

func hasPassword(user *url.Userinfo) bool {
	password, set := user.Password()
	return set && password != ""
}

// Target is the development host the transport calls.
func (t *LocalTransport) Target() Target { return t.target }

// Invoke posts the control to the host's /invocations with the bearer token and the session header.
func (t *LocalTransport) Invoke(ctx context.Context, sessionID string, control rt.RuntimeControl) (Reply, error) {
	payload, err := requestBytes(ctx, sessionID, control, t.target)
	if err != nil {
		return Reply{}, err
	}
	bounded, cancel := context.WithTimeout(ctx, controlTimeout(control.Operation, false))
	defer cancel()
	answer, err := t.invoke(bounded, sessionID, control, payload)
	if err != nil {
		return Reply{}, transportFailure(err, bounded, ctx)
	}
	return answer, nil
}

func (t *LocalTransport) invoke(ctx context.Context, sessionID string, control rt.RuntimeControl, payload []byte) (Reply, error) {
	response, err := Abortable(ctx, func(ctx context.Context) (*http.Response, error) {
		request, err := http.NewRequestWithContext(ctx, http.MethodPost, t.endpoint, bytes.NewReader(payload))
		if err != nil {
			return nil, err
		}
		request.Header.Set("Authorization", "Bearer "+t.token)
		request.Header.Set("Content-Type", "application/json")
		request.Header.Set(SessionHeader, sessionID)
		response, err := t.client.Do(request)
		if err == nil && ctx.Err() != nil {
			response.Body.Close()
		}
		return response, err
	})
	if err != nil {
		return Reply{}, err
	}
	if !isJSON(strings.Join(response.Header.Values("Content-Type"), ", ")) {
		response.Body.Close()
		return Reply{}, domain.NewError(domain.ProviderUnavailable)
	}
	value, raw, err := readJSON(ctx, response.Body)
	if err != nil {
		return Reply{}, err
	}
	return reply(sessionID, control, response.StatusCode, value, raw)
}

// Stop does nothing: cancellation with exact work identity belongs to the caller, and the shared host keeps
// running and replaces a session's finished runtime when its next work starts. It is not termination proof.
func (t *LocalTransport) Stop(context.Context, string, string) error { return nil }
