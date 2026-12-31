use jsjson::Value;
use rules::source_providers::{is_external_id, is_role_arn};

/// The name of every session of a connection's role.
pub const SESSION_NAME: &str = "milo-source";

/// The role a connection's credential names for the server to assume. The external ID is a secret.
pub struct Delegation {
    pub role_arn: String,
    pub external_id: Option<String>,
}

impl Delegation {
    /// Reads the token of a credential: a JSON object with a `roleArn` of at most 2048 characters, an optional
    /// `externalId` and nothing else. None for any other, such as an access key.
    pub fn parse(token: &str) -> Option<Delegation> {
        let Value::Object(object) = jsjson::parse(token).ok()? else { return None };
        if object.keys().any(|key| *key != "roleArn" && *key != "externalId") {
            return None;
        }
        let role_arn = object.string("roleArn")?.to_str().filter(|arn| arn.len() <= 2048 && is_role_arn(arn))?;
        let external_id = match object.get("externalId") {
            Some(id) => Some(id.as_js()?.to_str().filter(|id| is_external_id(id))?.to_owned()),
            None => None,
        };
        Some(Delegation { role_arn: role_arn.to_owned(), external_id })
    }

    /// The ARN CodeCommit names as the author of what a session of the role wrote; None for a role outside the `aws`
    /// partition, whose authors are not recognized.
    pub fn author_arn(&self) -> Option<String> {
        let (account, path) = self.role_arn.strip_prefix("arn:aws:iam::")?.split_once(":role/")?;
        let name = path.rsplit('/').next()?;
        Some(format!("arn:aws:sts::{account}:assumed-role/{name}/{SESSION_NAME}"))
    }
}
