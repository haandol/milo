//! What the recordings of the rules' behaviour share.

use jsjson::{JsStr, Object, Value};
use serde::de::DeserializeOwned;

/// The value with every object's members sorted, so that answers compare by content.
pub fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(members) => {
            let mut keys: Vec<&JsStr> = members.keys().collect();
            keys.sort();
            keys.into_iter().map(|key| (key, sorted(members.member(key)))).collect::<Object>().into()
        }
        _ => value.clone(),
    }
}

pub fn decode<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("the recording decodes")
}

/// A recording of rule calls: each case names the rule, its arguments and its answer.
pub struct Recording {
    pub root: Value,
    answer: fn(&str, &Value) -> Value,
}

impl Recording {
    pub fn new(json: &str, answer: fn(&str, &Value) -> Value) -> Recording {
        Recording { root: jsjson::parse(json).expect("the recording is JSON"), answer }
    }

    /// Reads the rule's answers as sets, which the recording lists as they were found.
    pub fn with_unordered(mut self, call: &str) -> Recording {
        let cases = self.root.as_object_mut().and_then(|root| root.get_mut("cases")).and_then(Value::as_array_mut);
        let is_unordered = |case: &&mut Value| case.member("call").as_js().is_some_and(|text| text == call);
        for case in cases.expect("the recording has cases").iter_mut().filter(is_unordered) {
            let mut paths: Vec<String> = decode(case.member("result"));
            paths.sort();
            case.as_object_mut().unwrap().set("result", paths);
        }
        self
    }

    fn cases(&self) -> &[Value] {
        self.root.member("cases").as_array().expect("the recording has cases")
    }

    /// Checks that a case is answered as recorded.
    fn replay(&self, case: &Value) -> Value {
        let call = case.member("call").as_js().and_then(JsStr::to_str).expect("a case names its rule");
        let answer = (self.answer)(call, case.member("args"));
        assert_eq!(sorted(&answer), sorted(case.member("result")), "{call} {:?}", case.member("name"));
        answer
    }

    pub fn replay_all(&self, at_least: usize) {
        assert!(self.cases().len() >= at_least, "only {} cases", self.cases().len());
        for case in self.cases() {
            self.replay(case);
        }
    }

    pub fn arguments(&self, call: &str, name: &str) -> &Value {
        self.case(call, name).member("args")
    }

    /// The rule's answer to the named case, which is the recorded one.
    pub fn answer<T: DeserializeOwned>(&self, call: &str, name: &str) -> T {
        decode(&self.replay(self.case(call, name)))
    }

    fn case(&self, call: &str, name: &str) -> &Value {
        let is_named = |case: &&Value| {
            case.member("call").as_js().is_some_and(|text| text == call)
                && case.member("name").as_js().is_some_and(|text| text == name)
        };
        self.cases().iter().find(is_named).unwrap_or_else(|| panic!("no {call} case {name:?}"))
    }
}
