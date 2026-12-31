//! Reads front matter the way Symphony reads a workflow file: what it does not take has no effect and is named, instead
//! of refusing the definition.

use cstore::{CheckKind, FactoryAdjustment, FactoryGoal};
use domain::{
    Bounds, FACTORY_HOOK_TIMEOUT_MS, FACTORY_READ_TIMEOUT_MS, FACTORY_RETRY_BACKOFF_MS, FACTORY_STALL_MS,
    FACTORY_TURNS,
};
use jsjson::{JsStr, JsString};

use crate::number;
use crate::schema::{DEFINITION, state_name};
use crate::settings::{BY_STATE, CONCURRENCY, MAX_CONCURRENCY, POLL_MS, TURN_TIMEOUT_MS};
use crate::validator::Shape;
use crate::values::{Js, Members, Refused, ValueId, Values};

/// How many keys are named at most, of those ignored and of those adjusted.
const REPORTED_MAX: usize = 50;

/// How many code points of a key are named.
const REPORTED_KEY_MAX: usize = 200;

/// The keys of Symphony that Milo deliberately does not take. The tracker and its credentials live in the project's
/// connections, the workspace in the task session, and the command of Codex, its approvals and its sandbox are fixed.
const IGNORED: [&str; 12] = [
    "tracker.kind",
    "tracker.provider",
    "tracker.endpoint",
    "tracker.api_key",
    "tracker.project_slug",
    "workspace",
    "codex.command",
    "codex.approval_policy",
    "codex.thread_sandbox",
    "codex.turn_sandbox_policy",
    "server",
    "worker",
];

/// The keys that only the other goal takes.
fn ignored_by(goal: FactoryGoal) -> &'static [&'static str] {
    match goal {
        FactoryGoal::Product => &["schedule"],
        FactoryGoal::Factory => &[
            "requiredCi",
            "tracker",
            "landing",
            "preview",
            "uiTest",
            "polling",
            "agent.max_concurrent_agents",
            "agent.max_concurrent_agents_by_state",
        ],
    }
}

/// Front matter as it is judged, with what reading it changed.
#[derive(Default)]
pub(crate) struct Readable {
    pub members: Members,
    /// The keys that have no effect: those of Symphony that Milo does not take, those Milo does not know, a concurrency
    /// limit by state that Symphony ignores, and the kind of a check that is none of Milo's (the check is one of kind
    /// `other`).
    pub ignored: Vec<JsString>,
    /// The numbers of Symphony that were moved to the nearest bound of Milo's range.
    pub adjusted: Vec<FactoryAdjustment>,
}

/// Reads the mapping of a front matter for a goal.
pub(crate) fn readable(values: &mut Values, mapping: Members, goal: FactoryGoal) -> Result<Readable, Refused> {
    let mut readable = Readable { members: mapping, ..Readable::default() };
    readable.drop_ignored(values, goal);
    let members = std::mem::take(&mut readable.members);
    if let Some(shape) = DEFINITION.shape() {
        readable.members = readable.known(values, members, shape, "".as_ref())?;
    }
    readable.keep_valid_limits(values);
    readable.keep_valid_check_kinds(values);
    readable.move_into_ranges(values);
    Ok(readable)
}

impl Readable {
    fn ignore<const N: usize>(&mut self, key: [&JsStr; N]) {
        if self.ignored.len() < REPORTED_MAX {
            self.ignored.push(named(&joined(key)));
        }
    }

    fn adjust<const N: usize>(&mut self, key: [&JsStr; N], value: f64) {
        if self.adjusted.len() < REPORTED_MAX {
            self.adjusted.push(FactoryAdjustment { key: named(&joined(key)).well_formed().into_owned(), value });
        }
    }

    /// A copy of the object under a key, to change.
    fn section(&self, values: &mut Values, key: &str) -> Option<Members> {
        self.members.get(key).and_then(|id| values.spread(id))
    }

    fn drop_ignored(&mut self, values: &mut Values, goal: FactoryGoal) {
        for key in IGNORED.iter().chain(ignored_by(goal)) {
            let Some((top, child)) = key.split_once('.') else {
                if self.members.has(key) {
                    self.members.delete(key);
                    self.ignore([key.as_ref()]);
                }
                continue;
            };
            if let Some(mut section) = self.section(values, top).filter(|section| section.has(child)) {
                section.delete(child);
                put_section(values, &mut self.members, top, section);
                self.ignore([key.as_ref()]);
            }
        }
    }

    /// The members without those the shape does not know, at every level.
    fn known(
        &mut self,
        values: &mut Values,
        members: Members,
        shape: &Shape,
        path: &JsStr,
    ) -> Result<Members, Refused> {
        // Aliases can name one mapping many times.
        values.spend(members.len())?;
        let mut known = Members::default();
        for (key, value) in members {
            let Some((_, schema)) = shape.iter().find(|(field, _)| key == *field) else {
                self.ignore([path, &key]);
                continue;
            };
            let path = || joined([path, &key, ".".as_ref()]);
            let object = values.spread(value).filter(|object| !object.is_empty());
            if let Some(shape) = schema.shape()
                && let Some(section) = object
            {
                let section = self.known(values, section, shape, &path())?;
                put_section(values, &mut known, &key, section);
            } else if let Some(shape) = schema.entry_shape()
                && let Some(entries) = values.object(value).cloned()
            {
                let path = path();
                let mut record = Members::default();
                for (name, entry) in entries {
                    let entry = match values.object(entry).cloned() {
                        Some(entry) => {
                            let entry = self.known(values, entry, shape, &joined([&path, &name, ".".as_ref()]))?;
                            values.push(Js::Object(Box::new(entry)))
                        }
                        None => entry,
                    };
                    record.set(name, entry);
                }
                known.set(key, values.push(Js::Object(Box::new(record))));
            } else if let Some(shape) = schema.item_shape()
                && let Some(items) = values.list(value).map(<[ValueId]>::to_vec)
            {
                let path = path();
                values.spend(items.len())?;
                let mut list = Vec::with_capacity(items.len());
                for (index, item) in items.into_iter().enumerate() {
                    list.push(match values.spread(item) {
                        Some(item) => {
                            let index = JsString::from(format!("{index}."));
                            let item = self.known(values, item, shape, &joined([&path, &index]))?;
                            values.push(Js::Object(Box::new(item)))
                        }
                        None => item,
                    });
                }
                known.set(key, values.push(Js::List(list)));
            } else {
                known.set(key, value);
            }
        }
        Ok(known)
    }

    /// Drops each concurrency limit by state that Symphony ignores (one of a state that is no name of a state, or that is
    /// no positive whole number) and moves a limit past the service's cap to it. Without a limit left the map goes, so
    /// that the installation's limits hold.
    fn keep_valid_limits(&mut self, values: &mut Values) {
        let Some(mut agent) = self.section(values, "agent") else { return };
        let limits = agent.get(BY_STATE).and_then(|id| values.spread(id));
        let Some(limits) = limits.filter(|limits| !limits.is_empty()) else { return };
        let mut kept = Members::default();
        for (state, limit) in limits {
            let key = ["agent.".as_ref(), BY_STATE.as_ref(), ".".as_ref(), &*state];
            let mut issues = Vec::new();
            let name = values.push(Js::String(state.clone()));
            state_name().judge(values, Some(name), &mut issues);
            let Some(limit) = integer(values, limit).filter(|limit| issues.is_empty() && *limit > 0.0) else {
                self.ignore(key);
                continue;
            };
            let cap = MAX_CONCURRENCY as f64;
            if limit > cap {
                self.adjust(key, cap);
            }
            kept.set(state, values.push(Js::Number(limit.min(cap))));
        }
        put_section(values, &mut agent, BY_STATE, kept);
        put_section(values, &mut self.members, "agent", agent);
    }

    /// Drops the kind of a check that is none of Milo's. A kind never changes how a check runs or is judged.
    fn keep_valid_check_kinds(&mut self, values: &mut Values) {
        let Some(checks) = self.members.get("checks") else { return };
        let Some(mut list) = values.list(checks).map(<[ValueId]>::to_vec) else { return };
        for (index, item) in list.iter_mut().enumerate() {
            let Some(kind) = values.object(*item).and_then(|check| check.get("kind")) else { continue };
            let is_known = |kind: &JsStr| kind.to_str().is_some_and(|kind| CheckKind::parse(kind).is_some());
            if values.string(kind).is_some_and(is_known) {
                continue;
            }
            let Some(mut check) = values.object(*item).cloned() else { continue };
            check.delete("kind");
            *item = values.push(Js::Object(Box::new(check)));
            self.ignore(["checks.".as_ref(), index.to_string().as_ref(), ".kind".as_ref()]);
        }
        self.members.set("checks", values.push(Js::List(list)));
    }

    /// Moves each whole number of Symphony that Symphony takes and Milo's range does not to the nearest bound. A stall time
    /// of 0 or less turns the judgement of quiet time off, as in Symphony, and reads as 0. What Symphony refuses stays, for
    /// the schema to refuse.
    fn move_into_ranges(&mut self, values: &mut Values) {
        const RANGES: [(&str, &str, Bounds); 8] = [
            ("polling", "interval_ms", POLL_MS),
            ("agent", "max_concurrent_agents", CONCURRENCY),
            ("agent", "max_turns", FACTORY_TURNS),
            ("agent", "max_retry_backoff_ms", FACTORY_RETRY_BACKOFF_MS),
            ("codex", "stall_timeout_ms", FACTORY_STALL_MS),
            ("codex", "turn_timeout_ms", TURN_TIMEOUT_MS),
            ("codex", "read_timeout_ms", FACTORY_READ_TIMEOUT_MS),
            ("hooks", "timeout_ms", FACTORY_HOOK_TIMEOUT_MS),
        ];
        for (top, child, bounds) in RANGES {
            let Some(mut section) = self.section(values, top) else { continue };
            let Some(number) = section.get(child).and_then(|id| integer(values, id)) else { continue };
            let bound = if number > 0.0 {
                number.clamp(bounds.min as f64, bounds.max as f64)
            } else if child == "stall_timeout_ms" {
                0.0
            } else {
                continue;
            };
            if bound == number {
                continue;
            }
            section.set(child, values.push(Js::Number(bound)));
            put_section(values, &mut self.members, top, section);
            if number > 0.0 {
                self.adjust([top.as_ref(), ".".as_ref(), child.as_ref()], bound);
            }
        }
    }
}

/// Puts a changed section back. One that is left without a member goes, so that it inherits as an absent key does; an
/// empty one would clear the inherited settings.
fn put_section(values: &mut Values, members: &mut Members, key: impl AsRef<JsStr>, section: Members) {
    let key = key.as_ref();
    if section.is_empty() {
        members.delete(key);
    } else {
        members.set(key, values.push(Js::Object(Box::new(section))));
    }
}

/// The whole number a value is, or that a text of digits means.
fn integer(values: &Values, id: ValueId) -> Option<f64> {
    let number = values.number(id).or_else(|| values.string(id).and_then(number::from_whole_text));
    number.filter(|number| number.is_finite() && number.fract() == 0.0)
}

fn joined<const N: usize>(parts: [&JsStr; N]) -> JsString {
    let mut text = JsString::new();
    parts.iter().for_each(|part| text.push_str(*part));
    text
}

/// A key as it is named: its first code points.
fn named(key: &JsStr) -> JsString {
    let mut points = key.code_points();
    match points.nth(REPORTED_KEY_MAX - 1) {
        Some(_) => key.slice_bytes(0, points.offset()).into(),
        None => key.into(),
    }
}
