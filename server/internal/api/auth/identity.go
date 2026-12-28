// Package auth is the installation's sign-in with Cognito: the managed-login code flow with PKCE and a nonce, whose
// verifier and nonce are kept sealed in the canonical store until the callback consumes them once; the local
// session that a verified ID token becomes; and the installation agent's ID token, accepted for its one subject on
// every request without a session.
package auth

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/api/httpapp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

const (
	// Installation is the project of installation-wide records.
	Installation = "installation"
	// AgentName is the display name of the installation agent's user.
	AgentName = "설치 에이전트"
	// StateCookie carries the login flow's state between the login and the callback.
	StateCookie = "milo_auth_state"

	flowLifetimeMs      = 10 * 60 * 1000
	sessionLifetimeMs   = 12 * 60 * 60 * 1000
	maxCodeLength       = 8192
	maxAgentTokenLength = 16 * 1024
)

var (
	opaqueValue = regexp.MustCompile(`^[A-Za-z0-9_-]{43}$`)
	compactJWT  = regexp.MustCompile(`^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$`)
	email       = regexp.MustCompile(`^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$`)
)

// StateCookieOptions are the attributes of the state cookie.
func StateCookieOptions() httpapp.CookieOptions {
	age := int64(flowLifetimeMs / 1000)
	return httpapp.CookieOptions{HTTPOnly: true, Secure: true, SameSite: "lax", Path: "/api/auth", MaxAge: &age}
}

// Store is what sign-in needs of the canonical store.
type Store interface {
	Atomic(ctx context.Context, operation func(ctx context.Context) error) error
	Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error)
	Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error)
	SaveSecret(ctx context.Context, projectID, id string, credential store.Credential) error
	Secret(ctx context.Context, projectID, id string) (store.Credential, error)
	AddToken(ctx context.Context, token, userID string, expiresAt *int64) error
	RevokeToken(ctx context.Context, token string) error
}

// Agent names the installation agent: the pool's client that only admin-password authentication can use, and
// the one subject it authenticates.
type Agent struct {
	ClientID string
	Subject  string
}

// Options configure an Identity.
type Options struct {
	Issuer   string
	ClientID string
	// Domain is the HTTPS origin of the Cognito managed-login domain.
	Domain           string
	PublicURL        string
	OperatorSubjects []string
	// Agent is nil when no request is an installation-agent request.
	Agent *Agent
	Store Store
	// Now is the time in milliseconds; the system clock when nil.
	Now func() int64
	// Transport carries the identity-provider requests; http.DefaultTransport when nil.
	Transport http.RoundTripper
	// VerifyIDToken is a trusted adapter that replaces the browser ID token's signature check; the identity
	// still checks every required claim itself.
	VerifyIDToken func(ctx context.Context, token string) (any, error)
}

// LoginStart is a started browser login.
type LoginStart struct {
	URL   string
	State string
	// ExpiresAt is in milliseconds; the HTTP boundary sets and clears the state cookie.
	ExpiresAt int64
}

// Session is a local session a verified ID token became.
type Session struct {
	User  *jsjson.Object
	Token string
	// ExpiresAt is in milliseconds, capped by the ID token's expiry.
	ExpiresAt int64
}

// Identity signs people and the installation agent in with one Cognito user pool.
type Identity struct {
	issuer, clientID, domain, redirectURI string
	operators                             map[string]bool
	agent                                 *Agent
	store                                 Store
	now                                   func() int64
	client                                *http.Client
	keys                                  *keySet
	verify                                func(ctx context.Context, token string) (any, error)
}

func notReady() error { return domain.NewError(domain.NotReady) }

// configuredURL accepts an https URL without credentials, query or fragment.
func configuredURL(value string) (*url.URL, error) {
	parsed, err := url.Parse(value)
	if err != nil || !strings.EqualFold(parsed.Scheme, "https") || parsed.User != nil || parsed.RawQuery != "" ||
		parsed.Fragment != "" || parsed.Host == "" || parsed.Opaque != "" {
		return nil, notReady()
	}
	parsed.Scheme = "https"
	parsed.Host = strings.ToLower(parsed.Host)
	parsed.Host = strings.TrimSuffix(parsed.Host, ":443")
	parsed.ForceQuery = false
	if parsed.Path == "" {
		parsed.Path = "/"
	}
	return parsed, nil
}

func origin(u *url.URL) string { return u.Scheme + "://" + u.Host }

func validLength(s string, max int) bool {
	n := jsjson.Length(s)
	return n > 0 && n <= max
}

// New returns the identity of the options; a configuration it cannot use is not_ready.
func New(options Options) (*Identity, error) {
	issuer, err := configuredURL(options.Issuer)
	if err != nil {
		return nil, err
	}
	domainURL, err := configuredURL(options.Domain)
	if err != nil {
		return nil, err
	}
	public, err := configuredURL(options.PublicURL)
	if err != nil {
		return nil, err
	}
	if issuer.Path == "/" || domainURL.Path != "/" || !validLength(options.ClientID, 256) {
		return nil, notReady()
	}
	operators := map[string]bool{}
	for _, subject := range options.OperatorSubjects {
		if !validLength(subject, 200) {
			return nil, notReady()
		}
		operators[subject] = true
	}
	if agent := options.Agent; agent != nil &&
		(!validLength(agent.ClientID, 256) || agent.ClientID == options.ClientID || !validLength(agent.Subject, 200)) {
		return nil, notReady()
	}
	if options.Store == nil {
		return nil, notReady()
	}
	now := options.Now
	if now == nil {
		now = func() int64 { return time.Now().UnixMilli() }
	}
	transport := options.Transport
	if transport == nil {
		transport = http.DefaultTransport
	}
	client := providerClient(transport)
	identity := &Identity{
		issuer:      strings.TrimSuffix(issuer.String(), "/"),
		clientID:    options.ClientID,
		domain:      origin(domainURL),
		redirectURI: origin(public) + "/api/auth/callback",
		operators:   operators,
		store:       options.Store,
		now:         now,
		client:      client,
		verify:      options.VerifyIDToken,
	}
	if options.Agent != nil {
		identity.agent = &Agent{ClientID: options.Agent.ClientID, Subject: options.Agent.Subject}
	}
	identity.keys = &keySet{url: identity.issuer + "/.well-known/jwks.json", client: client, clock: time.Now}
	return identity, nil
}

// AgentEnabled reports whether this installation has an installation agent whose requests the API accepts.
func (i *Identity) AgentEnabled() bool { return i.agent != nil }

// Hash is the TypeScript server's hash: SHA-256 (hex) of a string, or of the JSON of any other value.
func Hash(value any) string {
	text, ok := value.(string)
	if !ok {
		text = string(jsjson.MustStringify(value))
	}
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

func opaque() (string, error) {
	b := make([]byte, 32)
	if _, err := rand.Read(b); err != nil {
		return "", err
	}
	return base64.RawURLEncoding.EncodeToString(b), nil
}

// NewToken is an opaque session token: 32 random bytes in base64url.
func NewToken() (string, error) { return opaque() }

func isOpaque(value string) bool { return len(value) == 43 && opaqueValue.MatchString(value) }

func sameOpaque(left, right string) bool {
	return isOpaque(left) && isOpaque(right) && subtle.ConstantTimeCompare([]byte(left), []byte(right)) == 1
}

func (i *Identity) flowID(state string) string {
	return Hash([]any{i.issuer, i.clientID, i.domain, i.redirectURI, state})
}

func safe(err error) error {
	if err == nil {
		return nil
	}
	return domain.Safe(err)
}

func safeInteger(f float64) bool {
	return !math.IsInf(f, 0) && f == math.Trunc(f) && math.Abs(f) <= 1<<53-1
}

// put validates a record body against the canonical-record contract before the store writes it.
func put(ctx context.Context, s Store, kind store.Kind, value *jsjson.Object, expected int64) (*jsjson.Object, error) {
	body := jsjson.MustStringify(value)
	if err := cstore.Validate(string(kind), body); err != nil {
		return nil, domain.NewError(domain.InternalError)
	}
	stored, err := s.Put(ctx, kind, body, expected)
	if err != nil {
		return nil, err
	}
	return readObject(stored)
}

func readObject(raw json.RawMessage) (*jsjson.Object, error) {
	if raw == nil {
		return nil, nil
	}
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

func get(ctx context.Context, s Store, kind store.Kind, id string) (*jsjson.Object, error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return readObject(raw)
}

// Begin starts a browser login: the verifier and nonce are sealed and the flow recorded together, and only the
// S256 challenge leaves.
func (i *Identity) Begin(ctx context.Context) (LoginStart, error) {
	state, err1 := opaque()
	verifier, err2 := opaque()
	nonce, err3 := opaque()
	if err := errors.Join(err1, err2, err3); err != nil {
		return LoginStart{}, domain.NewError(domain.InternalError)
	}
	id, now := i.flowID(state), i.now()
	expiresAt := now + flowLifetimeMs
	if !safeInteger(float64(now)) || !safeInteger(float64(expiresAt)) {
		return LoginStart{}, domain.NewError(domain.InternalError)
	}
	err := i.store.Atomic(ctx, func(ctx context.Context) error {
		if err := i.store.SaveSecret(ctx, Installation, id, store.Credential{Token: verifier, WebhookSecret: &nonce}); err != nil {
			return err
		}
		_, err := put(ctx, i.store, "authFlows", jsjson.Obj("id", id, "projectId", Installation, "revision", 0,
			"createdAt", now, "updatedAt", now, "expiresAt", expiresAt, "consumed", false), 0)
		return err
	})
	if err != nil {
		return LoginStart{}, safe(err)
	}
	challenge := sha256.Sum256([]byte(verifier))
	query := httpapp.FormEncode([][2]string{
		{"response_type", "code"},
		{"client_id", i.clientID},
		{"redirect_uri", i.redirectURI},
		{"scope", "openid email"},
		{"state", state},
		{"nonce", nonce},
		{"code_challenge", base64.RawURLEncoding.EncodeToString(challenge[:])},
		{"code_challenge_method", "S256"},
	})
	return LoginStart{URL: i.domain + "/oauth2/authorize?" + query, State: state, ExpiresAt: expiresAt}, nil
}

// consume marks the flow of state consumed and returns its verifier and nonce; a flow is consumed once.
func (i *Identity) consume(ctx context.Context, state, cookieState string) (string, string, error) {
	if !sameOpaque(state, cookieState) {
		return "", "", domain.NewError(domain.Unauthenticated)
	}
	id := i.flowID(state)
	var verifier, nonce string
	err := i.store.Atomic(ctx, func(ctx context.Context) error {
		flow, err := get(ctx, i.store, "authFlows", id)
		if err != nil {
			return err
		}
		now := i.now()
		project, _ := flow.String("projectId")
		consumed, _ := flow.Get("consumed")
		expiresAt, finite := flow.Number("expiresAt")
		if flow == nil || project != Installation || consumed != false || !finite || math.IsInf(expiresAt, 0) || !(expiresAt > float64(now)) {
			return domain.NewError(domain.Unauthenticated)
		}
		secret, err := i.store.Secret(ctx, Installation, id)
		if err != nil {
			return err
		}
		if secret.WebhookSecret == nil || !isOpaque(secret.Token) || !isOpaque(*secret.WebhookSecret) {
			return domain.NewError(domain.Unauthenticated)
		}
		revision, _ := flow.Number("revision")
		if _, err := put(ctx, i.store, "authFlows", flow.Clone().Set("consumed", true).Set("updatedAt", now), int64(revision)); err != nil {
			return err
		}
		verifier, nonce = secret.Token, *secret.WebhookSecret
		return nil
	})
	if err != nil {
		var public *domain.Error
		if errors.As(err, &public) && public.Code == domain.Conflict {
			return "", "", domain.NewError(domain.Unauthenticated)
		}
		return "", "", safe(err)
	}
	return verifier, nonce, nil
}

// exchange trades the code for an ID token; access and refresh tokens never become sessions or records.
func (i *Identity) exchange(ctx context.Context, code, verifier string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, requestTimeoutSeconds*time.Second)
	defer cancel()
	form := httpapp.FormEncode([][2]string{
		{"grant_type", "authorization_code"},
		{"client_id", i.clientID},
		{"code", code},
		{"redirect_uri", i.redirectURI},
		{"code_verifier", verifier},
	})
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, i.domain+"/oauth2/token", strings.NewReader(form))
	if err != nil {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	request.Header.Set("Accept", "application/json")
	request.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	response, err := i.client.Do(request)
	if err != nil {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	switch response.StatusCode {
	case http.StatusBadRequest, http.StatusUnauthorized, http.StatusForbidden:
		response.Body.Close()
		return "", domain.NewError(domain.Unauthenticated)
	}
	value, err := providerJSON(response)
	if err != nil {
		return "", err
	}
	answer, _ := isPlainObject(value)
	token, ok := answer.String("id_token")
	if !ok || !validLength(token, maxResponseBytes) {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	return token, nil
}

// browserClaims are the ID token claims a person's session needs.
type browserClaims struct {
	sub, email, nonce string
	exp               float64
}

func readBrowserClaims(value any) (browserClaims, bool) {
	claims, ok := isPlainObject(value)
	if !ok {
		return browserClaims{}, false
	}
	_, issOK := claims.String("iss")
	_, audOK := claims.String("aud")
	sub, subOK := claims.String("sub")
	use, _ := claims.Get("token_use")
	nonce, nonceOK := claims.String("nonce")
	exp, expOK := claims.Number("exp")
	address, emailOK := claims.String("email")
	verified, _ := claims.Get("email_verified")
	if !issOK || !audOK || !subOK || !validLength(sub, 200) || use != "id" || !nonceOK || !expOK ||
		!safeInteger(exp) || !(exp > 0) || !emailOK || jsjson.Length(address) > 320 || !email.MatchString(address) ||
		verified != true {
		return browserClaims{}, false
	}
	return browserClaims{sub: sub, email: address, nonce: nonce, exp: exp}, true
}

// Complete finishes a browser login: the flow is consumed before the code is exchanged, the ID token is
// verified, and the user and its session are written together.
func (i *Identity) Complete(ctx context.Context, code, state, cookieState string) (Session, error) {
	if code == "" || jsjson.Length(code) > maxCodeLength {
		return Session{}, domain.NewError(domain.Unauthenticated)
	}
	verifier, nonce, err := i.consume(ctx, state, cookieState)
	if err != nil {
		return Session{}, err
	}
	idToken, err := i.exchange(ctx, code, verifier)
	if err != nil {
		return Session{}, safe(err)
	}
	var verified any
	if i.verify != nil {
		verified, err = i.verify(ctx, idToken)
	} else {
		verified, err = verifyToken(ctx, i.keys, idToken, verification{
			issuer: i.issuer, audience: i.clientID, now: i.now(),
			required: []string{"iss", "aud", "sub", "exp", "nonce", "token_use", "email", "email_verified"},
		})
	}
	claims, ok := readBrowserClaims(verified)
	if err != nil || !ok {
		return Session{}, domain.NewError(domain.Unauthenticated)
	}
	object, _ := isPlainObject(verified)
	iss, _ := object.String("iss")
	aud, _ := object.String("aud")
	if iss != i.issuer || aud != i.clientID || !sameOpaque(claims.nonce, nonce) || !safeInteger(claims.exp*1000) {
		return Session{}, domain.NewError(domain.Unauthenticated)
	}
	// The installation agent may sign in on the managed login page, but that never becomes a person's session.
	if i.agent != nil && claims.sub == i.agent.Subject {
		return Session{}, domain.NewError(domain.Unauthenticated)
	}
	id := Hash(jsjson.Obj("issuer", i.issuer, "sub", claims.sub))
	var session Session
	err = i.store.Atomic(ctx, func(ctx context.Context) error {
		existing, err := get(ctx, i.store, "users", id)
		if err != nil {
			return err
		}
		now := i.now()
		if !safeInteger(float64(now)) || !(claims.exp*1000 > float64(now)) {
			return domain.NewError(domain.Unauthenticated)
		}
		if existing != nil {
			project, _ := existing.String("projectId")
			enabled, _ := existing.Get("enabled")
			agent, _ := existing.Get("agent")
			if project != Installation || enabled != true || jsjson.Truthy(agent) {
				return domain.NewError(domain.Unauthenticated)
			}
		}
		operator := i.operators[claims.sub]
		var user *jsjson.Object
		switch {
		case existing == nil:
			user, err = put(ctx, i.store, "users", jsjson.Obj("id", id, "projectId", Installation, "revision", 0,
				"createdAt", now, "updatedAt", now, "name", claims.email, "operator", operator, "enabled", true), 0)
		case mustGet(existing, "operator") != operator:
			revision, _ := existing.Number("revision")
			user, err = put(ctx, i.store, "users", existing.Clone().Set("operator", operator).Set("updatedAt", now), int64(revision))
		default:
			user = existing
		}
		if err != nil {
			return err
		}
		token, err := opaque()
		if err != nil {
			return err
		}
		expiresAt := min(now+sessionLifetimeMs, int64(claims.exp*1000))
		userID, _ := user.String("id")
		if err := i.store.AddToken(ctx, token, userID, &expiresAt); err != nil {
			return err
		}
		session = Session{User: user, Token: token, ExpiresAt: expiresAt}
		return nil
	})
	if err != nil {
		return Session{}, safe(err)
	}
	return session, nil
}

func admitted(user *jsjson.Object) (*jsjson.Object, error) {
	project, _ := user.String("projectId")
	agent, _ := user.Get("agent")
	enabled, _ := user.Get("enabled")
	if user == nil || project != Installation || agent != true || enabled != true {
		return nil, domain.NewError(domain.Unauthenticated)
	}
	return user, nil
}

// AgentUser is the installation agent's user for one request carrying its ID token. The token is accepted only
// when it verifies against this pool's keys as an ID token the pool issued to the agent's client for the
// agent's subject and has not expired; nothing is remembered between requests and no session is created. The
// first accepted request records the agent's user; a record of that id that is not the agent's is refused.
func (i *Identity) AgentUser(ctx context.Context, token string) (*jsjson.Object, error) {
	agent := i.agent
	if agent == nil || jsjson.Length(token) > maxAgentTokenLength || !compactJWT.MatchString(token) {
		return nil, domain.NewError(domain.Unauthenticated)
	}
	verified, err := verifyToken(ctx, i.keys, token, verification{
		issuer: i.issuer, audience: agent.ClientID, now: i.now(),
		required: []string{"iss", "aud", "sub", "exp", "token_use"},
	})
	if err != nil {
		// An unreachable key set is the provider's failure, not the caller's credential.
		if providerFailure(err) {
			return nil, err
		}
		return nil, domain.NewError(domain.Unauthenticated)
	}
	iss, issOK := verified.String("iss")
	aud, audOK := verified.String("aud")
	sub, subOK := verified.String("sub")
	use, _ := verified.Get("token_use")
	exp, expOK := verified.Number("exp")
	if !issOK || !audOK || !subOK || !validLength(sub, 200) || use != "id" || !expOK || !safeInteger(exp) || !(exp > 0) {
		return nil, domain.NewError(domain.Unauthenticated)
	}
	if iss != i.issuer || aud != agent.ClientID || sub != agent.Subject || !safeInteger(exp*1000) || !(exp*1000 > float64(i.now())) {
		return nil, domain.NewError(domain.Unauthenticated)
	}
	id := Hash(jsjson.Obj("issuer", i.issuer, "sub", sub))
	existing, err := get(ctx, i.store, "users", id)
	if err != nil {
		return nil, safe(err)
	}
	if existing != nil {
		return admitted(existing)
	}
	var user *jsjson.Object
	err = i.store.Atomic(ctx, func(ctx context.Context) error {
		now := i.now()
		var err error
		user, err = put(ctx, i.store, "users", jsjson.Obj("id", id, "projectId", Installation, "revision", 0,
			"createdAt", now, "updatedAt", now, "name", AgentName, "operator", true, "enabled", true, "agent", true), 0)
		return err
	})
	if err != nil {
		var public *domain.Error
		if !errors.As(err, &public) || public.Code != domain.Conflict {
			return nil, safe(err)
		}
		// A concurrent first request recorded it; that record decides.
		existing, err := get(ctx, i.store, "users", id)
		if err != nil {
			return nil, safe(err)
		}
		return admitted(existing)
	}
	return user, nil
}
