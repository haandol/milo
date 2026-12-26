package runner

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// model runs one one-shot Codex invocation in the workspace with the stage's effort, read-only or not, answering
// with schema.
func (t *task) model(ctx context.Context, root string, ws *workspace.Workspace, effort sandbox.Effort, prompt string, schema any, readOnly bool) (process.Result, error) {
	schemaPath := filepath.Join(root, "schema.json")
	// A schema that is already JSON is written as it is, as the TypeScript runtime writes it.
	data, ok := schema.(json.RawMessage)
	if !ok {
		var err error
		if data, err = json.Marshal(schema); err != nil {
			return process.Result{}, err
		}
	}
	if err := os.WriteFile(schemaPath, data, 0o600); err != nil {
		return process.Result{}, err
	}
	args := []string{"exec", "--ignore-user-config", "--ignore-rules", "--ephemeral", "--json", "--skip-git-repo-check"}
	args = append(args, t.iso.CodexConfiguration(readOnly, t.opts.GatewayURL, t.opts.Model, effort, t.tools)...)
	args = append(args, "-C", sandbox.WorkspaceRoot, "--output-schema", sandbox.SchemaPath, "-")
	timeout, err := t.remaining(ctx)
	if err != nil {
		return process.Result{}, err
	}
	return t.iso.Codex(ctx, ws.Path, args, sandbox.CodexOptions{
		Timeout:    timeout,
		Watch:      t.watch,
		ReadOnly:   readOnly,
		SchemaPath: schemaPath,
		Input:      prompt,
		Tools:      t.tools,
	})
}

// converse runs the modifying Codex of a round: one `codex app-server` thread in the isolation and
// configuration of the one-shot invocation, kept alive across the round's turns and always stopped before
// this returns. The pinned turn limit and response wait apply; afterTurn runs the runner's own checks.
func (t *task) converse(
	ctx context.Context,
	ws *workspace.Workspace,
	work *contract.RuntimeWorkInput,
	prompt string,
	schema any,
	state *round,
	afterTurn func(ctx context.Context, turn codexappserver.Turn) (string, bool, error),
	onUsage func(usage *contract.RuntimeWorkResultUsage),
) (codexappserver.Conversation, error) {
	tools := t.tools
	args := append([]string{"app-server"}, t.iso.CodexConfiguration(false, t.opts.GatewayURL, t.opts.Model, stageEffort(work.Run.Kind), tools)...)
	timeout, err := t.remaining(ctx)
	if err != nil {
		return codexappserver.Conversation{}, err
	}
	state.afterRunDue = true
	// The operational settings pinned at dispatch.
	maxTurns := domain.FactoryTurns.Default
	readTimeout := domain.FactoryReadTimeoutMS.Default
	if execution := work.Run.Execution; execution != nil {
		maxTurns, readTimeout = execution.MaxTurns, execution.ReadTimeoutMS
	}
	conversation, err := codexappserver.Converse(ctx, codexappserver.Options{
		Open: func(ctx context.Context, onStdout func([]byte)) (codexappserver.Session, error) {
			return t.iso.CodexSession(ctx, ws.Path, args, sandbox.SessionOptions{Timeout: timeout, OnStdout: onStdout, Tools: tools})
		},
		Prompt:       prompt,
		OutputSchema: schema,
		MaxTurns:     int(maxTurns),
		Watch:        t.watch,
		ReadTimeout:  time.Duration(readTimeout) * time.Millisecond,
		Deadline:     t.deadlineTime(),
		AfterTurn:    afterTurn,
		OnUsage:      onUsage,
	})
	if err != nil {
		return codexappserver.Conversation{}, err
	}
	if conversation.RateLimits != nil {
		state.rateLimits = conversation.RateLimits
	}
	return conversation, nil
}

// validateOntology checks an ontology candidate with the runner's validator in a read-only isolation; a
// candidate it does not find valid is invalid_input.
func (t *task) validateOntology(ctx context.Context, root string, ws *workspace.Workspace, candidate *contract.Candidate) error {
	if t.opts.OntologyValidator == "" {
		return failure(contract.ToolUnavailable)
	}
	candidatePath := filepath.Join(root, "ontology.json")
	data, err := json.Marshal(candidate)
	if err != nil {
		return err
	}
	if err := os.WriteFile(candidatePath, data, 0o600); err != nil {
		return err
	}
	remaining, err := t.remaining(ctx)
	if err != nil {
		return err
	}
	result, err := t.iso.Command(ctx, ws.Path, []string{t.iso.Node(), ontologyValidatorMount}, sandbox.CommandOptions{
		Timeout:  min(ontologyCheckTimeout, remaining),
		ReadOnly: true,
		Mounts: []sandbox.Mount{
			{Source: candidatePath, Target: ontologyCandidateMount},
			{Source: t.opts.OntologyValidator, Target: ontologyValidatorMount},
		},
	})
	if err != nil {
		return err
	}
	switch {
	case !result.Terminated:
		return failure(contract.RuntimeErrorOutcomeUnknown)
	case result.Aborted:
		return failure(contract.RuntimeErrorCancelled)
	case result.TimedOut:
		return failure(contract.RuntimeErrorBudgetExhausted)
	case !codeIs(result.Code, 0) || result.Overflow:
		return failure(contract.InvalidInput)
	}
	var answer map[string]any
	// Invalid output is a validation failure.
	if json.Unmarshal([]byte(result.Stdout), &answer) != nil || answer["valid"] != true {
		return failure(contract.InvalidInput)
	}
	return nil
}

const (
	ontologyCheckTimeout   = 30 * time.Second
	ontologyCandidateMount = "/run/milo/ontology.json"
	ontologyValidatorMount = "/run/milo/ontology-check.mjs"
)
