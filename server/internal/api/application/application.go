// Package application is the Go API application: the request guards of httpapp, request authentication and the
// authentication routes of access, and every feature's routes over the composed services.
package application

import (
	"errors"

	"github.com/haandol/milo/server/internal/api/access"
	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectsroutes "github.com/haandol/milo/server/internal/api/features/projects/routes"
	reviewroutes "github.com/haandol/milo/server/internal/api/features/review/routes"
	runsroutes "github.com/haandol/milo/server/internal/api/features/runs/routes"
	ticketsroutes "github.com/haandol/milo/server/internal/api/features/tickets/routes"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/api/services"
)

// New is the application of the services: the authentication routes and every feature's routes, the agent's
// allowlist before any of them runs, and the check that an answer to a project's route still goes to a member of
// it. The access clock is the services' clock unless the access options name one.
func New(app httpapp.Options, options access.Options, s *services.Services, serving routes.Options) (*httpapp.App, *access.Access) {
	if options.Now == nil {
		options.Now = s.Ctx.Now
	}
	if app.Message == nil {
		app.Message = Message
	}
	served, a := access.NewApp(app, options)
	h := &routes.HTTP{App: served, Access: a, Services: s, Options: serving}
	served.SetResponseCheck(h.ProjectCheck)
	projectsroutes.Register(h)
	runsroutes.Register(h)
	reviewroutes.Register(h)
	ticketsroutes.Register(h)
	return served, a
}

// Message is the own text of the public failures whose TypeScript DomainError sets its message: a refused
// factory draft with its reasons, a profile referring to extensions, and a definition an improvement batch
// holds. Their text is fixed or names the definition parser's rules, never a draft's values.
func Message(err error) (string, bool) {
	var draft *profilehandler.DraftRejected
	if errors.As(err, &draft) {
		return draft.Error(), true
	}
	var extensions profilehandler.ExtensionsRefused
	if errors.As(err, &extensions) {
		return extensions.Error(), true
	}
	var held factoryloopdomain.BatchDefinitionHeld
	if errors.As(err, &held) {
		return held.Error(), true
	}
	return "", false
}
