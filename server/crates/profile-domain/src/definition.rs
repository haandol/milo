use std::borrow::Cow;

use cruntime::{EEncoding, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use cstore::FactoryGoal;
use factory::Parsed;
use jsjson::JsStr;
use sha2::{Digest, Sha256};

/// Why a definition file that [`definition_text`] reads no text from is no definition.
pub const UNREADABLE_DEFINITION: &str = "정의 파일을 텍스트로 읽을 수 없습니다.";

/// Reads a factory definition for a goal, its body judged as a strict work prompt template: the valid definition, or
/// the problems that refuse it. They name keys and rules, never the file's values.
pub fn parse_definition(text: impl AsRef<JsStr>, goal: FactoryGoal) -> Result<Parsed, Vec<String>> {
    factory::parse(text, goal, |body| liquid::template_problem(body))
}

/// The text of a definition file as a snapshot holds it, decoded where the snapshot keeps base64. None for a file the
/// snapshot keeps without its text: a binary one, or one over the size it keeps.
pub fn definition_text(file: &RuntimeSnapshotFile) -> Option<Cow<'_, str>> {
    if file.kind != RuntimeSnapshotFileKind::Text {
        return None;
    }
    let content = file.content.as_deref()?;
    Some(match file.encoding {
        EEncoding::Base64 => jsjson::decode_utf8(&js::decode_base64(content)).into_owned().into(),
        EEncoding::Utf8 => content.into(),
    })
}

/// The SHA-256 of a definition's text in hexadecimal, the same whichever provider later reads the file.
pub fn content_digest(text: impl AsRef<JsStr>) -> String {
    hex::encode(Sha256::digest(text.as_ref().well_formed().as_bytes()))
}
