use serde::Serialize;
use serde::de::DeserializeOwned;

/// A type that is what one document of its contract describes.
pub trait Document: DeserializeOwned + Serialize {
    /// The document's name.
    const NAME: &'static str;
}

/// Work with the type of a document whose name is known only at run time.
pub trait DocumentWork {
    type Answer;
    fn with<T: Document>(self) -> Self::Answer;
}

/// States the document of each generated type that is one's own.
#[macro_export]
macro_rules! documents {
    ($($kind:ident = $name:literal),* $(,)?) => {
        $(impl $crate::Document for $kind {
            const NAME: &'static str = $name;
        })*

        /// The documents that have a type of their own.
        pub const TYPED: &[&str] = &[$($name),*];

        /// Does the work with the type of the named document; None when the document has no type of its own.
        pub fn with_document<W: $crate::DocumentWork>(name: &str, work: W) -> Option<W::Answer> {
            match name {
                $($name => Some(work.with::<$kind>()),)*
                _ => None,
            }
        }
    };
}
