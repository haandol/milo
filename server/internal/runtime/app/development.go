package app

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"sync"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/task"
)

// DevelopmentMode is the only mode a DevelopmentHost accepts: the explicit development assembly.
const DevelopmentMode = "development"

// DevelopmentOptions configure a DevelopmentHost.
type DevelopmentOptions struct {
	// Mode must be DevelopmentMode.
	Mode string
	// Revision is the built image's source revision.
	Revision string
	// Model is the configured model; empty is not ready.
	Model string
	// ObjectStore is the one plain-HTTP object store origin and bucket the sessions' grants may name.
	ObjectStore objects.DevelopmentObjectStore
	// StateRoot holds each session's journal and the tasks' work.
	StateRoot string
	// ModelCatalog is the model's Codex catalog on the host, for the default task; empty is none.
	ModelCatalog string
	// LoadModelKey reads the Responses endpoint's key; unused when ModelBackend is set.
	LoadModelKey func(ctx context.Context) (string, error)
	// ModelBackend makes each session's model backend in place of the key endpoint, such as Bedrock as in
	// production.
	ModelBackend func() (gateway.Backend, error)
	// CreateTask makes each session's task; nil runs rounds in the image's worker process.
	CreateTask func() task.Task
	// Worker is the runtime worker's executable and its arguments, for the default task.
	Worker []string
	// ModelEndpoint is the Responses endpoint; empty is the provider's own.
	ModelEndpoint string
	// AllowLocalTestURLs lets the model endpoint be a loopback URL.
	AllowLocalTestURLs bool
}

// DevelopmentHost hosts isolated AgentCore-compatible sessions behind one listener, for Compose. Each session's
// runtime keeps exactly one job and its own restart fence in its own journal; canonical scheduling stays with
// the caller. AgentCore gives a session its caller stopped a fresh compute for its next job, such as the next
// build round of a request; here, where a stop reaches no one, the next job's start replaces a finished
// runtime. Model processes still receive only their own native namespace. It is safe for concurrent use.
type DevelopmentHost struct {
	options  DevelopmentOptions
	mu       sync.Mutex
	sessions map[string]*Runtime
	closing  bool
}

// NewDevelopmentHost returns the host. Any mode other than DevelopmentMode, or an object store origin that is
// not exactly a plain-HTTP origin without credentials, is invalid input.
func NewDevelopmentHost(options DevelopmentOptions) (*DevelopmentHost, error) {
	if options.Mode != DevelopmentMode {
		return nil, fail(contract.InvalidInput)
	}
	origin, err := gateway.ParseAbsolute(options.ObjectStore.Origin)
	if err != nil || origin.Scheme != "http" || gateway.Origin(origin) != options.ObjectStore.Origin || gateway.HasCredentials(origin) {
		return nil, fail(contract.InvalidInput)
	}
	return &DevelopmentHost{options: options, sessions: map[string]*Runtime{}}, nil
}

// Invoke runs the control in the session's own runtime, made on its first control. A start of another job than
// the finished one the runtime holds runs in a fresh runtime of the session.
func (h *DevelopmentHost) Invoke(control contract.RuntimeControl, sessionID string) (Answer, error) {
	runtime, err := h.runtime(sessionID, nil)
	if err != nil {
		return nil, err
	}
	answer, err := runtime.Invoke(control, sessionID)
	if codeOf(err, "") != contract.Conflict || control.Operation != contract.PurpleStart || !runtime.finishedOther(*control.WorkID) {
		return answer, err
	}
	if runtime, err = h.runtime(sessionID, runtime); err != nil {
		return nil, err
	}
	return runtime.Invoke(control, sessionID)
}

// runtime is the session's runtime, made when it has none or still has the finished one to replace.
func (h *DevelopmentHost) runtime(sessionID string, finished *Runtime) (*Runtime, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closing {
		return nil, fail(contract.RuntimeErrorNotReady)
	}
	if !sessionPattern.MatchString(sessionID) {
		return nil, fail(contract.InvalidInput)
	}
	current := h.sessions[sessionID]
	if current != nil && current != finished {
		return current, nil
	}
	if current != nil {
		current.Close()
		if err := os.Remove(h.journal(sessionID)); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return nil, fail(contract.RuntimeErrorNotReady)
		}
		delete(h.sessions, sessionID)
	}
	made, err := h.session(sessionID)
	if err != nil {
		return nil, err
	}
	h.sessions[sessionID] = made
	return made, nil
}

// journal is the session's journal file.
func (h *DevelopmentHost) journal(sessionID string) string {
	name := sha256.Sum256([]byte(sessionID))
	return filepath.Join(h.options.StateRoot, "sessions", hex.EncodeToString(name[:])+".json")
}

func (h *DevelopmentHost) session(sessionID string) (*Runtime, error) {
	o := h.options
	var backend gateway.Backend
	if o.ModelBackend != nil {
		made, err := o.ModelBackend()
		if err != nil {
			return nil, err
		}
		backend = made
	} else {
		load := o.LoadModelKey
		if load == nil {
			load = func(context.Context) (string, error) { return "", fail(contract.RuntimeErrorNotReady) }
		}
		backend = gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
			Model: o.Model, LoadKey: load, Endpoint: o.ModelEndpoint, AllowLocalTestURLs: o.AllowLocalTestURLs,
		})
	}
	var work task.Task
	if o.CreateTask != nil {
		work = o.CreateTask()
	} else {
		work = task.New(task.Options{
			Model:  o.Model,
			Worker: o.Worker,
			Sandbox: sandbox.Options{
				CodexExecutable:    CodexExecutable,
				ADRWriterPath:      ADRWriterPath,
				OntologyWriterPath: OntologyWriterPath,
				WorkRoot:           filepath.Join(o.StateRoot, "tasks"),
				ModelCatalog:       o.ModelCatalog,
			},
		})
	}
	store := o.ObjectStore
	return New(Options{
		Revision:     o.Revision,
		Model:        o.Model,
		Task:         work,
		Grants:       objects.Options{DevelopmentObjectStore: &store},
		ModelBackend: backend,
		StateFile:    h.journal(sessionID),
	})
}

// Ping answers HealthyBusy while any session is busy.
func (h *DevelopmentHost) Ping() Ping {
	h.mu.Lock()
	runtimes := make([]*Runtime, 0, len(h.sessions))
	for _, runtime := range h.sessions {
		runtimes = append(runtimes, runtime)
	}
	h.mu.Unlock()
	status := Healthy
	for _, runtime := range runtimes {
		if runtime.Ping().Status == HealthyBusy {
			status = HealthyBusy
			break
		}
	}
	return Ping{Status: status, TimeOfLastUpdate: time.Now().Unix()}
}

// Close refuses new controls and closes every session's runtime together.
func (h *DevelopmentHost) Close() {
	h.mu.Lock()
	h.closing = true
	runtimes := make([]*Runtime, 0, len(h.sessions))
	for _, runtime := range h.sessions {
		runtimes = append(runtimes, runtime)
	}
	h.mu.Unlock()
	var wg sync.WaitGroup
	for _, runtime := range runtimes {
		wg.Go(runtime.Close)
	}
	wg.Wait()
}
