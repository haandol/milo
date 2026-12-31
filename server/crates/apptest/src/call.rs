use std::ops::Deref;

use httpapp::{Answer, Headers, Method, Request, request_target};
use jsjson::{Object, Value};

/// The token of the installation's operator.
pub const ADMIN_TOKEN: &str = "test-admin-token";

/// The token of the user [`Installation::user`](crate::Installation::user) makes.
pub fn token(user_id: &str) -> String {
    format!("test-{user_id}-token")
}

/// A request to the API, by the installation's operator unless told otherwise.
pub struct Call {
    method: Method,
    target: String,
    headers: Headers,
    body: String,
}

/// A request to this path below `/api`.
pub fn get(path: &str) -> Call {
    Call::new(Method::GET, path)
}

pub fn post(path: &str) -> Call {
    Call::new(Method::POST, path)
}

pub fn put(path: &str) -> Call {
    Call::new(Method::PUT, path)
}

pub fn patch(path: &str) -> Call {
    Call::new(Method::PATCH, path)
}

pub fn delete(path: &str) -> Call {
    Call::new(Method::DELETE, path)
}

impl Call {
    fn new(method: Method, path: &str) -> Call {
        Call::to(method, &format!("/api{path}"))
    }

    /// A request to this path of the installation.
    pub fn to(method: Method, target: &str) -> Call {
        let call = Call { method, target: target.to_owned(), headers: Headers::new(), body: String::new() };
        call.header("host", "localhost:80").with_token(ADMIN_TOKEN)
    }

    pub fn json(self, body: impl Into<Value>) -> Call {
        self.text(body.into().to_json())
    }

    /// A body of the JSON content type that need not be JSON.
    pub fn text(mut self, body: impl Into<String>) -> Call {
        self.body = body.into();
        let length = self.body.len().to_string();
        self.header("content-type", "application/json").header("content-length", length)
    }

    /// By the user [`Installation::user`](crate::Installation::user) made with this id.
    pub fn by(self, user_id: &str) -> Call {
        self.with_token(&token(user_id))
    }

    pub fn with_token(self, token: &str) -> Call {
        self.header("authorization", format!("Bearer {token}"))
    }

    pub fn anonymous(mut self) -> Call {
        self.headers.remove("authorization");
        self
    }

    /// The header of the lower-case name.
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Call {
        self.headers.insert(name.to_owned(), value.into());
        self
    }

    pub fn request(self) -> Request {
        Request::new(self.method, request_target(&self.target), self.headers, self.body)
    }
}

/// What the API answered.
pub struct Reply(pub(crate) Answer);

impl Deref for Reply {
    type Target = Answer;

    fn deref(&self) -> &Answer {
        &self.0
    }
}

impl Reply {
    pub fn body(&self) -> &str {
        std::str::from_utf8(&self.body).expect("a text body")
    }

    /// The body, which must be a JSON object.
    pub fn object(&self) -> Object {
        jsjson::decode(&self.body).unwrap_or_else(|_| panic!("the body is no object: {}", self.body()))
    }

    /// The code of a public failure; empty for a success and for what no route serves.
    pub fn code(&self) -> String {
        if self.status < 400 {
            return String::new();
        }
        let body = jsjson::parse_bytes(&self.body).unwrap_or_default();
        body.member("error").member("code").as_js().map(ToString::to_string).unwrap_or_default()
    }

    /// Fails the test unless the answer has the status and the [`code`](Reply::code).
    #[track_caller]
    pub fn expect(self, status: u16, code: &str) -> Reply {
        assert_eq!((self.status, &*self.code()), (status, code), "{}", self.body());
        self
    }

    /// The object of a success.
    #[track_caller]
    pub fn given(self) -> Object {
        self.expect(200, "").object()
    }
}
