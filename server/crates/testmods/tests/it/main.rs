//! The macro on this directory itself, and on a crate of its own whose directory changes.

testmods::dir!("tests/it");

/// What the modules of this program share.
const SHARED: &str = "shared";

#[test]
fn the_modules_are_those_of_the_program() {
    assert_eq!(first::SAYS, second::says());
    assert_eq!(nested::SAYS, SHARED);
}
