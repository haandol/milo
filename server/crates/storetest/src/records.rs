//! The records of a table as the tests see them.

/// An entity document, or one of its revisions, as the table holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Document {
    pub kind: String,
    pub id: String,
    pub project_id: String,
    pub revision: i64,
    pub body: String,
}

impl Document {
    pub fn new(
        kind: impl Into<String>,
        id: impl Into<String>,
        project_id: impl Into<String>,
        revision: i64,
        body: impl Into<String>,
    ) -> Document {
        Document { kind: kind.into(), id: id.into(), project_id: project_id.into(), revision, body: body.into() }
    }
}

/// An audit entry as the table holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Audit {
    pub sequence: i64,
    pub project_id: String,
    pub actor_id: String,
    pub action: String,
    pub target_id: String,
    pub at: i64,
}

/// A sealed credential as the table holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Secret {
    pub id: String,
    pub project_id: String,
    pub sealed: String,
}

/// A session token as the table holds it: the hash of its value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Token {
    pub hash: String,
    pub user_id: String,
    pub expires_at: Option<i64>,
}

/// The table's records: documents by kind and id, revisions by kind, id and revision, audit entries by sequence, and
/// secrets and tokens by id and hash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub documents: Vec<Document>,
    pub revisions: Vec<Document>,
    pub audit: Vec<Audit>,
    pub secrets: Vec<Secret>,
    pub tokens: Vec<Token>,
}

/// The documents of a kind.
pub fn of(documents: &[Document], kind: impl AsRef<str>) -> Vec<&Document> {
    documents.iter().filter(|document| document.kind == kind.as_ref()).collect()
}

/// The documents of a project.
pub fn in_project<'a>(documents: &'a [Document], project_id: &str) -> Vec<&'a Document> {
    documents.iter().filter(|document| document.project_id == project_id).collect()
}
