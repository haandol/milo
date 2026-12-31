use std::fmt;

use base::{Error, Result, ResultExt, bail, err};

#[derive(Clone, Debug, PartialEq)]
struct Code(&'static str);

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Code {}

#[derive(Clone, Debug, PartialEq)]
struct Other;

impl fmt::Display for Other {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("other")
    }
}

impl std::error::Error for Other {}

#[test]
fn an_error_states_and_keeps_its_causes() {
    let failed: Result<(), Code> = Err(Code("stale"));
    let error = failed.context("write the run").with_context(|| "step 3").unwrap_err();
    assert_eq!(error.to_string(), "step 3: write the run: stale");
    assert_eq!(error.find::<Code>(), Some(&Code("stale")));
    assert!(error.is(&Code("stale")) && !error.is(&Code("other")) && !error.has::<Other>());

    let joined = Error::join([err!("first"), Other.into(), error.clone()]).unwrap();
    assert_eq!(joined.to_string(), "first\nother\nstep 3: write the run: stale");
    assert!(joined.is(&Other) && joined.is(&Code("stale")));
    assert!(Error::join([]).is_none());
    assert!(error.same(&error.clone()) && !error.same(&joined));
}

#[test]
fn causes_are_found_through_a_type_that_wraps_them() {
    #[derive(Debug)]
    struct Outer(Box<dyn std::error::Error + Send + Sync>);
    impl fmt::Display for Outer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("outer")
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&*self.0)
        }
    }
    let inner = Error::from(Code("inner")).context("while reading");
    let outer = Error::from(Outer(Box::new(inner.clone().into_std())));
    assert!(outer.is(&Code("inner")));
    // An error lent to the standard trait is the same error when it comes back.
    assert!(Error::from(inner.clone().into_std()).same(&inner));
}

#[test]
fn bail_returns_a_text() {
    let refuse = |n: i32| -> Result<i32> {
        if n > 1 {
            bail!("no {n}");
        }
        Ok(n)
    };
    assert_eq!(refuse(1).unwrap(), 1);
    assert_eq!(refuse(2).unwrap_err().to_string(), "no 2");
}
