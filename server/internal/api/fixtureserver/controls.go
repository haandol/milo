package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// answer is a control's answer: its status and JSON body.
type answer struct {
	status int
	body   any
}

func ok(body any) answer { return answer{http.StatusOK, body} }

func refusal(status int, message string) answer {
	return answer{status, map[string]any{"error": message}}
}

// controls arrange and read what a test needs, each a POST under /__fixture/ with the operator's token.
func (f *fixture) controls() http.Handler {
	routes := f.agentControls()
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		respond := func(result answer) {
			w.Header().Set("Content-Type", "application/json; charset=utf-8")
			w.WriteHeader(result.status)
			_ = json.NewEncoder(w).Encode(result.body)
		}
		route := routes[strings.TrimPrefix(r.URL.Path, "/__fixture/")]
		if route == nil || r.Method != http.MethodPost {
			respond(refusal(http.StatusNotFound, "no such fixture control"))
			return
		}
		if r.Header.Get("Authorization") != "Bearer "+adminToken {
			respond(refusal(http.StatusForbidden, "fixture only"))
			return
		}
		input := map[string]json.RawMessage{}
		if r.ContentLength != 0 {
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				respond(refusal(http.StatusBadRequest, "a JSON object is required"))
				return
			}
		}
		f.passing.Lock()
		result, err := route(r.Context(), input)
		f.passing.Unlock()
		if err != nil {
			fmt.Println("fixture control", r.URL.Path, "failed:", err)
			var public *domain.Error
			if errors.As(err, &public) {
				respond(refusal(http.StatusConflict, string(public.Code)))
				return
			}
			respond(refusal(http.StatusInternalServerError, err.Error()))
			return
		}
		respond(result)
	})
}

func field[T any](input map[string]json.RawMessage, key string) (T, bool) {
	var value T
	raw, present := input[key]
	if !present || string(raw) == "null" {
		return value, false
	}
	if json.Unmarshal(raw, &value) != nil {
		return value, false
	}
	return value, true
}

// project is a project record and its typed value.
func (f *fixture) project(ctx context.Context, id string) (*cstore.Project, error) {
	raw, err := f.store.Require(ctx, "projects", id)
	if err != nil {
		return nil, err
	}
	var project cstore.Project
	if err := cstore.Decode("projects", raw, &project); err != nil {
		return nil, err
	}
	return &project, nil
}

// firstPull is the project's first pull request record.
func (f *fixture) firstPull(ctx context.Context, projectID string) (*jsjson.Object, error) {
	pulls, err := f.store.List(ctx, "pulls", &projectID)
	if err != nil || len(pulls) == 0 {
		return nil, err
	}
	return object(pulls[0]), nil
}
