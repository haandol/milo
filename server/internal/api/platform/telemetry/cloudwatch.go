package telemetry

import (
	"bytes"
	"context"
	"io"
	"math"
	"math/big"
	"net/http"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	maxPoints = 900
	maxSpans  = 5_000
	// MaxAgentQueueChars is about how many characters of agent spans wait in the queue, so one round's many model
	// calls without messages fit as well as fewer with their message metadata.
	MaxAgentQueueChars = 32_000_000
	// AgentSpanAllowanceChars is the most characters an agent span takes in a request besides its messages.
	AgentSpanAllowanceChars = 1_000
	maxAgentRequestChars    = 1_000_000
	attempts                = 2
	requestTimeout          = 5 * time.Second
)

// jsRound rounds as JavaScript's Math.round does: to the nearest integer, halves toward +∞.
func jsRound(x float64) float64 {
	r := math.Floor(x)
	if x-r >= 0.5 {
		r++
	}
	return r
}

// nanos is a millisecond time as OTLP's decimal nanoseconds. A time that is not a finite number is the epoch.
func nanos(ms float64) string {
	r := jsRound(ms)
	if math.IsNaN(r) || math.IsInf(r, 0) {
		return "0"
	}
	whole, _ := new(big.Float).SetFloat64(r).Int(nil)
	return whole.Mul(whole, big.NewInt(1_000_000)).String()
}

func stringValue(value string) *jsjson.Object { return jsjson.Obj("stringValue", value) }

// attributes are the fixed keys only, each cut to 200 characters; anything else is dropped before encoding.
func attributes(values map[string]string) []any {
	encoded := []any{}
	for _, key := range Attributes {
		if value, ok := values[key]; ok {
			encoded = append(encoded, jsjson.Obj("key", key, "value", stringValue(js.PrefixUTF16(value, 200))))
		}
	}
	return encoded
}

func number(value any) (float64, bool) {
	switch v := value.(type) {
	case float64:
		return v, true
	case float32:
		return float64(v), true
	case int:
		return float64(v), true
	case int64:
		return float64(v), true
	case int32:
		return float64(v), true
	}
	return 0, false
}

const maxSafeInteger = 1<<53 - 1

// agentAttributes keep the agent spans' own fixed keys: numbers as non-negative safe integers, the message keys
// bounded as messages and every other value as a short word or identifier. Anything else is dropped.
func agentAttributes(values map[string]any) []any {
	encoded := []any{}
	for _, key := range AgentSpanAttributes {
		value, ok := values[key]
		if !ok {
			continue
		}
		if n, isNumber := number(value); isNumber {
			if n == math.Trunc(n) && math.Abs(n) <= maxSafeInteger && n >= 0 {
				encoded = append(encoded, jsjson.Obj("key", key, "value", jsjson.Obj("intValue", jsjson.FormatNumber(n))))
			}
			continue
		}
		text, isText := value.(string)
		if !isText {
			continue
		}
		limit := 200
		if messageKeys[key] {
			limit = MessagesMaxChars
		}
		encoded = append(encoded, jsjson.Obj("key", key, "value", stringValue(js.PrefixUTF16(text, limit))))
	}
	return encoded
}

func resourceOf(source Source, component Component) *jsjson.Object {
	return jsjson.Obj("attributes", []any{
		jsjson.Obj("key", "service.name", "value", stringValue(ServiceName(source.Namespace, component))),
		jsjson.Obj("key", "service.namespace", "value", stringValue(source.Namespace)),
		jsjson.Obj("key", "deployment.environment.name", "value", stringValue(source.Environment)),
	})
}

// OTLP span kinds: an execution or a round is its component's entry; a model call is a client call.
const (
	serverKind = 2
	clientKind = 3
)

func statusOf(failed bool) *jsjson.Object {
	if failed {
		return jsjson.Obj("code", 2)
	}
	return jsjson.Obj("code", 1)
}

// OTLPMetrics is the OTLP/JSON of metric points: gauges as gauges, sums as monotonic delta sums, grouped by name
// in the order the names first appear.
func OTLPMetrics(points []Point, source Resource) *jsjson.Object {
	var names []string
	byName := map[string][]Point{}
	for _, point := range points {
		if _, seen := byName[point.Name]; !seen {
			names = append(names, point.Name)
		}
		byName[point.Name] = append(byName[point.Name], point)
	}
	metrics := []any{}
	for _, name := range names {
		values := byName[name]
		dataPoints := []any{}
		for _, point := range values {
			data := jsjson.Obj("attributes", attributes(point.Attributes))
			if point.Kind == Sum {
				data.Set("startTimeUnixNano", nanos(point.At-1))
			}
			data.Set("timeUnixNano", nanos(point.At))
			data.Set("asDouble", point.Value)
			dataPoints = append(dataPoints, data)
		}
		if values[0].Kind == Gauge {
			metrics = append(metrics, jsjson.Obj("name", name, "unit", "1", "gauge", jsjson.Obj("dataPoints", dataPoints)))
		} else {
			metrics = append(metrics, jsjson.Obj("name", name, "unit", "1", "sum",
				jsjson.Obj("aggregationTemporality", 1, "isMonotonic", true, "dataPoints", dataPoints)))
		}
	}
	return jsjson.Obj("resourceMetrics", []any{jsjson.Obj(
		"resource", resourceOf(source.Source, source.Component),
		"scopeMetrics", []any{jsjson.Obj("scope", jsjson.Obj("name", "milo.factory"), "metrics", metrics)},
	)})
}

func spanObject(traceID, spanID, parentSpanID, name string, kind int, start, end float64, attributes []any, failed bool) *jsjson.Object {
	span := jsjson.Obj("traceId", traceID, "spanId", spanID)
	if parentSpanID != "" {
		span.Set("parentSpanId", parentSpanID)
	}
	return span.Set("name", name).Set("kind", kind).Set("startTimeUnixNano", nanos(start)).
		Set("endTimeUnixNano", nanos(math.Max(end, start))).Set("attributes", attributes).Set("status", statusOf(failed))
}

// OTLPSpans is the OTLP/JSON of traces. Execution spans are the sending component's; agent spans are the Code
// Runtime's, whose rounds they describe, although the control service sends them. A side without spans is left
// out.
func OTLPSpans(spans []Span, source Resource, agentSpans []AgentSpan) *jsjson.Object {
	resourceSpans := []any{}
	if len(spans) > 0 {
		encoded := []any{}
		for _, span := range spans {
			encoded = append(encoded, spanObject(span.TraceID, span.SpanID, span.ParentSpanID, span.Name, serverKind,
				span.Start, span.End, attributes(span.Attributes), span.Failed))
		}
		resourceSpans = append(resourceSpans, jsjson.Obj(
			"resource", resourceOf(source.Source, source.Component),
			"scopeSpans", []any{jsjson.Obj("scope", jsjson.Obj("name", "milo.factory"), "spans", encoded)},
		))
	}
	if len(agentSpans) > 0 {
		encoded := []any{}
		for _, span := range agentSpans {
			kind := clientKind
			if span.Kind == Server {
				kind = serverKind
			}
			encoded = append(encoded, spanObject(span.TraceID, span.SpanID, span.ParentSpanID, js.PrefixUTF16(span.Name, 200), kind,
				span.Start, span.End, agentAttributes(span.Attributes), span.Failed))
		}
		resourceSpans = append(resourceSpans, jsjson.Obj(
			"resource", resourceOf(source.Source, CodeRuntime),
			"scopeSpans", []any{jsjson.Obj("scope", jsjson.Obj("name", "milo.agent"), "spans", encoded)},
		))
	}
	return jsjson.Obj("resourceSpans", resourceSpans)
}

// agentSize is roughly the characters an agent span takes in a request: its messages and a fixed allowance.
func agentSize(span AgentSpan) int {
	size := AgentSpanAllowanceChars
	for _, key := range AgentMessageAttributes {
		switch value := span.Attributes[key].(type) {
		case nil:
		case string:
			size += jsjson.Length(value)
		default:
			if n, ok := number(value); ok {
				size += len(jsjson.FormatNumber(n))
			}
		}
	}
	return size
}

// HTTPDoer sends one HTTP request.
type HTTPDoer interface {
	Do(*http.Request) (*http.Response, error)
}

// CloudWatch exports metrics to the CloudWatch OTLP metrics endpoint and spans to the X-Ray OTLP endpoint of one
// Region with SigV4, and reads metrics back through CloudWatch's PromQL API. Data waits in a bounded queue; a
// send that keeps failing is dropped after finite attempts and never reaches the caller.
type CloudWatch struct {
	region      string
	credentials aws.CredentialsProvider
	source      Resource
	client      HTTPDoer
	now         func() time.Time

	mu         sync.Mutex
	points     []Point
	spans      []Span
	agentSpans []AgentSpan
	// agentChars is the size of the queued agent spans, as agentSize estimates it.
	agentChars int
	sending    chan struct{}

	report func(Failure)
}

// The events of a Failure.
const (
	// Rejected is a request the endpoint refused for good (a 4xx other than throttling); it is not sent again.
	Rejected = "telemetry.rejected"
	// Dropped is a request still failing after its finite attempts (throttling, a server error or no answer).
	Dropped = "telemetry.dropped"
	// QueryFailed is a PromQL query without a readable answer.
	QueryFailed = "telemetry.query_failed"
)

// The signals of a Failure.
const (
	MetricsSignal = "metrics"
	TracesSignal  = "traces"
	QuerySignal   = "query"
)

// Failure is a request the provider did not take: the event, the signal and the HTTP status of the last answer
// (0 when none came). It never carries the answer's body, the query or the data.
type Failure struct {
	Event  string
	Signal string
	Status int
	At     time.Time
}

// Code is the failure as one closed-set word: the signal and the status, `unanswered` without one.
func (f Failure) Code() string {
	if f.Status == 0 {
		return f.Signal + ".unanswered"
	}
	return f.Signal + "." + strconv.Itoa(f.Status)
}

// NewCloudWatch returns the exporter of one Region. client and now default to http.DefaultClient and time.Now.
// Constructing it reads no credential and sends nothing.
func NewCloudWatch(region string, credentials aws.CredentialsProvider, source Resource, client HTTPDoer, now func() time.Time) *CloudWatch {
	if client == nil {
		client = http.DefaultClient
	}
	if now == nil {
		now = time.Now
	}
	return &CloudWatch{region: region, credentials: credentials, source: source, client: client, now: now}
}

// OnFailure has report told of each request the provider does not take, before the exporter is used. Reporting
// never fails or delays the send it describes.
func (c *CloudWatch) OnFailure(report func(Failure)) *CloudWatch {
	c.report = report
	return c
}

func (c *CloudWatch) failed(event, signal string, status int) {
	if c.report == nil {
		return
	}
	defer func() { _ = recover() }()
	c.report(Failure{Event: event, Signal: signal, Status: status, At: c.now()})
}

// Enabled is true: this exporter sends data.
func (c *CloudWatch) Enabled() bool { return true }

// Region is the AWS Region data goes to.
func (c *CloudWatch) Region() string { return c.region }

// Namespace is the installation namespace every exported resource carries as `service.namespace`.
func (c *CloudWatch) Namespace() string { return c.source.Namespace }

// Emit queues data for export. It never fails and never waits for the provider; when the provider cannot keep up,
// the oldest data is dropped first.
func (c *CloudWatch) Emit(batch Batch) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.points = append(c.points, batch.Points...)
	c.spans = append(c.spans, batch.Spans...)
	for _, span := range batch.AgentSpans {
		c.agentSpans = append(c.agentSpans, span)
		c.agentChars += agentSize(span)
	}
	if len(c.points) > maxPoints*4 {
		c.points = append([]Point(nil), c.points[len(c.points)-maxPoints*4:]...)
	}
	if len(c.spans) > maxSpans {
		c.spans = append([]Span(nil), c.spans[len(c.spans)-maxSpans:]...)
	}
	dropped := 0
	for c.agentChars > MaxAgentQueueChars && dropped < len(c.agentSpans) {
		c.agentChars -= agentSize(c.agentSpans[dropped])
		dropped++
	}
	if dropped > 0 {
		c.agentSpans = append([]AgentSpan(nil), c.agentSpans[dropped:]...)
	}
}

// agentRequest is how many queued agent spans the next request takes: at least one, then while they fit its size.
func (c *CloudWatch) agentRequest() int {
	size, count := 0, 0
	for count < len(c.agentSpans) && count < maxSpans {
		next := agentSize(c.agentSpans[count])
		if count > 0 && size+next > maxAgentRequestChars {
			break
		}
		size += next
		count++
	}
	return count
}

// Flush sends what is queued, including what is emitted while it sends, in up to parallelRequests requests at
// once, so a long round's many requests fit the short wait an invocation gives them; a flush while one is
// already running waits for that one. Failures are dropped after finite retries, never returned.
func (c *CloudWatch) Flush() {
	c.mu.Lock()
	if running := c.sending; running != nil {
		c.mu.Unlock()
		<-running
		return
	}
	done := make(chan struct{})
	c.sending = done
	c.mu.Unlock()
	defer func() {
		c.mu.Lock()
		c.sending = nil
		c.mu.Unlock()
		close(done)
	}()
	var requests sync.WaitGroup
	slots := make(chan struct{}, parallelRequests)
	start := func(send func()) {
		slots <- struct{}{}
		requests.Go(func() {
			defer func() { <-slots }()
			send()
		})
	}
	for {
		c.mu.Lock()
		if len(c.points) == 0 && len(c.spans) == 0 && len(c.agentSpans) == 0 {
			c.mu.Unlock()
			// What the requests in flight leave queued, or what is emitted meanwhile, is sent too.
			requests.Wait()
			c.mu.Lock()
			queued := len(c.points) > 0 || len(c.spans) > 0 || len(c.agentSpans) > 0
			c.mu.Unlock()
			if !queued {
				return
			}
			continue
		}
		points := c.points[:min(maxPoints, len(c.points))]
		c.points = c.points[len(points):]
		spans := c.spans[:min(maxSpans, len(c.spans))]
		c.spans = c.spans[len(spans):]
		agents := c.agentSpans[:c.agentRequest()]
		c.agentSpans = c.agentSpans[len(agents):]
		for _, span := range agents {
			c.agentChars -= agentSize(span)
		}
		c.mu.Unlock()
		if len(points) > 0 {
			start(func() { c.sendMetrics(points) })
		}
		if len(spans) > 0 || len(agents) > 0 {
			start(func() {
				budget := splitRequests - 1
				c.sendTraces(spans, agents, &budget)
			})
		}
	}
}

// parallelRequests are the most requests one flush has in flight at once.
const parallelRequests = 4

// splitRequests are the most requests one queued trace request becomes when the endpoint refuses it and it is
// split to find the spans it refuses: enough to single out one span among the most a request holds.
const splitRequests = 32

func (c *CloudWatch) sendMetrics(points []Point) {
	status, outcome := c.deliver("monitoring", "/v1/metrics", OTLPMetrics(points, c.source))
	c.reportOutcome(outcome, MetricsSignal, status)
}

// sendTraces sends spans in one request. When the endpoint refuses a request of several spans as invalid or too
// large, which one span over its limits does to all of them, each half is sent again on its own while budget
// requests remain, so the other spans still arrive; only what is still refused is dropped.
func (c *CloudWatch) sendTraces(spans []Span, agents []AgentSpan, budget *int) {
	status, outcome := c.deliver("xray", "/v1/traces", OTLPSpans(spans, c.source, agents))
	if outcome == refused && (status == http.StatusBadRequest || status == http.StatusRequestEntityTooLarge) &&
		len(spans)+len(agents) > 1 && *budget >= 2 {
		*budget -= 2
		firstSpans, firstAgents, restSpans, restAgents := halves(spans, agents)
		c.sendTraces(firstSpans, firstAgents, budget)
		c.sendTraces(restSpans, restAgents, budget)
		return
	}
	c.reportOutcome(outcome, TracesSignal, status)
}

// halves are a request's spans in two halves, in order: execution spans first, then agent spans.
func halves(spans []Span, agents []AgentSpan) ([]Span, []AgentSpan, []Span, []AgentSpan) {
	half := (len(spans) + len(agents) + 1) / 2
	if half <= len(spans) {
		return spans[:half], nil, spans[half:], agents
	}
	return spans, agents[:half-len(spans)], nil, agents[half-len(spans):]
}

// The outcomes of a request.
type outcome int

const (
	delivered outcome = iota
	// refused is a request the endpoint refused for good (a 4xx other than throttling).
	refused
	// dropped is a request still failing after its finite attempts.
	dropped
)

func (c *CloudWatch) reportOutcome(result outcome, signal string, status int) {
	switch result {
	case refused:
		c.failed(Rejected, signal, status)
	case dropped:
		c.failed(Dropped, signal, status)
	}
}

// deliver sends one request with finite attempts: its outcome and the last answer's status, 0 when none came.
func (c *CloudWatch) deliver(service, path string, payload *jsjson.Object) (int, outcome) {
	host := service + "." + c.region + ".amazonaws.com"
	body := string(jsjson.MustStringify(payload))
	status := 0
	for attempt := 0; attempt < attempts; attempt++ {
		var done bool
		if done, status = c.post(host, path, service, body); done {
			if rejected(status) {
				return status, refused
			}
			return status, delivered
		}
	}
	return status, dropped
}

// rejected is an answer that refuses the request for good: a 4xx other than throttling.
func rejected(status int) bool {
	return status >= 400 && status < 500 && status != http.StatusTooManyRequests
}

// post sends one request and reports whether it is done (delivered, or rejected for good) and the answer's
// status, 0 when none came. Only throttling, server errors and network failures are tried again.
func (c *CloudWatch) post(host, path, service, body string) (bool, int) {
	ctx, cancel := context.WithTimeout(context.Background(), requestTimeout)
	defer cancel()
	credentials, err := c.credentials.Retrieve(ctx)
	if err != nil {
		return false, 0
	}
	headers, err := SignV4(SignInput{
		Method: http.MethodPost, Host: host, Path: path, Body: &body, Region: c.region, Service: service,
		Credentials: credentials, Now: c.now(),
	})
	if err != nil {
		return false, 0
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, "https://"+host+path, strings.NewReader(body))
	if err != nil {
		return false, 0
	}
	setHeaders(request, headers)
	response, err := c.client.Do(request)
	if err != nil {
		return false, 0
	}
	_, _ = io.Copy(io.Discard, response.Body)
	response.Body.Close()
	status := response.StatusCode
	return status >= 200 && status < 300 || status < 500 && status != http.StatusTooManyRequests, status
}

func setHeaders(request *http.Request, headers map[string]string) {
	for name, value := range headers {
		if name == "host" {
			request.Host = value
			continue
		}
		request.Header.Set(name, value)
	}
}

func unknown(reason string) Value { return Value{Reason: reason} }

// Query runs one instant PromQL query that answers a single scalar. A failure answers why the value is unknown,
// never the provider's text.
func (c *CloudWatch) Query(ctx context.Context, promql string) Value {
	host := "monitoring." + c.region + ".amazonaws.com"
	query := map[string]string{
		"query": promql,
		"time":  strconv.FormatInt(int64(math.Floor(float64(c.now().UnixMilli())/1000)), 10),
	}
	var answer answered
	value, err := c.query(ctx, host, query, &answer)
	if err != nil || answer.failed {
		c.failed(QueryFailed, QuerySignal, answer.status)
	}
	if err != nil {
		return unknown("CloudWatch 지표를 조회할 수 없습니다.")
	}
	return value
}

// errUnreadable is an answer whose reading fails, as a JavaScript property read of null throws.
type errUnreadable struct{}

func (errUnreadable) Error() string { return "unreadable answer" }

// answered is how a query was answered: the status (0 when no answer came), and whether the answer was a
// refusal or failure rather than a value or the absence of data.
type answered struct {
	status int
	failed bool
}

func (c *CloudWatch) query(ctx context.Context, host string, query map[string]string, answer *answered) (Value, error) {
	ctx, cancel := context.WithTimeout(ctx, requestTimeout)
	defer cancel()
	credentials, err := c.credentials.Retrieve(ctx)
	if err != nil {
		return Value{}, err
	}
	headers, err := SignV4(SignInput{
		Method: http.MethodGet, Host: host, Path: "/api/v1/query", Query: query, Region: c.region,
		Service: "monitoring", Credentials: credentials, Now: c.now(),
	})
	if err != nil {
		return Value{}, err
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, "https://"+host+"/api/v1/query?"+CanonicalQuery(query), nil)
	if err != nil {
		return Value{}, err
	}
	setHeaders(request, headers)
	response, err := c.client.Do(request)
	if err != nil {
		return Value{}, err
	}
	defer response.Body.Close()
	answer.status = response.StatusCode
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		answer.failed = true
		return unknown("CloudWatch 지표 조회가 거절되었습니다 (" + strconv.Itoa(response.StatusCode) + ")."), nil
	}
	raw, err := io.ReadAll(response.Body)
	if err != nil {
		return Value{}, err
	}
	body, err := jsjson.ParseBytes(bytes.TrimPrefix(raw, []byte("\xEF\xBB\xBF")))
	if err != nil {
		return Value{}, err
	}
	if body == nil {
		return Value{}, errUnreadable{}
	}
	if status, _ := member(body, "status"); status != "success" {
		answer.failed = true
		return unknown("CloudWatch 지표 조회가 실패했습니다."), nil
	}
	data, _ := member(body, "data")
	resultType, _ := member(data, "resultType")
	result, _ := member(data, "result")
	list, isList := result.([]any)
	switch {
	case resultType == "scalar" && isList:
		element, _ := index(list, 1)
		return toValue(element), nil
	case resultType == "vector" && isList:
		if len(list) == 0 {
			return unknown("조회 기간에 기록된 지표가 없습니다."), nil
		}
		if len(list) > 1 {
			return unknown("지표가 한 값으로 모이지 않았습니다."), nil
		}
		if list[0] == nil {
			return Value{}, errUnreadable{}
		}
		pair, _ := member(list[0], "value")
		element, _ := index(pair, 1)
		return toValue(element), nil
	}
	answer.failed = true
	return unknown("CloudWatch 지표 응답 형식을 확인할 수 없습니다."), nil
}

// member reads a property as JavaScript does for a JSON value: only an object has named members.
func member(value any, key string) (any, bool) {
	if object, ok := value.(*jsjson.Object); ok {
		return object.Get(key)
	}
	return nil, false
}

// index reads value[i] as JavaScript does for a JSON value: an array's element, a string's code unit or an
// object's member.
func index(value any, i int) (any, bool) {
	switch v := value.(type) {
	case []any:
		if i < len(v) {
			return v[i], true
		}
	case string:
		if units := jsjson.ToUTF16(v); i < len(units) {
			return jsjson.FromUTF16(units[i : i+1]), true
		}
	case *jsjson.Object:
		return v.Get(strconv.Itoa(i))
	}
	return nil, false
}

func toValue(raw any) Value {
	text, ok := raw.(string)
	if !ok {
		return unknown("지표 값을 계산할 수 없습니다.")
	}
	value := jsNumber(text)
	if math.IsNaN(value) || math.IsInf(value, 0) {
		return unknown("지표 값을 계산할 수 없습니다.")
	}
	return Value{Value: &value}
}

var (
	decimalLiteral = regexp.MustCompile(`^[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$`)
	radixLiteral   = regexp.MustCompile(`^0(?:[xX][0-9a-fA-F]+|[oO][0-7]+|[bB][01]+)$`)
)

// jsNumber converts a string to a number as JavaScript's Number(string) does: surrounding whitespace ignored, the
// empty string zero, decimal, hexadecimal, octal and binary literals and Infinity read, anything else NaN.
func jsNumber(text string) float64 {
	text = jsjson.Trim(text)
	switch {
	case text == "":
		return 0
	case text == "Infinity" || text == "+Infinity":
		return math.Inf(1)
	case text == "-Infinity":
		return math.Inf(-1)
	case radixLiteral.MatchString(text):
		base := map[byte]int{'x': 16, 'X': 16, 'o': 8, 'O': 8, 'b': 2, 'B': 2}[text[1]]
		whole, _ := new(big.Int).SetString(text[2:], base)
		value, _ := new(big.Float).SetInt(whole).Float64()
		return value
	case decimalLiteral.MatchString(text):
		value, err := strconv.ParseFloat(text, 64)
		if err != nil && !math.IsInf(value, 0) {
			return math.NaN()
		}
		return value
	}
	return math.NaN()
}
