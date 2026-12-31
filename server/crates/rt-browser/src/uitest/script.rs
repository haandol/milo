//! The bash script one side runs in its isolation.

use rt_sandbox::shell_word;

use super::{Launch, SideReason};

/// How long the script waits for the application to end once asked before it kills it.
const STOP_SECONDS: u32 = 3;

/// The tail of the seed's output the script prints; the side's log keeps less of it once the account values are replaced.
pub(super) const SEED_LOG_BYTES: usize = 8000;

/// How the script starts headless Chromium: the DevTools protocol on the descriptors 3 and 4 and a fixed window, with
/// nothing it would fetch for itself.
const BROWSER_ARGUMENTS: &str = "--headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage \
    --hide-scrollbars --no-first-run --no-default-browser-check --disable-extensions \
    --disable-background-networking --remote-debugging-pipe --user-data-dir=/tmp/task/chromium \
    --window-size=1280,800 about:blank";

/// The exit codes that name why a side never reached its browser; any other one is the browser's own end.
const NOT_READY: i32 = 64;
const SEED_FAILED: i32 = 65;
const SEED_TIMED_OUT: i32 = 66;

/// Why the script ended before it started the browser; None when it did start it.
pub(super) fn ended_early(code: i32) -> Option<SideReason> {
    match code {
        NOT_READY => Some(SideReason::NotReady),
        SEED_FAILED => Some(SideReason::SeedFailed),
        SEED_TIMED_OUT => Some(SideReason::SeedTimedOut),
        _ => None,
    }
}

fn shell_words(words: &[String]) -> String {
    words.iter().map(|word| shell_word(word)).collect::<Vec<_>>().join(" ")
}

/// The script one UI test side runs in its isolation, given the accounts' JSON on its input. It starts the application
/// with the descriptors 3 and 4 closed and without the accounts, waits for its port for the ready seconds (exit 64 when
/// it never answers), runs the seed with the accounts in `MILO_UI_ACCOUNTS` and its own time limit (exit 65 when it
/// fails, 66 when it times out), prints the tail of the seed's output once the seed ended, whatever it left running, and
/// then starts headless Chromium on the descriptors. The script closes its own copies of the descriptors once Chromium
/// holds them, and stops the application and exits 0 when Chromium ends. Every argument is quoted as one shell word, and
/// no account value is in the script.
pub fn script(launch: &Launch) -> String {
    let Launch { port, ready_seconds, seed_seconds, .. } = launch;
    let mut lines = vec![
        "set -u".to_owned(),
        "accounts=$(cat)".to_owned(),
        format!("{} </dev/null >/dev/null 2>&1 3<&- 4<&- &", shell_words(&launch.command)),
        "app=$!".to_owned(),
        // An application that ignores the request to end is killed, so the script ends with its own reason rather than
        // the runner's time limit.
        format!(
            r#"stop() {{ kill "$app" 2>/dev/null; for attempt in $(seq 1 {}); do kill -0 "$app" 2>/dev/null || break; sleep 0.1; done; kill -KILL "$app" 2>/dev/null; wait "$app" 2>/dev/null; }}"#,
            STOP_SECONDS * 10
        ),
        "ready=0".to_owned(),
        format!(
            r#"for attempt in $(seq 1 {ready_seconds}); do (exec 9<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null && {{ ready=1; break; }}; kill -0 "$app" 2>/dev/null || break; sleep 1; done"#
        ),
        format!(r#"[ "$ready" = 1 ] || {{ stop; exit {NOT_READY}; }}"#),
    ];
    if !launch.seed.is_empty() {
        lines.extend([
            // The seed's output goes to a file, not a pipe: a process the seed leaves running would hold a pipe open, and
            // the script would wait for it rather than start the browser.
            "seedlog=$(mktemp)".to_owned(),
            format!(
                r#"MILO_UI_ACCOUNTS="$accounts" timeout -k 5 {seed_seconds} {} </dev/null >"$seedlog" 2>&1 3<&- 4<&-"#,
                shell_words(&launch.seed)
            ),
            "seed=$?".to_owned(),
            format!(r#"tail -c {SEED_LOG_BYTES} "$seedlog" 3<&- 4<&-; rm -f "$seedlog""#),
            format!(
                r#"case "$seed" in 0) ;; 124|137) stop; exit {SEED_TIMED_OUT} ;; *) stop; exit {SEED_FAILED} ;; esac"#
            ),
        ]);
    }
    lines.extend([
        "unset accounts".to_owned(),
        format!("{} {BROWSER_ARGUMENTS} </dev/null >/dev/null 2>&1 &", shell_word(&launch.browser)),
        "browser=$!".to_owned(),
        "exec 3<&- 4<&-".to_owned(),
        r#"wait "$browser""#.to_owned(),
        "stop".to_owned(),
        "exit 0".to_owned(),
    ]);
    lines.join("\n")
}
