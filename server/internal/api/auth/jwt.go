package auth

import (
	"bytes"
	"context"
	"crypto"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"math"
	"math/big"
	"net/http"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The key set follows jose's remote JWKS: kept for ten minutes, read again for an unknown key at most every
// thirty seconds.
const (
	keySetMaxAge   = 10 * time.Minute
	keySetCooldown = 30 * time.Second
)

var (
	errInvalidToken  = errors.New("auth: the token does not verify")
	errNoMatchingKey = errors.New("auth: no key of the key set matches the token")
)

// decodeSegment decodes base64url as Uint8Array.fromBase64(value, { alphabet: 'base64url' }) does: ASCII
// whitespace is skipped, padding is optional and non-zero trailing bits are accepted.
func decodeSegment(value string) ([]byte, error) {
	var b strings.Builder
	for i := 0; i < len(value); i++ {
		switch c := value[i]; c {
		case ' ', '\t', '\n', '\f', '\r':
		default:
			b.WriteByte(c)
		}
	}
	text := b.String()
	if padded := strings.IndexByte(text, '='); padded >= 0 {
		rest := text[padded:]
		if (rest != "=" && rest != "==") || (len(text))%4 != 0 {
			return nil, errInvalidToken
		}
		text = text[:padded]
	}
	if len(text)%4 == 1 || strings.ContainsAny(text, "+/") {
		return nil, errInvalidToken
	}
	return base64.RawURLEncoding.DecodeString(text)
}

// strictJSON reads bytes as TextDecoder('utf-8', { fatal: true }) and JSON.parse do.
func strictJSON(data []byte) (any, error) {
	if !utf8.Valid(data) {
		return nil, errInvalidToken
	}
	return jsjson.Parse(string(bytes.TrimPrefix(data, []byte("\xEF\xBB\xBF"))))
}

// keySet is the identity provider's JSON Web Key Set, read through the provider client.
type keySet struct {
	url    string
	client *http.Client
	clock  func() time.Time

	mu      sync.Mutex
	keys    []*jsjson.Object
	fetched time.Time
	loaded  bool
}

func (k *keySet) fresh(within time.Duration) bool {
	return k.loaded && k.clock().Before(k.fetched.Add(within))
}

// reload reads the key set. A failed request that never got an answer fails as the request failed; an answer
// that is not a usable JSON document is provider_unavailable.
func (k *keySet) reload(ctx context.Context) error {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, k.url, nil)
	if err != nil {
		return err
	}
	request.Header.Set("Accept", "application/json, application/jwk-set+json")
	response, err := k.client.Do(request)
	if err != nil {
		return errInvalidToken
	}
	value, err := providerJSON(response)
	if err != nil {
		return err
	}
	set, ok := value.(*jsjson.Object)
	if !ok {
		return errInvalidToken
	}
	list, ok := set.Get("keys")
	entries, isArray := list.([]any)
	if !ok || !isArray {
		return errInvalidToken
	}
	var keys []*jsjson.Object
	for _, entry := range entries {
		key, ok := entry.(*jsjson.Object)
		if !ok {
			return errInvalidToken
		}
		keys = append(keys, key)
	}
	k.keys, k.fetched, k.loaded = keys, k.clock(), true
	return nil
}

// usable reports whether a key may verify an RS256 signature for a token naming kid (nil when it names none).
func usable(key *jsjson.Object, kid any) bool {
	if ext, ok := key.Get("ext"); ok {
		if _, boolean := ext.(bool); !boolean {
			return false
		}
	}
	if operations, ok := key.Get("key_ops"); ok {
		list, isArray := operations.([]any)
		if !isArray {
			return false
		}
		seen, verify := map[string]bool{}, false
		for _, operation := range list {
			name, ok := operation.(string)
			if !ok || seen[name] {
				return false
			}
			seen[name], verify = true, verify || name == "verify"
		}
		if !verify {
			return false
		}
	}
	if kty, _ := key.Get("kty"); kty != "RSA" {
		return false
	}
	if kid != nil {
		name, ok := kid.(string)
		if keyID, _ := key.Get("kid"); !ok || keyID != name {
			return false
		}
	}
	if alg, ok := key.Get("alg"); ok && alg != "RS256" {
		return false
	}
	if use, ok := key.Get("use"); ok && use != "sig" {
		return false
	}
	return true
}

// publicKey imports an RSA public key of at least 2048 bits.
func publicKey(key *jsjson.Object) (*rsa.PublicKey, error) {
	if key.Has("oth") || key.Has("d") {
		return nil, errInvalidToken
	}
	n, okN := key.String("n")
	e, okE := key.String("e")
	if !okN || !okE {
		return nil, errInvalidToken
	}
	modulus, err := base64.RawURLEncoding.DecodeString(strings.TrimRight(n, "="))
	if err != nil {
		return nil, errInvalidToken
	}
	exponent, err := base64.RawURLEncoding.DecodeString(strings.TrimRight(e, "="))
	if err != nil || len(exponent) == 0 || len(exponent) > 4 {
		return nil, errInvalidToken
	}
	value := new(big.Int).SetBytes(exponent)
	public := &rsa.PublicKey{N: new(big.Int).SetBytes(modulus), E: int(value.Int64())}
	if public.N.BitLen() < 2048 || public.E < 3 {
		return nil, errInvalidToken
	}
	return public, nil
}

// resolve finds the one key the token's header names, reading the key set when it is stale, and once more for
// an unknown key outside the cooldown.
func (k *keySet) resolve(ctx context.Context, kid any) (*rsa.PublicKey, error) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if !k.fresh(keySetMaxAge) {
		if err := k.reload(ctx); err != nil {
			return nil, err
		}
	}
	candidates := func() []*jsjson.Object {
		var found []*jsjson.Object
		for _, key := range k.keys {
			if usable(key, kid) {
				found = append(found, key)
			}
		}
		return found
	}
	found := candidates()
	if len(found) == 0 && !k.fresh(keySetCooldown) {
		if err := k.reload(ctx); err != nil {
			return nil, err
		}
		found = candidates()
	}
	if len(found) != 1 {
		return nil, errNoMatchingKey
	}
	return publicKey(found[0])
}

// verification is what a verified token must hold: its issuer, its audience, the claims it must have and the
// current time in milliseconds.
type verification struct {
	issuer, audience string
	required         []string
	now              int64
}

func isPlainObject(value any) (*jsjson.Object, bool) {
	object, ok := value.(*jsjson.Object)
	return object, ok && object != nil
}

// verifyToken verifies a compact RS256 JWT as jose's jwtVerify does with the issuer, audience, algorithms
// ['RS256'], current date and required claims, and returns its claims.
func verifyToken(ctx context.Context, keys *keySet, token string, check verification) (*jsjson.Object, error) {
	parts := strings.Split(token, ".")
	if len(parts) != 3 {
		return nil, errInvalidToken
	}
	headerBytes, err := decodeSegment(parts[0])
	if err != nil {
		return nil, errInvalidToken
	}
	parsedHeader, err := strictJSON(headerBytes)
	header, ok := isPlainObject(parsedHeader)
	if err != nil || !ok {
		return nil, errInvalidToken
	}
	encodedPayload := true
	if crit, present := header.Get("crit"); present {
		list, isArray := crit.([]any)
		if !isArray || len(list) == 0 {
			return nil, errInvalidToken
		}
		for _, item := range list {
			if name, ok := item.(string); !ok || name != "b64" {
				return nil, errInvalidToken
			}
		}
		b64, ok := header.Get("b64")
		flag, isBool := b64.(bool)
		if !ok || !isBool {
			return nil, errInvalidToken
		}
		encodedPayload = flag
	}
	if alg, _ := header.Get("alg"); alg != "RS256" {
		return nil, errInvalidToken
	}
	kid, _ := header.Get("kid")
	key, err := keys.resolve(ctx, kid)
	if err != nil {
		return nil, err
	}
	signature, err := decodeSegment(parts[2])
	if err != nil {
		return nil, errInvalidToken
	}
	if !encodedPayload {
		return nil, errInvalidToken
	}
	digest := sha256.Sum256([]byte(parts[0] + "." + parts[1]))
	if rsa.VerifyPKCS1v15(key, crypto.SHA256, digest[:], signature) != nil {
		return nil, errInvalidToken
	}
	payloadBytes, err := decodeSegment(parts[1])
	if err != nil {
		return nil, errInvalidToken
	}
	parsedPayload, err := strictJSON(payloadBytes)
	claims, ok := isPlainObject(parsedPayload)
	if err != nil || !ok {
		return nil, errInvalidToken
	}
	for _, name := range append(append([]string{}, check.required...), "aud", "iss") {
		if !claims.Has(name) {
			return nil, errInvalidToken
		}
	}
	if iss, _ := claims.Get("iss"); iss != check.issuer {
		return nil, errInvalidToken
	}
	switch aud := mustGet(claims, "aud").(type) {
	case string:
		if aud != check.audience {
			return nil, errInvalidToken
		}
	case []any:
		found := false
		for _, item := range aud {
			found = found || item == check.audience
		}
		if !found {
			return nil, errInvalidToken
		}
	default:
		return nil, errInvalidToken
	}
	now := float64(int64(math.Floor(float64(check.now) / 1000)))
	for _, name := range []string{"iat", "nbf", "exp"} {
		value, present := claims.Get(name)
		if !present {
			continue
		}
		number, ok := value.(float64)
		if !ok {
			return nil, errInvalidToken
		}
		if (name == "nbf" && number > now) || (name == "exp" && number <= now) {
			return nil, errInvalidToken
		}
	}
	return claims, nil
}

func mustGet(o *jsjson.Object, key string) any {
	value, _ := o.Get(key)
	return value
}

// provider failures keep their category; every other verification failure is the caller's credential.
func providerFailure(err error) bool {
	var public *domain.Error
	return errors.As(err, &public) && public.Code == domain.ProviderUnavailable
}
