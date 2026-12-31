//! The rules of the requests people and trackers make.

use cruntime::{EEncoding, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use domain::{REQUEST_STATEMENT_PATH, request_statement_text};
use sha2::{Digest, Sha256};

/// A fixed request revision as citable business-statement evidence: a text source file at [`REQUEST_STATEMENT_PATH`]
/// whose content is the request's statement text (the title, a blank line, then the body) and whose digest is the
/// SHA-256, in hex, of that text, so a citation is bound to the exact text.
pub fn request_statement(title: &str, body: &str) -> RuntimeSnapshotFile {
    let text = request_statement_text(title, body);
    RuntimeSnapshotFile {
        path: REQUEST_STATEMENT_PATH.to_owned(),
        digest: hex::encode(Sha256::digest(&text)),
        content: Some(text),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    }
}
