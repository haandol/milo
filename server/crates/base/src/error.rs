//! Errors that keep what caused them.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Any error, with everything that caused it. Its text states the causes too, outermost first and separated by
/// `": "`, as each layer added them. Cloning shares the error, so one failure can be answered to every caller that
/// waited for it.
///
/// A caller decides by the kind of an error and never by its text: [`Error::find`] answers the first error of a type
/// anywhere among the causes, and [`Error::is`] whether one equals a given error.
#[derive(Clone)]
pub struct Error(Arc<Node>);

enum Node {
    /// One concrete error, with the causes its own `source` names.
    Typed(Box<dyn StdError + Send + Sync>),
    /// A text with the errors that caused it.
    Because { text: String, causes: Vec<Error> },
}

impl Error {
    /// An error that is only a text.
    pub fn msg(text: impl Into<String>) -> Error {
        Error(Arc::new(Node::Because { text: text.into(), causes: Vec::new() }))
    }

    /// An error of a concrete type.
    pub fn new(error: impl StdError + Send + Sync + 'static) -> Error {
        Error(Arc::new(Node::Typed(Box::new(error))))
    }

    /// This error as the cause of `text`: it reads `text: this error`.
    pub fn context(self, text: impl fmt::Display) -> Error {
        let text = format!("{text}: {self}");
        Error(Arc::new(Node::Because { text, causes: vec![self] }))
    }

    /// An error whose text is exactly `text` and whose causes are these.
    pub fn because(text: impl Into<String>, causes: impl IntoIterator<Item = Error>) -> Error {
        Error(Arc::new(Node::Because { text: text.into(), causes: causes.into_iter().collect() }))
    }

    /// The errors joined, one to a line; None when there is none.
    pub fn join(errors: impl IntoIterator<Item = Error>) -> Option<Error> {
        let causes: Vec<Error> = errors.into_iter().collect();
        if causes.is_empty() {
            return None;
        }
        let text = causes.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
        Some(Error::because(text, causes))
    }

    /// The first error of type `T` among this error and its causes, outermost first.
    pub fn find<T: StdError + 'static>(&self) -> Option<&T> {
        match &*self.0 {
            Node::Typed(error) => {
                let mut current: Option<&(dyn StdError + 'static)> = Some(&**error);
                while let Some(error) = current {
                    if let Some(found) = error.downcast_ref::<T>() {
                        return Some(found);
                    }
                    if let Some(found) = error.downcast_ref::<Shared>().and_then(|shared| shared.0.find::<T>()) {
                        return Some(found);
                    }
                    current = error.source();
                }
                None
            }
            Node::Because { causes, .. } => causes.iter().find_map(Error::find),
        }
    }

    /// Whether an error of type `T` is among this error and its causes.
    pub fn has<T: StdError + 'static>(&self) -> bool {
        self.find::<T>().is_some()
    }

    /// Whether this error or one of its causes equals `error`.
    pub fn is<T: StdError + PartialEq + 'static>(&self, error: &T) -> bool {
        match &*self.0 {
            Node::Typed(typed) => {
                let mut current: Option<&(dyn StdError + 'static)> = Some(&**typed);
                while let Some(cause) = current {
                    if cause.downcast_ref::<T>() == Some(error) {
                        return true;
                    }
                    if cause.downcast_ref::<Shared>().is_some_and(|shared| shared.0.is(error)) {
                        return true;
                    }
                    current = cause.source();
                }
                false
            }
            Node::Because { causes, .. } => causes.iter().any(|cause| cause.is(error)),
        }
    }

    /// Whether both are the same error, not only equal texts.
    pub fn same(&self, other: &Error) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// The error as a standard error, for the `source` of a type that wraps it. Its causes are still found through
    /// that type.
    pub fn into_std(self) -> Shared {
        Shared(self)
    }
}

/// An [`Error`] as a standard error (see [`Error::into_std`]).
#[derive(Clone, Debug)]
pub struct Shared(Error);

impl fmt::Display for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl StdError for Shared {}

impl<E: StdError + Send + Sync + 'static> From<E> for Error {
    fn from(error: E) -> Error {
        // An error that was only lent to the standard trait is itself again.
        let mut error = Some(error);
        let lent = (&mut error as &mut dyn std::any::Any).downcast_mut::<Option<Shared>>();
        if let Some(shared) = lent.and_then(Option::take) {
            return shared.0;
        }
        match error {
            Some(error) => Error::new(error),
            None => Error::msg(""),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            Node::Typed(error) => fmt::Display::fmt(error, f),
            Node::Because { text, .. } => f.write_str(text),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            Node::Typed(error) => fmt::Debug::fmt(error, f),
            Node::Because { text, causes } if causes.is_empty() => fmt::Debug::fmt(text, f),
            Node::Because { text, causes } => f.debug_tuple(text).field(causes).finish(),
        }
    }
}

/// Adds what was being done to a failure.
pub trait ResultExt<T> {
    fn context(self, text: impl fmt::Display) -> Result<T>;
    fn with_context<D: fmt::Display>(self, text: impl FnOnce() -> D) -> Result<T>;
}

impl<T, E: Into<Error>> ResultExt<T> for std::result::Result<T, E> {
    fn context(self, text: impl fmt::Display) -> Result<T> {
        self.map_err(|error| error.into().context(text))
    }

    fn with_context<D: fmt::Display>(self, text: impl FnOnce() -> D) -> Result<T> {
        self.map_err(|error| error.into().context(text()))
    }
}

/// An [`Error`] that is a formatted text: `err!("no {name}")`.
#[macro_export]
macro_rules! err {
    ($($text:tt)*) => {
        $crate::Error::msg(format!($($text)*))
    };
}

/// Returns an [`Error`] that is a formatted text.
#[macro_export]
macro_rules! bail {
    ($($text:tt)*) => {
        return Err($crate::err!($($text)*))
    };
}
