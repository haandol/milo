use cstore::AnalysisSubtask;

use crate::decomposition::{states_goal, valid_split};
use crate::discoveries::same_title;

fn task(key: &str, depends_on: &[&str]) -> AnalysisSubtask {
    AnalysisSubtask {
        key: key.to_owned(),
        title: format!("Task {key}"),
        goal: format!("Do {key}"),
        depends_on: depends_on.iter().map(|key| (*key).to_owned()).collect(),
    }
}

#[test]
fn a_valid_split_is_ordered_by_its_dependencies() {
    let subtasks = [task("b", &["a"]), task("a", &[]), task("c", &["b"])];
    let split = valid_split(&subtasks).expect("a split");
    let keys: Vec<&str> = split.iter().map(|subtask| subtask.key.as_str()).collect();
    assert_eq!(keys, ["a", "b", "c"]);
}

#[test]
fn an_unusable_split_is_discarded() {
    let many: Vec<AnalysisSubtask> = (0..9).map(|index| task(&format!("t{index}"), &[])).collect();
    for (name, subtasks) in [
        ("a cycle", vec![task("a", &["b"]), task("b", &["a"])]),
        ("a self dependency", vec![task("a", &["a"]), task("b", &[])]),
        ("an unknown key", vec![task("a", &["z"]), task("b", &[])]),
        ("a duplicate key", vec![task("a", &[]), task("a", &[])]),
        ("a single subtask", vec![task("a", &[])]),
        ("more than eight subtasks", many),
        ("a repeated dependency", vec![task("a", &[]), task("b", &["a", "a"])]),
        ("no subtasks", vec![]),
    ] {
        assert_eq!(valid_split(&subtasks), None, "{name}");
    }
}

#[test]
fn a_title_is_the_same_whatever_its_case_and_spacing() {
    assert_eq!(same_title("  Fix\u{3000}The\n Docs "), "fix the docs");
    assert_ne!(same_title("Fix the docs"), same_title("Fix docs"));
}

#[test]
fn a_subtask_states_its_goal_whatever_its_position_and_parent() {
    let text = |position: &str, goal: &str, parent: &str| {
        format!("Milo 하위 작업 {position}: {goal}\n\n상위 요청:\n{parent}\nIts body.")
    };
    assert!(states_goal(&text("2/3", "Do a", "Orders"), "Do a"));
    assert!(states_goal(&text("1/8", "Do a", "Another title"), "Do a"));
    assert!(!states_goal(&text("2/3", "Do ab", "Orders"), "Do a"), "another goal that starts alike");
    assert!(!states_goal(&text("2", "Do a", "Orders"), "Do a"), "no position");
    assert!(!states_goal("Do a", "Do a"), "text of another request");
}
