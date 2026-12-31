//! The task session's Linux isolation and what runs in it: Codex, registered checks and probes ([`sandbox`]), a
//! project's workspace hooks with their one way out to the network ([`hooks`]), and the installation of a profile's
//! language tools ([`languagetools`]).

mod files;

pub mod hooks;
pub mod languagetools;
pub mod sandbox;

/// Quotes one word for a shell script.
pub fn shell_word(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}
