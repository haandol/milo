//! The business boundaries and rules repository paths relate to.

use std::collections::HashMap;

use cstore::{BoundedContext, BusinessHandoff, BusinessRule, BusinessStep, Evidence, Ontology, WorkScope};
use indexmap::IndexSet;

/// The business boundaries and rules a path maps to, in the order the evidence names them.
#[derive(Clone, Debug, Default)]
pub(crate) struct PathBoundaries<'a> {
    pub contexts: IndexSet<&'a str>,
    pub rules: IndexSet<&'a str>,
}

/// Allowed paths of a scope, and the boundaries and rules the work there concerns.
struct Pattern<'a> {
    globs: &'a [String],
    contexts: &'a [String],
    rules: &'a [String],
}

/// Maps a repository path to the business boundaries and rules the adopted model or the decision scope relates it to: by
/// their evidence and realizations, their concepts' evidence, and the allowed paths of the scope's work units and shared
/// scope. Nothing else maps a path.
#[derive(Default)]
pub(crate) struct BoundaryIndex<'a> {
    cited: HashMap<&'a str, PathBoundaries<'a>>,
    patterns: Vec<Pattern<'a>>,
}

impl<'a> BoundaryIndex<'a> {
    pub fn new(ontology: Option<&'a Ontology>, scope: Option<&'a WorkScope>) -> BoundaryIndex<'a> {
        let mut index = BoundaryIndex::default();
        if let Some(model) = ontology.and_then(|ontology| ontology.business_model.as_ref()) {
            index.add_model(&model.contexts, &model.rules, &model.steps, &model.handoffs);
        }
        if let Some(scope) = scope {
            index.add_model(&scope.contexts, &scope.rules, &scope.steps, &scope.handoffs);
        }
        for concept in ontology.iter().flat_map(|ontology| &ontology.concepts) {
            index.add(&concept.evidence, concept.context_id.as_deref().unwrap_or_default(), None);
        }
        if let Some(scope) = scope {
            for concept in &scope.concepts {
                index.add(&concept.evidence, &concept.context_id, None);
            }
            index.patterns.extend(scope.work_units.iter().map(|unit| Pattern {
                globs: &unit.allowed_paths,
                contexts: std::slice::from_ref(&unit.context_id),
                rules: &unit.rule_ids,
            }));
            index.patterns.extend(scope.shared_scope.iter().map(|shared| Pattern {
                globs: &shared.allowed_paths,
                contexts: &shared.context_ids,
                rules: &shared.rule_ids,
            }));
        }
        index
    }

    fn add_model(
        &mut self,
        contexts: &'a [BoundedContext],
        rules: &'a [BusinessRule],
        steps: &'a [BusinessStep],
        handoffs: &'a [BusinessHandoff],
    ) {
        for context in contexts {
            self.add(&context.evidence, &context.id, None);
        }
        for rule in rules {
            self.add(rule.evidence.iter().chain(&rule.realizations), &rule.context_id, Some(&rule.id));
        }
        for step in steps {
            self.add(step.evidence.iter().chain(&step.realizations), &step.context_id, None);
        }
        for handoff in handoffs {
            self.add(handoff.evidence.iter().chain(&handoff.realizations), &handoff.context_id, None);
        }
    }

    /// Relates the cited paths to the boundary and the rule; an empty id relates them to none.
    fn add(&mut self, evidence: impl IntoIterator<Item = &'a Evidence>, context: &'a str, rule: Option<&'a str>) {
        for item in evidence {
            let boundaries = self.cited.entry(&item.path).or_default();
            boundaries.contexts.extend(Some(context).filter(|id| !id.is_empty()));
            boundaries.rules.extend(rule.filter(|id| !id.is_empty()));
        }
    }

    pub fn of(&self, path: &str) -> PathBoundaries<'a> {
        let mut found = self.cited.get(path).cloned().unwrap_or_default();
        for pattern in &self.patterns {
            if matches_any(path, pattern.globs) {
                found.contexts.extend(pattern.contexts.iter().map(String::as_str));
                found.rules.extend(pattern.rules.iter().map(String::as_str));
            }
        }
        found
    }
}

/// Whether the path matches one of the globs.
pub(crate) fn matches_any(path: &str, globs: &[String]) -> bool {
    globs.iter().any(|glob| domain::matches_path(path, glob))
}

/// The business boundaries the paths of an example touch under the adopted model, and the paths the model does not map.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Boundaries {
    pub contexts: Vec<String>,
    pub unmapped: Vec<String>,
}

/// The business boundaries an adopted model maps the paths to by its evidence, and the paths it maps to none; without a
/// model every path is unmapped.
pub fn business_boundaries<'p>(
    paths: impl IntoIterator<Item = &'p str>,
    ontology: Option<&Ontology>,
) -> Boundaries {
    let index = BoundaryIndex::new(ontology, None);
    let mut contexts = IndexSet::new();
    let mut unmapped = Vec::new();
    for path in paths {
        let boundaries = index.of(path);
        if boundaries.contexts.is_empty() {
            unmapped.push(path.to_owned());
        }
        contexts.extend(boundaries.contexts);
    }
    Boundaries { contexts: contexts.into_iter().map(str::to_owned).collect(), unmapped }
}
