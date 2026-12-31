use rt_browser::uitest::{BROWSER_EXECUTABLE, Launch, script};

use crate::declared::{member, strings};

#[test]
fn a_side_starts_the_browser_itself_unless_the_launch_names_another() {
    // A distribution's launcher reads its own configuration, which the isolation does not show.
    let command = strings(&["node", "app.mjs"]);
    let launch = Launch { command, port: 4100, ..Default::default() };
    let other = Launch { browser: "/opt/other browser".to_owned(), ..launch.clone() };
    for (launch, browser) in [(launch, BROWSER_EXECUTABLE), (other, "/opt/other browser")] {
        let script = script(&launch);
        let started: Vec<_> = script.lines().filter(|line| line.contains(" --remote-debugging-pipe ")).collect();
        let [line] = started[..] else { panic!("one browser starts:\n{script}") };
        assert!(line.starts_with(&format!("'{browser}' ")), "{line}");
    }
}

#[test]
fn no_account_value_is_in_the_script() {
    let member = member();
    let seed = strings(&["bun", "seed.ts"]);
    let script = script(&Launch { seed, accounts: vec![member.clone()], ..Default::default() });
    assert!(!script.contains(&member.username) && !script.contains(&member.password));
}
