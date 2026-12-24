// Package objects is the work runtime's side of the signed object grants a start carries: a presigned GET of
// the job's input object and a presigned POST policy for its output object. It validates that both name
// exactly this job's private objects within their limits before any object is read, reads the input once
// and verifies it before it can become work, and uploads the output once without ever retrying an
// ambiguous upload as proof of success.
package objects

import (
	"bytes"
	"encoding/json"
	"net/url"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/runtime/gateway"
)

// maxFields is the most form fields an output grant may carry.
const maxFields = 30

var (
	// workID is the runtime contract's job identifier. It belongs with the contract's shared rules; it is
	// defined here until the domain package carries the object key rule.
	workID = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$`)
	// s3Host is a virtual-hosted S3 bucket endpoint.
	s3Host = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]*\.s3(?:\.[a-z0-9-]+)?\.amazonaws\.com(?:\.cn)?$`)
	// developmentBucket is a bucket name the development object store may use.
	developmentBucket = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$`)
	// allowedFields are the output form fields besides x-amz-*, compared in lower case.
	allowedFields = []string{"key", "bucket", "policy", "content-type", "acl", "success_action_status"}
)

// ObjectKind names one of a job's two private objects.
type ObjectKind string

// A job's objects.
const (
	InputObject  ObjectKind = "input"
	OutputObject ObjectKind = "output"
)

// Key is the object key of a job's input or output, which the caller and the runtime share, so a grant
// cannot point at a sibling job. A job identifier outside the contract's form is invalid input.
func Key(id string, kind ObjectKind) (string, error) {
	if !workID.MatchString(id) || (kind != InputObject && kind != OutputObject) {
		return "", domain.NewError(domain.InvalidInput)
	}
	return "jobs/" + id + "/" + string(kind) + ".json", nil
}

// DevelopmentObjectStore is the one object store origin and path-style bucket the explicit development assembly
// accepts in place of S3.
type DevelopmentObjectStore struct {
	// Origin is the store's plain-HTTP origin, such as http://objects:9000, without a path.
	Origin string
	// Bucket is the bucket the job's objects are in.
	Bucket string
}

// Options says which object URLs a runtime accepts.
type Options struct {
	// AllowedS3Origins are the exact virtual-hosted S3 bucket origins grants may name.
	AllowedS3Origins []string
	// AllowLocalTestURLs also accepts plain-HTTP loopback URLs, for tests.
	AllowLocalTestURLs bool
	// DevelopmentObjectStore is set only by the explicit development assembly.
	DevelopmentObjectStore *DevelopmentObjectStore
	// Now is the current time in milliseconds since the Unix epoch; nil means the system clock.
	Now func() int64
}

func (o Options) now() int64 {
	if o.Now != nil {
		return o.Now()
	}
	return time.Now().UnixMilli()
}

// grantURL parses a grant's URL and accepts only an exact allowed virtual-hosted S3 origin over HTTPS on its
// default port, the development store's origin, or an allowed loopback URL. Credentials in the URL, a
// fragment or a malformed development store are invalid input.
func grantURL(value string, options Options) (*url.URL, error) {
	invalid := domain.NewError(domain.InvalidInput)
	u, err := gateway.ParseAbsolute(value)
	if err != nil || gateway.HasCredentials(u) || u.Fragment != "" {
		return nil, invalid
	}
	if store := options.DevelopmentObjectStore; store != nil {
		origin, err := gateway.ParseAbsolute(store.Origin)
		if err != nil || gateway.Origin(origin) != store.Origin || !strings.EqualFold(origin.Scheme, "http") ||
			!developmentBucket.MatchString(store.Bucket) {
			return nil, invalid
		}
		if gateway.Origin(u) == store.Origin {
			return u, nil
		}
	}
	if options.AllowLocalTestURLs && gateway.IsLoopbackURL(u) {
		return u, nil
	}
	if !strings.EqualFold(u.Scheme, "https") || (u.Port() != "" && u.Port() != "443") ||
		!slices.Contains(options.AllowedS3Origins, gateway.Origin(u)) || !s3Host.MatchString(hostname(u)) {
		return nil, invalid
	}
	return u, nil
}

// hostname is u's host as a browser names it: lower case, an IPv6 address in brackets.
func hostname(u *url.URL) string {
	host := strings.ToLower(u.Hostname())
	if strings.Contains(host, ":") {
		return "[" + host + "]"
	}
	return host
}

// pathname is u's escaped path, "/" when it has none.
func pathname(u *url.URL) string {
	if path := u.EscapedPath(); path != "" {
		return path
	}
	return "/"
}

// ValidateGrants checks a start's object grants before any object is read. The input URL must name exactly
// the job's input object and the output URL the bucket's root, without a query; neither may have expired.
// The output's form fields (at most 30, distinct ignoring case) may only be the job's output key, the bucket,
// the policy, a JSON content type, a private ACL, a 204 success status and x-amz-* signing fields. Its policy
// must expire no later than the grant, fix the key, bound the length within the grant's maxBytes, and fix
// the bucket unless the target is an allowed loopback test URL. Anything else is invalid input.
func ValidateGrants(start runtime.RuntimeStart, options Options) error {
	invalid := domain.NewError(domain.InvalidInput)
	now := options.now()
	source, err := grantURL(start.Input.URL, options)
	if err != nil {
		return err
	}
	target, err := grantURL(start.Output.URL, options)
	if err != nil {
		return err
	}
	inputKey, err := Key(start.WorkID, InputObject)
	if err != nil {
		return err
	}
	outputKey, err := Key(start.WorkID, OutputObject)
	if err != nil {
		return err
	}
	development := options.DevelopmentObjectStore
	prefix := ""
	bucket := strings.SplitN(hostname(target), ".s3.", 2)[0]
	targets := []string{"/"}
	if development != nil {
		prefix = "/" + development.Bucket
		bucket = development.Bucket
		targets = []string{prefix + "/", prefix}
	}
	if pathname(source) != prefix+"/"+inputKey || !slices.Contains(targets, pathname(target)) || target.RawQuery != "" ||
		start.Input.ExpiresAt <= now || start.Output.ExpiresAt <= now {
		return invalid
	}
	fields := start.Output.Fields
	names := map[string]bool{}
	for _, field := range fields {
		names[strings.ToLower(field.Key)] = true
	}
	key, _ := fields.Get("key")
	if len(fields) > maxFields || len(names) != len(fields) || key != outputKey {
		return invalid
	}
	policyText := ""
	for _, field := range fields {
		name, value := strings.ToLower(field.Key), field.Value
		if !slices.Contains(allowedFields, name) && !strings.HasPrefix(name, "x-amz-") {
			return invalid
		}
		if (name == "acl" && value != "private") || (name == "bucket" && value != bucket) ||
			(name == "content-type" && value != "application/json") || (name == "success_action_status" && value != "204") {
			return invalid
		}
		if name == "policy" {
			policyText = value
		}
	}
	if policyText == "" {
		return invalid
	}
	var policy struct {
		Expiration json.RawMessage `json:"expiration"`
		Conditions json.RawMessage `json:"conditions"`
	}
	decoded := bytes.ToValidUTF8(js.DecodeBase64(policyText), []byte("\uFFFD"))
	if err := json.Unmarshal(decoded, &policy); err != nil || !bytes.HasPrefix(bytes.TrimSpace(decoded), []byte("{")) {
		return invalid
	}
	var expiration string
	if err := json.Unmarshal(policy.Expiration, &expiration); err != nil || !bytes.HasPrefix(policy.Expiration, []byte(`"`)) {
		return invalid
	}
	expiresAt, ok := parseDate(expiration)
	if !ok || expiresAt <= now || expiresAt > start.Output.ExpiresAt {
		return invalid
	}
	var conditions []any
	if !bytes.HasPrefix(policy.Conditions, []byte("[")) || json.Unmarshal(policy.Conditions, &conditions) != nil {
		return invalid
	}
	fixedKey, boundedLength, fixedBucket := false, false, false
	for _, condition := range conditions {
		switch condition := condition.(type) {
		case []any:
			at := func(index int) any {
				if index < len(condition) {
					return condition[index]
				}
				return nil
			}
			low, lowOK := at(1).(float64)
			high, highOK := at(2).(float64)
			if at(0) == "content-length-range" && len(condition) == 3 && lowOK && highOK &&
				low >= 0 && high >= low && high <= float64(start.Output.MaxBytes) {
				boundedLength = true
			}
			if at(0) == "eq" && at(1) == "$key" && at(2) == key {
				fixedKey = true
			}
			if at(0) == "eq" && at(1) == "$bucket" && at(2) == bucket {
				fixedBucket = true
			}
		case map[string]any:
			if condition["key"] == key {
				fixedKey = true
			}
			if condition["bucket"] == bucket {
				fixedBucket = true
			}
		}
	}
	loopbackTest := options.AllowLocalTestURLs && gateway.IsLoopbackURL(target)
	if !fixedKey || !boundedLength || ((development != nil || !loopbackTest) && !fixedBucket) {
		return invalid
	}
	return nil
}
