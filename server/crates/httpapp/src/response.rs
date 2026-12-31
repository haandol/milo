use bytes::Bytes;

use base::Result;
use jsjson::{Object, Raw, Value};

use crate::cookies::{Cookie, CookieOptions};

/// The content type of a handler's value and of its failure. A refusal of the response check and the gateway's own
/// answers leave the charset out.
pub(crate) const JSON: &str = "application/json; charset=utf-8";

/// One answer header, its name in lower case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub name: &'static str,
    pub value: String,
}

/// What a handler answers.
pub enum Reply {
    /// A value as the body, as `JSON.stringify` writes it.
    Json(Value),
    /// A redirect to this URL, 302 unless the handler set another status.
    Redirect(String),
}

impl From<Value> for Reply {
    fn from(value: Value) -> Reply {
        Reply::Json(value)
    }
}

impl From<Object> for Reply {
    fn from(object: Object) -> Reply {
        Reply::Json(object.into())
    }
}

impl From<Raw> for Reply {
    fn from(stored: Raw) -> Reply {
        Reply::Json(stored.into())
    }
}

/// What a handler sets of the answer besides its body. A failure keeps the headers and cookies set before it.
#[derive(Default)]
pub struct Response {
    status: Option<u16>,
    headers: Vec<Header>,
    cookies: Vec<Cookie>,
}

/// A complete answer. It has no `Debug`, since its cookies and body hold credentials.
#[derive(Clone)]
pub struct Answer {
    pub status: u16,
    /// The headers in order, the cookies apart.
    pub headers: Vec<Header>,
    /// The value of each Set-Cookie header.
    pub cookies: Vec<String>,
    pub body: Bytes,
}

impl Answer {
    /// The header of the lower-case name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|header| header.name == name).map(|header| header.value.as_str())
    }

    /// The answer as a server sends it, each cookie in a Set-Cookie header of its own. It fails on a header or cookie
    /// that is not visible ASCII.
    pub(crate) fn into_http(self) -> http::Result<http::Response<Bytes>> {
        let mut response = http::Response::builder().status(self.status);
        for header in self.headers {
            response = response.header(header.name, header.value);
        }
        for cookie in self.cookies {
            response = response.header(http::header::SET_COOKIE, cookie);
        }
        response.body(self.body)
    }
}

impl Response {
    pub fn set_status(&mut self, status: u16) {
        self.status = Some(status);
    }

    /// The status, 200 until another one is set.
    pub(crate) fn status(&self) -> u16 {
        self.status.unwrap_or(200)
    }

    /// Sets a header by its lower-case name; a header the response has keeps its place.
    pub fn set_header(&mut self, name: &'static str, value: impl Into<String>) {
        let value = value.into();
        match self.headers.iter_mut().find(|header| header.name == name) {
            Some(header) => header.value = value,
            None => self.headers.push(Header { name, value }),
        }
    }

    /// Sets a cookie; one of the same name and path keeps its place.
    pub fn set_cookie(&mut self, name: &'static str, value: impl Into<String>, options: CookieOptions) {
        self.put_cookie(Cookie::new(name, value.into(), options));
    }

    /// Makes the browser drop the cookie of this name and path, "/" when the options name none.
    pub fn clear_cookie(&mut self, name: &'static str, options: CookieOptions) {
        self.put_cookie(Cookie::clearing(name, options));
    }

    fn put_cookie(&mut self, cookie: Cookie) {
        match self.cookies.iter_mut().find(|other| cookie.replaces(other)) {
            Some(other) => *other = cookie,
            None => self.cookies.push(cookie),
        }
    }

    /// Takes over the handler's reply and answers the body it makes.
    pub(crate) fn reply(&mut self, reply: Reply) -> Result<Bytes> {
        match reply {
            Reply::Json(value) => {
                let body = jsjson::stringify(&value)?;
                self.set_header("content-type", JSON);
                Ok(body.into())
            }
            Reply::Redirect(url) => {
                self.status.get_or_insert(302);
                self.set_header("location", url);
                Ok(Bytes::new())
            }
        }
    }

    pub(crate) fn answer(self, body: Bytes) -> Answer {
        let status = self.status();
        let cookies = self.cookies.iter().map(Cookie::serialize).collect();
        Answer { status, headers: self.headers, cookies, body }
    }
}
