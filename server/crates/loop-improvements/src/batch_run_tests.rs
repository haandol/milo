use cstore::ImprovementPoint;
use jsjson::Object;

use crate::batch_run::improvement_analysis;

#[test]
fn the_fixed_analysis_of_a_batch_is_the_recorded_one() {
    let recording = include_bytes!("../../factory-loop-domain/testdata/typescript-loop.json");
    let recording: Object = jsjson::decode(recording).expect("the recording");
    let analysis = recording.member("analysis");
    let input = analysis.member("input").as_object().expect("the input");
    let points: Vec<ImprovementPoint> =
        jsjson::from_value(input.member("points").clone()).expect("improvement points");
    let kept: Vec<Object> = jsjson::from_value(input.member("kept").clone()).expect("evaluation cases");
    let [baseline_id, source_sha] = ["baselineId", "sourceSha"].map(|key| input.text(key));

    let answered = improvement_analysis(&points, &kept, &baseline_id, &source_sha, input.member("ontologyId"));

    assert_eq!(answered.to_json(), analysis.member("output").to_json());
}
