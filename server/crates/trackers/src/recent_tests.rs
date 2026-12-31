use crate::recent::Recent;

fn kept(recent: &Recent<i32>) -> Vec<(&'static str, i32)> {
    ["a", "b", "c", "d"].into_iter().filter_map(|key| recent.get(key).map(|value| (key, *value))).collect()
}

#[test]
fn the_entry_set_longest_ago_is_forgotten_and_setting_one_again_makes_it_the_latest() {
    let mut recent = Recent::new(2);
    recent.set("a".into(), 1);
    recent.set("b".into(), 2);
    recent.set("a".into(), 3);
    assert_eq!(kept(&recent), [("a", 3), ("b", 2)]);
    recent.set("c".into(), 4);
    assert_eq!(kept(&recent), [("a", 3), ("c", 4)]);
}

#[test]
fn reading_an_entry_does_not_keep_it_longer() {
    let mut recent = Recent::new(2);
    recent.set("a".into(), 1);
    recent.set("b".into(), 2);
    assert_eq!(recent.get("a"), Some(&1));
    recent.set("c".into(), 3);
    assert_eq!(kept(&recent), [("b", 2), ("c", 3)]);
}
