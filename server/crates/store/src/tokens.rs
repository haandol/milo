//! Session tokens, kept as digests.

use base::Result;
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Raw};
use table::name::{EXPIRES_AT, USER};
use table::{Item, Key, number, text};

use crate::body::Members;
use crate::documents::sha256_hex;
use crate::{Kind, Store, atomic};

/// The longest token, in UTF-16 code units, that is looked up.
const MAX_TOKEN_LENGTH: usize = 8192;

fn key(token: &str) -> Key {
    Key::token(&sha256_hex(token.as_bytes()))
}

impl Store {
    /// Records a session token of the user by its SHA-256 digest, valid until `expires_at` (milliseconds) or without
    /// end; it needs a transaction. The token becomes a redacted value.
    pub async fn add_token(&self, ctx: &Ctx, token: &str, user: &str, expires_at: Option<i64>) -> Result<()> {
        self.register_sensitive_value(token);
        self.require_transaction(ctx)?;
        ensure(!self.token_exists(ctx, token).await?, Code::Conflict)?;
        let mut session = Item::from([(USER, text(user))]);
        if let Some(expires_at) = expires_at {
            session.set(EXPIRES_AT, number(expires_at));
        }
        self.put_item(ctx, key(token), session)
    }

    /// The enabled user whose token, unexpired at `now`, this is; None for any other.
    pub async fn authenticate(&self, ctx: &Ctx, token: &str, now: i64) -> Result<Option<Raw>> {
        if token.is_empty() || JsStr::new(token).length() > MAX_TOKEN_LENGTH {
            return Ok(None);
        }
        let Some(session) = self.item(ctx, &key(token)).await? else { return Ok(None) };
        if session.has(EXPIRES_AT) && session.number(EXPIRES_AT) <= now {
            return Ok(None);
        }
        let user = self.get(ctx, Kind::Users, session.text(USER)).await?;
        let enabled = |user: &Raw| Members::of(user).is_some_and(|user| user.truthy("enabled"));
        let user = user.filter(enabled);
        if user.is_some() {
            self.register_sensitive_value(token);
        }
        Ok(user)
    }

    /// Removes a token in a transaction of its own, or in the caller's.
    pub async fn revoke_token(&self, ctx: &Ctx, token: &str) -> Result<()> {
        atomic(self, ctx, |ctx| async move { self.remove_item(&ctx, key(token)) }).await
    }

    /// Whether the token is recorded, expired or not.
    pub async fn token_exists(&self, ctx: &Ctx, token: &str) -> Result<bool> {
        Ok(self.item(ctx, &key(token)).await?.is_some())
    }
}
