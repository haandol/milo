//! The requests the table's port makes, seen by a DynamoDB that answers as told.

use std::sync::{Arc, Mutex};

use ctx::{Canceled, Ctx};
use domain::{Code, Failure};
use jsjson::Object;
use table::{Action, Check, Database, DynamoDb, Item, Key, Query, Range, Refusal, Update, flag, number, text};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// A request as the service got it: the operation and its input.
type Request = (String, Object);

/// Answers the requests with these statuses and bodies, one after the other and the last one for ever, and records
/// them.
async fn service(answers: Vec<(u16, &'static str)>) -> (DynamoDb, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(answer(stream, answers.clone(), recorded.clone()));
        }
    });
    (DynamoDb::new(table::local_client(&endpoint, "us-east-1"), "milo").unwrap(), requests)
}

async fn answer(stream: TcpStream, answers: Vec<(u16, &'static str)>, requests: Arc<Mutex<Vec<Request>>>) {
    let mut stream = BufReader::new(stream);
    loop {
        let (mut operation, mut length) = (String::new(), 0);
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let Some((name, value)) = line.trim_end().split_once(": ") else {
                if line == "\r\n" { break } else { continue }
            };
            match name.to_ascii_lowercase().as_str() {
                "x-amz-target" => operation = value.rsplit('.').next().unwrap().to_owned(),
                "content-length" => length = value.parse().unwrap(),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let input = jsjson::parse_bytes(&body).unwrap().as_object().unwrap().clone();
        let at = {
            let mut requests = requests.lock().unwrap();
            requests.push((operation, input));
            (requests.len() - 1).min(answers.len() - 1)
        };
        let (status, body) = answers[at];
        let length = body.len();
        let head = format!("HTTP/1.1 {status} X\r\ncontent-type: application/x-amz-json-1.0\r\n");
        let answer = format!("{head}content-length: {length}\r\n\r\n{body}");
        if stream.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn update() -> Update {
    Update {
        key: Key::fence(),
        change: "SET #a=:a".to_owned(),
        condition: "attribute_not_exists(#a)".to_owned(),
        names: vec![("#a", "a")],
        values: vec![(":a", number(1))],
    }
}

fn check() -> Check {
    Check {
        key: Key::fence(),
        condition: "attribute_not_exists(#a)".to_owned(),
        names: vec![("#a", "a")],
        values: vec![],
    }
}

fn query(range: Range) -> Query {
    Query { partition: "doc#runs".to_owned(), range, descending: true, limit: Some(3), from: None }
}

#[tokio::test]
async fn a_transaction_keeps_its_token_over_four_attempts() {
    let (table, requests) = service(vec![(500, r#"{"__type":"InternalServerError"}"#)]).await;
    let failed = table.transact(&Ctx::background(), vec![Action::Update(update())]).await.unwrap_err();
    assert!(!failed.has::<Refusal>());
    let requests = requests.lock().unwrap();
    let tokens: Vec<String> = requests.iter().map(|(_, input)| input.text("ClientRequestToken")).collect();
    assert_eq!(tokens.len(), 4);
    assert!(!tokens[0].is_empty() && tokens.iter().all(|token| *token == tokens[0]));
    assert!(requests.iter().all(|(operation, _)| operation == "TransactWriteItems"));
}

#[tokio::test]
async fn two_transactions_have_tokens_of_their_own() {
    let (table, requests) = service(vec![(200, "{}")]).await;
    for _ in 0..2 {
        // Two functions that start at the same moment of their machines' clocks seed the thread's generator alike.
        fastrand::seed(7);
        table.transact(&Ctx::background(), vec![Action::Check(check())]).await.unwrap();
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].1.text("ClientRequestToken"), requests[1].1.text("ClientRequestToken"));
}

#[tokio::test]
async fn every_read_is_strongly_consistent_and_of_one_item_or_partition() {
    let (table, requests) = service(vec![(200, r#"{"Items":[],"LastEvaluatedKey":{}}"#)]).await;
    let ctx = Ctx::background();
    assert!(table.get(&ctx, &Key::fence()).await.unwrap().is_none());
    let ranges = [Range::All, Range::Prefix("p#".to_owned()), Range::Between("a".to_owned(), "b".to_owned())];
    for range in ranges {
        assert!(table.query(&ctx, &query(range)).await.unwrap().next.is_none());
    }
    let requests = requests.lock().unwrap();
    let operations: Vec<&str> = requests.iter().map(|(operation, _)| &**operation).collect();
    assert_eq!(operations, ["GetItem", "Query", "Query", "Query"]);
    for (_, input) in &*requests {
        assert_eq!((input.bool("ConsistentRead"), &*input.text("TableName")), (Some(true), "milo"));
    }
    for (_, input) in &requests[1..] {
        assert_eq!((input.bool("ScanIndexForward"), input.number("Limit")), (Some(false), Some(3.0)));
    }
    let conditions: Vec<String> =
        requests[1..].iter().map(|(_, input)| input.text("KeyConditionExpression")).collect();
    assert_eq!(
        conditions,
        ["pk=:pk", "pk=:pk AND begins_with(sk,:prefix)", "pk=:pk AND sk BETWEEN :low AND :high"]
    );
}

#[tokio::test]
async fn a_transaction_is_made_of_single_item_writes() {
    let (table, requests) = service(vec![(200, "{}")]).await;
    let item = Item::from([("pk", text("a")), ("sk", text("b")), ("removed", flag())]);
    let actions = vec![
        Action::Check(check()),
        Action::Put(item),
        Action::Delete(Key::new("a", "b")),
        Action::Update(update()),
    ];
    table.transact(&Ctx::background(), actions).await.unwrap();
    table.update(&Ctx::background(), update()).await.unwrap();
    let requests = requests.lock().unwrap();
    let actions = requests[0].1.array("TransactItems").unwrap();
    let kinds: Vec<String> = actions
        .iter()
        .map(|action| action.as_object().unwrap().keys().next().unwrap().to_owned().to_string())
        .collect();
    assert_eq!(kinds, ["ConditionCheck", "Put", "Delete", "Update"]);
    // An expression without values has none: DynamoDB refuses an empty set.
    assert!(actions[0].member("ConditionCheck").member("ExpressionAttributeValues").is_undefined());
    assert_eq!(requests[1].0, "UpdateItem");
}

#[tokio::test]
async fn a_refusal_is_told_from_every_other_failure() {
    let canceled = r#"{"__type":"TransactionCanceledException","CancellationReasons":[{"Code":"None"},{"Code":"TransactionConflict"},{}]}"#;
    let reasons = ["None", "TransactionConflict", "None"].map(str::to_owned).to_vec();
    for (body, refusal) in [
        (canceled, Some(Refusal::Canceled(reasons))),
        (r#"{"__type":"com.amazonaws.dynamodb.v20120810#TransactionConflictException"}"#, Some(Refusal::Conflict)),
        (r#"{"__type":"ConditionalCheckFailedException"}"#, Some(Refusal::ConditionFailed)),
        (r#"{"__type":"ResourceNotFoundException"}"#, Some(Refusal::NoTable)),
        (r#"{"__type":"ValidationException"}"#, None),
        (r#"{"__type":"AccessDeniedException"}"#, None),
    ] {
        let (table, requests) = service(vec![(400, body)]).await;
        let failed = match &refusal {
            Some(Refusal::Canceled(_)) => table.transact(&Ctx::background(), vec![Action::Check(check())]).await,
            _ => table.update(&Ctx::background(), update()).await,
        };
        assert_eq!(failed.unwrap_err().find::<Refusal>(), refusal.as_ref(), "{body}");
        assert_eq!(requests.lock().unwrap().len(), 1, "{body}");
    }
}

#[tokio::test]
async fn a_call_ends_with_its_context() {
    let (table, requests) = service(vec![(200, "{}")]).await;
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    assert!(table.get(&ctx, &Key::fence()).await.unwrap_err().is(&Canceled));
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_table_has_a_name() {
    let refused = DynamoDb::new(table::local_client("http://127.0.0.1:1", "us-east-1"), "").err();
    assert!(refused.unwrap().is(&Failure { code: Code::NotReady }));
}

#[test]
fn a_key_dynamodb_cannot_hold_is_invalid() {
    let long = |length: usize| "é".repeat(length / 2);
    for key in [Key::new("a", "b"), Key::new(long(2048), long(1024))] {
        key.check().unwrap();
    }
    for key in [Key::new("", "b"), Key::new("a", ""), Key::new(long(2050), "b"), Key::new("a", long(1026))] {
        assert!(key.check().unwrap_err().is(&Failure { code: Code::InvalidInput }));
    }
}
