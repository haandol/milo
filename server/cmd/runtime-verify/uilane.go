package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/uitest"
)

// descriptorPing is what the gate sends through the command's descriptor 3 and reads back on its descriptor 4.
const descriptorPing = "milo-descriptor-ping"

// descriptorScript lists the descriptors the command sees inside the isolation on standard output, then copies
// descriptor 3 to descriptor 4.
const descriptorScript = `ls -1 /proc/self/fd | tr '\n' ' '; cat <&3 >&4`

// passDescriptors runs one command in the isolation, as a UI test side does, with two pipes as its descriptors
// 3 and 4, and proves both reach the command through unshare and bwrap: the command lists them and copies what
// the gate writes on the one to the other. It returns the descriptors the command saw.
func passDescriptors(ctx context.Context, isolation uitest.Commander, root string) string {
	workspace := filepath.Join(root, "tasks", "descriptors", "workspace")
	must(os.MkdirAll(workspace, 0o700))
	commandRead, commandWrite, err := os.Pipe()
	must(err)
	replyRead, replyWrite, err := os.Pipe()
	if err != nil {
		_ = commandRead.Close()
		_ = commandWrite.Close()
		panic(err)
	}
	defer commandWrite.Close()
	defer replyRead.Close()
	type ended struct {
		result process.Result
		err    error
	}
	done := make(chan ended, 1)
	go func() {
		// Command closes the gate's copies of the command's ends on every path.
		result, err := isolation.Command(ctx, workspace, []string{"bash", "-c", descriptorScript}, sandbox.CommandOptions{
			Timeout:    30 * time.Second,
			ExtraFiles: []*os.File{commandRead, replyWrite},
		})
		done <- ended{result, err}
	}()
	_, err = io.WriteString(commandWrite, descriptorPing)
	must(err)
	must(commandWrite.Close())
	must(replyRead.SetReadDeadline(time.Now().Add(30 * time.Second)))
	reply, readErr := io.ReadAll(io.LimitReader(replyRead, 1024))
	outcome := <-done
	must(outcome.err)
	ensure(outcome.result.Terminated, "The descriptor command must terminate.")
	ensure(exitedZero(outcome.result), "The descriptor command must copy descriptor 3 to descriptor 4.")
	must(readErr)
	ensure(string(reply) == descriptorPing, "Descriptor 4 must carry back what descriptor 3 received.")
	seen := strings.Fields(outcome.result.Stdout)
	ensure(slices.Contains(seen, "3") && slices.Contains(seen, "4"), "Descriptors 3 and 4 must reach the command inside the isolation.")
	return strings.Join(seen, " ")
}

// uiRound runs the evaluation with the UI test lane on, from the runner directly (the control service still
// withholds the lane from the runtime outside the local full stack), and checks what the lane must and must never do: both sides prepare with
// `afterCreate` alone, the seed gets the account once the app answers and the app never does, the declared
// sign-in comes before the test's steps, the base fails the step only the candidate passes and is captured, no
// account value is in the result, and the probes, receipts, verdict and model calls are those of an evaluation
// without the lane. It returns what the gate reports of the lane.
func uiRound(ctx context.Context, perform func(context.Context, map[string]any) *contract.RuntimeWorkResult, p *provider, evaluation map[string]any, node string) object {
	before := map[string]int{}
	for _, job := range []string{"plan", "probes", "judge"} {
		before[job], _ = p.count(job)
	}
	result := perform(ctx, uiInput(evaluation, node))
	ensure(result.Interrupted == nil, "The UI lane's evaluation must not be interrupted.")
	assessment := result.BusinessAssessment
	ensure(assessment != nil && len(assessment.Probes) == 1, "The UI lane's evaluation must write one probe.")
	ensure(slices.Equal(receiptStatuses(assessment.Receipts), []string{"failed/passed"}),
		"The UI lane's probe must fail at the base and pass on the candidate.")
	ensure(assessment.Verdict == nil, "Proving receipts need no verdict with the UI lane either.")
	// One probe writer ran its command and answered, as the evaluation without the lane did; nothing else.
	ensure(counted(p, "uiprobes", 2), "The UI lane's probe writer must make the calls of a probe writer without it.")
	for job, n := range before {
		ensure(counted(p, job, n), "The UI lane must not run another %s.", job)
	}
	ensure(result.UIReport != nil, "The UI lane must report.")
	text := string(encode(result))
	ensure(!strings.Contains(text, uiUsername) && !strings.Contains(text, uiPassword), "No account value may leave the runner.")
	report := tree(result.UIReport).(map[string]any)
	ensure(report["status"] == "ran", "The UI lane must run both sides.")
	ensure(report["planRevision"] == float64(1), "The UI report must name the plan revision.")
	ensure(len(report["refused"].([]any)) == 0, "The written UI test must be accepted.")
	tests := report["tests"].([]any)
	ensure(len(tests) == 1 && string(encode(tests[0])) == string(encode(tree(uiTest))), "The report must carry the written UI test.")
	placeholder := domain.AccountPlaceholder(uiAccount, "password")
	browser := ""
	for _, name := range []string{"base", "candidate"} {
		side := at(report, "sides", name)
		// The reason is the contract's own word for why a side stopped, never process output.
		ensure(side["ran"] == true && side["reason"] == nil,
			"The %s side must run; its app started only prepared and without the accounts (reason: %v).", name, side["reason"])
		preparation, _ := side["preparation"].(map[string]any)
		ensure(preparation != nil && preparation["status"] == "passed", "The %s side's afterCreate must pass.", name)
		// The seed echoed the password; the log names it by its placeholder.
		ensure(strings.Contains(side["log"].(string), placeholder), "The %s side's seed log must name the password by its placeholder.", name)
		version, _ := side["browser"].(string)
		ensure(version != "", "The %s side must name its browser.", name)
		browser = version
	}
	results := report["results"].([]any)
	ensure(len(results) == 1, "The report must have one result.")
	outcome := results[0].(map[string]any)
	candidate, base := outcome["candidate"].(map[string]any), outcome["base"].(map[string]any)
	loginSteps := int(contract.UILoginStepsMax)
	candidateSteps := candidate["steps"].([]any)
	ensure(candidate["status"] == "passed" && len(candidateSteps) == loginSteps+4, "The candidate must pass the sign-in and every step.")
	for i, raw := range candidateSteps {
		step := raw.(map[string]any)
		phase := "test"
		if i < loginSteps {
			phase = "login"
		}
		ensure(step["phase"] == phase && step["status"] == "passed", "The candidate's step %d must pass in its phase.", i)
	}
	baseSteps := base["steps"].([]any)
	ensure(base["status"] == "failed" && len(baseSteps) == loginSteps+4, "The base must fail the test after its sign-in.")
	for i, raw := range baseSteps {
		step := raw.(map[string]any)
		switch {
		case i < loginSteps+2:
			ensure(step["status"] == "passed", "The base's step %d must pass.", i)
		case i == loginSteps+2:
			// Only the candidate shows "New order"; the failure is captured.
			screen, _ := step["screen"].(map[string]any)
			ensure(step["status"] == "failed" && step["failure"] == "not_found", "The base must not find New order.")
			ensure(screen != nil && screen["status"] == "captured" && screen["digest"] != nil, "The base's failure must be captured.")
		default:
			ensure(step["status"] == "skipped", "The base's steps after its failure must be skipped.")
		}
	}
	shot, _ := candidateSteps[len(candidateSteps)-1].(map[string]any)["screen"].(map[string]any)
	ensure(shot != nil && shot["status"] == "captured", "The candidate's screenshot must be captured.")
	screens := report["screens"].([]any)
	ensure(len(screens) >= 2, "The report must carry the base's failure and the candidate's screenshot.")
	signature := []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'}
	for _, raw := range screens {
		screen := raw.(map[string]any)
		png, err := base64.StdEncoding.DecodeString(screen["png"].(string))
		ensure(err == nil && bytes.HasPrefix(png, signature) && len(png) <= contract.PreviewMaxBytes, "Every carried capture must be a bounded PNG.")
		sum := sha256.Sum256(png)
		ensure(screen["digest"] == hex.EncodeToString(sum[:]), "Every carried capture must have its digest.")
	}
	return obj(
		"status", "passed",
		"browser", browser,
		"screens", len(screens),
		"steps", "the declared sign-in then the test's steps on both sides; New order not_found on the base and captured",
		"accounts", "seed got MILO_UI_ACCOUNTS once the app answered; the app never did; no account value in the result",
	)
}
