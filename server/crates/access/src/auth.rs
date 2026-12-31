//! The installation's sign-in with Cognito.
//!
//! A person signs in on the managed login with the code flow, PKCE and a nonce. The verifier and the nonce stay sealed
//! in the canonical store until the callback uses them, once, and the verified ID token becomes a session of Milo's
//! own. The installation agent has no session: each of its requests carries its ID token, accepted for its one subject.

mod encoding;
mod identity;
mod jwt;
mod keys;
mod provider;

#[cfg(test)]
mod encoding_tests;
#[cfg(test)]
mod jwt_tests;

pub use identity::{AGENT_NAME, Agent, INSTALLATION, Identity, LoginStart, Options, Session, user_id};
pub(crate) use identity::{FLOW_LIFETIME_MS, SESSION_LIFETIME_MS, random_token};
