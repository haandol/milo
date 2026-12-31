//! What of a request the gateway forwards.

use std::fmt;

use bytes::Bytes;
use domain::{Code, ensure};
use indexmap::IndexMap;
use jsjson::Value;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// The types of tools a forwarded request may declare, at the top, in an input item or in a namespace. A hosted tool such
/// as web search would let the provider act outside the sandbox.
const FORWARDED_TOOLS: [&str; 3] = ["function", "custom", "namespace"];

/// Checks a Responses request and answers the body the gateway forwards: the request's own members in their order, each
/// with the very text it was sent with, and `store` set to false. The request must be a JSON object for `model` with an
/// input list, not in the background, and declare only [`FORWARDED_TOOLS`]; any other is `invalid_input`.
pub(crate) fn forward_body(request: &[u8], model: &str) -> base::Result<Bytes> {
    let text = js::valid_utf8(request);
    let checked = jsjson::parse(&*text).map_err(|_| Code::InvalidInput)?;
    ensure(is_forwardable(&checked, model), Code::InvalidInput)?;
    // The values are never written anew: a number would lose the spelling it was sent with.
    let mut members: IndexMap<String, &RawValue> = serde_json::from_str(&text).map_err(|_| Code::InvalidInput)?;
    let holders = ["input", "tools"].iter().filter_map(|name| members.get(*name));
    ensure(holders.into_iter().all(|list| are_unambiguous(list)), Code::InvalidInput)?;
    members.insert("store".to_owned(), RawValue::FALSE);
    Ok(serde_json::to_vec(&members).map_err(|_| Code::InvalidInput)?.into())
}

fn is_forwardable(request: &Value, model: &str) -> bool {
    let is_for_model = request.member("model").as_js().is_some_and(|name| name == model);
    let is_in_background = *request.member("background") == Value::Bool(true);
    // An input item can declare tools too (`additional_tools`, `tool_search_output`).
    let has_input =
        request.member("input").as_array().is_some_and(|items| items.iter().all(declares_forwarded_tools));
    is_for_model && !is_in_background && has_input && declares_forwarded_tools(request)
}

/// Whether the `tools` of a request, an input item or a namespace are absent, null or a list of only
/// [`FORWARDED_TOOLS`], those of each namespace included.
fn declares_forwarded_tools(holder: &Value) -> bool {
    let is_forwarded = |tool: &Value| {
        let is_known = |kind| FORWARDED_TOOLS.iter().any(|forwarded| kind == *forwarded);
        tool.member("type").as_js().is_some_and(is_known) && declares_forwarded_tools(tool)
    };
    match holder.member("tools") {
        Value::Undefined | Value::Null => true,
        Value::Array(tools) => tools.iter().all(is_forwarded),
        _ => false,
    }
}

/// Whether each input item or tool of a list, those of a namespace included, states its type and its tools once. Of a
/// repeated member the check above reads the last one and the provider might read the first: a tool nobody checked.
fn are_unambiguous(list: &RawValue) -> bool {
    serde_json::from_str::<Option<Vec<&RawValue>>>(list.get())
        .is_ok_and(|holders| holders.into_iter().flatten().all(is_unambiguous))
}

fn is_unambiguous(holder: &RawValue) -> bool {
    if !holder.get().starts_with('{') {
        return true;
    }
    let Ok(Members(members)) = serde_json::from_str(holder.get()) else { return false };
    let is_stated_once = |name| members.iter().filter(|(member, _)| member == name).count() <= 1;
    let mut tools = members.iter().filter(|(member, _)| member == "tools");
    is_stated_once("type") && is_stated_once("tools") && tools.all(|(_, tools)| are_unambiguous(tools))
}

/// Every member of an object, repeated ones included.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Members<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Collect;
        impl<'de> Visitor<'de> for Collect {
            type Value = Vec<(String, &'de RawValue)>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                std::iter::from_fn(|| map.next_entry().transpose()).collect()
            }
        }
        deserializer.deserialize_map(Collect).map(Members)
    }
}
