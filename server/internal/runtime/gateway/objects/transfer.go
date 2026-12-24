package objects

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"mime/multipart"
	"net/http"
	"net/textproto"
	"time"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

// transferTimeout bounds one object transfer; a grant expiring sooner bounds it to its expiry.
const transferTimeout = 30 * time.Second

// errRedirect refuses every redirect an object store answers with.
var errRedirect = errors.New("redirect refused")

// client transfers grant objects: it never follows a redirect, never asks for or decodes a compressed body,
// and ignores proxy settings in the environment.
var client = func() *http.Client {
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	transport.DisableCompression = true
	return &http.Client{
		Transport:     transport,
		CheckRedirect: func(*http.Request, []*http.Request) error { return errRedirect },
	}
}()

// deadline is how long a transfer under a grant expiring at expiresAt may take: at most transferTimeout, and
// at least a millisecond.
func deadline(expiresAt, now int64) time.Duration {
	return min(transferTimeout, max(time.Millisecond, time.Duration(expiresAt-now)*time.Millisecond))
}

// DownloadInput validates the start's grants and reads the job's input object once. A store that cannot be
// reached, redirects, refuses or sends an encoded body is unavailable. A stated or actual length other than
// the grant's byte count, another SHA-256 digest, or a body that is not a UTF-8 runtime input is invalid
// input; the body is parsed only after its length and digest are verified.
func DownloadInput(ctx context.Context, start runtime.RuntimeStart, options Options) (runtime.RuntimeInput, error) {
	var input runtime.RuntimeInput
	if err := ValidateGrants(start, options); err != nil {
		return input, err
	}
	unavailable := domain.NewError(domain.ProviderUnavailable)
	invalid := domain.NewError(domain.InvalidInput)
	ctx, cancel := context.WithTimeout(ctx, deadline(start.Input.ExpiresAt, options.now()))
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, start.Input.URL, nil)
	if err != nil {
		return input, unavailable
	}
	res, err := client.Do(req)
	if err != nil {
		return input, unavailable
	}
	defer res.Body.Close()
	if res.StatusCode < 200 || res.StatusCode > 299 || res.Header.Get("Content-Encoding") != "" {
		return input, unavailable
	}
	if res.ContentLength >= 0 && res.ContentLength != start.Input.Bytes {
		return input, invalid
	}
	body, err := io.ReadAll(io.LimitReader(res.Body, start.Input.Bytes+1))
	if int64(len(body)) > start.Input.Bytes {
		return input, invalid
	}
	if err != nil {
		return input, unavailable
	}
	sum := sha256.Sum256(body)
	if int64(len(body)) != start.Input.Bytes || hex.EncodeToString(sum[:]) != start.Input.Sha256 || !utf8.Valid(body) {
		return input, invalid
	}
	// A UTF-8 decoder drops a leading byte order mark before the JSON is read.
	body = bytes.TrimPrefix(body, []byte("\xef\xbb\xbf"))
	if err := runtime.Decode("runtimeInput", body, &input); err != nil {
		return runtime.RuntimeInput{}, invalid
	}
	return input, nil
}

// UploadOutput posts the job's output once under its output grant and returns the confirmed upload's digest
// and size. An output grant that is not valid, or an output that is not a valid runtime output or exceeds the
// grant's maxBytes, is invalid input. An expired grant, and an upload that fails or whose result is
// ambiguous, is an unknown outcome: it is never retried, and the caller reconciles the private object.
func UploadOutput(ctx context.Context, start runtime.RuntimeStart, output runtime.RuntimeOutput, options Options) (runtime.RuntimeObservationUpload, error) {
	var upload runtime.RuntimeObservationUpload
	// Input expiry need not outlive execution; only the output capability is needed now.
	target, err := grantURL(start.Output.URL, options)
	if err != nil {
		return upload, err
	}
	unknown := domain.NewError(domain.OutcomeUnknown)
	if start.Output.ExpiresAt <= options.now() {
		return upload, unknown
	}
	body, err := encodeOutput(output)
	if err != nil || int64(len(body)) > start.Output.MaxBytes {
		return upload, domain.NewError(domain.InvalidInput)
	}
	form, contentType, err := uploadForm(start.Output.Fields, body)
	if err != nil {
		return upload, domain.NewError(domain.InvalidInput)
	}
	ctx, cancel := context.WithTimeout(ctx, deadline(start.Output.ExpiresAt, options.now()))
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, target.String(), bytes.NewReader(form))
	if err != nil {
		return upload, unknown
	}
	req.Header.Set("Content-Type", contentType)
	res, err := client.Do(req)
	if err != nil {
		return upload, unknown
	}
	res.Body.Close()
	if res.StatusCode < 200 || res.StatusCode > 299 {
		return upload, unknown
	}
	sum := sha256.Sum256(body)
	return runtime.RuntimeObservationUpload{Confirmed: true, Sha256: hex.EncodeToString(sum[:]), Bytes: int64(len(body))}, nil
}

// encodeOutput writes the output as compact JSON without HTML escaping, after checking it against the
// runtime contract and the rules it states only in code: an output carries a result or an error, and its
// model calls follow the recorder's rules.
func encodeOutput(output runtime.RuntimeOutput) ([]byte, error) {
	if output.Result == nil && output.Error == nil {
		return nil, errInvalidOutput
	}
	if err := checkModelCalls(output.ModelCalls); err != nil {
		return nil, err
	}
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(output); err != nil {
		return nil, err
	}
	body := bytes.TrimSuffix(buffer.Bytes(), []byte("\n"))
	if err := runtime.Validate("runtimeOutput", body); err != nil {
		return nil, err
	}
	return body, nil
}

var errInvalidOutput = errors.New("runtime output is not valid")

// checkModelCalls applies the model-call rules the contract states only in code: a call marked without
// messages carries none, and a call's earlier messages are in a call before it.
func checkModelCalls(calls []runtime.ModelCall) error {
	for index, call := range calls {
		if call.MessagesOmitted != nil && *call.MessagesOmitted && (len(call.Input) > 0 || len(call.Output) > 0) {
			return errInvalidOutput
		}
		if call.Earlier != nil && call.Earlier.Call >= int64(index) {
			return errInvalidOutput
		}
	}
	return nil
}

// uploadForm is the POST policy form: the grant's fields in order, then the output as file
// output.json of type application/json, which S3 requires last.
func uploadForm(fields runtime.Record[string], body []byte) ([]byte, string, error) {
	var form bytes.Buffer
	writer := multipart.NewWriter(&form)
	// The fields go in the order the grant states them, as the TypeScript runtime appends them.
	for _, field := range fields {
		if err := writer.WriteField(field.Key, field.Value); err != nil {
			return nil, "", err
		}
	}
	header := textproto.MIMEHeader{}
	header.Set("Content-Disposition", `form-data; name="file"; filename="output.json"`)
	header.Set("Content-Type", "application/json")
	part, err := writer.CreatePart(header)
	if err != nil {
		return nil, "", err
	}
	if _, err := part.Write(body); err != nil {
		return nil, "", err
	}
	if err := writer.Close(); err != nil {
		return nil, "", err
	}
	return form.Bytes(), writer.FormDataContentType(), nil
}
