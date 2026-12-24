package access

import (
	"context"
	"math"

	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/contract/httpauth"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const localSessionMs = 12 * 60 * 60 * 1000

func fail(code domain.Code) error { return domain.NewError(code) }

// input checks a request's input, as JSON.parse reads it, against its document of the authentication contract
// (contracts/http/auth): an input the document refuses is invalid_input, as the TypeScript route answers.
func input(document string, value any) error {
	if _, undefined := value.(jsjson.Undefined); undefined {
		return fail(domain.InvalidInput)
	}
	raw, err := jsjson.Stringify(value)
	if err != nil {
		return err
	}
	if httpauth.Validate(document, raw) != nil {
		return fail(domain.InvalidInput)
	}
	return nil
}

// Register serves the health check, the sign-in configuration, the browser login and its callback, the
// session (sign-in with a local token, the current user, sign-out) and the installation's users.
func Register(app *httpapp.App, a *Access) {
	identity := a.options.Identity
	app.Handle("GET", "/health", func(*httpapp.Request, *httpapp.Response) (any, error) {
		return jsjson.Obj("ready", true), nil
	})
	app.Handle("GET", "/api/auth/config", func(*httpapp.Request, *httpapp.Response) (any, error) {
		mode := "local"
		if identity != nil {
			mode = "cognito"
		}
		return jsjson.Obj("mode", mode), nil
	})
	app.Handle("GET", "/api/auth/login", func(r *httpapp.Request, w *httpapp.Response) (any, error) {
		if identity == nil {
			return nil, fail(domain.NotReady)
		}
		login, err := identity.Begin(r.Context())
		if err != nil {
			return nil, err
		}
		w.SetCookie(auth.StateCookie, login.State, auth.StateCookieOptions())
		w.Redirect(login.URL)
		return nil, nil
	})
	app.Handle("GET", "/api/auth/callback", func(r *httpapp.Request, w *httpapp.Response) (any, error) {
		if identity == nil {
			return nil, fail(domain.NotReady)
		}
		if err := input("authCallbackQuery", r.QueryValue()); err != nil {
			return nil, err
		}
		code, _ := r.Query("code")
		state, _ := r.Query("state")
		// The state cookie is cleared whatever the outcome.
		defer w.ClearCookie(auth.StateCookie, httpapp.CookieOptions{Path: "/api/auth"})
		cookieState, _ := r.Cookie(auth.StateCookie)
		session, err := identity.Complete(r.Context(), code, state, cookieState)
		if err != nil {
			return nil, err
		}
		age := int64(math.Max(0, math.Floor(float64(session.ExpiresAt-a.options.Now())/1000)))
		w.SetCookie(SessionCookie, session.Token, httpapp.CookieOptions{
			HTTPOnly: true, Secure: true, SameSite: "strict", Path: "/", MaxAge: &age,
		})
		target := a.options.PublicURL
		if target == "" {
			target = "/"
		}
		w.Redirect(target)
		return nil, nil
	})
	app.Handle("POST", "/api/session", func(r *httpapp.Request, w *httpapp.Response) (any, error) {
		if a.options.LocalLoginDisabled || identity != nil {
			return nil, fail(domain.Forbidden)
		}
		value, err := r.JSONBody()
		if err != nil {
			return nil, err
		}
		if err := input("sessionRequest", value); err != nil {
			return nil, err
		}
		token, _ := value.(*jsjson.Object).String("token")
		raw, err := a.options.Store.Authenticate(r.Context(), token, a.options.Now())
		if err != nil {
			return nil, err
		}
		if raw == nil {
			return nil, fail(domain.Unauthenticated)
		}
		user, err := jsjson.ParseBytes(raw)
		if err != nil {
			return nil, err
		}
		userID, _ := user.(*jsjson.Object).String("id")
		session, err := auth.NewToken()
		if err != nil {
			return nil, err
		}
		expiresAt := a.options.Now() + localSessionMs
		if err := a.options.Store.Atomic(r.Context(), func(ctx context.Context) error {
			return a.options.Store.AddToken(ctx, session, userID, &expiresAt)
		}); err != nil {
			return nil, err
		}
		age := int64(localSessionMs / 1000)
		w.SetCookie(SessionCookie, session, httpapp.CookieOptions{
			HTTPOnly: true, SameSite: "strict", Secure: a.options.SecureCookies, Path: "/", MaxAge: &age,
		})
		return jsjson.Obj("user", user), nil
	})
	app.Handle("GET", "/api/session", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		user, err := a.Actor(r)
		if err != nil {
			return nil, err
		}
		return jsjson.Obj("user", user), nil
	})
	app.Handle("DELETE", "/api/session", func(r *httpapp.Request, w *httpapp.Response) (any, error) {
		if token, _ := r.Cookie(SessionCookie); token != "" {
			if err := a.options.Store.RevokeToken(r.Context(), token); err != nil {
				return nil, err
			}
		}
		w.ClearCookie(SessionCookie, httpapp.CookieOptions{Path: "/"})
		return jsjson.Obj("ok", true), nil
	})
	app.Handle("GET", "/api/users", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		user, err := a.Actor(r)
		if err != nil {
			return nil, err
		}
		if operator, _ := user.Get("operator"); !jsjson.Truthy(operator) {
			return nil, fail(domain.Forbidden)
		}
		project := auth.Installation
		raws, err := a.options.Store.List(r.Context(), "users", &project)
		if err != nil {
			return nil, err
		}
		users := make([]any, len(raws))
		for i, raw := range raws {
			users[i] = raw
		}
		return jsjson.Obj("users", users), nil
	})
}

// NewApp is the API application of the routes served in Go: the access hook before every handler and the
// authentication routes.
func NewApp(app httpapp.Options, options Options) (*httpapp.App, *Access) {
	served := httpapp.New(app)
	a := New(options)
	served.SetPreHandler(a.AgentScope)
	Register(served, a)
	return served, a
}
