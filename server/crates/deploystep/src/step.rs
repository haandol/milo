//! What a deployment step is.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

use async_trait::async_trait;
use aws_smithy_runtime_api::client::result::SdkError;
use awsconf::ProvideErrorMetadata;
use ctx::Ctx;

/// The values a step's resource offers the stack.
pub type Data = BTreeMap<&'static str, String>;

/// One deployment step.
#[async_trait]
pub trait Step: Send + Sync {
    /// What the reason of a failure begins with.
    fn title(&self) -> &'static str;

    /// Names the resource when CloudFormation has not named it yet. `logical_id` is its name in the template.
    fn id(&self, logical_id: &str, properties: &Properties) -> String;

    /// Brings the installation to what the properties describe; it runs again on every change of them.
    async fn ensure(&self, ctx: &Ctx, properties: &Properties) -> Result<Data, Failure>;

    /// Undoes the step when its resource is deleted. A step that does not say how keeps everything it made.
    async fn remove(&self, _ctx: &Ctx, _properties: &Properties) -> Result<(), Failure> {
        Ok(())
    }
}

/// The properties the stack gives a step's resource, which CloudFormation sends as text.
pub struct Properties(HashMap<String, String>);

impl Properties {
    /// A property, empty when the stack does not give it: AWS refuses an empty value where it needs one.
    pub fn text(&self, name: &str) -> &str {
        self.0.get(name).map_or("", String::as_str)
    }
}

impl<N: Into<String>, V: Into<String>> FromIterator<(N, V)> for Properties {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(properties: I) -> Properties {
        Properties(properties.into_iter().map(|(name, value)| (name.into(), value.into())).collect())
    }
}

/// Why a step failed, by the one part of it that may leave the function: a step's own name for it, the error code of the
/// AWS service, or `Error`. The rest is not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure(Cow<'static, str>);

impl Failure {
    pub const fn named(name: &'static str) -> Failure {
        Failure(Cow::Borrowed(name))
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failure {}

/// A call that got no answer in the step's time, or anything else that no service names.
impl From<base::Error> for Failure {
    fn from(_: base::Error) -> Failure {
        Failure::named("Error")
    }
}

impl<E: ProvideErrorMetadata, R> From<SdkError<E, R>> for Failure {
    fn from(error: SdkError<E, R>) -> Failure {
        error.code().map_or(Failure::named("Error"), |code| Failure(Cow::Owned(code.to_owned())))
    }
}
