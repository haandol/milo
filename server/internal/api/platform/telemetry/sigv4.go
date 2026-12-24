package telemetry

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"sort"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	v4 "github.com/aws/aws-sdk-go-v2/aws/signer/v4"
)

// encodeRFC3986 percent-encodes every byte but the unreserved characters, as Signature Version 4 requires for
// canonical query strings.
func encodeRFC3986(value string) string {
	var b strings.Builder
	for i := 0; i < len(value); i++ {
		c := value[i]
		if c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-' || c == '_' || c == '.' || c == '~' {
			b.WriteByte(c)
			continue
		}
		const hexDigits = "0123456789ABCDEF"
		b.WriteByte('%')
		b.WriteByte(hexDigits[c>>4])
		b.WriteByte(hexDigits[c&15])
	}
	return b.String()
}

// CanonicalQuery is the canonical query string of the parameters: each key and value RFC 3986 encoded, sorted by
// key. Send exactly this so the provider signs the same bytes.
func CanonicalQuery(query map[string]string) string {
	pairs := make([][2]string, 0, len(query))
	for key, value := range query {
		pairs = append(pairs, [2]string{encodeRFC3986(key), encodeRFC3986(value)})
	}
	sort.Slice(pairs, func(i, j int) bool {
		if pairs[i][0] != pairs[j][0] {
			return pairs[i][0] < pairs[j][0]
		}
		return pairs[i][1] < pairs[j][1]
	})
	parts := make([]string, len(pairs))
	for i, pair := range pairs {
		parts[i] = pair[0] + "=" + pair[1]
	}
	return strings.Join(parts, "&")
}

// SignInput is one HTTPS request to sign. Body is nil for a request without one; ContentType defaults to
// application/json.
type SignInput struct {
	Method      string
	Host        string
	Path        string
	Query       map[string]string
	Body        *string
	ContentType string
	Region      string
	Service     string
	Credentials aws.Credentials
	Now         time.Time
}

func sha256Hex(value string) string {
	digest := sha256.Sum256([]byte(value))
	return hex.EncodeToString(digest[:])
}

// SignV4 signs one HTTPS request with AWS Signature Version 4 (the AWS SDK's signer) and answers the headers to
// send, keyed in lower case. The signed headers are host, x-amz-date, the session token when there is one and,
// for a body, its content type and content hash.
func SignV4(input SignInput) (map[string]string, error) {
	payload := sha256Hex("")
	if input.Body != nil {
		payload = sha256Hex(*input.Body)
	}
	target := "https://" + input.Host + input.Path
	if query := CanonicalQuery(input.Query); query != "" {
		target += "?" + query
	}
	// The signer signs the headers the request carries; this one carries exactly the headers to sign.
	request, err := http.NewRequest(input.Method, target, nil)
	if err != nil {
		return nil, err
	}
	if input.Body != nil {
		contentType := input.ContentType
		if contentType == "" {
			contentType = "application/json"
		}
		request.Header.Set("Content-Type", contentType)
		request.Header.Set("X-Amz-Content-Sha256", payload)
	}
	if err := v4.NewSigner().SignHTTP(context.Background(), input.Credentials, request, payload, input.Service,
		input.Region, input.Now); err != nil {
		return nil, err
	}
	headers := map[string]string{"host": input.Host}
	for name := range request.Header {
		headers[strings.ToLower(name)] = request.Header.Get(name)
	}
	return headers, nil
}
