//! The packages cargo resolves for the workspace and what each links: its normal dependencies. What only a test or a
//! build script uses is in no program, so it may come from any layer.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use serde::Deserialize;

/// The server's workspace.
pub static WORKSPACE: LazyLock<Graph> = LazyLock::new(Graph::read);

pub fn workspace_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the crate is in server/crates").to_owned()
}

pub struct Package {
    pub name: String,
    /// Whether it is a crate of the workspace, not a library from outside.
    pub member: bool,
    /// The names of its programs.
    pub programs: Vec<String>,
    /// What cargo builds of it, with whether it runs their tests.
    pub targets: Vec<Target>,
    pub features: Vec<String>,
    pub directory: PathBuf,
    /// The packages it links, by their place in the graph.
    pub uses: Vec<usize>,
}

pub struct Graph(pub Vec<Package>);

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Described>,
    workspace_members: HashSet<String>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct Described {
    id: String,
    name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
pub struct Target {
    pub name: String,
    pub kind: Vec<String>,
    pub src_path: PathBuf,
    /// Whether `cargo test` builds and runs the tests in its sources, and the examples in their documentation.
    pub test: bool,
    pub doctest: bool,
}

#[derive(Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    features: Vec<String>,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    pkg: String,
    dep_kinds: Vec<Kind>,
}

#[derive(Deserialize)]
struct Kind {
    /// Absent for a normal dependency.
    kind: Option<String>,
}

impl Graph {
    fn read() -> Self {
        let Metadata { packages, workspace_members, resolve } =
            serde_json::from_str(&cargo(&["metadata", "--format-version", "1", "--locked", "--offline"]))
                .expect("cargo metadata's format 1");
        let places: HashMap<_, _> = packages.iter().enumerate().map(|(place, p)| (p.id.clone(), place)).collect();
        let mut graph = Self(
            packages
                .into_iter()
                .map(|package| Package {
                    name: package.name,
                    member: workspace_members.contains(&package.id),
                    programs: package
                        .targets
                        .iter()
                        .filter(|target| target.kind.iter().any(|kind| kind == "bin"))
                        .map(|target| target.name.clone())
                        .collect(),
                    targets: package.targets,
                    features: Vec::new(),
                    directory: package.manifest_path.parent().expect("a manifest is in a directory").to_owned(),
                    uses: Vec::new(),
                })
                .collect(),
        );
        for node in resolve.nodes {
            let package = &mut graph.0[places[&node.id]];
            package.features = node.features;
            package.uses = node
                .deps
                .iter()
                .filter(|dependency| dependency.dep_kinds.iter().any(|kind| kind.kind.is_none()))
                .map(|dependency| places[&dependency.pkg])
                .collect();
        }
        graph
    }

    /// The workspace's own crates.
    pub fn members(&self) -> impl Iterator<Item = &Package> {
        self.0.iter().filter(|package| package.member)
    }

    /// The packages `package` names in its manifest and links.
    pub fn uses(&self, package: &Package) -> impl Iterator<Item = &Package> {
        package.uses.iter().map(|place| &self.0[*place])
    }

    /// The shortest way from `package` to one that is `wanted`, as the names of the packages on it. It leads through no
    /// package that is `closed`.
    pub fn way(
        &self,
        package: &Package,
        wanted: impl Fn(&Package) -> bool,
        closed: impl Fn(&Package) -> bool,
    ) -> Option<String> {
        let mut ways = VecDeque::from([(package, package.name.clone())]);
        let mut seen = HashSet::new();
        while let Some((current, way)) = ways.pop_front() {
            for used in self.uses(current).filter(|used| !closed(used)) {
                let way = format!("{way} → {}", used.name);
                if wanted(used) {
                    return Some(way);
                }
                if seen.insert(std::ptr::from_ref(used)) {
                    ways.push_back((used, way));
                }
            }
        }
        None
    }
}

/// The libraries cargo resolves for a command that selects `packages`, each with its version and the features it gets
/// there, on every platform.
pub fn libraries(packages: &[&str]) -> BTreeSet<String> {
    let format = ["--prefix", "none", "--format", "{p} [{f}]"];
    let output = cargo(&[&["tree", "--locked", "--offline", "--target", "all"], &format[..], packages].concat());
    let lines = output.lines().map(|line| line.trim_end_matches(" (*)").replace(" (proc-macro)", ""));
    // A crate of the workspace has its directory behind its version.
    lines.filter(|line| !line.is_empty() && !line.contains(" (/")).collect()
}

/// What cargo answers in the server's workspace.
fn cargo(arguments: &[&str]) -> String {
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(arguments)
        .current_dir(workspace_directory())
        .output()
        .expect("cargo starts");
    assert!(
        output.status.success(),
        "cargo {} failed; `cargo fetch --locked` gets every crate it reads:\n{}",
        arguments[0],
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("cargo writes UTF-8")
}

/// A graph of made-up packages for the tests of the checks, one for each `name: used used …`. A name that starts with
/// `milo-` is a crate of the workspace, and one that ends in `!` has a program.
pub fn example(packages: &[&str]) -> Graph {
    let lines: Vec<(&str, &str)> = packages.iter().map(|line| line.split_once(':').expect("a colon")).collect();
    let place = |name: &str| {
        let listed = |(listed, _): &(&str, &str)| listed.trim_end_matches('!') == name;
        lines.iter().position(listed).expect("a package of the example")
    };
    let package = |(name, used): &(&str, &str)| Package {
        name: name.trim_end_matches('!').to_owned(),
        member: name.starts_with("milo-"),
        programs: name.strip_suffix('!').map(str::to_owned).into_iter().collect(),
        targets: Vec::new(),
        features: Vec::new(),
        directory: PathBuf::new(),
        uses: used.split_whitespace().map(place).collect(),
    };
    Graph(lines.iter().map(package).collect())
}
