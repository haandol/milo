//! The native gate of the work runtime's image. It runs the image's real pinned Codex, mise and kernel namespaces, never
//! stand-ins, to verify the isolation, the runner, the model gateway, the language tools and the readiness. Only the model
//! is one: a local Responses provider answers the model processes, which work on a fixture repository.

mod answer;
mod descriptors;
mod expectation;
mod fixture;
mod gate;
mod ontology;
mod provider;
mod rounds;
mod scripts;
mod ui_lane;

pub use gate::verify;

#[cfg(test)]
mod expectation_tests;
#[cfg(test)]
mod fixture_tests;
#[cfg(test)]
mod provider_tests;
#[cfg(test)]
mod scripts_tests;
