//! The rules of a project's profile: the factory definition with its body as a strict work prompt template
//! ([`parse_definition`]), the profile candidate a definition yields ([`factory_candidate`]), and what looks like a
//! credential and is therefore stored in neither ([`is_secret_shaped`]).

mod candidate;
mod canonical;
mod definition;
mod secret_shape;

pub use candidate::{ProfileCandidate, candidate_limits, factory_candidate};
pub use canonical::canonical;
pub use definition::{UNREADABLE_DEFINITION, content_digest, definition_text, parse_definition};
pub use secret_shape::is_secret_shaped;
