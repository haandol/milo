use cstore::{Evidence, WorkUnit, WorkUnitPrecondition};

use super::behavior::includes_evidence;
use super::model::{Element, all_accepted};
use super::problems::Judge;
use crate::repeats::repeats;

impl Judge<'_> {
    /// Judges one work unit: its responsibility context, owned rules and steps, distinct mappings, paths within the
    /// analysed impact, realizing contracts, preconditions and handoffs.
    pub(super) fn unit(&mut self, unit: &WorkUnit) {
        let WorkUnit { id, context_id, rule_ids, step_ids, handoff_ids, allowed_paths, .. } = unit;
        // Stored lists have the evidence of all preconditions before the unit's other problems.
        for precondition in &unit.preconditions {
            let label = format!("선행 조건 {id}/{}", precondition.step_id);
            self.claim(&label, &precondition.evidence, None);
        }
        if !self.has_context(context_id) {
            self.problem(format!("작업의 책임 업무 경계가 없습니다: {id}"));
        }
        let owns_rule =
            |rule: &String| self.rules.get(rule.as_str()).is_some_and(|rule| rule.context_id == *context_id);
        let owns_step =
            |step: &String| self.steps.get(step.as_str()).is_some_and(|step| step.context_id == *context_id);
        if rule_ids.is_empty()
            || step_ids.is_empty()
            || !rule_ids.iter().all(owns_rule)
            || !step_ids.iter().all(owns_step)
        {
            self.problem(format!("작업의 규칙·단계 소유권을 확인해야 합니다: {id}"));
        }
        if [rule_ids, step_ids, handoff_ids, allowed_paths].into_iter().any(repeats)
            || repeats(unit.preconditions.iter().map(|item| (&item.step_id, &item.condition)))
        {
            self.problem(format!("작업 범위의 대응이 중복됩니다: {id}"));
        }
        if !allowed_paths.iter().all(|path| self.is_affected(path)) {
            self.problem(format!("분석한 영향 범위 밖의 작업 경로가 있습니다: {id}"));
        }
        if !self.realizes_owned_contracts(unit) {
            self.problem(format!("작업이 실현할 담당 계약의 대응과 현재 근거를 확인해야 합니다: {id}"));
        }
        for precondition in &unit.preconditions {
            self.precondition(unit, precondition);
        }
        for step_id in step_ids {
            let Some(step) = self.steps.get(step_id.as_str()).copied() else { continue };
            for earlier in &step.predecessors {
                if !unit.preconditions.iter().any(|item| item.step_id == *earlier) {
                    self.problem(format!("작업의 선행 조건이 빠졌습니다: {id}/{earlier}"));
                }
            }
        }
        for handoff_id in handoff_ids {
            let connects = self.handoffs.get(handoff_id.as_str()).is_some_and(|handoff| {
                step_ids.contains(&handoff.from_step_id) || step_ids.contains(&handoff.to_step_id)
            });
            if !connects {
                self.problem(format!("작업의 인계 대응이 맞지 않습니다: {id}/{handoff_id}"));
            }
        }
    }

    /// Whether the unit cites exactly the Accepted contracts of the elements it owns, or none when every one of them
    /// waits for its decision.
    fn realizes_owned_contracts(&self, unit: &WorkUnit) -> bool {
        let scope = self.scope;
        let rules = scope.rules.iter().filter(|rule| unit.rule_ids.contains(&rule.id)).map(Element::from);
        let steps = scope.steps.iter().filter(|step| unit.step_ids.contains(&step.id)).map(Element::from);
        let handoffs = scope
            .handoffs
            .iter()
            .filter(|handoff| handoff.context_id == unit.context_id && unit.handoff_ids.contains(&handoff.id))
            .map(Element::from);
        let owned: Vec<Element> = rules.chain(steps).chain(handoffs).collect();
        if !owned.is_empty() && owned.iter().all(|element| self.is_pending(element)) {
            return unit.realizations.is_empty();
        }
        let contracts: Vec<Evidence> = owned.iter().flat_map(|element| element.realizations).cloned().collect();
        !unit.realizations.is_empty()
            && all_accepted(&unit.realizations, &self.sources)
            && includes_evidence(&unit.realizations, &contracts)
            && includes_evidence(&contracts, &unit.realizations)
    }

    /// A precondition names a selected step, and one on another boundary's step comes over a handoff the unit takes on.
    fn precondition(&mut self, unit: &WorkUnit, precondition: &WorkUnitPrecondition) {
        let label = format!("{}/{}", unit.id, precondition.step_id);
        let Some(step) = self.steps.get(precondition.step_id.as_str()) else {
            return self.problem(format!("작업의 선행 업무 단계가 없습니다: {label}"));
        };
        let is_handed_over = || {
            self.scope.handoffs.iter().any(|handoff| {
                handoff.from_step_id == precondition.step_id
                    && unit.step_ids.contains(&handoff.to_step_id)
                    && unit.handoff_ids.contains(&handoff.id)
            })
        };
        if step.context_id != unit.context_id && !is_handed_over() {
            self.problem(format!("다른 업무 경계의 선행 결과를 받을 인계가 없습니다: {label}"));
        }
    }
}
