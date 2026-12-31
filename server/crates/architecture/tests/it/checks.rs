//! The checks: each answers what breaks its rule, a line for each finding.

use std::collections::BTreeSet;

use crate::graph::{Graph, Package};
use crate::layers::{Layer, Layers, PURE_LIBRARIES};

/// The crates of the workspace that are in no layer.
pub fn unlisted(graph: &Graph, layers: &Layers) -> Vec<String> {
    names(graph.members().filter(|package| !layers.contains_key(&package.name)))
}

/// The crates the layers name that the workspace does not have.
pub fn absent(graph: &Graph, layers: &Layers) -> Vec<String> {
    let members: BTreeSet<_> = graph.members().map(|package| &package.name).collect();
    layers.keys().filter(|name| !members.contains(name)).cloned().collect()
}

/// What the crates of a layer use that its rule does not let them: a crate of another layer, or, through any library, a
/// library it refuses. What lies behind a refused library, or behind a crate whose own layer refuses the library too, is
/// not named again.
pub fn beyond_its_layer(graph: &Graph, layers: &Layers, layer: Layer) -> Vec<String> {
    let rule = layer.rule();
    let of = |package: &Package| layers.get(&package.name).copied();
    let mut found = Vec::new();
    for package in graph.members().filter(|package| of(package) == Some(layer)) {
        for used in graph.uses(package) {
            if of(used).is_some_and(|other| !rule.uses.contains(&other)) {
                found.push(format!("{} → {}", package.name, used.name));
            }
        }
        for library in rule.refuses {
            let is_it = |package: &Package| named(library, &package.name);
            let is_another_finding = |package: &Package| {
                of(package).is_some_and(|other| other.rule().refuses.contains(library))
                    || rule.refuses.iter().any(|other| other != library && named(other, &package.name))
            };
            found.extend(graph.way(package, is_it, is_another_finding));
        }
    }
    found
}

/// The libraries the manifests of the pure layers name besides `PURE_LIBRARIES`.
pub fn unjudged_libraries(graph: &Graph, layers: &Layers) -> Vec<String> {
    let mut found = Vec::new();
    for package in graph.members().filter(|package| layers.get(&package.name).is_some_and(|layer| layer.is_pure()))
    {
        for used in graph.uses(package).filter(|used| !used.member && !PURE_LIBRARIES.contains(&used.name.as_str()))
        {
            found.push(format!("{} → {}", package.name, used.name));
        }
    }
    found
}

/// How each program that is not test support itself comes to hold some.
pub fn test_support(graph: &Graph, layers: &Layers) -> Vec<String> {
    let is_support = |package: &Package| layers.get(&package.name) == Some(&Layer::TestSupport);
    graph
        .members()
        .filter(|package| !package.programs.is_empty() && !is_support(package))
        .filter_map(|package| graph.way(package, is_support, |_| false))
        .collect()
}

/// What reads time zones besides `crates/tz` and test support: another crate that uses a time zone database, a library
/// that finds the host's zone, and the parts of `jiff` that read the host's files.
pub fn other_time_zones(graph: &Graph, layers: &Layers) -> Vec<String> {
    let mut found = Vec::new();
    for package in &graph.0 {
        let databases = graph.uses(package).filter(|used| ["chrono-tz", "jiff-tzdb"].contains(&used.name.as_str()));
        if package.name != "milo-tz" && layers.get(&package.name) != Some(&Layer::TestSupport) {
            found.extend(databases.map(|used| format!("{} → {}", package.name, used.name)));
        }
        if package.name == "iana-time-zone" {
            found.push(package.name.clone());
        }
        if package.name == "jiff" {
            let host = package.features.iter().filter(|name| *name == "tz-system" || name.starts_with("tzdb-"));
            found.extend(host.map(|name| format!("jiff's feature {name}")));
        }
    }
    found
}

fn names<'a>(packages: impl Iterator<Item = &'a Package>) -> Vec<String> {
    packages.map(|package| package.name.clone()).collect()
}

/// Whether a library has this name, or one that starts with it when it ends in a `*`.
fn named(library: &str, name: &str) -> bool {
    library.strip_suffix('*').map_or(library == name, |start| name.starts_with(start))
}
