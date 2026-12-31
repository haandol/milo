//! The installation's first operator.

use async_trait::async_trait;
use aws_sdk_cognitoidentityprovider as cognito;
use aws_sdk_cognitoidentityprovider::types::{AttributeType, MessageActionType};
use aws_sdk_ssm as ssm;
use aws_sdk_ssm::types::ParameterType;
use awsconf::SdkConfig;
use ctx::Ctx;

use crate::users::{MISSING_SUBJECT, is_missing_user, new_password, or_none, subject, verified_email};
use crate::{Data, Failure, Properties, Step};

/// The installation's first operator, created once from an email address. The pool is retained, and so is its operator:
/// removing the resource deletes no user.
pub(crate) struct Operator {
    users: cognito::Client,
    parameters: ssm::Client,
}

impl Operator {
    pub(crate) fn new(config: &SdkConfig) -> Operator {
        Operator { users: cognito::Client::new(config), parameters: ssm::Client::new(config) }
    }
}

#[async_trait]
impl Step for Operator {
    fn title(&self) -> &'static str {
        "Operator bootstrap"
    }

    fn id(&self, _: &str, properties: &Properties) -> String {
        format!("operator-{}", or_none(properties.text("email")))
    }

    /// Answers the operator's subject. No invitation is sent; the temporary password goes to a SecureString parameter only
    /// this account can read, before the user exists. An existing user keeps its password and nothing is written for it.
    async fn ensure(&self, ctx: &Ctx, properties: &Properties) -> Result<Data, Failure> {
        let (pool, email) = (properties.text("userPoolId"), properties.text("email"));
        let existing = self.users.admin_get_user().user_pool_id(pool).username(email).send();
        match ctx.run(existing).await? {
            Ok(user) => return described(user.user_attributes(), false),
            Err(error) if is_missing_user(&error) => {}
            Err(error) => return Err(error.into()),
        }
        let password = new_password(24)?;
        let kept = self
            .parameters
            .put_parameter()
            .name(properties.text("parameterName"))
            .value(&password)
            .r#type(ParameterType::SecureString)
            .overwrite(true)
            .description(
                "Temporary password of the first Milo operator; Cognito asks for a new one at first login.",
            );
        ctx.run(kept.send()).await??;
        let created = self
            .users
            .admin_create_user()
            .user_pool_id(pool)
            .username(email)
            .temporary_password(password)
            .message_action(MessageActionType::Suppress)
            .set_user_attributes(Some(verified_email(email)));
        let created = ctx.run(created.send()).await??;
        described(created.user().ok_or(MISSING_SUBJECT)?.attributes(), true)
    }
}

fn described(attributes: &[AttributeType], created: bool) -> Result<Data, Failure> {
    let subject = subject(attributes).ok_or(MISSING_SUBJECT)?;
    Ok(Data::from([("Sub", subject), ("Created", created.to_string())]))
}
