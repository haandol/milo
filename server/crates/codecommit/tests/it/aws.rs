//! A small CodeCommit, CodeBuild and IAM in memory. Commits are trees, and branches move only by conditional writes.

use std::collections::{HashMap, HashSet, VecDeque};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use indexmap::{IndexMap, IndexSet};
use jsjson::{Object, Value, arr, obj};
use sha2::{Digest, Sha256};

pub const REPOSITORY_ARN: &str = "arn:aws:codecommit:ap-northeast-1:123456789012:orders";
pub const ALICE: &str = "arn:aws:iam::123456789012:user/engineering/Alice";
pub const SSO_ROLE: &str = "AWSReservedSSO_Reviewers_0123456789abcdef";
pub const SSO_ROLE_ARN: &str = "arn:aws:iam::123456789012:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_Reviewers_0123456789abcdef";

/// Who CodeCommit names as the author of what the adapter wrote.
const SESSION: &str = "arn:aws:sts::123456789012:assumed-role/milo-source/milo-source";

/// How many build ids CodeBuild lists on a page and reads for a request at most.
const BUILD_PAGE: usize = 100;

pub const NORMAL: &str = "NORMAL";
pub const EXECUTABLE: &str = "EXECUTABLE";

/// What a service answers: its output, or the code of its error, which is empty for an error without one.
pub type Answer = Result<Value, &'static str>;

/// Sees each call before the services do, and answers it in their place with Some.
pub type Hook = Box<dyn FnMut(&mut Aws, &str, &Object) -> Option<Answer> + Send>;

/// An object id that stands for `name`.
pub fn oid(name: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(name))[..40].to_owned()
}

#[derive(Clone, Debug, PartialEq)]
pub struct File {
    pub blob: String,
    pub mode: &'static str,
}

/// The files of a commit by their paths.
pub type Tree = IndexMap<String, File>;

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub id: String,
    pub content: String,
    pub author: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pull {
    pub title: String,
    pub description: String,
    pub source: String,
    pub destination: String,
    pub status: &'static str,
    pub token: String,
    pub author: String,
    /// The commit that landed.
    pub merged: Option<String>,
    pub rules: IndexMap<String, String>,
    pub comments: Vec<Comment>,
}

pub struct Build {
    pub id: String,
    version: String,
    status: &'static str,
    complete: bool,
    /// In milliseconds since the epoch.
    pub started: i64,
    /// Type, status, and the status code and message of each context.
    pub phases: Vec<(&'static str, &'static str, Vec<(&'static str, &'static str)>)>,
}

pub struct Role {
    pub arn: &'static str,
    pub path: &'static str,
    pub name: &'static str,
}

/// A call the adapter sent.
#[derive(Clone)]
pub struct Call {
    pub name: String,
    /// Its members by their names, for the order the SDK writes them in means nothing.
    pub input: Object,
    pub host: String,
    pub authorization: String,
}

pub struct Aws {
    pub base: String,
    pub commits: HashMap<String, Tree>,
    pub branches: IndexMap<String, String>,
    blobs: HashMap<String, Vec<u8>>,
    pub pulls: IndexMap<String, Pull>,
    pub parents: HashMap<String, Vec<String>>,
    /// The email of a commit's author.
    pub authors: HashMap<String, &'static str>,
    /// The committer date of a commit in seconds since the epoch. A commit without one has no committer.
    pub committed: HashMap<String, i64>,
    builds: IndexMap<String, Vec<Build>>,
    /// Builds that are listed and cannot be read.
    pub unreadable: HashSet<String>,
    pub roles: HashMap<String, Role>,
    /// What IAM decides for a principal's policies.
    pub decisions: HashMap<&'static str, &'static str>,
    pub approved: bool,
    pub overridden: bool,
    /// Calls the role may not make.
    pub denied: HashSet<&'static str>,
    /// Calls the service is not available for.
    pub failing: HashSet<&'static str>,
    /// Calls whose next answer is lost after they did what they were asked.
    pub lost: HashSet<&'static str>,
    pub hook: Option<Hook>,
    pub calls: Vec<Call>,
    /// The roles assumed so far.
    pub assumed: Vec<Object>,
    /// The error of the next call that assumes a role.
    pub refuse_role: Option<&'static str>,
}

impl Aws {
    /// The repository with these files at its main branch: path, content and mode.
    pub fn new(files: impl IntoIterator<Item = (String, Vec<u8>, &'static str)>) -> Aws {
        let roles = [
            Role { arn: "arn:aws:iam::123456789012:role/team/reviewers", path: "/team/", name: "reviewers" },
            Role { arn: SSO_ROLE_ARN, path: "/aws-reserved/sso.amazonaws.com/ap-northeast-1/", name: SSO_ROLE },
        ];
        let mut aws = Aws {
            base: String::new(),
            commits: HashMap::new(),
            branches: IndexMap::new(),
            blobs: HashMap::new(),
            pulls: IndexMap::new(),
            parents: HashMap::new(),
            authors: HashMap::new(),
            committed: HashMap::new(),
            builds: IndexMap::from([("orders-ci".to_owned(), Vec::new())]),
            unreadable: HashSet::new(),
            roles: roles.into_iter().map(|role| (role.name.to_lowercase(), role)).collect(),
            decisions: HashMap::new(),
            approved: true,
            overridden: false,
            denied: HashSet::new(),
            failing: HashSet::new(),
            lost: HashSet::new(),
            hook: None,
            calls: Vec::new(),
            assumed: Vec::new(),
            refuse_role: None,
        };
        let tree = files.into_iter().map(|(path, content, mode)| (path, aws.file(content, mode))).collect();
        aws.base = aws.commit(tree, "base", []);
        aws.branches.insert("main".into(), aws.base.clone());
        aws
    }

    pub fn file(&mut self, content: impl Into<Vec<u8>>, mode: &'static str) -> File {
        let content = content.into();
        // The id Git gives an empty blob; the others only have to differ.
        let blob =
            if content.is_empty() { "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391".into() } else { oid(&content) };
        self.blobs.insert(blob.clone(), content);
        File { blob, mode }
    }

    /// A commit of the tree; `salt` tells it from another one of the same tree.
    pub fn commit<const N: usize>(&mut self, tree: Tree, salt: &str, parents: [&str; N]) -> String {
        let id = oid(format!("{salt} {parents:?} {tree:?}"));
        self.commits.insert(id.clone(), tree);
        self.parents.insert(id.clone(), parents.map(str::to_owned).to_vec());
        id
    }

    /// A commit on top of `parent` with one more file.
    pub fn commit_on(&mut self, parent: &str, path: &str, content: &str) -> String {
        let mut tree = self.commits[parent].clone();
        tree.insert(path.into(), self.file(content, NORMAL));
        self.commit(tree, path, [parent])
    }

    /// Lands another change on main and answers its commit.
    pub fn land(&mut self, path: &str, content: &str) -> String {
        let landed = self.commit_on(&self.branches["main"].clone(), path, content);
        self.branches.insert("main".into(), landed.clone());
        landed
    }

    pub fn branch(&self, name: &str) -> Option<&str> {
        self.branches.get(name).map(String::as_str)
    }

    /// The text of a commit's file.
    pub fn text(&self, commit: &str, path: &str) -> Option<&str> {
        let file = self.commits[commit].get(path)?;
        Some(std::str::from_utf8(&self.blobs[&file.blob]).unwrap())
    }

    /// A build of the project that ended, or for `IN_PROGRESS` still runs.
    pub fn build(&mut self, project: &str, version: &str, status: &'static str) -> &mut Build {
        let builds = self.builds.entry(project.into()).or_default();
        let number = builds.len() as i64;
        builds.push(Build {
            id: format!("{project}:{}", number + 1),
            version: version.into(),
            status,
            complete: status != "IN_PROGRESS",
            started: 1_700_000_000_000 + number,
            phases: Vec::new(),
        });
        builds.last_mut().unwrap()
    }

    /// `count` builds of other commits, one started each millisecond from `start` on.
    pub fn other_builds(&mut self, name: &str, count: i64, start: i64) {
        for number in 0..count {
            self.build("orders-ci", &oid(format!("{name}-{number}")), "SUCCEEDED").started = start + number;
        }
    }

    pub fn is_ancestor(&self, older: &str, newer: &str) -> bool {
        self.history(newer).contains(older)
    }

    fn history(&self, head: &str) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut pending = vec![head.to_owned()];
        while let Some(commit) = pending.pop() {
            pending.extend(self.parents.get(&commit).into_iter().flatten().filter(|p| !seen.contains(*p)).cloned());
            seen.insert(commit);
        }
        seen
    }

    fn merge_base(&self, left: &str, right: &str) -> Option<String> {
        let shared = self.history(left);
        let mut pending = VecDeque::from([right.to_owned()]);
        while let Some(commit) = pending.pop_front() {
            if shared.contains(&commit) {
                return Some(commit);
            }
            pending.extend(self.parents.get(&commit).into_iter().flatten().cloned());
        }
        None
    }

    /// The commit a branch's name or a commit id stands for.
    fn commit_of(&self, input: &Object, key: &str) -> Result<String, &'static str> {
        let named = input.text(key);
        let commit = self.branches.get(&named).unwrap_or(&named);
        if self.commits.contains_key(commit) { Ok(commit.clone()) } else { Err("CommitDoesNotExistException") }
    }

    fn pull(&mut self, input: &Object) -> Result<&mut Pull, &'static str> {
        self.pulls.get_mut(&input.text("pullRequestId")).ok_or("PullRequestDoesNotExistException")
    }

    fn pull_request(&self, id: &str) -> Value {
        let pull = &self.pulls[id];
        let (source, destination) = (self.branch(&pull.source), self.branch(&pull.destination));
        let merge_base = match (&pull.merged, source.zip(destination)) {
            (None, Some((source, destination))) => self.merge_base(source, destination),
            _ => None,
        };
        let mut merge = obj! { "isMerged" => pull.merged.is_some() };
        let mut target = obj! {
            "repositoryName" => "orders",
            "sourceReference" => format!("refs/heads/{}", pull.source),
            "destinationReference" => format!("refs/heads/{}", pull.destination),
            "mergeBase" => merge_base.unwrap_or_else(|| self.base.clone()),
        };
        merge.extend(pull.merged.as_ref().map(|commit| ("mergeCommitId", commit)));
        target.extend(source.map(|commit| ("sourceCommit", commit)));
        target.extend(destination.map(|commit| ("destinationCommit", commit)));
        target.set("mergeMetadata", merge);
        let rules = pull.rules.iter();
        let rules =
            rules.map(|(name, content)| obj! { "approvalRuleName" => name, "approvalRuleContent" => content });
        obj! {
            "pullRequestId" => id,
            "title" => &pull.title,
            "description" => &pull.description,
            "pullRequestStatus" => pull.status,
            "authorArn" => &pull.author,
            "revisionId" => format!("rev-{id}"),
            "approvalRules" => rules.collect::<Value>(),
            "pullRequestTargets" => arr![target],
        }
        .into()
    }

    /// What the services answer a call.
    pub fn answer(&mut self, name: &str, input: &Object) -> Answer {
        if let Some(mut hook) = self.hook.take() {
            let answer = hook(self, name, input);
            self.hook.get_or_insert(hook);
            if let Some(answer) = answer {
                return answer;
            }
        }
        if self.denied.contains(name) {
            return Err("AccessDeniedException");
        }
        if self.failing.contains(name) {
            return Err("ServiceUnavailableException");
        }
        if input.string("repositoryName").is_some_and(|repository| *repository != "orders") {
            return Err("RepositoryDoesNotExistException");
        }
        match name {
            "GetRepository" => Ok(obj! { "repositoryMetadata" => obj! {
                "repositoryId" => "repo-uuid",
                "repositoryName" => "orders",
                "cloneUrlHttp" => "https://git-codecommit.ap-northeast-1.amazonaws.com/v1/repos/orders",
                "Arn" => REPOSITORY_ARN,
            }}
            .into()),
            "GetBranch" => {
                let name = input.text("branchName");
                let head = self.branch(&name).ok_or("BranchDoesNotExistException")?;
                Ok(obj! { "branch" => obj! { "branchName" => &name, "commitId" => head } }.into())
            }
            "GetFolder" => self.folder(input),
            "GetBlob" => {
                let content = self.blobs.get(&input.text("blobId")).ok_or("BlobIdDoesNotExistException")?;
                Ok(obj! { "content" => BASE64_STANDARD.encode(content) }.into())
            }
            "GetFile" => {
                let commit = self.commit_of(input, "commitSpecifier")?;
                let file = self.commits[&commit].get(&input.text("filePath")).ok_or("FileDoesNotExistException")?;
                let content = BASE64_STANDARD.encode(&self.blobs[&file.blob]);
                Ok(obj! { "blobId" => &file.blob, "fileMode" => file.mode, "fileContent" => content }.into())
            }
            "GetDifferences" => self.differences(input),
            "GetCommit" => self.get_commit(input),
            "GetMergeConflicts" => self.merge_conflicts(input),
            "CreateBranch" => {
                let commit = self.commit_of(input, "commitId")?;
                let name = input.text("branchName");
                if self.branches.contains_key(&name) {
                    return Err("BranchNameExistsException");
                }
                self.branches.insert(name, commit);
                Ok(Object::new().into())
            }
            "DeleteBranch" => {
                let name = input.text("branchName");
                let commit = self.branches.shift_remove(&name).ok_or("BranchDoesNotExistException")?;
                Ok(obj! { "deletedBranch" => obj! { "branchName" => name, "commitId" => commit } }.into())
            }
            "CreateCommit" => self.create_commit(input),
            "CreateUnreferencedMergeCommit" => self.merge_commit(input),
            "MergeBranchesByFastForward" => {
                let source = self.commit_of(input, "sourceCommitSpecifier")?;
                let destination = self.commit_of(input, "destinationCommitSpecifier")?;
                let target = input.text("targetBranch");
                let tip = self.branch(&target).ok_or("BranchDoesNotExistException")?;
                if !self.is_ancestor(&destination, &source) || !self.is_ancestor(tip, &source) {
                    return Err("ManualMergeRequiredException");
                }
                self.branches.insert(target, source.clone());
                Ok(obj! { "commitId" => source }.into())
            }
            "CreatePullRequest" => self.create_pull(input),
            "GetPullRequest" => {
                self.pull(input)?;
                Ok(obj! { "pullRequest" => self.pull_request(&input.text("pullRequestId")) }.into())
            }
            "ListPullRequests" => {
                let status = input.text("pullRequestStatus");
                let ids = self.pulls.iter().filter(|(_, pull)| pull.status == status).map(|(id, _)| id);
                Ok(obj! { "pullRequestIds" => ids.collect::<Value>() }.into())
            }
            "UpdatePullRequestTitle" => {
                self.pull(input)?.title = input.text("title");
                Ok(Object::new().into())
            }
            "UpdatePullRequestDescription" => {
                self.pull(input)?.description = input.text("description");
                Ok(Object::new().into())
            }
            "UpdatePullRequestStatus" => {
                let pull = self.pull(input)?;
                if pull.status == "CLOSED" || input.text("pullRequestStatus") != "CLOSED" {
                    return Err("InvalidPullRequestStatusUpdateException");
                }
                pull.status = "CLOSED";
                Ok(obj! { "pullRequest" => self.pull_request(&input.text("pullRequestId")) }.into())
            }
            "MergePullRequestByFastForward" => self.merge_pull(input),
            "EvaluatePullRequestApprovalRules" => {
                let unmet = if self.approved { arr![] } else { arr!["a rule"] };
                let evaluation = obj! { "approved" => self.approved, "overridden" => self.overridden };
                Ok(obj! { "evaluation" => evaluation.with("approvalRulesNotSatisfied", unmet) }.into())
            }
            "GetPullRequestApprovalStates" => {
                self.pull(input)?;
                Ok(obj! { "approvals" => arr![] }.into())
            }
            "CreatePullRequestApprovalRule" => {
                let content = input.text("approvalRuleContent");
                self.pull(input)?.rules.insert(input.text("approvalRuleName"), content);
                Ok(Object::new().into())
            }
            "UpdatePullRequestApprovalRuleContent" => {
                let content = input.text("newRuleContent");
                self.pull(input)?.rules.insert(input.text("approvalRuleName"), content);
                Ok(Object::new().into())
            }
            "DeletePullRequestApprovalRule" => {
                self.pull(input)?.rules.shift_remove(&input.text("approvalRuleName"));
                Ok(Object::new().into())
            }
            "GetCommentsForPullRequest" => {
                let comments = self.pull(input)?.comments.iter().map(|comment| {
                    let (id, content) = (&comment.id, &comment.content);
                    obj! { "commentId" => id, "content" => content, "authorArn" => &comment.author }
                });
                let thread = obj! { "comments" => comments.collect::<Value>() };
                Ok(obj! { "commentsForPullRequestData" => arr![thread] }.into())
            }
            "PostCommentForPullRequest" => {
                // The service validates its input before it looks for the pull request.
                if input.text("beforeCommitId") == input.text("afterCommitId") {
                    return Err("BeforeCommitIdAndAfterCommitIdAreSameException");
                }
                let comments = &mut self.pull(input)?.comments;
                let id = format!("comment-{}", comments.len());
                comments.push(Comment { id: id.clone(), content: input.text("content"), author: SESSION.into() });
                Ok(obj! { "comment" => obj! { "commentId" => id } }.into())
            }
            "UpdateComment" => {
                let id = input.text("commentId");
                let mut comments = self.pulls.values_mut().flat_map(|pull| &mut pull.comments);
                let comment = comments.find(|comment| comment.id == id).ok_or("CommentDoesNotExistException")?;
                comment.content = input.text("content");
                Ok(obj! { "comment" => obj! { "commentId" => id } }.into())
            }
            "ListBuildsForProject" => self.list_builds(input),
            "BatchGetBuilds" => self.read_builds(input),
            "StartBuild" => {
                Ok(obj! { "build" => obj! { "id" => format!("{}:started", input.text("projectName")) } }.into())
            }
            "GetUser" if input.text("UserName").eq_ignore_ascii_case("alice") => {
                Ok(obj! { "User" => obj! { "Arn" => ALICE, "UserName" => "Alice" } }.into())
            }
            "GetUser" => Err("NoSuchEntity"),
            "GetRole" => {
                let role = self.roles.get(&input.text("RoleName").to_lowercase()).ok_or("NoSuchEntity")?;
                let role = obj! { "Arn" => role.arn, "Path" => role.path, "RoleName" => role.name };
                Ok(obj! { "Role" => role }.into())
            }
            "SimulatePrincipalPolicy" => {
                let decision = *self.decisions.get(&*input.text("PolicySourceArn")).ok_or("NoSuchEntity")?;
                let actions = input.array("ActionNames").unwrap().iter();
                let results = actions.map(|action| obj! { "EvalActionName" => action, "EvalDecision" => decision });
                Ok(obj! { "EvaluationResults" => results.collect::<Value>() }.into())
            }
            _ => panic!("the adapter sent {name}"),
        }
    }

    fn folder(&self, input: &Object) -> Answer {
        let commit = self.commit_of(input, "commitSpecifier")?;
        let folder = input.text("folderPath");
        let prefix = match folder.trim_start_matches('/') {
            "" => String::new(),
            folder => format!("{folder}/"),
        };
        let mut files = Vec::new();
        let mut folders = IndexSet::new();
        for (path, file) in &self.commits[&commit] {
            let Some(rest) = path.strip_prefix(&prefix) else { continue };
            match rest.split_once('/') {
                Some((folder, _)) => {
                    folders.insert(format!("{prefix}{folder}"));
                }
                None => {
                    files.push(obj! { "absolutePath" => path, "blobId" => &file.blob, "fileMode" => file.mode });
                }
            }
        }
        let folders = folders.into_iter().map(|path| obj! { "absolutePath" => path });
        Ok(obj! {
            "commitId" => commit,
            "folderPath" => folder,
            "files" => files,
            "subFolders" => folders.collect::<Value>(),
        }
        .into())
    }

    fn differences(&self, input: &Object) -> Answer {
        let before = &self.commits[&self.commit_of(input, "beforeCommitSpecifier")?];
        let after = &self.commits[&self.commit_of(input, "afterCommitSpecifier")?];
        let paths = before.keys().chain(after.keys()).collect::<IndexSet<_>>().into_iter();
        let changed = paths.filter(|path| before.get(*path) != after.get(*path));
        let differences = changed.map(|path| {
            let blob = |file: &File| {
                let mode = if file.mode == EXECUTABLE { "100755" } else { "100644" };
                obj! { "path" => path, "blobId" => &file.blob, "mode" => mode }
            };
            let mut difference = Object::new();
            difference.extend(before.get(path).map(|file| ("beforeBlob", blob(file))));
            difference.extend(after.get(path).map(|file| ("afterBlob", blob(file))));
            difference
        });
        Ok(obj! { "differences" => differences.collect::<Value>() }.into())
    }

    fn get_commit(&self, input: &Object) -> Answer {
        let id = self.commit_of(input, "commitId")?;
        let email = self.authors.get(&id).copied().unwrap_or("milo@example.test");
        let parents = self.parents[&id].as_slice();
        let mut commit = obj! { "commitId" => &id, "parents" => parents, "author" => obj! { "email" => email } };
        let at = self.committed.get(&id);
        commit.extend(at.map(|at| ("committer", obj! { "email" => email, "date" => format!("{at} +0900") })));
        Ok(obj! { "commit" => commit }.into())
    }

    fn merge_conflicts(&self, input: &Object) -> Answer {
        let destination = self.commit_of(input, "destinationCommitSpecifier")?;
        let source = self.commit_of(input, "sourceCommitSpecifier")?;
        if input.text("mergeOption") == "FAST_FORWARD_MERGE" {
            return Ok(obj! { "mergeable" => self.is_ancestor(&destination, &source) }.into());
        }
        let mut answer = obj! { "mergeable" => true };
        answer.extend(self.merge_base(&destination, &source).map(|base| ("baseCommitId", base)));
        Ok(answer.into())
    }

    fn create_commit(&mut self, input: &Object) -> Answer {
        let parent = input.text("parentCommitId");
        let mut tree = self.commits.get(&parent).ok_or("ParentCommitDoesNotExistException")?.clone();
        let branch = input.text("branchName");
        if self.branch(&branch).ok_or("BranchDoesNotExistException")? != parent {
            return Err("ParentCommitIdOutdatedException");
        }
        let entries =
            |key: &str| input.array(key).unwrap_or_default().iter().map(|e| e.as_object().unwrap().clone());
        let mode = |entry: &Object| if entry.text("fileMode") == EXECUTABLE { EXECUTABLE } else { NORMAL };
        for entry in entries("putFiles") {
            let content = BASE64_STANDARD.decode(entry.text("fileContent")).unwrap();
            tree.insert(entry.text("filePath"), self.file(content, mode(&entry)));
        }
        for entry in entries("deleteFiles") {
            tree.shift_remove(&entry.text("filePath")).ok_or("FileDoesNotExistException")?;
        }
        for entry in entries("setFileModes") {
            tree.get_mut(&entry.text("filePath")).ok_or("FileDoesNotExistException")?.mode = mode(&entry);
        }
        let commit = self.commit(tree, &input.text("commitMessage"), [&parent]);
        self.branches.insert(branch, commit.clone());
        Ok(obj! { "commitId" => commit }.into())
    }

    /// A three-way merge, in which the source wins paths in conflict when the call says so.
    fn merge_commit(&mut self, input: &Object) -> Answer {
        let source = self.commit_of(input, "sourceCommitSpecifier")?;
        let destination = self.commit_of(input, "destinationCommitSpecifier")?;
        let base = self.merge_base(&source, &destination).ok_or("ManualMergeRequiredException")?;
        let [base, ours, theirs] = [&base, &destination, &source].map(|commit| &self.commits[commit]);
        let mut merged = Tree::new();
        for path in base.keys().chain(ours.keys()).chain(theirs.keys()).collect::<IndexSet<_>>() {
            let (original, mine, other) = (base.get(path), ours.get(path), theirs.get(path));
            let conflict = original != mine && original != other && mine != other;
            if conflict && input.text("conflictResolutionStrategy") != "ACCEPT_SOURCE" {
                return Err("ManualMergeRequiredException");
            }
            let kept = if conflict || original == mine { other } else { mine };
            merged.extend(kept.map(|file| (path.clone(), file.clone())));
        }
        let commit = self.commit(merged, &input.text("commitMessage"), [&destination, &source]);
        Ok(obj! { "commitId" => commit }.into())
    }

    fn create_pull(&mut self, input: &Object) -> Answer {
        let target = input.array("targets").unwrap()[0].as_object().unwrap();
        let (source, destination) = (target.text("sourceReference"), target.text("destinationReference"));
        if source == destination {
            return Err("SourceAndDestinationAreSameException");
        }
        let token = input.text("clientRequestToken");
        let known = self.pulls.iter().find(|(_, pull)| pull.token == token).map(|(id, _)| id.clone());
        let id = known.unwrap_or_else(|| {
            let id = (self.pulls.len() + 1).to_string();
            let pull = Pull {
                title: input.text("title"),
                description: input.text("description"),
                source,
                destination,
                status: "OPEN",
                token,
                author: SESSION.into(),
                merged: None,
                rules: IndexMap::new(),
                comments: Vec::new(),
            };
            self.pulls.insert(id.clone(), pull);
            id
        });
        Ok(obj! { "pullRequest" => self.pull_request(&id) }.into())
    }

    fn merge_pull(&mut self, input: &Object) -> Answer {
        let commit = input.text("sourceCommitId");
        let pull = self.pull(input)?;
        let (source, destination) = (pull.source.clone(), pull.destination.clone());
        if self.branch(&source) != Some(&commit) {
            return Err("TipOfSourceReferenceIsDifferentException");
        }
        if !self.is_ancestor(&self.branches[&destination], &commit) {
            return Err("ManualMergeRequiredException");
        }
        self.branches.insert(destination, commit.clone());
        let pull = self.pull(input)?;
        pull.merged = Some(commit);
        pull.status = "CLOSED";
        Ok(Object::new().into())
    }

    fn list_builds(&self, input: &Object) -> Answer {
        let builds = self.builds.get(&input.text("projectName")).ok_or("ResourceNotFoundException")?;
        // The service takes no order for a project with more than 100 builds.
        if input.has("sortOrder") && builds.len() > BUILD_PAGE {
            return Err("InvalidInputException");
        }
        let start = input.string("nextToken").map_or(0, |token| token.to_str().unwrap().parse::<usize>().unwrap());
        let ids = builds.iter().rev().map(|build| &build.id);
        let mut answer = obj! { "ids" => ids.skip(start).take(BUILD_PAGE).collect::<Value>() };
        let next = start + BUILD_PAGE;
        answer.extend((next < builds.len()).then(|| ("nextToken", next.to_string())));
        Ok(answer.into())
    }

    fn read_builds(&self, input: &Object) -> Answer {
        let ids: Vec<String> = input.array("ids").unwrap().iter().map(|id| js::string(id).to_string()).collect();
        if ids.len() > BUILD_PAGE {
            return Err("InvalidInputException");
        }
        let all = self.builds.iter().flat_map(|(project, builds)| builds.iter().map(move |build| (project, build)));
        let found: Vec<_> =
            all.filter(|(_, build)| ids.contains(&build.id) && !self.unreadable.contains(&build.id)).collect();
        let missing = ids.iter().filter(|id| !found.iter().any(|(_, build)| build.id == **id));
        let builds = found.iter().map(|(project, build)| {
            let phases = build.phases.iter().map(|(kind, status, contexts)| {
                let contexts =
                    contexts.iter().map(|(code, message)| obj! { "statusCode" => *code, "message" => *message });
                obj! { "phaseType" => *kind, "phaseStatus" => *status, "contexts" => contexts.collect::<Value>() }
            });
            obj! {
                "id" => &build.id,
                "projectName" => *project,
                "resolvedSourceVersion" => &build.version,
                "buildStatus" => build.status,
                "buildComplete" => build.complete,
                "startTime" => build.started as f64 / 1000.0,
                "phases" => phases.collect::<Value>(),
            }
        });
        Ok(obj! { "builds" => builds.collect::<Value>(), "buildsNotFound" => missing.collect::<Value>() }.into())
    }
}
