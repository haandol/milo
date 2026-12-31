use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aws_sdk_dynamodb::types::{AttributeValue, DeleteRequest, PutRequest, WriteRequest};
use ctx::Ctx;
use futures::StreamExt;
use table::name::{
    ACTION, ACTOR, AT, BODY, EPOCH, EXPIRES_AT, PARTITION_KEY, PROJECT, REMOVED, REVISION, SEALED, SEQUENCE,
    TARGET, USER,
};
use table::{Client, Database, DynamoDb, Item, Key, document_id, flag, number, partition, text};

use crate::local::{LOCAL, Local, LocalTable};
use crate::{Audit, Document, Secret, State, Token};

/// How many items one request writes, as DynamoDB allows, and how many such requests are made at once.
const BATCH: usize = 25;
const PARALLEL_BATCHES: usize = 4;

/// One test's canonical table, deleted when it is dropped.
pub struct Table {
    pub name: String,
    client: Client,
    local: &'static Local,
}

impl Table {
    /// Creates a table of the test's own; None skips the test.
    pub async fn create() -> Option<Table> {
        let local = LOCAL.as_ref()?;
        let table = Table::new(local, local.databases[fastrand::usize(..local.databases.len())].clone());
        let (client, name) = (table.client.clone(), table.name.clone());
        let created = async move { table::create(&Ctx::background(), &client, &name).await };
        local.call(created).await.expect("the test's table");
        Some(table)
    }

    /// Names a table for the test without creating it, in the database that [`table::local_client`] reaches; None
    /// skips the test.
    pub async fn named() -> Option<Table> {
        let local = LOCAL.as_ref()?;
        Some(Table::new(local, local.named.clone()))
    }

    fn new(local: &'static Local, client: Client) -> Table {
        let mut suffix = [0; 16];
        getrandom::fill(&mut suffix).expect("a random name");
        Table { name: format!("milo-test-{}", hex::encode(suffix)), client, local }
    }

    /// The table for a store. A test may pause its clock and use it.
    pub fn database(&self) -> Arc<dyn Database> {
        let table = DynamoDb::new(self.client.clone(), &*self.name).expect("the table's name");
        Arc::new(LocalTable { local: self.local, table: Arc::new(table) })
    }

    /// Runs a request to its answer.
    async fn call<T, E>(&self, request: impl Future<Output = Result<T, E>> + Send + 'static) -> T
    where
        T: Send + 'static,
        E: std::fmt::Debug + Send + 'static,
    {
        self.local.call(request).await.expect("the local DynamoDB's answer")
    }

    /// The table's items, in no order.
    pub async fn items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        let mut from = None;
        loop {
            let scan = self.client.scan().table_name(&self.name).consistent_read(true);
            let page = self.call(scan.set_exclusive_start_key(from).send()).await;
            items.extend(page.items.unwrap_or_default().into_iter().map(Item::from));
            from = page.last_evaluated_key;
            if from.is_none() {
                return items;
            }
        }
    }

    /// One item; None when there is none.
    pub async fn item(&self, key: &Key) -> Option<Item> {
        let request = self.client.get_item().table_name(&self.name).consistent_read(true);
        self.call(request.set_key(attributes(key)).send()).await.item.map(Item::from)
    }

    /// The document's last revision in the table, 0 when it has none.
    async fn last_revision(&self, document: &Document) -> i64 {
        let query = self.client.query().table_name(&self.name).consistent_read(true).scan_index_forward(false);
        let request = query
            .limit(1)
            .key_condition_expression(format!("{PARTITION_KEY}=:pk"))
            .expression_attribute_values(":pk", text(partition::revisions(&document.kind, &document.id)));
        let last = self.call(request.send()).await.items.unwrap_or_default().pop();
        last.map_or(0, |last| Item::from(last).number(REVISION))
    }

    async fn batch(&self, requests: Vec<WriteRequest>) {
        // Parts of their own keep the future `Send`: a double of a port writes records while it answers.
        let parts: Vec<Vec<WriteRequest>> = requests.chunks(BATCH).map(<[WriteRequest]>::to_vec).collect();
        let parts = parts.into_iter().map(|part| async {
            let mut left = HashMap::from([(self.name.clone(), part)]);
            while !left.is_empty() {
                let request = self.client.batch_write_item().set_request_items(Some(left));
                left = self.call(request.send()).await.unprocessed_items.unwrap_or_default();
            }
        });
        futures::stream::iter(parts).buffer_unordered(PARALLEL_BATCHES).collect::<Vec<()>>().await;
    }

    /// Makes the table hold these records and nothing else, as [`Table::seed`] writes them into a new table: the audit
    /// sequence goes on from the last of these entries. It writes only what differs, so a test that starts again and
    /// again from similar states pays for the differences.
    pub async fn replace(&self, state: &State) {
        let mut wanted = items_of(state);
        let mut requests = Vec::new();
        for held in self.items().await {
            let key = held.key();
            match wanted.get(&key) {
                Some(item) if *item == held => {
                    wanted.remove(&key);
                }
                Some(_) => {}
                None => requests.push(delete(&key)),
            }
        }
        requests.extend(wanted.into_values().map(put));
        self.batch(requests).await;
        self.advance_to(last_sequence(state)).await;
    }

    /// Writes the records into the table. A document is also the revision it names, which must be its last, and
    /// revisions without a document are a removed one's. The fence follows the audit entries and advances, as a commit
    /// does.
    pub async fn seed(&self, state: &State) {
        self.batch(items_of(state).into_values().map(put).collect()).await;
        self.advance_to(last_sequence(state)).await;
    }

    /// Puts documents over what the table holds, as another writer did: new ones, and the present ones at their last
    /// revision or a later one.
    pub async fn write(&self, documents: &[Document]) {
        for document in documents {
            let held = self.last_revision(document).await;
            assert!(held <= document.revision, "{} {} is at {held}", document.kind, document.id);
        }
        self.seed(&State { documents: documents.to_vec(), ..State::default() }).await;
    }

    /// Adds revisions of documents the table holds, before their last one.
    pub async fn write_history(&self, revisions: &[Document]) {
        let mut requests = Vec::new();
        for document in revisions {
            if document.revision < self.last_revision(document).await {
                let key = Key::revision(&document.kind, &document.id, document.revision);
                requests.push(put(item(&key, record(document))));
            }
        }
        self.batch(requests).await;
    }

    /// Moves the fence as another writer's commit does.
    pub async fn advance(&self) {
        self.advance_to(0).await;
    }

    /// Moves the fence as a commit whose last audit entry is `sequence` does.
    async fn advance_to(&self, sequence: i64) {
        let mut fence = self.item(&Key::fence()).await.unwrap_or_else(|| Key::fence().item());
        fence.set(EPOCH, number(fence.number(EPOCH) + 1));
        fence.set(SEQUENCE, number(fence.number(SEQUENCE).max(sequence)));
        let request = self.client.put_item().table_name(&self.name).set_item(Some(fence.into_attributes()));
        self.call(request.send()).await;
    }

    /// Deletes a document and keeps its revisions, as the store removes a membership.
    pub async fn remove(&self, kind: impl AsRef<str>, id: &str) {
        let kind = kind.as_ref();
        let state = self.state().await;
        for document in state.documents.iter().filter(|document| document.kind == kind && document.id == id) {
            let last = Key::revision(kind, id, document.revision);
            let revision = self.item(&last).await.expect("the document's last revision");
            let listed = Key::document(kind, &document.project_id, id);
            self.batch(vec![put(revision.with(REMOVED, flag())), delete(&listed)]).await;
        }
        self.advance().await;
    }

    /// Deletes every credential.
    pub async fn remove_secrets(&self) {
        let secrets = self.state().await.secrets;
        let keys = secrets
            .iter()
            .flat_map(|secret| [Key::secret_owner(&secret.id), Key::secret(&secret.project_id, &secret.id)]);
        self.batch(keys.map(|key| delete(&key)).collect()).await;
        self.advance().await;
    }

    /// Every record.
    pub async fn state(&self) -> State {
        let mut state = State::default();
        for item in self.items().await {
            let key = item.key();
            let (family, rest) = key.partition.split_once('#').unwrap_or((&key.partition, ""));
            let document = |kind: &str, id: &str| {
                Document::new(kind, id, item.text(PROJECT), item.number(REVISION), item.text(BODY))
            };
            match family {
                "doc" => state.documents.push(document(rest, document_id(&item))),
                "rev" => {
                    let (kind, id) = rest.split_once('#').unwrap_or((rest, ""));
                    state.revisions.push(document(kind, id));
                }
                "audit" => state.audit.push(Audit {
                    sequence: item.number(SEQUENCE),
                    project_id: rest.to_owned(),
                    actor_id: item.text(ACTOR).to_owned(),
                    action: item.text(ACTION).to_owned(),
                    target_id: item.text(TARGET).to_owned(),
                    at: item.number(AT),
                }),
                "secrets" => state.secrets.push(Secret {
                    id: key.sort.clone(),
                    project_id: rest.to_owned(),
                    sealed: item.text(SEALED).to_owned(),
                }),
                "token" => state.tokens.push(Token {
                    hash: rest.to_owned(),
                    user_id: item.text(USER).to_owned(),
                    expires_at: item.has(EXPIRES_AT).then(|| item.number(EXPIRES_AT)),
                }),
                _ => {}
            }
        }
        for documents in [&mut state.documents, &mut state.revisions] {
            documents.sort_by(|a, b| (&a.kind, &a.id, a.revision).cmp(&(&b.kind, &b.id, b.revision)));
        }
        state.audit.sort_by_key(|entry| entry.sequence);
        state.secrets.sort_by(|a, b| a.id.cmp(&b.id));
        state.tokens.sort_by(|a, b| a.hash.cmp(&b.hash));
        state
    }

    /// Every record as text, to compare the state before and after a refused request or to look for a value in it.
    pub async fn everything(&self) -> String {
        format!("{:?}", self.state().await)
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // A named table may not exist, and one that is left only costs the local DynamoDB memory.
        let _ = self.local.wait(self.client.delete_table().table_name(&self.name).send());
    }
}

fn attributes(key: &Key) -> Option<HashMap<String, AttributeValue>> {
    Some(key.item().into_attributes())
}

fn put(item: Item) -> WriteRequest {
    let request = PutRequest::builder().set_item(Some(item.into_attributes())).build();
    WriteRequest::builder().put_request(request.expect("the item to put")).build()
}

fn delete(key: &Key) -> WriteRequest {
    let request = DeleteRequest::builder().set_key(attributes(key)).build();
    WriteRequest::builder().delete_request(request.expect("the key to delete")).build()
}

fn item(key: &Key, attributes: Item) -> Item {
    let mut item = key.item();
    item.extend(attributes);
    item
}

fn record(document: &Document) -> Item {
    Item::from([
        (PROJECT, text(&*document.project_id)),
        (REVISION, number(document.revision)),
        (BODY, text(&*document.body)),
    ])
}

fn last_sequence(state: &State) -> i64 {
    state.audit.iter().map(|entry| entry.sequence).max().unwrap_or(0)
}

/// The state's records as the store keeps them.
fn items_of(state: &State) -> HashMap<Key, Item> {
    let mut items = HashMap::new();
    let mut add = |key: Key, attributes: Item| {
        items.insert(key.clone(), item(&key, attributes));
    };
    let revision_key = |document: &Document| Key::revision(&document.kind, &document.id, document.revision);
    let mut last: HashMap<(&str, &str), i64> = HashMap::new();
    for revision in &state.revisions {
        add(revision_key(revision), record(revision));
        let last = last.entry((&revision.kind, &revision.id)).or_default();
        *last = revision.revision.max(*last);
    }
    let mut current = HashSet::new();
    for document in &state.documents {
        let id = (document.kind.as_str(), document.id.as_str());
        let last = last.get(&id).copied().unwrap_or(0);
        assert!(document.revision >= last, "{} {} is not at its last revision", document.kind, document.id);
        add(revision_key(document), record(document));
        add(Key::document(&document.kind, &document.project_id, &document.id), record(document));
        current.insert(id);
    }
    for revision in &state.revisions {
        let id = (revision.kind.as_str(), revision.id.as_str());
        if !current.contains(&id) && last.get(&id) == Some(&revision.revision) {
            add(revision_key(revision), record(revision).with(REMOVED, flag()));
        }
    }
    for entry in &state.audit {
        let attributes = Item::from([
            (SEQUENCE, number(entry.sequence)),
            (ACTOR, text(&*entry.actor_id)),
            (ACTION, text(&*entry.action)),
            (TARGET, text(&*entry.target_id)),
            (AT, number(entry.at)),
        ]);
        add(Key::audit(&entry.project_id, entry.sequence), attributes);
    }
    for secret in &state.secrets {
        add(Key::secret_owner(&secret.id), Item::from([(PROJECT, text(&*secret.project_id))]));
        add(Key::secret(&secret.project_id, &secret.id), Item::from([(SEALED, text(&*secret.sealed))]));
    }
    for token in &state.tokens {
        let mut session = Item::from([(USER, text(&*token.user_id))]);
        if let Some(expires_at) = token.expires_at {
            session.set(EXPIRES_AT, number(expires_at));
        }
        add(Key::token(&token.hash), session);
    }
    items
}
