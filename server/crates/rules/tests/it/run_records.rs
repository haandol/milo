use jsjson::{Object, Value, arr, obj};
use rules::run_records::{ChangeStart, change_start};

#[test]
fn a_change_starts_from_its_recorded_checkpoint() {
    let changes = arr![obj! { "path" => "docs/guide.md", "content" => "Accepted.", "encoding" => "utf8" }];
    let checkpoint = obj! { "round" => 2, "digest" => "d", "changes" => &changes };
    let start = change_start(&obj! { "checkpoint" => checkpoint });
    assert_eq!(start, ChangeStart { round: 2.into(), changes });
}

#[test]
fn a_change_starts_from_the_base_commit_until_a_round_advanced_the_checkpoint() {
    let runs = [
        Object::new(),
        obj! { "checkpoint" => Value::Null },
        obj! { "checkpoint" => Value::Undefined },
        obj! { "changes" => arr![obj! { "path" => "a" }] },
    ];
    for run in runs {
        assert_eq!(change_start(&run), ChangeStart { round: Value::Null, changes: arr![] }, "{run:?}");
    }
}
