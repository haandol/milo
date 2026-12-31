//! The declared preview of a finished change: each route captured once on the base and once on the candidate.

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use base::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cruntime::{
    Change, FactorySettingsPreview, PREVIEW_MAX_BYTES, RuntimeError, RuntimeWorkInput,
    RuntimeWorkResultScreen as Screen, RuntimeWorkScreenSide as Side, RuntimeWorkScreenStatus as Status,
};
use ctx::Ctx;
use rt_sandbox::sandbox::{CommandOptions, Mount};
use rt_sandbox::shell_word;
use rt_workspace::prepare;
use rustix::fs::OFlags;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::failure::{failure, is_fatal};
use crate::round::Round;

/// Where a preview's captures appear inside its isolation.
pub const PREVIEW_OUTPUT: &str = "/run/milo/screens";

/// How long a preview has for its port unless the profile names a time.
const READY_SECONDS: i64 = 30;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The script that starts a preview, waits up to `ready` seconds for its port, captures each route with headless
/// Chromium into `output`, and stops the preview. Every argument is quoted as one shell word.
pub fn preview_script(command: &[String], port: i64, routes: &[String], ready: i64, output: &str) -> String {
    let command: Vec<_> = command.iter().map(|word| shell_word(word)).collect();
    let mut lines = vec![
        "set -u".to_owned(),
        format!("{} >/dev/null 2>&1 &", command.join(" ")),
        "preview=$!".to_owned(),
        format!(
            "for attempt in $(seq 1 {ready}); do (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null && break; sleep 1; done"
        ),
    ];
    lines.extend(routes.iter().enumerate().map(|(index, route)| {
        let url = shell_word(&format!("http://127.0.0.1:{port}{route}"));
        format!(
            "chromium --headless=new --no-sandbox --disable-gpu --hide-scrollbars --window-size=1280,800 \
             --virtual-time-budget=5000 --screenshot={output}/{index}.png {url} >/dev/null 2>&1 || true"
        )
    }));
    lines.push(r#"kill "$preview" 2>/dev/null; wait "$preview" 2>/dev/null"#.to_owned());
    lines.push("exit 0".to_owned());
    lines.join("\n")
}

impl Round<'_> {
    /// Starts the declared preview command in the same isolation as registered checks (no network, no secrets), once
    /// on a copy of the base and once on a copy of the candidate, and captures each declared route with headless
    /// Chromium inside that isolation. Each side gets a bounded time. A failed capture is recorded as such; None means
    /// the profile declares no preview.
    pub async fn capture_screens(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        changes: &[Change],
    ) -> Result<Option<Vec<Screen>>> {
        let Some(preview) = work.run.profile.factory.as_ref().and_then(|factory| factory.preview.as_ref()) else {
            return Ok(None);
        };
        let mut screens = Vec::new();
        for (side, name, changes) in
            [(Side::Base, "preview-base", &[][..]), (Side::Candidate, "preview-candidate", changes)]
        {
            let root = self.root.join(name);
            match self.capture_side(ctx, work, preview, side, &root, changes).await {
                Ok(captured) => screens.extend(captured),
                Err(error) if is_fatal(&error) || ctx.is_ended() => return Err(error),
                Err(_) => screens.extend(
                    preview
                        .routes
                        .iter()
                        .map(|route| failed(side, route, "The preview did not start within its time.")),
                ),
            }
        }
        Ok(Some(screens))
    }

    async fn capture_side(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        preview: &FactorySettingsPreview,
        side: Side,
        root: &Path,
        changes: &[Change],
    ) -> Result<Vec<Screen>> {
        create_private(root).await?;
        let workspace = prepare(ctx, root, &work.snapshot, changes).await?;
        let output = root.join("screens");
        create_private(&output).await?;
        let ready = preview.ready_seconds.unwrap_or(READY_SECONDS);
        let most = Duration::from_secs(ready.unsigned_abs() + 20 * preview.routes.len() as u64 + 10);
        let script = preview_script(&preview.command, preview.port, &preview.routes, ready, PREVIEW_OUTPUT);
        let options = CommandOptions {
            timeout: self.remaining(ctx)?.min(most),
            loopback: true,
            mounts: vec![Mount::writable(&output, PREVIEW_OUTPUT)],
            tools: self.tools.clone(),
            ..CommandOptions::default()
        };
        let command = ["bash".to_owned(), "-c".to_owned(), script];
        let result = self.options.isolation.command(ctx, &workspace.path, &command, options).await?;
        if !result.terminated {
            return Err(failure(RuntimeError::OutcomeUnknown));
        }
        let mut screens = Vec::with_capacity(preview.routes.len());
        for (index, route) in preview.routes.iter().enumerate() {
            screens.push(read_capture(&output.join(format!("{index}.png")), side, route).await);
        }
        Ok(screens)
    }
}

async fn create_private(path: &Path) -> Result<()> {
    Ok(tokio::fs::DirBuilder::new().mode(0o700).create(path).await?)
}

/// The capture of one route the browser may have written at `path`.
async fn read_capture(path: &Path, side: Side, route: &str) -> Screen {
    let png = read_regular(path, PREVIEW_MAX_BYTES + 1).await.unwrap_or_default();
    if !png.starts_with(PNG_SIGNATURE) {
        return failed(side, route, "The route could not be captured.");
    }
    if png.len() > PREVIEW_MAX_BYTES {
        return failed(side, route, "The capture exceeded the size limit.");
    }
    Screen {
        route: route.to_owned(),
        png: Some(STANDARD.encode(&png)),
        digest: Some(hex::encode(Sha256::digest(&png))),
        ..Screen::new(side, Status::Captured)
    }
}

/// At most the first `most` bytes of the file at `path`. The preview's own commands write that directory, so what is there
/// may be anything: a link is not followed, and a pipe neither holds the read up nor counts as a file.
async fn read_regular(path: &Path, most: usize) -> std::io::Result<Vec<u8>> {
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed();
    let file = tokio::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).await?;
    if !file.metadata().await?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut content = Vec::new();
    file.take(most as u64).read_to_end(&mut content).await?;
    Ok(content)
}

fn failed(side: Side, route: &str, reason: &str) -> Screen {
    Screen { route: route.to_owned(), reason: Some(reason.to_owned()), ..Screen::new(side, Status::Failed) }
}
