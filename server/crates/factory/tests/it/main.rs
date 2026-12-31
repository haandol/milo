testmods::dir!("tests/it");

use cstore::FactoryGoal;
use factory::Parsed;
use jsjson::JsStr;

fn judged(text: impl AsRef<JsStr>, goal: FactoryGoal) -> Result<Parsed, Vec<String>> {
    factory::parse(text, goal, |body| liquid::template_problem(body))
}

#[track_caller]
fn parsed_for(goal: FactoryGoal, text: &str) -> Parsed {
    judged(text, goal).unwrap_or_else(|problems| panic!("{text}\nis refused: {problems:?}"))
}

#[track_caller]
fn parsed(text: &str) -> Parsed {
    parsed_for(FactoryGoal::Product, text)
}

#[track_caller]
fn refused_for(goal: FactoryGoal, text: &str) -> Vec<String> {
    let Err(problems) = judged(text, goal) else { panic!("{text}\nis no valid definition") };
    assert!(!problems.is_empty(), "{text}\nis refused without a problem");
    problems
}

#[track_caller]
fn refused(text: &str) -> Vec<String> {
    refused_for(FactoryGoal::Product, text)
}
