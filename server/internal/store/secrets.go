package store

import (
	"bytes"
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"sort"
	"strconv"
	"strings"
	"sync"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/jackc/pgx/v5"
)

// Credential is a provider credential kept sealed in the store. WebhookSecret holds a browser login's nonce (see
// auth.Identity); an event connection sealed before Milo stopped receiving webhooks may still carry its webhook
// secret there, which is read without error, kept redacted and used for nothing else.
type Credential struct {
	Token         string  `json:"token"`
	Username      *string `json:"username,omitempty"`
	WebhookSecret *string `json:"webhookSecret,omitempty"`
}

// minimumSensitive is the shortest value, in UTF-16 code units, the store redacts.
const minimumSensitive = 8

// codec seals credentials bound to their project and record, and redacts the sensitive values it knows.
type codec struct {
	key        []byte
	mu         sync.Mutex
	registered []string
	known      map[string]bool
}

func newCodec(key string) (*codec, error) {
	c := &codec{key: nodeHex(key), known: map[string]bool{}}
	if len(c.key) != 32 {
		return nil, fail(domain.NotReady)
	}
	c.register(key)
	return c, nil
}

// nodeHex decodes hex as Node's Buffer.from(value, 'hex') does: pairs from the start up to the first pair
// that is not two hex digits.
func nodeHex(value string) []byte {
	var decoded []byte
	for i := 0; i+1 < len(value); i += 2 {
		pair, err := hex.DecodeString(value[i : i+2])
		if err != nil {
			break
		}
		decoded = append(decoded, pair...)
	}
	return decoded
}

func (c *codec) register(value string) {
	if jsjson.DecodedLength(value) < minimumSensitive {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if !c.known[value] {
		c.known[value] = true
		c.registered = append(c.registered, value)
	}
}

func (c *codec) aead(nonceSize int) (cipher.AEAD, error) {
	block, err := aes.NewCipher(c.key)
	if err != nil {
		return nil, err
	}
	return cipher.NewGCMWithNonceSize(block, nonceSize)
}

// seal returns base64(iv).base64(tag).base64(ciphertext) of the credential's JSON under AES-256-GCM, with the
// project and record identity as additional data.
func (c *codec) seal(projectID, id string, credential Credential) (string, error) {
	var plaintext bytes.Buffer
	encoder := json.NewEncoder(&plaintext)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(credential); err != nil {
		return "", err
	}
	iv := make([]byte, 12)
	if _, err := rand.Read(iv); err != nil {
		return "", err
	}
	aead, err := c.aead(len(iv))
	if err != nil {
		return "", err
	}
	sealed := aead.Seal(nil, iv, bytes.TrimSuffix(plaintext.Bytes(), []byte("\n")), []byte(projectID+":"+id))
	ciphertext, tag := sealed[:len(sealed)-aead.Overhead()], sealed[len(sealed)-aead.Overhead():]
	return strings.Join([]string{
		base64.StdEncoding.EncodeToString(iv),
		base64.StdEncoding.EncodeToString(tag),
		base64.StdEncoding.EncodeToString(ciphertext),
	}, "."), nil
}

func (c *codec) open(projectID, id, sealed string) (Credential, error) {
	parts := strings.Split(sealed, ".")
	if len(parts) < 3 {
		return Credential{}, fail(domain.NotReady)
	}
	iv, tag, data := js.DecodeBase64(parts[0]), js.DecodeBase64(parts[1]), js.DecodeBase64(parts[2])
	if len(iv) == 0 || len(tag) != 16 {
		return Credential{}, fail(domain.NotReady)
	}
	aead, err := c.aead(len(iv))
	if err != nil {
		return Credential{}, fail(domain.NotReady)
	}
	plaintext, err := aead.Open(nil, iv, append(data, tag...), []byte(projectID+":"+id))
	if err != nil {
		return Credential{}, fail(domain.NotReady)
	}
	var credential Credential
	if err := json.Unmarshal(plaintext, &credential); err != nil {
		return Credential{}, fail(domain.NotReady)
	}
	return credential, nil
}

// fingerprint is an HMAC-SHA256 of value under the data key, kept apart per purpose.
func (c *codec) fingerprint(purpose, value string) string {
	mac := hmac.New(sha256.New, c.key)
	mac.Write([]byte("milo:" + purpose + "\x00" + value))
	return hex.EncodeToString(mac.Sum(nil))
}

// redactor scopes the prepared values to one payload; it never caches credentials across requests. Values are
// replaced in the order the TypeScript store's set holds them: registered values first, then each credential's
// token, webhook secret and, for a JSON object token, its string members in JavaScript property order.
func (c *codec) redactor(credentials []Credential) func(string) string {
	c.mu.Lock()
	values := append([]string(nil), c.registered...)
	c.mu.Unlock()
	seen := map[string]bool{}
	for _, value := range values {
		seen[value] = true
	}
	add := func(value string) {
		if jsjson.DecodedLength(value) >= minimumSensitive && !seen[value] {
			seen[value] = true
			values = append(values, value)
		}
	}
	for _, credential := range credentials {
		add(credential.Token)
		if credential.WebhookSecret != nil {
			add(*credential.WebhookSecret)
		}
		if strings.HasPrefix(credential.Token, "{") {
			for _, value := range objectStrings([]byte(credential.Token)) {
				add(value)
			}
		}
	}
	return func(text string) string {
		for _, value := range values {
			for _, representation := range []string{value, uriComponent(value)} {
				text = strings.ReplaceAll(text, representation, "[redacted]")
			}
		}
		return text
	}
}

// uriComponent is value as encodeURIComponent writes it. JavaScript refuses a lone surrogate, which a URL then
// carries as U+FFFD, so such a value is redacted in that form.
func uriComponent(value string) string {
	encoded, err := js.EncodeURIComponent(value)
	if err != nil {
		encoded, _ = js.EncodeURIComponent(jsjson.WellFormed(value))
	}
	return encoded
}

// objectStrings returns the string values of a JSON object in Object.values order: array-index keys
// ascending, then the other keys in first-appearance order, each with its last value.
func objectStrings(value []byte) []string {
	members, _, ok := objectMembers(value)
	if !ok {
		return nil
	}
	var order []string
	last := map[string][]byte{}
	for _, m := range members {
		if _, ok := last[m.key]; !ok {
			order = append(order, m.key)
		}
		last[m.key] = value[m.valueStart:m.valueEnd]
	}
	var indexed, named []string
	for _, key := range order {
		if _, ok := arrayIndex(key); ok {
			indexed = append(indexed, key)
		} else {
			named = append(named, key)
		}
	}
	sort.Slice(indexed, func(i, j int) bool {
		a, _ := arrayIndex(indexed[i])
		b, _ := arrayIndex(indexed[j])
		return a < b
	})
	var texts []string
	for _, key := range append(indexed, named...) {
		var text string
		if raw := last[key]; raw[0] == '"' && json.Unmarshal(raw, &text) == nil {
			texts = append(texts, text)
		}
	}
	return texts
}

// arrayIndex reports whether JavaScript orders key as an array index (a canonical integer below 2^32-1).
func arrayIndex(key string) (uint64, bool) {
	index, err := strconv.ParseUint(key, 10, 64)
	if err != nil || index >= 1<<32-1 || strconv.FormatUint(index, 10) != key {
		return 0, false
	}
	return index, true
}

// SaveSecret seals and stores a credential of the project; it needs a transaction.
func (s *Store) SaveSecret(ctx context.Context, projectID, id string, credential Credential) error {
	if _, err := s.requireTransaction(ctx); err != nil {
		return err
	}
	sealed, err := s.codec.seal(projectID, id, credential)
	if err != nil {
		return err
	}
	_, err = s.write(ctx, "INSERT INTO secrets(id,project_id,sealed) VALUES($1,$2,$3)", id, projectID, sealed)
	return err
}

// Secret opens the project's credential; another project's, a missing or an unreadable one fails with
// not_ready.
func (s *Store) Secret(ctx context.Context, projectID, id string) (Credential, error) {
	var sealed []string
	if err := s.rows(ctx, "SELECT sealed FROM secrets WHERE id=$1 AND project_id=$2", []any{id, projectID},
		func(rows pgx.Rows) error {
			var value string
			err := rows.Scan(&value)
			sealed = append(sealed, value)
			return err
		}); err != nil {
		return Credential{}, err
	}
	if len(sealed) == 0 {
		return Credential{}, fail(domain.NotReady)
	}
	return s.codec.open(projectID, id, sealed[0])
}

// SecretOwner returns the project a credential belongs to.
func (s *Store) SecretOwner(ctx context.Context, id string) (string, error) {
	var owners []string
	if err := s.rows(ctx, "SELECT project_id FROM secrets WHERE id=$1", []any{id}, func(rows pgx.Rows) error {
		var owner string
		err := rows.Scan(&owner)
		owners = append(owners, owner)
		return err
	}); err != nil {
		return "", err
	}
	if len(owners) == 0 {
		return "", fail(domain.NotReady)
	}
	return owners[0], nil
}

// Fingerprint is a keyed digest of value for purpose under the installation's data key: only this installation
// can make it, and it stays the same for as long as that key does.
func (s *Store) Fingerprint(purpose, value string) string { return s.codec.fingerprint(purpose, value) }

// Redactor returns a function that replaces, in a text, the project's credentials and every sensitive value
// this store knows, each also in its URI-encoded form.
func (s *Store) Redactor(ctx context.Context, projectID string) (func(string) string, error) {
	type row struct{ id, sealed string }
	var rows []row
	if err := s.rows(ctx, "SELECT id,sealed FROM secrets WHERE project_id=$1 ORDER BY id", []any{projectID},
		func(r pgx.Rows) error {
			var value row
			err := r.Scan(&value.id, &value.sealed)
			rows = append(rows, value)
			return err
		}); err != nil {
		return nil, err
	}
	credentials := make([]Credential, 0, len(rows))
	for _, value := range rows {
		credential, err := s.codec.open(projectID, value.id, value.sealed)
		if err != nil {
			return nil, err
		}
		credentials = append(credentials, credential)
	}
	return s.codec.redactor(credentials), nil
}

// Redact replaces the project's sensitive values in text.
func (s *Store) Redact(ctx context.Context, projectID, text string) (string, error) {
	redact, err := s.Redactor(ctx, projectID)
	if err != nil {
		return "", err
	}
	return redact(text), nil
}

// RegisterSensitiveValue adds a value (8 or more UTF-16 code units) this store's redaction always replaces.
func (s *Store) RegisterSensitiveValue(value string) { s.codec.register(value) }
