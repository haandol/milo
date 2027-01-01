//! A GitHub or GitLab with one repository and its pull request 1.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use cstore::Provider;
use git::Repository;
use http::Method;
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Answer, Fake, Sent, sha};

pub const KINDS: [Provider; 2] = [Provider::Github, Provider::Gitlab];

pub fn base() -> String {
    sha("base")
}

pub fn head() -> String {
    sha("wire-head")
}

/// The commit the provider made of the head and the target.
fn integration() -> String {
    sha("integration")
}

pub struct State {
    pub repository_id: i64,
    pub branch_deleted: bool,
    pub can_push: bool,
    pub scopes: Option<&'static str>,
    /// What changes in GitHub's answer about the protection.
    pub protection: Object,
    /// What changes in GitLab's answer about the project.
    pub project: Object,
    /// Whether the protection requires the check `test`.
    pub enforced: bool,
    pub required_reviews: i64,
    pub deny_checks: bool,
    pub deny_comments: bool,
    pub deny_collaborators: bool,
    pub users: HashMap<&'static str, Object>,
    pub permissions: HashMap<&'static str, &'static str>,
    /// The status of each `base...head` GitHub can compare.
    pub comparisons: HashMap<String, &'static str>,
    pub target_branch: &'static str,
    /// What changes in GitHub's answer about the pull request.
    pub pull: Object,
    pub reviews: Value,
    pub comments: Value,
    /// The conclusion of the check run `test`, or the status of GitLab's job.
    pub conclusion: &'static str,
    /// Check runs beside `test`.
    pub more_checks: Vec<Object>,
    /// The diff of GitLab's one file.
    pub patch: &'static str,
    /// Whether anything was written, which on GitLab puts the merge request on its train.
    pub written: bool,
}

pub struct Wire {
    fake: Fake,
    state: Arc<Mutex<State>>,
}

impl Deref for Wire {
    type Target = Fake;
    fn deref(&self) -> &Fake {
        &self.fake
    }
}

impl Wire {
    pub fn new(provider: Provider) -> Wire {
        let state = Arc::new(Mutex::new(State {
            repository_id: 1,
            branch_deleted: false,
            can_push: true,
            scopes: Some("repo"),
            protection: Object::new(),
            project: Object::new(),
            enforced: true,
            required_reviews: 0,
            deny_checks: false,
            deny_comments: false,
            deny_collaborators: false,
            users: HashMap::from([
                ("alice", obj! { "id" => 101, "login" => "Alice", "type" => "User" }),
                ("release-bot", obj! { "id" => 202, "login" => "release-bot", "type" => "Bot" }),
            ]),
            permissions: HashMap::from([("alice", "write")]),
            comparisons: HashMap::new(),
            target_branch: "main",
            pull: Object::new(),
            reviews: arr![
                obj! {
                    "id" => 11, "state" => "COMMENTED", "body" => "Refunds after 14 days must be rejected.",
                    "submitted_at" => "2026-11-13T01:00:00Z",
                    "user" => obj! { "login" => "domain-lead", "type" => "User" },
                },
                obj! {
                    "id" => 12, "state" => "COMMENTED", "body" => "",
                    "user" => obj! { "login" => "quiet", "type" => "User" },
                },
            ],
            comments: arr![
                obj! {
                    "id" => 21, "body" => "Automated summary", "created_at" => "2026-11-13T00:30:00Z",
                    "user" => obj! { "login" => "ci-bot", "type" => "Bot" },
                },
                obj! {
                    "id" => 22, "body" => "Please also notify the customer.", "created_at" => "2026-11-13T02:00:00Z",
                    "user" => obj! { "login" => "domain-lead", "type" => "User" },
                },
            ],
            conclusion: "success",
            more_checks: Vec::new(),
            patch: "@@ -1 +1 @@\n-eror\n+error\n",
            written: false,
        }));
        let shared = state.clone();
        let fake = Fake::new(provider, Repository::new(Vec::new()), move |sent| {
            let mut state = shared.lock().unwrap();
            let answer = if sent.method != Method::GET {
                state.written = true;
                Answer::ok(obj! { "merged" => true, "merge_request" => obj! { "iid" => 1 } })
            } else if provider == Provider::Github {
                github(&state, sent)
            } else {
                gitlab(&state, sent)
            };
            Some(answer.with_scopes(state.scopes))
        });
        Wire { fake, state }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

fn github(state: &State, sent: &Sent) -> Answer {
    if let Some(login) = sent.path.strip_prefix("/users/") {
        return state.users.get(&*login.to_lowercase()).map_or_else(Answer::missing, Answer::ok);
    }
    let path = sent.path.strip_prefix("/repos/team/repository").expect("a path of the repository");
    if let Some(login) = path.strip_prefix("/collaborators/").and_then(|path| path.strip_suffix("/permission")) {
        if state.deny_collaborators {
            return Answer::denied();
        }
        let permission = state.permissions.get(&*login.to_lowercase()).copied().unwrap_or("none");
        return Answer::ok(obj! { "permission" => permission });
    }
    if let Some(compared) = path.strip_prefix("/compare/") {
        let Some(status) = state.comparisons.get(compared).copied() else { return Answer::missing() };
        let behind = i64::from(matches!(status, "behind" | "diverged"));
        return Answer::ok(obj! { "status" => status, "ahead_by" => 0, "behind_by" => behind });
    }
    if path.starts_with("/commits/") && path.ends_with("/check-runs") {
        return if state.deny_checks { Answer::denied() } else { Answer::ok(check_runs(state)) };
    }
    match path {
        "" => Answer::ok(obj! {
            "id" => state.repository_id,
            "full_name" => "team/repository",
            "clone_url" => "https://github.com/team/repository.git",
            "permissions" => obj! { "push" => state.can_push },
        }),
        "/branches/main" | "/branches/release" | "/branches/milo%2Fgone" => {
            if state.branch_deleted {
                Answer::missing()
            } else {
                Answer::ok(obj! { "commit" => obj! { "sha" => base() } })
            }
        }
        "/branches/main/protection" | "/branches/release/protection" => Answer::ok(protection(state)),
        "/pulls/1" => Answer::ok(github_pull(state)),
        "/pulls/1/files" => Answer::ok(arr![obj! {
            "filename" => "docs/guide.md", "status" => "modified", "additions" => 1, "deletions" => 1,
            "patch" => "-eror\n+error",
        }]),
        "/pulls/1/reviews" => Answer::ok(&state.reviews),
        "/issues/1/comments" => {
            if state.deny_comments {
                Answer::denied()
            } else {
                Answer::ok(&state.comments)
            }
        }
        _ => panic!("GitHub was asked for {}", sent.line()),
    }
}

fn protection(state: &State) -> Object {
    let context = if state.enforced { "test" } else { "different-check" };
    let mut protection = obj! {
        "required_status_checks" => obj! {
            "strict" => true,
            "contexts" => [context],
            "checks" => [obj! { "context" => context, "app_id" => 1 }],
        },
        "enforce_admins" => obj! { "enabled" => true },
        "required_pull_request_reviews" => obj! { "required_approving_review_count" => state.required_reviews },
    };
    protection.extend(state.protection.clone());
    protection
}

fn github_pull(state: &State) -> Object {
    let mut pull = obj! {
        "number" => 1,
        "html_url" => "https://github.com/team/repository/pull/1",
        "head" => obj! { "sha" => head(), "ref" => "milo/test" },
        "base" => obj! { "sha" => base(), "ref" => state.target_branch },
        "state" => "open",
        "merged_at" => Value::Null,
        "merge_commit_sha" => integration(),
        "draft" => false,
        "title" => "Fix",
        "changed_files" => 1,
        "labels" => arr![],
        "mergeable" => true,
        "mergeable_state" => "clean",
        "auto_merge" => Value::Null,
    };
    pull.extend(state.pull.clone());
    pull
}

fn check_runs(state: &State) -> Object {
    let mut runs = vec![obj! {
        "id" => 31,
        "name" => "test",
        "head_sha" => head(),
        "status" => "completed",
        "conclusion" => state.conclusion,
        "app" => obj! { "id" => 1, "slug" => "github-actions" },
    }];
    runs.extend(state.more_checks.clone());
    obj! { "total_count" => runs.len(), "check_runs" => runs }
}

fn gitlab(state: &State, sent: &Sent) -> Answer {
    match &*sent.path {
        "/api/v4/personal_access_tokens/self" => {
            return Answer::ok(obj! { "scopes" => ["api", "read_repository"] });
        }
        "/api/v4/user" => return Answer::ok(obj! { "id" => 5, "username" => "milo-bot" }),
        _ => {}
    }
    let path = sent.path.strip_prefix("/api/v4/projects/team%2Frepository").expect("a path of the project");
    if path == format!("/repository/commits/{}", integration()) {
        return Answer::ok(obj! { "parent_ids" => [head(), base()] });
    }
    match path {
        "" => Answer::ok(gitlab_project(state)),
        "/pipelines" if state.deny_checks => Answer::denied(),
        "/pipelines" => Answer::ok([obj! { "id" => 7, "sha" => integration() }]),
        "/repository/branches/main" => Answer::ok(obj! { "commit" => obj! { "id" => base() } }),
        "/repository/branches/milo%2Ftest" => Answer::ok(obj! { "commit" => obj! { "id" => head() } }),
        "/protected_branches/main" => Answer::ok(obj! {
            "name" => "main",
            "merge_access_levels" => [obj! {
                "access_level" => 40, "user_id" => Value::Null, "group_id" => Value::Null,
            }],
        }),
        "/merge_requests" => {
            let requests = [(2, "opened", 8, "a-person"), (1, "merged", 5, "milo-bot")].map(|request| {
                let (iid, status, author, username) = request;
                obj! {
                    "iid" => iid, "source_branch" => "milo/test", "state" => status,
                    "author" => obj! { "id" => author, "username" => username },
                }
            });
            let is_listed = sent.parameter("source_branch") == "milo/test";
            Answer::ok(if is_listed { Value::from(requests) } else { arr![] })
        }
        "/merge_requests/1" => Answer::ok(obj! {
            "iid" => 1,
            "sha" => head(),
            "source_branch" => "milo/test",
            "target_branch" => "main",
            "web_url" => "https://gitlab.com/team/repository/-/merge_requests/1",
            "title" => "Fix",
            "state" => "opened",
            "draft" => false,
            "labels" => arr![],
            "changes_count" => "1",
            "head_pipeline" => obj! { "id" => 7, "sha" => integration() },
            "has_conflicts" => false,
            "detailed_merge_status" => "mergeable",
        }),
        "/merge_requests/1/diffs" => Answer::ok([obj! {
            "new_path" => "docs/guide.md", "old_path" => "docs/guide.md", "diff" => state.patch,
            "renamed_file" => false,
        }]),
        "/pipelines/7/jobs" => Answer::ok([obj! {
            "name" => "test",
            "status" => if state.conclusion == "success" { "success" } else { "failed" },
            "commit" => obj! { "id" => integration() },
            "allow_failure" => !state.enforced,
        }]),
        "/merge_requests/1/approvals" => Answer::ok(obj! { "approvals_left" => 0 }),
        "/merge_trains/merge_requests/1" if state.written => Answer::ok(obj! { "status" => "fresh" }),
        "/merge_trains/merge_requests/1" => Answer::missing(),
        _ => panic!("GitLab was asked for {}", sent.line()),
    }
}

fn gitlab_project(state: &State) -> Object {
    let mut project = obj! {
        "id" => state.repository_id,
        "path_with_namespace" => "team/repository",
        "http_url_to_repo" => "https://gitlab.com/team/repository.git",
        "permissions" => obj! { "project_access" => obj! { "access_level" => 40 } },
        "merge_trains_enabled" => true,
        "merge_pipelines_enabled" => true,
        "only_allow_merge_if_pipeline_succeeds" => true,
        "allow_merge_on_skipped_pipeline" => false,
    };
    project.extend(state.project.clone());
    project
}
