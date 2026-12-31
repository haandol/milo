//! What the steps of a test do in the browser.

use cruntime::{
    Action, FactorySettingsUiTestLogin, From, UiAssert, UiAssertKind, UiStep, UiStepKey, UiStepState, UiTarget,
    UiTest, UiValue, UiValueField,
};
use domain::UiAccountValue;

use crate::cdp::Key;

/// What one step does.
pub(super) enum Act<'a> {
    GoTo(&'a str),
    /// Waits for the load the click before it started.
    Settle,
    Click {
        target: &'a UiTarget,
        /// Drops the page's earlier load events before the click, so the next step waits for the load the click starts.
        drain: bool,
    },
    /// Replaces the target's content with the text.
    Fill {
        target: &'a UiTarget,
        text: &'a str,
    },
    /// Presses a key on the focused element.
    Press(Key),
    WaitFor {
        target: &'a UiTarget,
        state: UiStepState,
    },
    ExpectVisible(&'a UiTarget),
    ExpectHidden(&'a UiTarget),
    ExpectText(&'a str),
    ExpectPath(&'a str),
    Screenshot,
    /// A step the contract does not allow. None reaches a side; one that does fails as unavailable.
    Refused,
}

impl<'a> Act<'a> {
    /// What a declared step does.
    pub fn of(step: &'a UiStep, accounts: &'a [UiAccountValue]) -> Act<'a> {
        let target = step.target.as_ref();
        let act = match step.action {
            Action::Goto => step.route.as_deref().map(Act::GoTo),
            Action::Click => target.map(|target| Act::Click { target, drain: false }),
            Action::Fill => {
                let text = step.value.as_ref().and_then(|value| typed(value, accounts));
                target.zip(text).map(|(target, text)| Act::Fill { target, text })
            }
            Action::Press => step.key.map(|key| Act::Press(browser_key(key))),
            Action::WaitFor => target.zip(step.state).map(|(target, state)| Act::WaitFor { target, state }),
            Action::Expect => step.assert.as_ref().map(Act::expect),
            Action::Screenshot => Some(Act::Screenshot),
        };
        act.unwrap_or(Act::Refused)
    }

    /// The steps that sign in with the account the test names, none for a test without one. None when the side cannot sign
    /// in with it.
    pub fn login(
        test: &UiTest,
        login: Option<&'a FactorySettingsUiTestLogin>,
        accounts: &'a [UiAccountValue],
    ) -> Option<Vec<Act<'a>>> {
        let Some(name) = &test.account else { return Some(Vec::new()) };
        let account = named(accounts, name)?;
        let login = login?;
        // Without a declared success check the login is done once the page its click leads to has loaded.
        let done = login.success.as_ref().map_or(Act::Settle, Act::expect);
        Some(vec![
            Act::GoTo(&login.route),
            Act::Fill { target: &login.username, text: &account.username },
            Act::Fill { target: &login.password, text: &account.password },
            Act::Click { target: &login.submit, drain: login.success.is_none() },
            done,
        ])
    }

    fn expect(assert: &'a UiAssert) -> Act<'a> {
        let UiAssert { kind, target, text, route } = assert;
        match (kind, target, text, route) {
            (UiAssertKind::Visible, Some(target), ..) => Act::ExpectVisible(target),
            (UiAssertKind::Hidden, Some(target), ..) => Act::ExpectHidden(target),
            (UiAssertKind::Text, _, Some(text), _) => Act::ExpectText(text),
            (UiAssertKind::Path, _, _, Some(route)) => Act::ExpectPath(route),
            _ => Act::Refused,
        }
    }
}

fn named<'a>(accounts: &'a [UiAccountValue], name: &str) -> Option<&'a UiAccountValue> {
    accounts.iter().find(|account| account.name == name)
}

/// What a fill step types: a text, or a field of an account.
fn typed<'a>(value: &'a UiValue, accounts: &'a [UiAccountValue]) -> Option<&'a str> {
    match value.from {
        From::Text => value.text.as_deref(),
        From::Account => {
            let account = named(accounts, value.account.as_ref()?)?;
            Some(match value.field? {
                UiValueField::Username => &account.username,
                UiValueField::Password => &account.password,
            })
        }
    }
}

fn browser_key(key: UiStepKey) -> Key {
    match key {
        UiStepKey::ArrowDown => Key::ARROW_DOWN,
        UiStepKey::ArrowLeft => Key::ARROW_LEFT,
        UiStepKey::ArrowRight => Key::ARROW_RIGHT,
        UiStepKey::ArrowUp => Key::ARROW_UP,
        UiStepKey::Backspace => Key::BACKSPACE,
        UiStepKey::Enter => Key::ENTER,
        UiStepKey::Escape => Key::ESCAPE,
        UiStepKey::Space => Key::SPACE,
        UiStepKey::Tab => Key::TAB,
    }
}
