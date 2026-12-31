use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::Method;
use tokio::sync::OnceCell;

use base::Result;
use domain::Code;
use jsjson::{Object, Value};

use crate::url::parse_query;
use crate::{BODY_LIMIT, cookies};

/// Request headers by their lower-case names, the values of a repeated one joined.
pub type Headers = HashMap<String, String>;

/// The path parameters of a matched route by their names.
pub(crate) type Params = HashMap<String, String>;

/// One request as the application receives it. It has no `Debug`, since its headers and body hold credentials.
pub struct Request {
    pub method: Method,
    /// The path and the query string.
    pub url: String,
    pub headers: Headers,
    pub body: Bytes,

    query: BTreeMap<String, Vec<String>>,
    route: Option<Matched>,
    /// The body as text, when it has a type the application reads.
    text: Option<String>,
    memo: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

/// The route a request reached.
pub(crate) struct Matched {
    pub(crate) pattern: String,
    pub(crate) params: Params,
}

impl Request {
    pub fn new(method: Method, url: impl Into<String>, headers: Headers, body: impl Into<Bytes>) -> Request {
        let url = url.into();
        let query = url.split_once('?').map(|(_, query)| parse_query(query)).unwrap_or_default();
        Request { method, url, headers, body: body.into(), query, route: None, text: None, memo: Mutex::default() }
    }

    /// The URL without its query string.
    pub(crate) fn path(&self) -> &str {
        self.url.split_once('?').map_or(&self.url, |(path, _)| path)
    }

    pub(crate) fn matched(&mut self, route: Matched) {
        self.route = Some(route);
    }

    /// Whether the method only reads (GET, HEAD and OPTIONS), so another site may start the request.
    pub fn is_safe(&self) -> bool {
        matches!(self.method, Method::GET | Method::HEAD | Method::OPTIONS)
    }

    /// The pattern of the matched route, such as "/api/projects/:projectId"; None when no route matched.
    pub fn route(&self) -> Option<&str> {
        self.route.as_ref().map(|route| route.pattern.as_str())
    }

    /// The path parameter of the matched route; None when the route has no such parameter.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.route.as_ref()?.params.get(name).map(String::as_str)
    }

    /// The header of the lower-case name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        cookies::parse(self.header("cookie")?).remove(name)
    }

    /// The query parameter's only value; None when it is absent or repeated.
    pub fn query(&self, name: &str) -> Option<&str> {
        match self.query.get(name)?.as_slice() {
            [value] => Some(value),
            _ => None,
        }
    }

    /// The query as an object, its names sorted: each parameter's value, or the list of its values when the query
    /// repeats it.
    pub fn query_value(&self) -> Object {
        let value = |values: &Vec<String>| match values.as_slice() {
            [value] => Value::from(value),
            values => Value::from(values),
        };
        self.query.iter().map(|(name, values)| (name, value(values))).collect()
    }

    /// The body as `JSON.parse` reads it, undefined when the request has none. A text that is no JSON is refused as
    /// invalid input here, not before the route runs, so that a caller is authenticated first.
    pub fn json_body(&self) -> Result<Value> {
        match &self.text {
            Some(text) => jsjson::parse(text).map_err(|_| Code::InvalidInput.error()),
            None => Ok(Value::Undefined),
        }
    }

    /// The value of type `T` kept for this request. It is made once: who asks while it is made waits for it.
    pub async fn memo<T: Clone + Send + Sync + 'static>(&self, make: impl Future<Output = T>) -> T {
        let cell = self
            .memo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(OnceCell::<T>::new()))
            .clone();
        let cell = cell.downcast::<OnceCell<T>>().expect("a cell is kept by the type it holds");
        cell.get_or_init(|| make).await.clone()
    }

    /// Reads the body of a method that has one as text. A body of another type than JSON or plain text is refused,
    /// except on a path no route has, which is not found whatever was sent; one past the limit is always refused.
    pub(crate) fn read_body(&mut self) -> Result<()> {
        if !matches!(self.method, Method::DELETE | Method::OPTIONS | Method::PATCH | Method::POST | Method::PUT) {
            return Ok(());
        }
        let readable = match self.header("content-type") {
            Some(content_type) => {
                matches!(media_type(content_type).as_deref(), Some("application/json" | "text/plain"))
            }
            None if self.states_body() => false,
            None => return Ok(()),
        };
        if !readable {
            return domain::ensure(self.route.is_none(), Code::InvalidInput);
        }
        let stated: Option<i64> = self.header("content-length").and_then(|length| length.parse().ok());
        let limit = BODY_LIMIT as i64;
        domain::ensure(
            self.body.len() <= BODY_LIMIT && stated.is_none_or(|length| length <= limit),
            Code::InvalidInput,
        )?;
        self.text = Some(jsjson::decode_utf8(&self.body).into_owned());
        Ok(())
    }

    /// Whether the headers say that a body follows.
    fn states_body(&self) -> bool {
        self.headers.contains_key("transfer-encoding")
            || self.header("content-length").is_some_and(|length| length != "0")
    }
}

/// The lower-case media type a Content-Type header states; None when the header is no valid one.
pub(crate) fn media_type(header: &str) -> Option<String> {
    const SPACE: [char; 6] = [' ', '\t', '\n', '\r', '\u{b}', '\u{c}'];
    let token = |text: &str| {
        !text.is_empty()
            && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&byte))
    };
    let media = header.split(';').next()?.to_ascii_lowercase();
    let (kind, subtype) = media.split_once('/')?;
    let (kind, subtype) = (kind.trim_start_matches(SPACE), subtype.trim_end_matches(SPACE));
    (token(kind) && token(subtype)).then(|| format!("{kind}/{subtype}"))
}
