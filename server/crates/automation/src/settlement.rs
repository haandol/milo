//! How a tier write whose outcome Milo's records leave open is settled by what the pull request shows.

use base::Result;
use cstore::{Operation, OperationState, Project, Provider, Pull, PullTierLabel, RemotePullState};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use platform::hash_text;
use ports::STOPPED_ADMISSION_MS;
use projects::read_back;
use records::{Entry, listed, stored, string_list};
use review::unsettled_tier_write;
use review_domain::is_request_shown;
use reviewtier::is_tier_label;

use crate::approvals::provider_identities;
use crate::automation::Automation;
use crate::record::Settles;
use crate::review_requests::sorted_union;
use crate::writes::Connected;

/// What a read of a tier write found of it on the provider.
enum Remains {
    /// None of its artifact is left.
    Nothing,
    /// A Milo tier label.
    Label,
    /// Milo's comment, as Milo then records it.
    Comment(Object),
    Request {
        /// Whether the write's own effect is in place.
        is_effect: bool,
        /// Whom its withdrawal removes.
        identities: Vec<String>,
    },
}

impl Remains {
    /// What a receipt confirmed by the read keeps of it.
    fn kept(&self) -> Value {
        match self {
            Remains::Nothing => obj! { "remains" => false },
            Remains::Label => obj! { "remains" => true },
            Remains::Comment(comment) => obj! { "remains" => true, "comment" => comment },
            Remains::Request { is_effect, identities } => {
                obj! { "remains" => true, "effect" => *is_effect, "identities" => &identities[..] }
            }
        }
        .into()
    }
}

/// The artifact a tier write leaves on a pull request, as its receipt states it.
enum Artifact {
    Label,
    Comment { digest: String },
    Request { head: String, digest: String, identities: Vec<String>, required: f64 },
}

/// A tier write to settle on its pull request.
struct Unsettled<'a> {
    connected: &'a Connected<'a>,
    receipt: &'a Operation,
    /// The write as the receipt keeps it, whose members the record of it copies.
    write: &'a Object,
    artifact: Artifact,
}

impl Automation {
    /// Reads back each tier write of the project whose outcome is unclear, or that the provider confirmed while Milo's
    /// pull request record of it was never written (see [`unsettled_tier_write`]), whatever the processing mode, on a pull
    /// request that is not merged, and settles it by what the read shows there.
    ///
    /// Nothing is sent here: a write a read cannot settle keeps its receipt, and is read again on the next call.
    pub(crate) async fn settle_tier_writes(&self, ctx: &Ctx, project: &Project) -> Result<()> {
        let store = &*self.context.store;
        for receipt in listed::<Operation>(ctx, store, Some(&project.id)).await? {
            if !unsettled_tier_write(&receipt.value, self.context.now() as f64) {
                continue;
            }
            let pull = stored::<Pull>(ctx, store, &receipt.value.target_id).await?;
            let is_settled_here =
                |pull: &Pull| pull.project_id == project.id && pull.remote.state != RemotePullState::Merged;
            if let Some(pull) = pull.filter(|pull| is_settled_here(&pull.value)) {
                // The receipt stays unsettled; the next call reads it again.
                let _ = self.settle_tier_write(ctx, project, &pull.value, &receipt).await;
            }
        }
        Ok(())
    }

    /// Reads one unsettled tier write back from the provider and settles it by what the pull request shows, judged as the
    /// withdrawal of that kind confirms its own outcome by reading.
    ///
    /// While Milo's tier artifact of the write is still there — the write's own effect, or the label, comment, reviewer
    /// requests or approval rule a person changed since — it is recorded as the write itself would have recorded it, so the
    /// withdrawal removes it. Once none of it is left, the receipt is settled as no longer present and nothing is recorded.
    /// An unclear receipt is settled so only once it was last recorded [`STOPPED_ADMISSION_MS`] ago, so no write still in
    /// flight can land after the read. A confirmed write is done, so a read settles it right away, and one Milo's record
    /// already covers needs no read. The record and the receipt's unrecorded mark change in one transaction.
    async fn settle_tier_write(
        &self,
        ctx: &Ctx,
        project: &Project,
        pull: &Pull,
        receipt: &Entry<Operation>,
    ) -> Result<()> {
        let Some(write) = receipt.object().object("tierWrite") else { return Ok(()) };
        let connected = &self.connect(ctx, project, pull).await?;
        let unsettled = Unsettled { connected, receipt: &receipt.value, write, artifact: artifact(write) };
        let changes = if unsettled.is_confirmed() && unsettled.is_recorded() {
            Object::new()
        } else {
            let Some(remains) = unsettled.read(ctx).await? else { return Ok(()) };
            match remains {
                Remains::Nothing => Object::new(),
                Remains::Label => obj! { "tierLabel" => write.member("tier") },
                Remains::Comment(comment) => obj! { "tierComment" => comment },
                Remains::Request { is_effect, identities } => {
                    let latest = self.pull(ctx, &pull.id).await?;
                    unsettled.request_changes(&latest, is_effect, &identities)
                }
            }
        };
        let settles = Settles { receipt: Some(&receipt.value.id), rule: None };
        self.record_settling(ctx, &pull.id, changes, settles).await
    }
}

fn artifact(write: &Object) -> Artifact {
    match write.text("kind").as_str() {
        "tier_label" => Artifact::Label,
        "tier_comment" => Artifact::Comment { digest: write.text("digest") },
        _ => Artifact::Request {
            head: write.text("headSha"),
            digest: write.text("digest"),
            identities: string_list(write.member("identities")),
            required: write.number("required").unwrap_or_default(),
        },
    }
}

impl Unsettled<'_> {
    fn is_confirmed(&self) -> bool {
        self.receipt.state == OperationState::Confirmed
    }

    fn is_codecommit(&self) -> bool {
        self.connected.project.connection.provider == Provider::Codecommit
    }

    /// Whether Milo's record of the pull request already covers what the write left.
    fn is_recorded(&self) -> bool {
        let pull = self.connected.pull;
        match &self.artifact {
            // Any recorded tier label has its withdrawal remove them all, and display replaces one that differs.
            Artifact::Label => pull.tier_label.is_value(),
            Artifact::Comment { digest } => {
                pull.tier_comment.get().is_some_and(|comment| comment.digest == *digest)
            }
            Artifact::Request { head, digest, .. } => {
                let request = pull.review_request.get();
                request.is_some_and(|request| request.head_sha == *head && request.digest == *digest)
            }
        }
    }

    /// What a read establishes; None while it leaves the outcome open. A confirmed receipt is not confirmed again; an
    /// unclear one is confirmed with what the read establishes.
    async fn read(&self, ctx: &Ctx) -> Result<Option<Remains>> {
        if self.is_confirmed() {
            return self.remains(ctx).await;
        }
        let context = &self.connected.automation.context;
        read_back(ctx, context, &self.receipt.id, self.remains(ctx), Remains::kept).await
    }

    async fn remains(&self, ctx: &Ctx) -> Result<Option<Remains>> {
        let found = match &self.artifact {
            Artifact::Label => self.remaining_label(ctx).await?,
            Artifact::Comment { digest } => self.remaining_comment(ctx, digest).await?,
            Artifact::Request { identities, required, .. } => {
                self.remaining_request(ctx, identities, *required).await?
            }
        };
        // An invocation that may still run could write after this read.
        let age = self.connected.automation.context.now() as f64 - self.receipt.updated_at;
        let is_over = self.is_confirmed() || age >= STOPPED_ADMISSION_MS as f64;
        Ok(found.or(is_over.then_some(Remains::Nothing)))
    }

    /// Every tier label is Milo's: its withdrawal removes them all and is confirmed once none is left.
    async fn remaining_label(&self, ctx: &Ctx) -> Result<Option<Remains>> {
        let remote = self.connected.remote(ctx).await?;
        let is_labelled = remote.labels.iter().any(|label| is_tier_label(label));
        Ok(is_labelled.then_some(Remains::Label))
    }

    async fn remaining_comment(&self, ctx: &Ctx, digest: &str) -> Result<Option<Remains>> {
        let Some(found) = self.connected.tier_comment(ctx).await? else { return Ok(None) };
        let shown = hash_text(&found.body);
        let comment = |shows: Value| obj! { "id" => &found.id, "digest" => &shown, "shows" => shows };
        if shown == digest {
            return Ok(Some(Remains::Comment(comment(self.write.member("shows").clone()))));
        }
        // The comment as Milo records it already holds nothing of this write.
        let recorded = self.connected.pull.tier_comment.get();
        if recorded.is_some_and(|recorded| recorded.id == found.id && recorded.digest == shown) {
            return Ok(None);
        }
        // A person changed Milo's comment, which may still show a tier: a withdrawal says that none applies.
        Ok(Some(Remains::Comment(comment(true.into()))))
    }

    async fn remaining_request(&self, ctx: &Ctx, identities: &[String], required: f64) -> Result<Option<Remains>> {
        let state = self.connected.review_state(ctx).await?;
        if is_request_shown(&state, self.is_codecommit(), required, identities) {
            return Ok(Some(Remains::Request { is_effect: true, identities: identities.to_vec() }));
        }
        // What its withdrawal removes and confirms gone: Milo's approval rule, or its requests of these reviewers.
        let is_left = |identity: &&String| {
            if self.is_codecommit() { state.rule.is_some() } else { state.requested.contains(identity) }
        };
        let left: Vec<String> = identities.iter().filter(is_left).cloned().collect();
        Ok((!left.is_empty()).then_some(Remains::Request { is_effect: false, identities: left }))
    }

    /// How the record of the pull request changes for what is left of a review request.
    fn request_changes(&self, latest: &Entry<Pull>, is_effect: bool, identities: &[String]) -> Object {
        let write = self.write;
        let mut changes = Object::new();
        // Only the write's own effect is the request Milo confirmed for the head.
        let is_of_head =
            matches!(&self.artifact, Artifact::Request { head, .. } if latest.value.remote.head_sha == *head);
        if is_effect && is_of_head {
            let mut request = obj! {
                "headSha" => write.member("headSha"),
                "tier" => write.member("tier"),
                "identities" => write.member("identities"),
                "digest" => write.member("digest"),
            };
            if write.truthy("ruleOnly") {
                request.set("ruleOnly", true);
            }
            changes.set("reviewRequest", request);
            // A rule of the high tier's count holds the head whatever judgment it was written for.
            if write.text("tier") == PullTierLabel::High.as_str() {
                changes.set("voidedRuleHeadSha", Value::Null);
            }
        }
        if !self.is_codecommit() {
            let all = sorted_union(provider_identities(&latest.value), identities);
            changes.set("providerReview", obj! { "identities" => all, "required" => Value::Null });
            return changes;
        }
        let earlier = latest.object().member("providerReview");
        if is_effect || earlier.is_nullish() {
            let rule = obj! { "identities" => write.member("identities"), "required" => write.member("required") };
            changes.set("providerReview", rule);
        } else {
            changes.set("providerReview", earlier);
        }
        changes.set("ruleFreeHeadSha", Value::Null);
        changes
    }
}
