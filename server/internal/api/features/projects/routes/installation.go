package projectsroutes

import (
	"errors"

	"github.com/haandol/milo/server/internal/api/httpapp"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/jsjson"
)

// registerInstallation serves the installation's settings to any signed-in user and the installation agent's
// enablement to operators. The settings' tool status is the readiness the runtime's probes last recorded, so
// reading it starts no runtime session and calls no model.
func registerInstallation(h *routes.HTTP) {
	h.Handle("GET", "/api/settings", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		if _, err := h.Actor(r); err != nil {
			return nil, err
		}
		c := h.Ctx()
		origins := make([]any, len(c.Origins))
		for i, origin := range c.Origins {
			origins[i] = origin
		}
		tools, checkedAt, err := recordedTools(r, c.Runner)
		if err != nil {
			return nil, err
		}
		return jsjson.Obj("origins", origins, "tools", tools, "toolsCheckedAt", checkedAt), nil
	})
	h.Handle("PUT", "/api/users/:id/enabled", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		operator, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		user, err := h.Services.Projects.AgentEnabled(r.Context(), operator, r.Param("id"), body)
		if err != nil {
			return nil, err
		}
		return jsjson.Obj("user", user), nil
	})
}

// recordedTools is the tool status the settings answer and when it was checked: the readiness last recorded for
// the runtime's current image, in the runtime probe's key order; null tools and time when none was recorded for
// it (or the runner records none). Without a runner nothing is ready, and nothing was checked.
func recordedTools(r *httpapp.Request, runner runtimeplatform.Runner) (any, any, error) {
	if runner == nil {
		return jsjson.Obj("runtime", false, "codex", nil, "adrWriter", nil, "ontologyWriter", nil, "modelConfigured", false), nil, nil
	}
	records, ok := runner.(runtimeplatform.ReadinessRecords)
	if !ok {
		return nil, nil, nil
	}
	checked, err := records.RecordedReadiness(r.Context())
	if errors.Is(err, errors.ErrUnsupported) || (err == nil && checked == nil) {
		return nil, nil, nil
	}
	if err != nil {
		return nil, nil, err
	}
	text := func(value *string) any {
		if value == nil {
			return nil
		}
		return *value
	}
	readiness := checked.Readiness
	return jsjson.Obj("runtime", readiness.Runtime, "codex", text(readiness.Codex), "adrWriter", text(readiness.AdrWriter),
		"ontologyWriter", text(readiness.OntologyWriter), "modelConfigured", readiness.ModelConfigured), checked.ObservedAt, nil
}
