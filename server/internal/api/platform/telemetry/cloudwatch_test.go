package telemetry

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fixture is what the TypeScript exporter answered for the same inputs (the recorded TypeScript behavior,
// testdata/typescript-telemetry.json), read with JavaScript's JSON rules so lone surrogates survive.
func fixture(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-telemetry.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func list(t *testing.T, object *jsjson.Object, key string) []any {
	t.Helper()
	value, ok := object.Get(key)
	items, isList := value.([]any)
	if !ok || !isList {
		t.Fatalf("fixture has no list %q", key)
	}
	return items
}

func text(object *jsjson.Object, key string) string {
	value, _ := object.String(key)
	return value
}

func float(value any) float64 {
	switch v := value.(type) {
	case float64:
		return v
	case string:
		return jsNumber(v)
	}
	return math.NaN()
}

func strings2(object *jsjson.Object) map[string]string {
	values := map[string]string{}
	if object == nil {
		return values
	}
	for _, key := range object.Keys() {
		value, _ := object.Get(key)
		if s, ok := value.(string); ok {
			values[key] = s
		}
	}
	return values
}

func resourceFrom(object *jsjson.Object) Resource {
	return Resource{Source: Source{Namespace: text(object, "namespace"), Environment: text(object, "environment")}, Component: Component(text(object, "component"))}
}

func TestSignaturesMatchTheTypeScriptSigner(t *testing.T) {
	for _, item := range list(t, fixture(t), "signatures") {
		c := item.(*jsjson.Object)
		input, _ := c.Object("input")
		credentials, _ := input.Object("credentials")
		at, err := time.Parse(time.RFC3339Nano, text(input, "now"))
		if err != nil {
			t.Fatal(err)
		}
		query, _ := input.Object("query")
		sign := SignInput{
			Method: text(input, "method"), Host: text(input, "host"), Path: text(input, "path"), Query: strings2(query),
			ContentType: text(input, "contentType"), Region: text(input, "region"), Service: text(input, "service"),
			Credentials: aws.Credentials{
				AccessKeyID: text(credentials, "accessKeyId"), SecretAccessKey: text(credentials, "secretAccessKey"),
				SessionToken: text(credentials, "sessionToken"),
			},
			Now: at,
		}
		if body, ok := input.String("body"); ok {
			sign.Body = &body
		}
		headers, err := SignV4(sign)
		if err != nil {
			t.Fatal(err)
		}
		want, _ := c.Object("headers")
		if fmt.Sprint(headers) != fmt.Sprint(strings2(want)) {
			t.Errorf("SignV4(%s %s%s) =\n%v\nwant\n%v", sign.Method, sign.Host, sign.Path, headers, strings2(want))
		}
	}
}

func TestCanonicalQueriesMatchTheTypeScriptSigner(t *testing.T) {
	for _, item := range list(t, fixture(t), "queries") {
		c := item.(*jsjson.Object)
		query, _ := c.Object("query")
		if got := CanonicalQuery(strings2(query)); got != text(c, "canonical") {
			t.Errorf("CanonicalQuery(%v) = %s, want %s", strings2(query), got, text(c, "canonical"))
		}
	}
}

// The published get-vanilla test vector and the requests whose signatures the AWS SDK produced.
func TestSignatureVersion4Vectors(t *testing.T) {
	example := aws.Credentials{AccessKeyID: "AKIDEXAMPLE", SecretAccessKey: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}
	vanilla, _ := SignV4(SignInput{Method: "GET", Host: "example.amazonaws.com", Path: "/", Region: "us-east-1",
		Service: "service", Credentials: example, Now: time.Date(2015, 8, 30, 12, 36, 0, 0, time.UTC)})
	if vanilla["authorization"] != "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31" {
		t.Fatalf("get-vanilla = %s", vanilla["authorization"])
	}
	at := time.Date(2026, 11, 23, 1, 2, 3, 0, time.UTC)
	token := example
	token.SessionToken = "session-token"
	query := map[string]string{"query": `sum({"milo.factory.in_flight"}) or 0*x`, "time": "1700000000"}
	headers, _ := SignV4(SignInput{Method: "GET", Host: "monitoring.ap-northeast-2.amazonaws.com", Path: "/api/v1/query",
		Query: query, Region: "ap-northeast-2", Service: "monitoring", Credentials: token, Now: at})
	want := map[string]string{
		"host":                 "monitoring.ap-northeast-2.amazonaws.com",
		"x-amz-date":           "20261123T010203Z",
		"x-amz-security-token": "session-token",
		"authorization":        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261123/ap-northeast-2/monitoring/aws4_request, SignedHeaders=host;x-amz-date;x-amz-security-token, Signature=fe1012fa59bceb880c5738b6a72a4b9bf9692b35f074e6b3c6c73098a838bd86",
	}
	if fmt.Sprint(headers) != fmt.Sprint(want) {
		t.Fatalf("PromQL headers = %v", headers)
	}
	// The query sent is byte-for-byte the canonical one: spaces are %20, never '+'.
	if got := CanonicalQuery(query); got != "query=sum%28%7B%22milo.factory.in_flight%22%7D%29%20or%200%2Ax&time=1700000000" {
		t.Fatalf("canonical query = %s", got)
	}
	body := `{"resourceMetrics":[]}`
	posted, _ := SignV4(SignInput{Method: "POST", Host: "monitoring.ap-northeast-2.amazonaws.com", Path: "/v1/metrics",
		Body: &body, Region: "ap-northeast-2", Service: "monitoring", Credentials: token, Now: at})
	if posted["x-amz-content-sha256"] != "9f798c168d6b36b4347eb64c5bc9dc316ff1811ce866529d7d1d4d3fe82a9df5" ||
		posted["authorization"] != "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261123/ap-northeast-2/monitoring/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token, Signature=ae9d3b2620e62362a9b4185411475d07c7698f0a2dfc97990f2b9428983eb0f0" {
		t.Fatalf("OTLP headers = %v", posted)
	}
}

func pointFrom(object *jsjson.Object) Point {
	attributes, _ := object.Object("attributes")
	value, _ := object.Get("value")
	at, _ := object.Get("at")
	return Point{Name: text(object, "name"), Kind: Kind(text(object, "kind")), Value: float(value), Attributes: strings2(attributes), At: float(at)}
}

func spanFrom(object *jsjson.Object) Span {
	attributes, _ := object.Object("attributes")
	start, _ := object.Get("start")
	end, _ := object.Get("end")
	failed, _ := object.Get("failed")
	return Span{TraceID: text(object, "traceId"), SpanID: text(object, "spanId"), ParentSpanID: text(object, "parentSpanId"),
		Name: text(object, "name"), Start: float(start), End: float(end), Attributes: strings2(attributes), Failed: failed == true}
}

func agentFrom(object *jsjson.Object) AgentSpan {
	attributes, _ := object.Object("attributes")
	values := map[string]any{}
	for _, key := range attributes.Keys() {
		values[key], _ = attributes.Get(key)
	}
	start, _ := object.Get("start")
	end, _ := object.Get("end")
	failed, _ := object.Get("failed")
	return AgentSpan{TraceID: text(object, "traceId"), SpanID: text(object, "spanId"), ParentSpanID: text(object, "parentSpanId"),
		Name: text(object, "name"), Kind: SpanKind(text(object, "kind")), Start: float(start), End: float(end),
		Attributes: values, Failed: failed == true}
}

func TestOTLPEncodingMatchesTheTypeScriptExporter(t *testing.T) {
	data := fixture(t)
	for i, item := range list(t, data, "metrics") {
		c := item.(*jsjson.Object)
		source, _ := c.Object("source")
		var points []Point
		for _, point := range list(t, c, "points") {
			points = append(points, pointFrom(point.(*jsjson.Object)))
		}
		if got := string(jsjson.MustStringify(OTLPMetrics(points, resourceFrom(source)))); got != text(c, "json") {
			t.Errorf("metrics %d =\n%s\nwant\n%s", i, got, text(c, "json"))
		}
	}
	for i, item := range list(t, data, "spans") {
		c := item.(*jsjson.Object)
		source, _ := c.Object("source")
		var spans []Span
		for _, span := range list(t, c, "spans") {
			spans = append(spans, spanFrom(span.(*jsjson.Object)))
		}
		var agents []AgentSpan
		for _, span := range list(t, c, "agentSpans") {
			agents = append(agents, agentFrom(span.(*jsjson.Object)))
		}
		if got, want := string(jsjson.MustStringify(OTLPSpans(spans, resourceFrom(source), agents))), withoutContinuedMessages(t, text(c, "json")); got != want {
			t.Errorf("spans %d =\n%.2000s\nwant\n%.2000s", i, got, want)
		}
	}
}

// withoutContinuedMessages is a recorded TypeScript encoding without the attributes that continued a side's
// message content past its first attribute (`milo.messages.input.<n>`, `milo.messages.output.<n>`): agent
// spans carry one side's message metadata in one attribute now, and those keys are no longer exported
// (platform/observability ADR, 2026-12-08: metadata only).
func withoutContinuedMessages(t *testing.T, encoded string) string {
	t.Helper()
	value, err := jsjson.Parse(encoded)
	if err != nil {
		t.Fatal(err)
	}
	resources, _ := value.(*jsjson.Object).Get("resourceSpans")
	for _, resource := range resources.([]any) {
		scopes, _ := resource.(*jsjson.Object).Get("scopeSpans")
		for _, scope := range scopes.([]any) {
			spans, _ := scope.(*jsjson.Object).Get("spans")
			for _, span := range spans.([]any) {
				attributes, _ := span.(*jsjson.Object).Get("attributes")
				kept := []any{}
				for _, attribute := range attributes.([]any) {
					key, _ := attribute.(*jsjson.Object).String("key")
					if !strings.HasPrefix(key, "milo.messages.input.") && !strings.HasPrefix(key, "milo.messages.output.") {
						kept = append(kept, attribute)
					}
				}
				span.(*jsjson.Object).Set("attributes", kept)
			}
		}
	}
	return string(jsjson.MustStringify(value))
}

var source = Resource{Source: Source{Namespace: "milo", Environment: "production"}, Component: ConductorStep}

func point() Point {
	return Point{Name: "milo.runs.finished", Kind: Sum, Value: 1, At: 1_700_000_000_000,
		Attributes: map[string]string{"milo.project.id": "project-1", "milo.outcome": "completed"}}
}

var span = Span{
	TraceID: strings.Repeat("a", 32), SpanID: strings.Repeat("b", 16), Name: "milo.run.change",
	Start: 1_700_000_000_000, End: 1_700_000_005_000,
	Attributes: map[string]string{"milo.project.id": "project-1", "milo.run.kind": "change"}, Failed: true,
}

func TestOTLPEncodesSumsAndGaugesAndDropsEveryAttributeOutsideTheFixedSet(t *testing.T) {
	smuggled := point()
	smuggled.Attributes["request.title"] = "secret title"
	smuggled.Attributes["user.email"] = "person@example.com"
	gauge := Point{Name: "milo.factory.in_flight", Kind: Gauge, Value: 4, At: 1_700_000_000_000, Attributes: map[string]string{"milo.project.id": "p"}}
	encoded := string(jsjson.MustStringify(OTLPMetrics([]Point{smuggled, gauge}, source)))
	for _, want := range []string{
		`"name":"milo.runs.finished","unit":"1","sum":{"aggregationTemporality":1,"isMonotonic":true,`,
		`"name":"milo.factory.in_flight","unit":"1","gauge":{"dataPoints":[{`,
		`"asDouble":4}`,
		`"timeUnixNano":"1700000000000000000"`,
	} {
		if !strings.Contains(encoded, want) {
			t.Fatalf("encoded lacks %s: %s", want, encoded)
		}
	}
	if strings.Contains(encoded, "secret title") || strings.Contains(encoded, "person@example.com") {
		t.Fatalf("encoded carries a smuggled attribute: %s", encoded)
	}
}

func TestOTLPEncodesAFailedRunSpanWithAnErrorStatus(t *testing.T) {
	encoded := string(jsjson.MustStringify(OTLPSpans([]Span{span}, source, nil)))
	if !strings.Contains(encoded, `{"traceId":"`+span.TraceID+`","spanId":"`+span.SpanID+`","name":"milo.run.change","kind":2,"startTimeUnixNano":"1700000000000000000","endTimeUnixNano":"1700000005000000000",`) ||
		!strings.Contains(encoded, `"status":{"code":2}`) || strings.Contains(encoded, "parentSpanId") {
		t.Fatalf("encoded = %s", encoded)
	}
}

func agent() AgentSpan {
	return AgentSpan{
		TraceID: strings.Repeat("a", 32), SpanID: strings.Repeat("c", 16), Name: "invoke_agent milo-change", Kind: Server,
		Start: 1_700_000_000_000, End: 1_700_000_003_000,
		Attributes: map[string]any{
			"milo.project.id": "project-1", "gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "milo-change",
			"gen_ai.usage.input_tokens": 1_900,
		},
	}
}

func resourceValues(t *testing.T, resource any) map[string]string {
	t.Helper()
	values := map[string]string{}
	attributes, _ := resource.(*jsjson.Object).Get("attributes")
	for _, attribute := range attributes.([]any) {
		object := attribute.(*jsjson.Object)
		value, _ := object.Object("value")
		values[text(object, "key")] = text(value, "stringValue")
	}
	return values
}

func TestEachComponentIsItsOwnServiceInTheInstallationNamespaceAndEnvironment(t *testing.T) {
	names := map[string]bool{}
	for _, component := range []Component{API, Dispatcher, ConductorStep} {
		from := Resource{Source: Source{Namespace: "milo-dev", Environment: "production"}, Component: component}
		want := fmt.Sprint(map[string]string{
			"service.name": "milo-dev-" + string(component), "service.namespace": "milo-dev", "deployment.environment.name": "production",
		})
		metrics, _ := OTLPMetrics([]Point{point()}, from).Get("resourceMetrics")
		spans, _ := OTLPSpans([]Span{span}, from, nil).Get("resourceSpans")
		for _, resource := range []any{metrics.([]any)[0], spans.([]any)[0]} {
			got, _ := resource.(*jsjson.Object).Get("resource")
			if fmt.Sprint(resourceValues(t, got)) != want {
				t.Fatalf("resource = %v, want %s", resourceValues(t, got), want)
			}
		}
		names["milo-dev-"+string(component)] = true
	}
	names[ServiceName("milo-dev", CodeRuntime)] = true
	if len(names) != len(Components) {
		t.Fatalf("services = %v", names)
	}
}

func spansOf(t *testing.T, encoded *jsjson.Object) []map[string]any {
	t.Helper()
	var decoded struct {
		ResourceSpans []struct {
			ScopeSpans []struct{ Spans []map[string]any }
		}
	}
	if err := json.Unmarshal(jsjson.MustStringify(encoded), &decoded); err != nil {
		t.Fatal(err)
	}
	var spans []map[string]any
	for _, resource := range decoded.ResourceSpans {
		spans = append(spans, resource.ScopeSpans[0].Spans...)
	}
	return spans
}

func TestAgentSpansAreTheCodeRuntimesServiceWithGenAIKeysOnly(t *testing.T) {
	chat := agent()
	chat.SpanID = strings.Repeat("d", 16)
	chat.ParentSpanID = strings.Repeat("c", 16)
	chat.Name = "chat fixture-only"
	chat.Kind = Client
	chat.Failed = true
	chat.Attributes = map[string]any{
		"milo.project.id": "project-1", "gen_ai.operation.name": "chat", "gen_ai.request.model": "fixture-only",
		"gen_ai.usage.output_tokens": 70,
		"gen_ai.input.messages":      `[{"role":"user","parts":[{"type":"text","content":"x"}]}]`,
		"gen_ai.output.messages":     strings.Repeat("y", MessagesMaxChars+50),
		// One side's messages are one attribute; no key continues them.
		"milo.messages.output.2": "beyond the fixed keys",
		"request.title":          "secret title", "gen_ai.usage.input_tokens": -1,
	}
	encoded := OTLPSpans([]Span{span}, source, []AgentSpan{agent(), chat})
	resources, _ := encoded.Get("resourceSpans")
	var services []string
	for _, resource := range resources.([]any) {
		value, _ := resource.(*jsjson.Object).Get("resource")
		services = append(services, resourceValues(t, value)["service.name"])
	}
	if fmt.Sprint(services) != "[milo-conductor-step milo-code-runtime]" {
		t.Fatalf("services = %v", services)
	}
	spans := spansOf(t, encoded)
	execution, round, call := spans[0], spans[1], spans[2]
	if execution["kind"] != float64(2) || round["kind"] != float64(2) || fmt.Sprint(round["status"]) != "map[code:1]" {
		t.Fatalf("execution = %v, round = %v", execution["kind"], round)
	}
	if _, has := round["parentSpanId"]; has {
		t.Fatal("the round has a parent")
	}
	if !strings.Contains(fmt.Sprint(round["attributes"]), "map[key:gen_ai.usage.input_tokens value:map[intValue:1900]]") {
		t.Fatalf("round attributes = %v", round["attributes"])
	}
	if call["kind"] != float64(3) || call["parentSpanId"] != strings.Repeat("c", 16) || fmt.Sprint(call["status"]) != "map[code:2]" {
		t.Fatalf("call = %v", call)
	}
	values := map[string]string{}
	for _, attribute := range call["attributes"].([]any) {
		object := attribute.(map[string]any)
		value := object["value"].(map[string]any)
		values[object["key"].(string)], _ = value["stringValue"].(string)
	}
	for _, absent := range []string{"request.title", "gen_ai.usage.input_tokens", "milo.messages.output.2"} {
		if _, has := values[absent]; has {
			t.Fatalf("call carries %s", absent)
		}
	}
	if len(values["gen_ai.output.messages"]) != MessagesMaxChars || len(values["gen_ai.input.messages"]) != 57 {
		t.Fatalf("message lengths = %d %d", len(values["gen_ai.output.messages"]), len(values["gen_ai.input.messages"]))
	}
	text := string(jsjson.MustStringify(encoded))
	if strings.Contains(text, "beyond the fixed keys") || strings.Contains(text, "secret title") {
		t.Fatal("a dropped attribute was encoded")
	}
	// Agent spans alone travel without an empty execution resource.
	alone, _ := OTLPSpans(nil, source, []AgentSpan{agent()}).Get("resourceSpans")
	if len(alone.([]any)) != 1 {
		t.Fatalf("resources = %d", len(alone.([]any)))
	}
}

func TestTheAgentQueueHoldsTheLongestRoundTheRuntimeReports(t *testing.T) {
	callsMax := rt.OutputMaxBytes / 2 / 1_536
	if MaxAgentQueueChars < RoundMessagesMaxChars+(callsMax+1)*AgentSpanAllowanceChars {
		t.Fatalf("MaxAgentQueueChars = %d", MaxAgentQueueChars)
	}
}

type call struct {
	url     string
	headers http.Header
	body    string
}

type fakeHTTP struct {
	mu     sync.Mutex
	calls  []call
	answer func(call, int) (*http.Response, error)
}

func (f *fakeHTTP) Do(request *http.Request) (*http.Response, error) {
	body := ""
	if request.Body != nil {
		raw, _ := io.ReadAll(request.Body)
		body = string(raw)
	}
	f.mu.Lock()
	c := call{url: request.URL.String(), headers: request.Header.Clone(), body: body}
	if request.Host != "" {
		c.headers.Set("Host", request.Host)
	}
	f.calls = append(f.calls, c)
	index := len(f.calls) - 1
	f.mu.Unlock()
	return f.answer(c, index)
}

func (f *fakeHTTP) all() []call {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]call(nil), f.calls...)
}

func respond(status int, body string) (*http.Response, error) {
	return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{}}, nil
}

func statusOnly(status int) *fakeHTTP {
	return &fakeHTTP{answer: func(call, int) (*http.Response, error) { return respond(status, "{}") }}
}

var at = time.Date(2026, 11, 23, 1, 2, 3, 0, time.UTC)

func credentials() aws.CredentialsProvider {
	return aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
		return aws.Credentials{AccessKeyID: "AKIDEXAMPLE", SecretAccessKey: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", SessionToken: "session-token"}, nil
	})
}

func exporter(client HTTPDoer) *CloudWatch {
	return NewCloudWatch("ap-northeast-2", credentials(), source, client, func() time.Time { return at })
}

func TestSendsMetricsAndSpansToTheRegionOTLPEndpointsSigned(t *testing.T) {
	http := statusOnly(200)
	telemetry := exporter(http)
	telemetry.Emit(Batch{Points: []Point{point()}, Spans: []Span{span}})
	telemetry.Flush()
	// The two requests may go at once, so in either order.
	calls := http.all()
	if len(calls) == 2 && calls[0].url > calls[1].url {
		calls[0], calls[1] = calls[1], calls[0]
	}
	if len(calls) != 2 || calls[0].url != "https://monitoring.ap-northeast-2.amazonaws.com/v1/metrics" ||
		calls[1].url != "https://xray.ap-northeast-2.amazonaws.com/v1/traces" {
		t.Fatalf("calls = %+v", calls)
	}
	credential := regexp.MustCompile(`^AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261123/ap-northeast-2/`)
	for _, c := range calls {
		if !credential.MatchString(c.headers.Get("Authorization")) || c.headers.Get("X-Amz-Security-Token") != "session-token" ||
			c.headers.Get("Content-Type") != "application/json" {
			t.Fatalf("headers = %v", c.headers)
		}
	}
	if !strings.Contains(calls[1].headers.Get("Authorization"), "/xray/aws4_request") {
		t.Fatalf("traces signed for %s", calls[1].headers.Get("Authorization"))
	}
	if calls[0].body != string(jsjson.MustStringify(OTLPMetrics([]Point{point()}, source))) {
		t.Fatalf("metrics body = %s", calls[0].body)
	}
	// Sent data leaves the queue.
	telemetry.Flush()
	if len(http.all()) != 2 {
		t.Fatalf("calls = %d", len(http.all()))
	}
	if !telemetry.Enabled() || telemetry.Region() != "ap-northeast-2" {
		t.Fatal("the exporter does not say where data goes")
	}
}

func TestRetriesThrottlingAndServerErrorsAFiniteNumberOfTimesThenDropsTheBatch(t *testing.T) {
	failing := statusOnly(503)
	telemetry := exporter(failing)
	telemetry.Emit(Batch{Points: []Point{point()}})
	telemetry.Flush()
	if len(failing.all()) != 2 {
		t.Fatalf("calls = %d, want 2", len(failing.all()))
	}
	telemetry.Flush()
	if len(failing.all()) != 2 {
		t.Fatalf("a dropped batch was sent again")
	}
	throttled := statusOnly(429)
	again := exporter(throttled)
	again.Emit(Batch{Points: []Point{point()}})
	again.Flush()
	if len(throttled.all()) != 2 {
		t.Fatalf("throttled calls = %d, want 2", len(throttled.all()))
	}
	rejected := statusOnly(400)
	once := exporter(rejected)
	once.Emit(Batch{Points: []Point{point()}})
	once.Flush()
	if len(rejected.all()) != 1 {
		t.Fatalf("rejected calls = %d, want 1", len(rejected.all()))
	}
	offline := &fakeHTTP{answer: func(call, int) (*http.Response, error) { return nil, errors.New("ECONNRESET") }}
	unreachable := exporter(offline)
	unreachable.Emit(Batch{Spans: []Span{span}})
	unreachable.Flush()
	if len(offline.all()) != 2 {
		t.Fatalf("offline calls = %d, want 2", len(offline.all()))
	}
}

// failures records what the exporter reports.
type failures struct {
	mu   sync.Mutex
	seen []Failure
}

func (f *failures) report(failure Failure) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.seen = append(f.seen, failure)
}

func (f *failures) codes() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	var codes []string
	for _, failure := range f.seen {
		codes = append(codes, failure.Event+" "+failure.Code())
	}
	return codes
}

// A request the endpoint refuses for good, or that still fails after its attempts, is reported by its signal and
// status only; a delivered one is not reported.
func TestSendsTheEndpointDoesNotTakeAreReportedByStatusOnly(t *testing.T) {
	refusal := `{"message":"rejected for arn:aws:iam::123456789012:role/secret"}`
	for _, c := range []struct {
		answer func(call, int) (*http.Response, error)
		batch  Batch
		want   string
	}{
		{func(call, int) (*http.Response, error) { return respond(400, refusal) }, Batch{Points: []Point{point()}}, "telemetry.rejected metrics.400"},
		{func(call, int) (*http.Response, error) { return respond(403, refusal) }, Batch{Spans: []Span{span}}, "telemetry.rejected traces.403"},
		{func(call, int) (*http.Response, error) { return respond(503, refusal) }, Batch{Points: []Point{point()}}, "telemetry.dropped metrics.503"},
		{func(call, int) (*http.Response, error) { return respond(429, refusal) }, Batch{Spans: []Span{span}}, "telemetry.dropped traces.429"},
		{func(call, int) (*http.Response, error) { return nil, errors.New("ECONNRESET") }, Batch{Spans: []Span{span}}, "telemetry.dropped traces.unanswered"},
		{func(call, int) (*http.Response, error) { return respond(200, refusal) }, Batch{Points: []Point{point()}, Spans: []Span{span}}, ""},
	} {
		seen := &failures{}
		telemetry := exporter(&fakeHTTP{answer: c.answer}).OnFailure(seen.report)
		telemetry.Emit(c.batch)
		telemetry.Flush()
		if got := strings.Join(seen.codes(), ","); got != c.want {
			t.Errorf("reported %q, want %q", got, c.want)
		}
		for _, failure := range seen.seen {
			if !failure.At.Equal(at) {
				t.Errorf("reported at %v, want the exporter's clock %v", failure.At, at)
			}
		}
	}
	// A report that fails never reaches the send.
	panicking := exporter(statusOnly(400)).OnFailure(func(Failure) { panic("log unavailable") })
	panicking.Emit(Batch{Points: []Point{point()}})
	panicking.Flush()
}

// A query without a readable answer is reported by its status only; an answer of a value or of no data is not.
func TestQueriesWithoutAReadableAnswerAreReportedByStatusOnly(t *testing.T) {
	for _, c := range []struct {
		answer func(call, int) (*http.Response, error)
		want   string
	}{
		{func(call, int) (*http.Response, error) {
			return respond(400, `{"status":"error","error":"Range selector 604800000ms exceeds 86400000ms limit"}`)
		}, "telemetry.query_failed query.400"},
		{func(call, int) (*http.Response, error) {
			return respond(200, `{"status":"error","error":"parse error"}`)
		}, "telemetry.query_failed query.200"},
		{func(call, int) (*http.Response, error) {
			return respond(200, `{"status":"success","data":{"resultType":"matrix","result":[]}}`)
		}, "telemetry.query_failed query.200"},
		{func(call, int) (*http.Response, error) { return respond(200, `not json`) }, "telemetry.query_failed query.200"},
		{func(call, int) (*http.Response, error) { return nil, errors.New("ECONNRESET") }, "telemetry.query_failed query.unanswered"},
		{func(call, int) (*http.Response, error) {
			return respond(200, `{"status":"success","data":{"resultType":"vector","result":[]}}`)
		}, ""},
		{func(call, int) (*http.Response, error) {
			return respond(200, `{"status":"success","data":{"resultType":"scalar","result":[1,"2"]}}`)
		}, ""},
	} {
		seen := &failures{}
		exporter(&fakeHTTP{answer: c.answer}).OnFailure(seen.report).Query(t.Context(), "sum(up)")
		if got := strings.Join(seen.codes(), ","); got != c.want {
			t.Errorf("reported %q, want %q", got, c.want)
		}
	}
}

func TestQueriesAnswerAScalarOrUnknownWithAReasonThatNeverCarriesTheProviderText(t *testing.T) {
	answers := list(t, fixture(t), "answers")
	http := &fakeHTTP{answer: func(_ call, index int) (*http.Response, error) {
		c := answers[index].(*jsjson.Object)
		status, _ := c.Number("status")
		return respond(int(status), text(c, "body"))
	}}
	telemetry := exporter(http)
	for i, item := range answers {
		c := item.(*jsjson.Object)
		got := telemetry.Query(context.Background(), "sum(up)")
		want, _ := c.Object("value")
		wantValue, _ := want.Get("value")
		wantReason, _ := want.Get("reason")
		switch {
		case wantValue != nil:
			if got.Value == nil || *got.Value != wantValue.(float64) || got.Reason != "" {
				t.Errorf("answer %d (%s) = %+v, want %v", i, text(c, "body"), got, wantValue)
			}
		default:
			if got.Value != nil || got.Reason != wantReason {
				t.Errorf("answer %d (%s) = %v %q, want %q", i, text(c, "body"), got.Value, got.Reason, wantReason)
			}
		}
		if strings.Contains(got.Reason, "arn:aws") || strings.Contains(got.Reason, "parse error") {
			t.Fatalf("reason carries the provider text: %s", got.Reason)
		}
	}
	first, err := url.Parse(http.all()[0].url)
	if err != nil {
		t.Fatal(err)
	}
	if first.Host != "monitoring.ap-northeast-2.amazonaws.com" || first.Path != "/api/v1/query" ||
		first.Query().Get("query") != "sum(up)" || first.Query().Get("time") != fmt.Sprint(at.Unix()) ||
		first.RawQuery != CanonicalQuery(map[string]string{"query": "sum(up)", "time": fmt.Sprint(at.Unix())}) {
		t.Fatalf("query = %s", first)
	}
	failing := NewCloudWatch("ap-northeast-2", aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
		return aws.Credentials{}, errors.New("no credentials")
	}), source, http, func() time.Time { return at })
	if got := failing.Query(context.Background(), "sum(up)"); got.Value != nil || got.Reason != "CloudWatch 지표를 조회할 수 없습니다." {
		t.Fatalf("query without credentials = %+v", got)
	}
}

func decodedSpans(t *testing.T, calls []call) []map[string]any {
	t.Helper()
	var spans []map[string]any
	for _, c := range calls {
		if len(c.body) >= 1_200_000 {
			t.Fatalf("request of %d characters", len(c.body))
		}
		if !strings.HasSuffix(c.url, "/v1/traces") {
			t.Fatalf("call to %s", c.url)
		}
		var decoded struct {
			ResourceSpans []struct {
				ScopeSpans []struct{ Spans []map[string]any }
			}
		}
		if err := json.Unmarshal([]byte(c.body), &decoded); err != nil {
			t.Fatal(err)
		}
		spans = append(spans, decoded.ResourceSpans[0].ScopeSpans[0].Spans...)
	}
	return spans
}

func TestQueuedAgentSpansGoInRequestsOfBoundedSizeAndAreDroppedAfterFiniteAttempts(t *testing.T) {
	messages := strings.Repeat("z", MessagesMaxChars)
	sent := statusOnly(200)
	telemetry := exporter(sent)
	var batch []AgentSpan
	for i := 0; i < 80; i++ {
		span := agent()
		span.SpanID = fmt.Sprintf("%016x", i)
		span.Attributes = map[string]any{"milo.project.id": "project-1", "gen_ai.input.messages": messages, "gen_ai.output.messages": messages}
		batch = append(batch, span)
	}
	telemetry.Emit(Batch{AgentSpans: batch})
	telemetry.Flush()
	if len(sent.all()) <= 1 || len(decodedSpans(t, sent.all())) != 80 {
		t.Fatalf("requests = %d", len(sent.all()))
	}

	// The queue is bounded by size, not by count: every span of a round of many calls without messages goes.
	many := statusOnly(200)
	long := exporter(many)
	batch = []AgentSpan{agent()}
	for i := 0; i < 2_500; i++ {
		span := agent()
		span.SpanID = fmt.Sprintf("%016x", i+1)
		span.ParentSpanID = strings.Repeat("c", 16)
		span.Name = "chat fixture-only"
		span.Kind = Client
		batch = append(batch, span)
	}
	long.Emit(Batch{AgentSpans: batch})
	long.Flush()
	// Requests may go at once, so the round's span is in any of them.
	delivered := decodedSpans(t, many.all())
	ids := map[any]bool{}
	for _, span := range delivered {
		ids[span["spanId"]] = true
	}
	if len(delivered) != 2_501 || len(ids) != 2_501 || !ids[strings.Repeat("c", 16)] {
		t.Fatalf("delivered = %d", len(delivered))
	}

	failing := statusOnly(503)
	dropped := exporter(failing)
	dropped.Emit(Batch{AgentSpans: []AgentSpan{agent()}})
	dropped.Flush()
	dropped.Flush()
	if len(failing.all()) != 2 {
		t.Fatalf("calls = %d, want 2", len(failing.all()))
	}
}

// messageSpans are agent spans carrying both message attributes at their longest, about thirty to a request.
func messageSpans(count int) []AgentSpan {
	messages := strings.Repeat("z", MessagesMaxChars)
	var spans []AgentSpan
	for i := 0; i < count; i++ {
		span := agent()
		span.SpanID = fmt.Sprintf("%016x", i)
		span.Attributes = map[string]any{"milo.project.id": "project-1", "gen_ai.input.messages": messages, "gen_ai.output.messages": messages}
		spans = append(spans, span)
	}
	return spans
}

// spanIDs are the span identifiers of every request, of either resource.
func spanIDs(t *testing.T, calls []call) []string {
	t.Helper()
	var ids []string
	for _, c := range calls {
		var decoded struct {
			ResourceSpans []struct {
				ScopeSpans []struct{ Spans []struct{ SpanID string } }
			}
		}
		if err := json.Unmarshal([]byte(c.body), &decoded); err != nil {
			t.Fatal(err)
		}
		for _, resource := range decoded.ResourceSpans {
			for _, span := range resource.ScopeSpans[0].Spans {
				ids = append(ids, span.SpanID)
			}
		}
	}
	return ids
}

// A long round's many requests go up to parallelRequests at once, never more, so they fit the short wait an
// invocation gives them; the endpoint holds each request until that many have arrived.
func TestALongRoundsRequestsGoAtOnceUpToTheirBound(t *testing.T) {
	var mu sync.Mutex
	arrived, inFlight, most := 0, 0, 0
	gate := make(chan struct{})
	endpoint := &fakeHTTP{answer: func(call, int) (*http.Response, error) {
		mu.Lock()
		arrived++
		inFlight++
		most = max(most, inFlight)
		if arrived == parallelRequests {
			close(gate)
		}
		mu.Unlock()
		// Sending one at a time would never open the gate; the fallback only keeps such a failure from hanging.
		select {
		case <-gate:
		case <-time.After(5 * time.Second):
		}
		mu.Lock()
		inFlight--
		mu.Unlock()
		return respond(200, "{}")
	}}
	telemetry := exporter(endpoint)
	telemetry.Emit(Batch{AgentSpans: messageSpans(300), Points: []Point{point()}})
	telemetry.Flush()
	var ids []string
	for _, c := range endpoint.all() {
		if strings.HasSuffix(c.url, "/v1/traces") {
			ids = append(ids, spanIDs(t, []call{c})...)
		}
	}
	if len(endpoint.all()) < 2*parallelRequests || len(ids) != 300 {
		t.Fatalf("requests = %d, spans = %d", len(endpoint.all()), len(ids))
	}
	if most != parallelRequests {
		t.Fatalf("at most %d requests at once, want %d", most, parallelRequests)
	}
}

// One span the endpoint refuses (one over X-Ray's per-span limit refuses its whole request with 400 or 413) is
// singled out by sending each half of a refused request again: every other span arrives, and only that one is
// dropped and reported.
func TestARefusedRequestIsSplitSoOneSpanDropsAlone(t *testing.T) {
	for _, status := range []int{http.StatusBadRequest, http.StatusRequestEntityTooLarge} {
		agents := messageSpans(9)
		oversized := agent()
		oversized.SpanID = "ffffffffffffffff"
		oversized.Attributes = map[string]any{"gen_ai.input.messages": "OVERSIZED"}
		agents = append(agents[:4], append([]AgentSpan{oversized}, agents[4:]...)...)
		var executions []Span
		for i := 0; i < 3; i++ {
			execution := span
			execution.SpanID = fmt.Sprintf("e%015x", i)
			executions = append(executions, execution)
		}
		var delivered []call
		var mu sync.Mutex
		endpoint := &fakeHTTP{answer: func(c call, _ int) (*http.Response, error) {
			if strings.Contains(c.body, "OVERSIZED") {
				return respond(status, `{"message":"span exceeds 200 KB"}`)
			}
			mu.Lock()
			delivered = append(delivered, c)
			mu.Unlock()
			return respond(200, "{}")
		}}
		seen := &failures{}
		telemetry := exporter(endpoint).OnFailure(seen.report)
		telemetry.Emit(Batch{Spans: executions, AgentSpans: agents})
		telemetry.Flush()
		ids := spanIDs(t, delivered)
		slices.Sort(ids)
		if len(ids) != 12 || slices.Contains(ids, "ffffffffffffffff") || len(slices.Compact(slices.Clone(ids))) != 12 {
			t.Fatalf("%d: delivered %v", status, ids)
		}
		if got := strings.Join(seen.codes(), ","); got != "telemetry.rejected traces."+strconv.Itoa(status) {
			t.Fatalf("%d: reported %q", status, got)
		}
		if requests := len(endpoint.all()); requests > splitRequests {
			t.Fatalf("%d: %d requests", status, requests)
		}
	}
}

// An endpoint that refuses every span is asked a bounded number of times per request; a refused request of one
// span is not sent again.
func TestAnEndpointRefusingEverySpanIsAskedABoundedNumberOfTimes(t *testing.T) {
	refusing := statusOnly(400)
	telemetry := exporter(refusing)
	var spans []Span
	for i := 0; i < maxSpans; i++ {
		execution := span
		execution.SpanID = fmt.Sprintf("%016x", i)
		spans = append(spans, execution)
	}
	telemetry.Emit(Batch{Spans: spans})
	telemetry.Flush()
	if requests := len(refusing.all()); requests <= 1 || requests > splitRequests {
		t.Fatalf("requests = %d", requests)
	}
	single := statusOnly(400)
	seen := &failures{}
	one := exporter(single).OnFailure(seen.report)
	one.Emit(Batch{Spans: []Span{span}})
	one.Flush()
	if len(single.all()) != 1 || strings.Join(seen.codes(), ",") != "telemetry.rejected traces.400" {
		t.Fatalf("requests = %d, reported %q", len(single.all()), seen.codes())
	}
	// A server error is retried, not split.
	failing := statusOnly(500)
	again := exporter(failing)
	again.Emit(Batch{Spans: spans[:10]})
	again.Flush()
	if len(failing.all()) != attempts {
		t.Fatalf("requests = %d", len(failing.all()))
	}
}

func TestTheQueueDropsTheOldestDataFirst(t *testing.T) {
	telemetry := exporter(statusOnly(200))
	var points []Point
	for i := 0; i < maxPoints*4+10; i++ {
		p := point()
		p.At = float64(i)
		points = append(points, p)
	}
	telemetry.Emit(Batch{Points: points})
	if len(telemetry.points) != maxPoints*4 || telemetry.points[0].At != 10 {
		t.Fatalf("points = %d from %v", len(telemetry.points), telemetry.points[0].At)
	}
	huge := agent()
	huge.Attributes = map[string]any{"gen_ai.input.messages": strings.Repeat("x", MaxAgentQueueChars)}
	telemetry.Emit(Batch{AgentSpans: []AgentSpan{agent(), huge}})
	if len(telemetry.agentSpans) != 0 || telemetry.agentChars != 0 {
		t.Fatalf("agent queue = %d spans of %d characters", len(telemetry.agentSpans), telemetry.agentChars)
	}
}

func TestAFlushWhileOneRunsWaitsForIt(t *testing.T) {
	release := make(chan struct{})
	var once sync.Once
	slow := &fakeHTTP{answer: func(call, int) (*http.Response, error) {
		<-release
		return respond(200, "{}")
	}}
	telemetry := exporter(slow)
	telemetry.Emit(Batch{Points: []Point{point()}})
	first := make(chan struct{})
	go func() { telemetry.Flush(); close(first) }()
	for len(slow.all()) == 0 {
		time.Sleep(time.Millisecond)
	}
	second := make(chan struct{})
	go func() { telemetry.Flush(); close(second) }()
	select {
	case <-second:
		t.Fatal("the second flush did not wait for the first")
	case <-time.After(50 * time.Millisecond):
	}
	once.Do(func() { close(release) })
	<-first
	<-second
	if len(slow.all()) != 1 {
		t.Fatalf("calls = %d", len(slow.all()))
	}
}

func TestNanosRoundsAsJavaScriptDoes(t *testing.T) {
	for ms, want := range map[float64]string{
		0: "0", 1.5: "2000000", 2.5: "3000000", -0.5: "0", -1.5: "-1000000", 0.49999999999999994: "0",
		1_700_000_000_000: "1700000000000000000", 1_700_000_000_000.5: "1700000000001000000",
	} {
		if got := nanos(ms); got != want {
			t.Errorf("nanos(%v) = %s, want %s", ms, got, want)
		}
	}
}
