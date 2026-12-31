use ctx::Ctx;
use jsjson::Value;
use store::Kind;
use storetest::Table;

use crate::operator::record_operator;

/// Each start of the API records it, and several may start at once.
#[tokio::test]
async fn the_development_operator_is_recorded_once() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), apitest::store(&table));
    let token = "a-token";
    let starts = (0..4).map(|_| record_operator(&ctx, &store, token));
    futures::future::try_join_all(starts).await.unwrap();
    record_operator(&ctx, &store, token).await.unwrap();
    let users = store.list(&ctx, Kind::Users, None).await.unwrap();
    let [operator] = users.as_slice() else { panic!("{} users", users.len()) };
    let authenticated = store.authenticate(&ctx, token, base::system_now()).await.unwrap().unwrap();
    assert_eq!(*authenticated, **operator);
    let operator = jsjson::parse_bytes(operator).unwrap();
    let operator = operator.as_object().unwrap();
    assert_eq!((operator.text("name"), operator.text("projectId")), ("운영자".into(), "installation".into()));
    assert_eq!(operator.get("operator"), Some(&Value::from(true)));

    // Another token is another operator's.
    record_operator(&ctx, &store, "another-token").await.unwrap();
    assert_eq!(store.list(&ctx, Kind::Users, None).await.unwrap().len(), 2);
}
