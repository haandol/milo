//! What the steps that create users of the installation's Cognito pool share.

use aws_sdk_cognitoidentityprovider::types::AttributeType;
use aws_smithy_runtime_api::client::result::SdkError;
use awsconf::ProvideErrorMetadata;
use ring::rand::{SecureRandom, SystemRandom};

use crate::Failure;

pub(crate) const MISSING_SUBJECT: Failure = Failure::named("MissingSubject");

/// `value` as the end of a physical id.
pub(crate) fn or_none(value: &str) -> &str {
    if value.is_empty() { "none" } else { value }
}

/// Whether the pool has no user of the name the call stated.
pub(crate) fn is_missing_user<E: ProvideErrorMetadata, R>(error: &SdkError<E, R>) -> bool {
    error.code() == Some("UserNotFoundException")
}

/// The attributes of a new user: its address, which nobody is asked to confirm.
pub(crate) fn verified_email(address: &str) -> Vec<AttributeType> {
    [("email", address), ("email_verified", "true")]
        .map(|(name, value)| AttributeType::builder().name(name).value(value).build().expect("it has a name"))
        .into()
}

/// The subject among a user's attributes, which is what the installation knows the user by.
pub(crate) fn subject(attributes: &[AttributeType]) -> Option<String> {
    let subject = attributes.iter().find(|attribute| attribute.name() == "sub")?.value()?;
    (!subject.is_empty()).then(|| subject.to_owned())
}

/// The characters of a password by the class the pool's password policy requires, without the ones people confuse.
pub(crate) const PASSWORD_CLASSES: [&str; 4] =
    ["ABCDEFGHJKLMNPQRSTUVWXYZ", "abcdefghijkmnopqrstuvwxyz", "23456789", "!#%+-=?@^_"];

/// A random password of `length` characters with every class.
pub(crate) fn new_password(length: usize) -> Result<String, Failure> {
    let every = PASSWORD_CLASSES.concat();
    let sets = PASSWORD_CLASSES.into_iter().chain(std::iter::repeat(every.as_str()));
    let mut password = sets
        .take(length)
        .map(|set| random(set.len()).map(|index| set.as_bytes()[index]))
        .collect::<Result<Vec<u8>, Failure>>()?;
    for last in (1..password.len()).rev() {
        password.swap(last, random(last + 1)?);
    }
    Ok(password.into_iter().map(char::from).collect())
}

/// A number below `below`, which is at most 256, each as likely as the others.
fn random(below: usize) -> Result<usize, Failure> {
    let mask = below.next_power_of_two() - 1;
    loop {
        let mut byte = [0];
        SystemRandom::new().fill(&mut byte).map_err(|_| Failure::named("Error"))?;
        let number = usize::from(byte[0]) & mask;
        if number < below {
            return Ok(number);
        }
    }
}
