//! The session's journal: the file that tells a restarted runtime which job its session belongs to and what is known
//! about it. It never holds a grant or the reported step, so a restart can answer for a job and never run one.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use base::{Result, bail, err};
use cruntime::RuntimeObservation;
use jsjson::Value;
use serde::Serialize;

/// What the journal keeps of the session.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Journal {
    version: i64,
    pub session_id: String,
    /// The fingerprint of the job's start; None as long as the session has no job.
    pub fingerprint: Option<String>,
    pub observation: Option<RuntimeObservation>,
}

impl Journal {
    /// The journal of a session with the fingerprint and the observation of its job, if it has one.
    pub fn new(session_id: String, job: Option<(String, RuntimeObservation)>) -> Journal {
        let (fingerprint, observation) = job.unzip();
        Journal { version: 1, session_id, fingerprint, observation }
    }

    /// Reads the journal; None when the session never wrote one. It has exactly its four members.
    pub fn read(path: &Path) -> Result<Option<Journal>> {
        let text = match fs::read(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            text => text?,
        };
        let value = jsjson::parse_bytes(&text)?;
        let not_one = || err!("the session's journal is not one");
        let members = value.as_object().filter(|members| members.len() == 4).ok_or_else(not_one)?;
        let (Some(session_id), Some(fingerprint), Some(observation)) =
            (members.string("sessionId"), members.get("fingerprint"), members.get("observation"))
        else {
            return Err(not_one());
        };
        let fingerprint = (!fingerprint.is_null()).then(|| fingerprint.as_js().and_then(|text| text.to_str()));
        let is_fingerprint = fingerprint.is_none_or(|text| text.is_some_and(|text| is_hex(text, 64)));
        let is_named = (1..=256).contains(&session_id.length());
        if members.number("version") != Some(1.0) || !is_named || !is_fingerprint {
            return Err(not_one());
        }
        Ok(Some(Journal {
            version: 1,
            session_id: session_id.well_formed().into_owned(),
            fingerprint: fingerprint.flatten().map(str::to_owned),
            observation: read_observation(observation)?,
        }))
    }

    /// Writes the journal so that a crash at any moment leaves the earlier one or this one, whole: into a file beside it
    /// that is on the disk before it takes the journal's name, with the directory that states the name.
    pub fn write(&self, path: &Path) -> Result<()> {
        let text = jsjson::encode(self)?;
        let Some(directory) = path.parent() else { bail!("the session's journal has no directory") };
        DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
        let next = path.with_added_extension("next");
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&next)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&next, path)?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }
}

fn read_observation(value: &Value) -> Result<Option<RuntimeObservation>> {
    if value.is_null() {
        return Ok(None);
    }
    cruntime::check("runtimeObservation", value)?;
    Ok(Some(jsjson::from_value(value.clone())?))
}

/// Whether the text is that many lower-case hexadecimal digits.
pub(crate) fn is_hex(text: &str, digits: usize) -> bool {
    text.len() == digits && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
