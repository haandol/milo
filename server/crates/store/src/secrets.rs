//! Sealed credentials and what is redacted with them.

use base::Result;
use ctx::Ctx;
use domain::{Code, ensure};
use table::name::{PROJECT, SEALED, SORT_KEY};
use table::{Item, Key, partition, text};

use crate::items::Selection;
use crate::{Credential, Redactor, Store};

impl Store {
    /// Seals and stores a credential of the project; it needs a transaction. An id any project's credential has is a
    /// conflict.
    pub async fn save_secret(&self, ctx: &Ctx, project: &str, id: &str, credential: &Credential) -> Result<()> {
        self.require_transaction(ctx)?;
        let sealed = self.codec.seal(project, id, credential)?;
        ensure(self.item(ctx, &Key::secret_owner(id)).await?.is_none(), Code::Conflict)?;
        self.put_item(ctx, Key::secret_owner(id), Item::from([(PROJECT, text(project))]))?;
        self.put_item(ctx, Key::secret(project, id), Item::from([(SEALED, text(sealed))]))
    }

    /// Opens the project's credential; another project's, a missing or an unreadable one is not ready.
    pub async fn secret(&self, ctx: &Ctx, project: &str, id: &str) -> Result<Credential> {
        let stored = self.item(ctx, &Key::secret(project, id)).await?.ok_or(Code::NotReady)?;
        self.codec.open(project, id, stored.text(SEALED))
    }

    /// The project a credential belongs to; not ready when there is none.
    pub async fn secret_owner(&self, ctx: &Ctx, id: &str) -> Result<String> {
        let mut owner = self.item(ctx, &Key::secret_owner(id)).await?.ok_or(Code::NotReady)?;
        Ok(owner.take_text(PROJECT))
    }

    /// A keyed digest of the value for the purpose under the installation's data key: only this installation can make
    /// it, and it stays the same for as long as that key does.
    pub fn fingerprint(&self, purpose: &str, value: &str) -> String {
        self.codec.fingerprint(purpose, value)
    }

    /// Replaces the project's credentials and every sensitive value this store knows, each also in its URI-encoded
    /// form. It fails when one of the credentials cannot be read, so a text that may hold it is not written.
    pub async fn redactor(&self, ctx: &Ctx, project: &str) -> Result<Redactor> {
        let stored = self.select(ctx, Selection::all(partition::secrets(project))).await?;
        let open = |secret: &Item| self.codec.open(project, secret.text(SORT_KEY), secret.text(SEALED));
        let credentials = stored.iter().map(open).collect::<Result<Vec<_>>>()?;
        Ok(self.codec.redactor(&credentials))
    }

    /// The text with the project's sensitive values replaced (see [`Store::redactor`]).
    pub async fn redact(&self, ctx: &Ctx, project: &str, text: &str) -> Result<String> {
        Ok(self.redactor(ctx, project).await?.redact(text))
    }

    /// Adds a value of 8 or more UTF-16 code units that this store's redaction always replaces.
    pub fn register_sensitive_value(&self, value: &str) {
        self.codec.register(value);
    }
}
