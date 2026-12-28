// Package access resolves who a request acts as and serves the authentication routes: a person by a session cookie
// or a bearer token, the installation agent by its ID token alone, held to the agent's allowlist before any route
// runs.
package access

import (
	"context"
	"encoding/json"
	"net/http"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/gateway"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// SessionCookie carries a person's session token.
const SessionCookie = "milo_session"

// Store is what request authentication and the authentication routes need of the canonical store.
type Store interface {
	auth.Store
	Authenticate(ctx context.Context, token string, now int64) (json.RawMessage, error)
	List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error)
}

// Check decides whether the installation agent may make an allowlisted write.
type Check func(r *httpapp.Request, user *jsjson.Object) (bool, error)

// Options configure request authentication and the authentication routes.
type Options struct {
	Store Store
	// Identity is the Cognito sign-in; nil is the local mode, where an operator signs in with a token.
	Identity *auth.Identity
	// LocalLoginDisabled refuses the local token sign-in even without Cognito.
	LocalLoginDisabled bool
	// SecureCookies marks the local session cookie Secure.
	SecureCookies bool
	// PublicURL is where a completed browser login returns; "/" when empty.
	PublicURL string
	// Now is the application's clock in milliseconds; the system clock when nil.
	Now func() int64
}

// Access authenticates requests and keeps the installation agent's allowlist.
type Access struct {
	options Options
	reads   map[string]bool
	writes  map[string]Check
}

// New returns the access of the options with the agent's read allowlist; writes are allowed by the features
// that serve them (Allow).
func New(options Options) *Access {
	if options.Now == nil {
		options.Now = func() int64 { return time.Now().UnixMilli() }
	}
	reads := map[string]bool{}
	// The reads the setup needs, whichever server serves them.
	for _, route := range []string{
		"/api/session",
		"/api/users",
		"/api/projects",
		"/api/projects/:projectId/state",
		"/api/projects/:projectId/collections/:kind",
		"/api/projects/:projectId/factory-draft",
		"/api/projects/:projectId/control-jobs/:id",
		"/api/projects/:projectId/audit",
	} {
		reads[route] = true
	}
	return &Access{options: options, reads: reads, writes: map[string]Check{}}
}

// Allow lets the installation agent make the write "METHOD /route" when check admits it; the route still
// makes its own permission, revision and input checks.
func (a *Access) Allow(method, route string, check Check) { a.writes[method+" "+route] = check }

// AgentRoutes are the routes the installation agent may call, as "METHOD /route".
func (a *Access) AgentRoutes() []string {
	var names []string
	for route := range a.reads {
		names = append(names, http.MethodGet+" "+route)
	}
	for route := range a.writes {
		names = append(names, route)
	}
	return names
}

// IsAgentRequest reports whether the request claims to come from the installation agent; it is then
// authenticated only as that.
func IsAgentRequest(r *httpapp.Request) bool {
	_, ok := r.HeaderValue(gateway.AgentTokenHeader)
	return ok
}

type agentKey struct{}

type agentResult struct {
	user *jsjson.Object
	err  error
}

// Actor is the request's user. An agent request carries exactly one credential, the agent's ID token: one that
// also sends a session cookie or a bearer token is refused, so an agent request never runs as a person and a
// browser session never runs with the agent's authority. The agent's token is verified once per request.
func (a *Access) Actor(r *httpapp.Request) (*jsjson.Object, error) {
	if IsAgentRequest(r) {
		result := r.Memo(agentKey{}, func() any {
			token, _ := r.HeaderValue(gateway.AgentTokenHeader)
			_, bearer := r.HeaderValue("authorization")
			_, session := r.Cookie(SessionCookie)
			identity := a.options.Identity
			if identity == nil || !identity.AgentEnabled() || bearer || session {
				return agentResult{err: domain.NewError(domain.Unauthenticated)}
			}
			user, err := identity.AgentUser(r.Context(), token)
			return agentResult{user, err}
		}).(agentResult)
		return result.user, result.err
	}
	token := ""
	if authorization, _ := r.HeaderValue("authorization"); strings.HasPrefix(authorization, "Bearer ") {
		token = authorization[len("Bearer "):]
	} else if cookie, ok := r.Cookie(SessionCookie); ok {
		token = cookie
	}
	raw, err := a.options.Store.Authenticate(r.Context(), token, a.options.Now())
	if err != nil {
		return nil, domain.Safe(err)
	}
	if raw == nil {
		return nil, domain.NewError(domain.Unauthenticated)
	}
	value, err := jsjson.ParseBytes(raw)
	user, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	if agent, _ := user.Get("agent"); jsjson.Truthy(agent) {
		return nil, domain.NewError(domain.Unauthenticated)
	}
	return user, nil
}

// AgentScope refuses an authenticated installation-agent request outside its allowlist with forbidden before
// the route runs, so a refused request changes nothing. It is the application's pre-handler hook.
func (a *Access) AgentScope(r *httpapp.Request) error {
	if !IsAgentRequest(r) {
		return nil
	}
	user, err := a.Actor(r)
	if err != nil {
		return err
	}
	route := r.Route()
	if agent, _ := user.Get("agent"); agent != true || route == "" {
		return domain.NewError(domain.Forbidden)
	}
	if r.Method == "GET" || r.Method == "HEAD" {
		if !a.reads[route] {
			return domain.NewError(domain.Forbidden)
		}
		return nil
	}
	check := a.writes[r.Method+" "+route]
	if check == nil {
		return domain.NewError(domain.Forbidden)
	}
	allowed, err := check(r, user)
	if err != nil {
		return err
	}
	if !allowed {
		return domain.NewError(domain.Forbidden)
	}
	return nil
}
