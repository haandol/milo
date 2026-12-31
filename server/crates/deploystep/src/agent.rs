//! The installation agent.

use std::sync::LazyLock;

use async_trait::async_trait;
use aws_sdk_cognitoidentityprovider as cognito;
use aws_sdk_cognitoidentityprovider::types::{
    AuthFlowType, ChallengeNameType, MessageActionType, SoftwareTokenMfaSettingsType,
    VerifySoftwareTokenResponseType,
};
use aws_sdk_secretsmanager as secretsmanager;
use awsconf::SdkConfig;
use ctx::Ctx;
use data_encoding::{BASE32_NOPAD, Encoding};
use jsjson::Object;
use ring::hmac;

use crate::users::{MISSING_SUBJECT, is_missing_user, new_password, or_none, subject, verified_email};
use crate::{Data, Failure, Properties, Step};

/// The installation agent, a non-human user of the installation's Cognito pool. Disabling the agent removes its user.
pub(crate) struct Agent {
    users: cognito::Client,
    secrets: secretsmanager::Client,
    /// The milliseconds since the epoch.
    pub(crate) now: fn() -> i64,
}

impl Agent {
    pub(crate) fn new(config: &SdkConfig) -> Agent {
        Agent {
            users: cognito::Client::new(config),
            secrets: secretsmanager::Client::new(config),
            now: base::system_now,
        }
    }

    /// The subject of the user, which is created without an invitation when it is missing. The TOTP of an existing one is
    /// removed, once its subject is known.
    async fn user(&self, ctx: &Ctx, pool: &str, username: &str) -> Result<String, Failure> {
        let existing = self.users.admin_get_user().user_pool_id(pool).username(username).send();
        match ctx.run(existing).await? {
            Ok(user) => {
                let subject = subject(user.user_attributes()).ok_or(MISSING_SUBJECT)?;
                if user.user_mfa_setting_list().iter().any(|setting| setting == "SOFTWARE_TOKEN_MFA") {
                    let totp = self.users.admin_delete_software_token().user_pool_id(pool).username(username);
                    ctx.run(totp.send()).await??;
                }
                Ok(subject)
            }
            Err(error) if is_missing_user(&error) => {
                let created = self
                    .users
                    .admin_create_user()
                    .user_pool_id(pool)
                    .username(username)
                    .message_action(MessageActionType::Suppress)
                    .set_user_attributes(Some(verified_email(username)));
                let created = ctx.run(created.send()).await??;
                created.user().and_then(|user| subject(user.attributes())).ok_or(MISSING_SUBJECT)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Registers the TOTP that Cognito generates for the user and answers its secret. One sign-in through the agent's client
    /// receives the MFA setup challenge, whose session associates and verifies the TOTP.
    async fn register_totp(
        &self,
        ctx: &Ctx,
        pool: &str,
        client: &str,
        username: &str,
        password: &str,
    ) -> Result<String, Failure> {
        let started = self
            .users
            .admin_initiate_auth()
            .user_pool_id(pool)
            .client_id(client)
            .auth_flow(AuthFlowType::AdminUserPasswordAuth)
            .auth_parameters("USERNAME", username)
            .auth_parameters("PASSWORD", password);
        let started = ctx.run(started.send()).await??;
        let (Some(ChallengeNameType::MfaSetup), Some(session)) = (started.challenge_name, stated(started.session))
        else {
            return Err(Failure::named("UnexpectedChallenge"));
        };
        let associated = ctx.run(self.users.associate_software_token().session(session).send()).await??;
        let (Some(secret), Some(session)) = (stated(associated.secret_code), stated(associated.session)) else {
            return Err(Failure::named("NoTotpSecret"));
        };
        let verified = self
            .users
            .verify_software_token()
            .session(session)
            .user_code(totp(&secret, (self.now)() / 1000)?)
            .friendly_device_name("milo-installation-agent");
        let verified = ctx.run(verified.send()).await??;
        if verified.status != Some(VerifySoftwareTokenResponseType::Success) {
            return Err(Failure::named("TotpNotVerified"));
        }
        let preferred = SoftwareTokenMfaSettingsType::builder().enabled(true).preferred_mfa(true).build();
        let preference = self
            .users
            .admin_set_user_mfa_preference()
            .user_pool_id(pool)
            .username(username)
            .software_token_mfa_settings(preferred);
        ctx.run(preference.send()).await??;
        Ok(secret)
    }
}

#[async_trait]
impl Step for Agent {
    fn title(&self) -> &'static str {
        "Installation agent step"
    }

    fn id(&self, _: &str, properties: &Properties) -> String {
        format!("installation-agent-{}", or_none(properties.text("username")))
    }

    /// Creates the user if it is missing, then gives it a new password and a new TOTP, which the pool's required MFA asks
    /// for. Only when it can sign in with them are both written to the agent's secret, together, and nowhere else: not to
    /// the answer, the log or any other resource. A user without a subject fails the step before either changes. A failure
    /// in between leaves the step failed and the agent unable to sign in; the deployment rolls back, which runs this again
    /// and replaces both.
    async fn ensure(&self, ctx: &Ctx, properties: &Properties) -> Result<Data, Failure> {
        let (pool, username) = (properties.text("userPoolId"), properties.text("username"));
        let subject = self.user(ctx, pool, username).await?;
        let password = new_password(40)?;
        let permanent = self
            .users
            .admin_set_user_password()
            .user_pool_id(pool)
            .username(username)
            .password(&password)
            .permanent(true);
        ctx.run(permanent.send()).await??;
        let totp = self.register_totp(ctx, pool, properties.text("clientId"), username, &password).await?;
        let secret = Object::new().with("password", password).with("totp", totp).to_json();
        let written = self.secrets.put_secret_value().secret_id(properties.text("secretArn")).secret_string(secret);
        ctx.run(written.send()).await??;
        Ok(Data::from([("Sub", subject)]))
    }

    /// Deletes the agent's user; one already gone is no failure.
    async fn remove(&self, ctx: &Ctx, properties: &Properties) -> Result<(), Failure> {
        let user = self
            .users
            .admin_delete_user()
            .user_pool_id(properties.text("userPoolId"))
            .username(properties.text("username"));
        match ctx.run(user.send()).await? {
            Err(error) if !is_missing_user(&error) => Err(error.into()),
            _ => Ok(()),
        }
    }
}

fn stated(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.is_empty())
}

/// Reads a secret whose last character holds bits beyond its last byte, whatever these are.
static BASE32: LazyLock<Encoding> = LazyLock::new(|| {
    let mut lenient = BASE32_NOPAD.specification();
    lenient.check_trailing_bits = false;
    lenient.encoding().expect("an alphabet of 32 characters")
});

/// The RFC 6238 code of a base32 secret at a time in seconds since the epoch, with HMAC-SHA1, 30-second steps and 6 digits:
/// what Cognito verifies.
pub(crate) fn totp(secret: &str, at: i64) -> Result<String, Failure> {
    let secret = secret.trim_end_matches('=').to_ascii_uppercase();
    let key = BASE32.decode(secret.as_bytes()).map_err(|_| Failure::named("InvalidTotpSecret"))?;
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &key);
    let digest = hmac::sign(&key, &(at / 30).to_be_bytes());
    let digest = digest.as_ref();
    let offset = usize::from(digest[digest.len() - 1] & 0xf);
    let code = digest[offset..offset + 4].iter().fold(0, |code, byte| code << 8 | u32::from(*byte));
    Ok(format!("{:06}", (code & 0x7fff_ffff) % 1_000_000))
}
