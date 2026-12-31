use std::fmt;

use cstore::{Document, FactoryGoal};
use jsjson::{Object, Value};
use schemaset::DocumentWork;

use crate::roundtrip::{records_in_order, same_json, well_formed};

/// What the server makes of an instance, undefined where only the judgement counts, or why it refuses it.
pub type Judgement = Result<Value, Refused>;

/// Judges an instance, given as its JSON, of what the name stands for in a contract.
pub type Judge = fn(&str, &str) -> Judgement;

pub struct Refused {
    pub error: String,
    /// What the refusal is about, undefined when its text says it all.
    pub value: Value,
}

impl Refused {
    fn with(self, value: Value) -> Refused {
        Refused { value, ..self }
    }
}

impl<E: fmt::Display> From<E> for Refused {
    fn from(error: E) -> Refused {
        Refused { error: error.to_string(), value: Value::Undefined }
    }
}

/// The judge of the named contract.
pub fn of(contract: &str) -> Option<Judge> {
    Some(match contract {
        "runtime" => |name, json| Ok(cruntime::validate(name, json.as_bytes()).map(|()| Value::Undefined)?),
        "http/auth" => |name, json| Ok(chttp::validate(name, json.as_bytes()).map(|()| Value::Undefined)?),
        "store" => |kind, body| {
            cstore::with_document(kind, ReadAndWrite(body))
                .unwrap_or_else(|| Err(cstore::UnknownKind(kind.to_owned()).into()))
        },
        "definition" => definition,
        _ => return None,
    })
}

/// Reads the body of a record as its type and writes it again.
struct ReadAndWrite<'a>(&'a str);

impl DocumentWork for ReadAndWrite<'_> {
    type Answer = Judgement;

    fn with<T: Document>(self) -> Judgement {
        let record: T = cstore::decode(self.0.as_bytes()).map_err(|error| format!("invalid: {error}"))?;
        let written = jsjson::parse(jsjson::encode(&record)?)?;
        let original = well_formed(&jsjson::parse(self.0)?);
        let kept = same_json(&original, &written)
            .map_err(|fault| format!("changed by its type: {fault}").into())
            .and_then(|()| Ok(records_in_order(&record, &original)?));
        match kept {
            Ok(()) => Ok(written),
            Err(refused) => Err(Refused::with(refused, written)),
        }
    }
}

fn definition(goal: &str, json: &str) -> Judgement {
    let goal = FactoryGoal::parse(goal).ok_or_else(|| format!("{goal:?} is no goal of a factory"))?;
    let text = jsjson::parse(json)?;
    let text = text.as_js().ok_or("the definition is no text")?.well_formed();
    match profile_domain::parse_definition(&*text, goal) {
        Ok(parsed) => Ok(Object::new()
            .with("definition", jsjson::to_value(&parsed.definition)?)
            .with("body", parsed.body)
            .with("ignored", jsjson::to_value(&parsed.ignored)?)
            .with("adjusted", jsjson::to_value(&parsed.adjusted)?)
            .into()),
        Err(problems) => Err(Refused::from("refused").with(jsjson::to_value(&problems)?)),
    }
}
