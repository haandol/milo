//! Functions as Lambda runs them: each test is a process of its own that talks to a Runtime API of the test. The process
//! is this test program again, running only one of the ignored tests below.

testmods::dir!("tests/it");
