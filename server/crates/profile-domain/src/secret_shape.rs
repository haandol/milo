/// The prefixes of OpenAI, GitHub and GitLab tokens.
const TOKEN_PREFIXES: [&str; 3] = ["sk-", "ghp_", "glpat-"];

/// Whether a text holds what looks like a credential: a token prefix, or the header of a private key
/// (`BEGIN … PRIVATE KEY` on one line), whatever the case of its ASCII letters.
///
/// Such a text is refused wherever a person's or a model's text would be stored as a definition or a profile.
pub fn is_secret_shaped(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let is_key_header = |line: &str| line.split_once("begin").is_some_and(|(_, rest)| rest.contains("private key"));
    TOKEN_PREFIXES.iter().any(|prefix| text.contains(prefix))
        || text.split(['\n', '\r', '\u{2028}', '\u{2029}']).any(is_key_header)
}
