package uitest

import (
	"fmt"
	"strings"
)

// The exit codes of Script that name why a side never reached its browser; anything else, 0 included, is the
// browser's own end.
const (
	exitNotReady     = 64
	exitSeedFailed   = 65
	exitSeedTimedOut = 66
)

// stopSeconds is how long the script waits for the application to end once asked before it kills it.
const stopSeconds = 3

// seedLogBytes is the tail of the seed's output the script keeps; the side's log keeps less of it once the
// account values are replaced (see sideLog).
const seedLogBytes = 8000

// BrowserExecutable is the headless Chromium a side starts unless its launch names another: the browser itself,
// not Debian's /usr/bin/chromium launcher, which reads /etc/chromium.d, a directory the isolation does not show,
// and so ends before the browser starts.
const BrowserExecutable = "/usr/lib/chromium/chromium"

// browserArguments are how the script starts headless Chromium: the DevTools protocol on descriptors 3 and 4
// and a fixed window, with nothing it would fetch for itself.
var browserArguments = []string{
	"--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--hide-scrollbars",
	"--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-background-networking",
	"--remote-debugging-pipe", "--user-data-dir=/tmp/task/chromium", "--window-size=1280,800", "about:blank",
}

// shellWord single-quotes one shell word.
func shellWord(value string) string { return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'" }

func shellWords(words []string) string {
	quoted := make([]string, len(words))
	for i, word := range words {
		quoted[i] = shellWord(word)
	}
	return strings.Join(quoted, " ")
}

// Script is the bash script one UI test side runs in its isolation, given the accounts JSON on its input. It
// starts the application with the descriptors 3 and 4 closed and without the accounts, waits up to the
// ready seconds for its port (exit 64 when it never answers), runs the seed with the accounts in
// MILO_UI_ACCOUNTS and its own time limit (exit 65 when it fails, 66 when it times out), prints the tail of the
// seed's output once the seed ended, whatever it left running, and then starts
// headless Chromium on the descriptors. The script closes its own copies of the descriptors once Chromium
// holds them, and stops the application and exits 0 when Chromium ends. Every argument is quoted as one shell
// word, and no account value is in the script.
func Script(l Launch) string {
	l = l.normalized()
	lines := []string{
		"set -u",
		"accounts=$(cat)",
		shellWords(l.Command) + " </dev/null >/dev/null 2>&1 3<&- 4<&- &",
		"app=$!",
		// An application that ignores the request to end is killed after stopSeconds, so the script ends with its
		// own reason rather than the runner's time limit.
		fmt.Sprintf(`stop() { kill "$app" 2>/dev/null; for attempt in $(seq 1 %d); do kill -0 "$app" 2>/dev/null || break; sleep 0.1; done; kill -KILL "$app" 2>/dev/null; wait "$app" 2>/dev/null; }`,
			stopSeconds*10),
		"ready=0",
		fmt.Sprintf(`for attempt in $(seq 1 %d); do (exec 9<>/dev/tcp/127.0.0.1/%d) 2>/dev/null && { ready=1; break; }; kill -0 "$app" 2>/dev/null || break; sleep 1; done`,
			l.ReadySeconds, l.Port),
		fmt.Sprintf(`[ "$ready" = 1 ] || { stop; exit %d; }`, exitNotReady),
	}
	if len(l.Seed) > 0 {
		lines = append(lines,
			// The seed's output goes to a file, not a pipe: a process the seed leaves running would hold a pipe
			// open, and the script would wait for it rather than start the browser.
			"seedlog=$(mktemp)",
			fmt.Sprintf(`MILO_UI_ACCOUNTS="$accounts" timeout -k 5 %d %s </dev/null >"$seedlog" 2>&1 3<&- 4<&-`,
				l.SeedSeconds, shellWords(l.Seed)),
			"seed=$?",
			fmt.Sprintf(`tail -c %d "$seedlog" 3<&- 4<&-; rm -f "$seedlog"`, seedLogBytes),
			fmt.Sprintf(`case "$seed" in 0) ;; 124|137) stop; exit %d ;; *) stop; exit %d ;; esac`, exitSeedTimedOut, exitSeedFailed),
		)
	}
	return strings.Join(append(lines,
		"unset accounts",
		shellWord(l.Browser)+" "+strings.Join(browserArguments, " ")+" </dev/null >/dev/null 2>&1 &",
		"browser=$!",
		"exec 3<&- 4<&-",
		`wait "$browser"`,
		"stop",
		"exit 0",
	), "\n")
}
