use ctx::Ctx;

use super::CanonicalTable;

/// A fixture creates and deletes tables, so it must never reach an account's.
#[tokio::test]
async fn only_a_test_dynamodb_is_accepted() {
    let refuses = async |endpoint: &str, is_flow| {
        let table = CanonicalTable::create(&Ctx::background(), endpoint, is_flow).await;
        table.err().expect("a refusal").to_string() == "the fixture accepts a loopback test DynamoDB only"
    };
    for endpoint in [
        "https://dynamodb.us-east-1.amazonaws.com",
        "http://127.0.0.1.example.test:8007",
        "http://127.0.0.1@example.test:8007",
        "http://localhost.example.test",
        "http://10.0.0.1:8007",
        "http://0.0.0.0:8007",
    ] {
        assert!(refuses(endpoint, false).await && refuses(endpoint, true).await, "{endpoint}");
    }
    assert!(refuses("http://dynamodb-test:8000", false).await, "Compose's is a flow's");
    assert!(CanonicalTable::create(&Ctx::background(), "no address", false).await.is_err());
}
