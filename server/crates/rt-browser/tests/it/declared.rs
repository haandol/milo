//! The steps, tests and launches the sides are given.

use cruntime::{
    Action, By, FactorySettingsUiTestLogin, From, UiAssert, UiAssertKind, UiStep, UiStepKey, UiStepState, UiTarget,
    UiTest, UiValue,
};
use domain::UiAccountValue;

pub fn member() -> UiAccountValue {
    account("member", "member@example.test", "s3cret-local-pass")
}

pub fn account(name: &str, username: &str, password: &str) -> UiAccountValue {
    UiAccountValue { name: name.to_owned(), username: username.to_owned(), password: password.to_owned() }
}

pub fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// A test without an account.
pub fn test(scenario: &str, steps: impl Into<Vec<UiStep>>) -> UiTest {
    UiTest { account: None, scenario_id: scenario.to_owned(), steps: steps.into() }
}

/// A test signed in as [`member`].
pub fn test_of_member(scenario: &str, steps: impl Into<Vec<UiStep>>) -> UiTest {
    UiTest { account: Some("member".to_owned()), ..test(scenario, steps) }
}

/// The sign-in of the stand-in application.
pub fn login(success: Option<UiAssert>) -> FactorySettingsUiTestLogin {
    FactorySettingsUiTestLogin {
        route: "/login".to_owned(),
        username: by_name("Email"),
        password: by_name("Password"),
        submit: by_role("button", "Sign in"),
        success,
    }
}

pub fn by_role(role: &str, name: &str) -> UiTarget {
    UiTarget { role: Some(role.to_owned()), name: Some(name.to_owned()), ..UiTarget::new(By::Role) }
}

pub fn by_name(name: &str) -> UiTarget {
    UiTarget { name: Some(name.to_owned()), ..UiTarget::new(By::Name) }
}

pub fn by_test_id(id: &str) -> UiTarget {
    UiTarget { test_id: Some(id.to_owned()), ..UiTarget::new(By::TestId) }
}

pub fn go_to(route: &str) -> UiStep {
    UiStep { route: Some(route.to_owned()), ..UiStep::new(Action::Goto) }
}

pub fn click(target: UiTarget) -> UiStep {
    UiStep { target: Some(target), ..UiStep::new(Action::Click) }
}

pub fn fill(target: UiTarget, value: UiValue) -> UiStep {
    UiStep { target: Some(target), value: Some(value), ..UiStep::new(Action::Fill) }
}

pub fn text(text: &str) -> UiValue {
    UiValue { text: Some(text.to_owned()), ..UiValue::new(From::Text) }
}

pub fn press(key: UiStepKey) -> UiStep {
    UiStep { key: Some(key), ..UiStep::new(Action::Press) }
}

pub fn wait_for(target: UiTarget, state: UiStepState) -> UiStep {
    UiStep { target: Some(target), state: Some(state), ..UiStep::new(Action::WaitFor) }
}

pub fn screenshot(label: &str) -> UiStep {
    UiStep { label: Some(label.to_owned()), ..UiStep::new(Action::Screenshot) }
}

pub fn expect(assert: UiAssert) -> UiStep {
    UiStep { assert: Some(assert), ..UiStep::new(Action::Expect) }
}

pub fn visible(target: UiTarget) -> UiStep {
    expect(UiAssert { target: Some(target), ..UiAssert::new(UiAssertKind::Visible) })
}

pub fn hidden(target: UiTarget) -> UiStep {
    expect(UiAssert { target: Some(target), ..UiAssert::new(UiAssertKind::Hidden) })
}

pub fn shows(text: &str) -> UiStep {
    expect(UiAssert { text: Some(text.to_owned()), ..UiAssert::new(UiAssertKind::Text) })
}

pub fn at(route: &str) -> UiStep {
    expect(path(route))
}

pub fn path(route: &str) -> UiAssert {
    UiAssert { route: Some(route.to_owned()), ..UiAssert::new(UiAssertKind::Path) }
}
