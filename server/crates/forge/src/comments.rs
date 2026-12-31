//! What people wrote on a GitHub pull request.

use base::Result;
use connectors::values::{WrongShape, item_child};
use cstore::{PullComment, PullCommentKind};
use js::{date_parse, locale_compare, prefix_utf16};
use jsjson::{JsStr, Value};
use reviewtier::TIER_COMMENT_MARKER;

use crate::api::{word, written};

/// How many comments of a pull request are kept, the newest ones.
const MAX_COMMENTS: usize = 50;

/// The longest body of a comment that is kept, in UTF-16 code units.
const MAX_BODY: usize = 4000;

/// The bodies of the reviews and the comments of the conversation that people wrote, oldest first, the newest
/// [`MAX_COMMENTS`].
pub(crate) fn human_comments(reviews: &[Value], conversation: &[Value]) -> Result<Vec<PullComment>, WrongShape> {
    let mut comments = Vec::new();
    for review in reviews {
        if is_human(review)? {
            let state = review.member("state").as_js().map(|state| state.well_formed().into_owned());
            let kept = comment(review, "review", "submitted_at", PullCommentKind::Review)?;
            comments.push(PullComment { state, ..kept });
        }
    }
    for item in conversation {
        if is_human(item)? {
            comments.push(comment(item, "comment", "created_at", PullCommentKind::Comment)?);
        }
    }
    comments.sort_by(|a, b| a.at.total_cmp(&b.at).then_with(|| locale_compare(&a.id, &b.id)));
    Ok(comments.split_off(comments.len().saturating_sub(MAX_COMMENTS)))
}

/// Whether a person wrote the comment: it is no bot's, it has text, and it is not Milo's own tier comment, which shows a
/// judgment and is never feedback.
fn is_human(comment: &Value) -> Result<bool, WrongShape> {
    let is_bot = word(item_child(comment, "user")?.member("type")) == "Bot";
    let has_text = |body: &JsStr| !body.trim().is_empty() && !body.contains(TIER_COMMENT_MARKER);
    Ok(!is_bot && comment.member("body").as_js().is_some_and(has_text))
}

fn comment(item: &Value, source: &str, time: &str, kind: PullCommentKind) -> Result<PullComment, WrongShape> {
    let login = item_child(item, "user")?.member("login");
    let body = prefix_utf16(js::string(item.member("body")), MAX_BODY);
    // A time that cannot be read counts as the oldest.
    let at = date_parse(&written(item.member(time)));
    Ok(PullComment {
        id: format!("{source}-{}", written(item.member("id"))),
        author: if login.is_nullish() { "unknown".into() } else { written(login) },
        body: body.well_formed().into_owned(),
        at: if at.is_finite() { at } else { 0.0 },
        ..PullComment::new(kind)
    })
}
