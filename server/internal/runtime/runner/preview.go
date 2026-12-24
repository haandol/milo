package runner

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// PreviewOutput is where a preview's captures appear inside its isolation.
const PreviewOutput = "/run/milo/screens"

// previewReadySeconds is how long a preview has for its port unless the profile names a time.
const previewReadySeconds = 30

var pngSignature = []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'}

// shellWord single-quotes one shell word.
func shellWord(value string) string { return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'" }

// PreviewScript is the script that starts a preview, waits up to ready seconds for its port, captures each
// route with headless Chromium into output, and stops the preview. Every argument is quoted as one shell word.
func PreviewScript(command []string, port int64, routes []string, ready int64, output string) string {
	captures := make([]string, len(routes))
	for i, route := range routes {
		captures[i] = fmt.Sprintf("chromium --headless=new --no-sandbox --disable-gpu --hide-scrollbars --window-size=1280,800 --virtual-time-budget=5000 --screenshot=%s/%d.png %s >/dev/null 2>&1 || true",
			output, i, shellWord(fmt.Sprintf("http://127.0.0.1:%d%s", port, route)))
	}
	words := make([]string, len(command))
	for i, word := range command {
		words[i] = shellWord(word)
	}
	return strings.Join([]string{
		"set -u",
		strings.Join(words, " ") + " >/dev/null 2>&1 &",
		"preview=$!",
		fmt.Sprintf("for attempt in $(seq 1 %d); do (exec 3<>/dev/tcp/127.0.0.1/%d) 2>/dev/null && break; sleep 1; done", ready, port),
		strings.Join(captures, "\n"),
		`kill "$preview" 2>/dev/null; wait "$preview" 2>/dev/null`,
		"exit 0",
	}, "\n")
}

// captureScreens starts the declared preview command in the same isolation as registered checks (no network,
// no secrets), once on a copy of the base and once on a copy of the candidate, and captures each declared route
// with headless Chromium inside that isolation. Each side gets a bounded time. A failed capture is recorded as
// such; nil means the profile declares no preview.
func (t *task) captureScreens(ctx context.Context, root string, work *contract.RuntimeWorkInput, changes []contract.Change) ([]contract.RuntimeWorkResultScreen, error) {
	factory := work.Run.Profile.Factory
	if factory == nil || factory.Preview == nil {
		return nil, nil
	}
	preview := factory.Preview
	captures := []contract.RuntimeWorkResultScreen{}
	for _, side := range []contract.RuntimeWorkScreenSide{contract.Base, contract.RuntimeWorkScreenSideCandidate} {
		failed := func(reason string) contract.RuntimeWorkResultScreen {
			return contract.RuntimeWorkResultScreen{Side: side, Status: contract.RuntimeWorkScreenStatusFailed, Reason: pointer(reason)}
		}
		err := func() error {
			sideRoot := filepath.Join(root, "preview-"+string(side))
			if err := os.Mkdir(sideRoot, 0o700); err != nil {
				return err
			}
			sideChanges := changes
			if side == contract.Base {
				sideChanges = nil
			}
			prepared, err := workspace.Prepare(ctx, sideRoot, work.Snapshot, sideChanges)
			if err != nil {
				return err
			}
			output := filepath.Join(sideRoot, "screens")
			if err := os.Mkdir(output, 0o700); err != nil {
				return err
			}
			ready := int64(previewReadySeconds)
			if preview.ReadySeconds != nil {
				ready = *preview.ReadySeconds
			}
			remaining, err := t.remaining(ctx)
			if err != nil {
				return err
			}
			budget := min(remaining, time.Duration(ready+int64(len(preview.Routes))*20+10)*time.Second)
			result, err := t.iso.Command(ctx, prepared.Path,
				[]string{"bash", "-c", PreviewScript(preview.Command, preview.Port, preview.Routes, ready, PreviewOutput)},
				sandbox.CommandOptions{
					Timeout:  budget,
					Loopback: true,
					Mounts:   []sandbox.Mount{{Source: output, Target: PreviewOutput, Writable: true}},
					Tools:    t.tools,
				})
			if err != nil {
				return err
			}
			if !result.Terminated {
				return failure(contract.RuntimeErrorOutcomeUnknown)
			}
			for i, route := range preview.Routes {
				data, err := os.ReadFile(filepath.Join(output, fmt.Sprintf("%d.png", i)))
				switch {
				case err != nil || len(data) == 0 || !bytes.HasPrefix(data, pngSignature):
					capture := failed("The route could not be captured.")
					capture.Route = route
					captures = append(captures, capture)
				case len(data) > contract.PreviewMaxBytes:
					capture := failed("The capture exceeded the size limit.")
					capture.Route = route
					captures = append(captures, capture)
				default:
					sum := sha256.Sum256(data)
					captures = append(captures, contract.RuntimeWorkResultScreen{
						Route: route, Side: side, Status: contract.RuntimeWorkScreenStatusCaptured,
						PNG:    pointer(base64.StdEncoding.EncodeToString(data)),
						Digest: pointer(hex.EncodeToString(sum[:])),
					})
				}
			}
			return nil
		}()
		if err != nil {
			if codeOf(err) == contract.RuntimeErrorOutcomeUnknown || ctx.Err() != nil {
				return nil, err
			}
			for _, route := range preview.Routes {
				capture := failed("The preview did not start within its time.")
				capture.Route = route
				captures = append(captures, capture)
			}
		}
	}
	return captures, nil
}
