//! One side of a UI test report: a project's application and headless Chromium in one isolated command, driven through
//! the declared steps of each test ([`uitest`]) over the browser's DevTools pipe ([`cdp`]).

pub mod cdp;
pub mod uitest;
