use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use ctx::Ctx;
use serde_json::{Value, json};

use crate::agent::{Agent, totp};
use crate::aws_double::{Answer, Service, config};
use crate::cloudformation_tests::handled;
use crate::operator::Operator;
use crate::users::{PASSWORD_CLASSES, new_password};
use crate::{Data, Failure, Properties, Step};

/// The secret of the test vectors of RFC 6238.
const TOTP_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const REFUSED: &str = "AccessDeniedException";

/// A Cognito user pool that requires MFA, with one user at most, and the stores beside it. Every write is recorded in order;
/// `fail` names the call that fails, which takes effect all the same.
struct Pool {
    exists: bool,
    registered: bool,
    password: Value,
    secret_code: &'static str,
    challenge: &'static str,
    without_subject: bool,
    fail: &'static str,
    writes: Vec<String>,
    created: Option<Value>,
    parameter: Option<Value>,
    secret: Option<Value>,
}

impl Pool {
    fn new() -> Pool {
        Pool {
            exists: false,
            registered: false,
            password: Value::Null,
            secret_code: TOTP_SECRET,
            challenge: "MFA_SETUP",
            without_subject: false,
            fail: "",
            writes: Vec::new(),
            created: None,
            parameter: None,
            secret: None,
        }
    }

    fn attributes(&self) -> Value {
        let email = json!({ "Name": "email", "Value": "somebody@example.com" });
        if self.without_subject {
            return json!([email]);
        }
        json!([email, { "Name": "sub", "Value": "subject" }])
    }
}

impl Service for Pool {
    fn call(&mut self, operation: &str, input: &Value) -> Answer {
        if operation != "AdminGetUser" {
            self.writes.push(operation.to_owned());
        }
        let output = match operation {
            "AdminGetUser" if self.exists => {
                let settings = if self.registered { json!(["SOFTWARE_TOKEN_MFA"]) } else { json!([]) };
                json!({ "UserAttributes": self.attributes(), "UserMFASettingList": settings })
            }
            "AdminGetUser" | "AdminDeleteUser" if !self.exists && self.fail != operation => {
                return Err("UserNotFoundException");
            }
            "AdminGetUser" => json!({}),
            "AdminCreateUser" => {
                (self.created, self.exists) = (Some(input.clone()), true);
                json!({ "User": { "Attributes": self.attributes() } })
            }
            "AdminDeleteUser" => {
                self.exists = false;
                json!({})
            }
            "AdminDeleteSoftwareToken" => {
                self.registered = false;
                json!({})
            }
            "AdminSetUserPassword" => {
                assert_eq!(input["Permanent"], true, "the agent cannot answer a new-password challenge");
                self.password = input["Password"].clone();
                json!({})
            }
            "AdminInitiateAuth" => {
                let expected = json!({
                    "UserPoolId": "pool",
                    "ClientId": "client",
                    "AuthFlow": "ADMIN_USER_PASSWORD_AUTH",
                    "AuthParameters": { "USERNAME": "installation-agent@milo.invalid", "PASSWORD": self.password },
                });
                if self.registered || *input != expected {
                    return Err("NotAuthorizedException");
                }
                json!({ "ChallengeName": self.challenge, "Session": "signed-in" })
            }
            "AssociateSoftwareToken" => {
                assert_eq!(*input, json!({ "Session": "signed-in" }));
                json!({ "SecretCode": self.secret_code, "Session": "associated" })
            }
            "VerifySoftwareToken" => {
                assert_eq!(input["Session"], "associated");
                // The code of the RFC's secret at its time 1234567890, cut to six digits.
                self.registered = input["UserCode"] == "005924";
                json!({ "Status": if self.registered { "SUCCESS" } else { "ERROR" } })
            }
            "AdminSetUserMFAPreference" => {
                let preferred = json!({ "Enabled": true, "PreferredMfa": true });
                assert_eq!(input["SoftwareTokenMfaSettings"], preferred, "a sign-in asks for no TOTP");
                json!({})
            }
            "PutParameter" => {
                self.parameter = Some(input.clone());
                json!({})
            }
            "PutSecretValue" => {
                self.secret = Some(input.clone());
                json!({})
            }
            other => panic!("the step called {other}"),
        };
        if self.fail == operation { Err(REFUSED) } else { Ok(output) }
    }
}

const OPERATOR: [(&str, &str); 3] = [
    ("userPoolId", "pool"),
    ("email", "operator@example.com"),
    ("parameterName", "/milo/operator/initial-password"),
];

async fn ensure_operator(pool: &Arc<Mutex<Pool>>) -> Result<Data, Failure> {
    Operator::new(&config(pool)).ensure(&Ctx::background(), &Properties::from_iter(OPERATOR)).await
}

#[tokio::test]
async fn the_first_operator_is_created_once_without_an_invitation() {
    let pool = Arc::new(Mutex::new(Pool::new()));
    let data = ensure_operator(&pool).await.unwrap();
    assert_eq!(data, Data::from([("Sub", "subject".to_owned()), ("Created", "true".to_owned())]));
    let pool = pool.lock().unwrap();
    // The password is kept before the user exists, so no user is left whose password nobody can read.
    assert_eq!(pool.writes, ["PutParameter", "AdminCreateUser"]);
    let (parameter, created) = (pool.parameter.as_ref().unwrap(), pool.created.as_ref().unwrap());
    assert_eq!(parameter["Type"], "SecureString");
    assert_eq!(parameter["Name"], "/milo/operator/initial-password");
    assert_eq!(parameter["Overwrite"], true);
    assert!(parameter["Value"] == created["TemporaryPassword"], "another password is kept");
    assert_eq!(parameter["Value"].as_str().unwrap().len(), 24);
    assert_eq!(created["UserPoolId"], "pool");
    assert_eq!(created["Username"], "operator@example.com");
    assert_eq!(created["MessageAction"], "SUPPRESS");
    let attributes = json!([
        { "Name": "email", "Value": "operator@example.com" }, { "Name": "email_verified", "Value": "true" }
    ]);
    assert_eq!(created["UserAttributes"], attributes);
}

#[tokio::test]
async fn an_existing_operator_is_left_as_it_is() {
    let pool = Arc::new(Mutex::new(Pool { exists: true, ..Pool::new() }));
    let data = ensure_operator(&pool).await.unwrap();
    assert_eq!(data, Data::from([("Sub", "subject".to_owned()), ("Created", "false".to_owned())]));
    assert!(pool.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn no_operator_is_created_when_its_password_cannot_be_kept() {
    for fail in ["AdminGetUser", "PutParameter"] {
        let pool = Arc::new(Mutex::new(Pool { fail, ..Pool::new() }));
        assert_eq!(ensure_operator(&pool).await.unwrap_err().to_string(), REFUSED, "{fail}");
        assert!(pool.lock().unwrap().created.is_none(), "{fail}");
    }
}

#[tokio::test]
async fn an_operator_without_a_subject_fails_the_step() {
    for exists in [true, false] {
        let pool = Arc::new(Mutex::new(Pool { exists, without_subject: true, ..Pool::new() }));
        assert_eq!(ensure_operator(&pool).await.unwrap_err().to_string(), "MissingSubject");
    }
}

const AGENT: [(&str, &str); 4] = [
    ("userPoolId", "pool"),
    ("clientId", "client"),
    ("username", "installation-agent@milo.invalid"),
    ("secretArn", "secret"),
];

fn agent(pool: &Arc<Mutex<Pool>>) -> Agent {
    let mut agent = Agent::new(&config(pool));
    agent.now = || 1_234_567_890_123;
    agent
}

async fn ensure(agent: &Agent) -> Result<Data, Failure> {
    agent.ensure(&Ctx::background(), &Properties::from_iter(AGENT)).await
}

#[tokio::test]
async fn the_agent_gets_a_password_and_a_totp_that_only_its_secret_holds() {
    for (exists, first) in [(false, "AdminCreateUser"), (true, "AdminDeleteSoftwareToken")] {
        let pool = Arc::new(Mutex::new(Pool { exists, registered: exists, ..Pool::new() }));
        let properties = json!(AGENT.iter().copied().collect::<std::collections::BTreeMap<_, _>>());
        let set_up =
            handled(&agent(&pool), json!({ "RequestType": "Create", "ResourceProperties": properties })).await;
        assert_eq!(set_up.answer["Status"], "SUCCESS");
        assert_eq!(set_up.answer["Data"], json!({ "Sub": "subject" }));
        let pool = pool.lock().unwrap();
        let writes = [
            first,
            "AdminSetUserPassword",
            "AdminInitiateAuth",
            "AssociateSoftwareToken",
            "VerifySoftwareToken",
            "AdminSetUserMFAPreference",
            "PutSecretValue",
        ];
        assert_eq!(pool.writes, writes);
        let written = pool.secret.as_ref().unwrap();
        assert_eq!(written["SecretId"], "secret");
        let password = pool.password.as_str().unwrap();
        assert_eq!(password.len(), 40);
        let secret: Value = serde_json::from_str(written["SecretString"].as_str().unwrap()).unwrap();
        assert!(secret == json!({ "password": password, "totp": TOTP_SECRET }), "the secret holds something else");
        for told in [set_up.answer.to_string(), set_up.log] {
            assert!(!told.contains(password) && !told.contains(TOTP_SECRET), "a secret left the function");
        }
        if let Some(created) = &pool.created {
            assert_eq!(created["MessageAction"], "SUPPRESS");
            assert_eq!(created.get("TemporaryPassword"), None);
            let attributes = json!([
                { "Name": "email", "Value": "installation-agent@milo.invalid" },
                { "Name": "email_verified", "Value": "true" }
            ]);
            assert_eq!(created["UserAttributes"], attributes);
        }
    }
}

#[tokio::test]
async fn an_agent_without_a_totp_has_none_removed() {
    let pool = Arc::new(Mutex::new(Pool { exists: true, ..Pool::new() }));
    ensure(&agent(&pool)).await.unwrap();
    let pool = pool.lock().unwrap();
    assert_eq!(pool.writes[0], "AdminSetUserPassword");
    assert!(pool.created.is_none());
}

#[tokio::test]
async fn the_secret_is_written_only_once_the_agent_can_sign_in_with_it() {
    let cases = [
        (Pool { challenge: "SMS_MFA", ..Pool::new() }, "UnexpectedChallenge"),
        (Pool { secret_code: "", ..Pool::new() }, "NoTotpSecret"),
        (Pool { secret_code: "not base32!", ..Pool::new() }, "InvalidTotpSecret"),
        (Pool { fail: "AdminGetUser", ..Pool::new() }, REFUSED),
        (Pool { fail: "AdminSetUserPassword", ..Pool::new() }, REFUSED),
        (Pool { fail: "AdminInitiateAuth", ..Pool::new() }, REFUSED),
        (Pool { fail: "AssociateSoftwareToken", ..Pool::new() }, REFUSED),
        (Pool { fail: "VerifySoftwareToken", ..Pool::new() }, REFUSED),
        (Pool { fail: "AdminSetUserMFAPreference", ..Pool::new() }, REFUSED),
    ];
    for (pool, expected) in cases {
        let pool = Arc::new(Mutex::new(pool));
        assert_eq!(ensure(&agent(&pool)).await.unwrap_err().to_string(), expected);
        assert!(pool.lock().unwrap().secret.is_none(), "{expected}");
    }
    // A code of another time, which Cognito refuses.
    let pool = Arc::new(Mutex::new(Pool::new()));
    let mut agent = agent(&pool);
    agent.now = || 1_234_567_890_123 + 60 * 60 * 1000;
    assert_eq!(ensure(&agent).await.unwrap_err().to_string(), "TotpNotVerified");
    assert!(pool.lock().unwrap().secret.is_none());
}

#[tokio::test]
async fn an_agent_without_a_subject_fails_the_step_and_keeps_what_it_signs_in_with() {
    for (exists, writes) in [(true, vec![]), (false, vec!["AdminCreateUser"])] {
        let pool = Pool { exists, registered: exists, without_subject: true, ..Pool::new() };
        let pool = Arc::new(Mutex::new(pool));
        assert_eq!(ensure(&agent(&pool)).await.unwrap_err().to_string(), "MissingSubject");
        let pool = pool.lock().unwrap();
        assert_eq!(pool.writes, writes);
        assert_eq!((pool.registered, pool.secret.is_none()), (exists, true));
    }
}

#[tokio::test]
async fn removing_the_agent_deletes_its_user() {
    let remove =
        async |pool: &Arc<Mutex<Pool>>| agent(pool).remove(&Ctx::background(), &Properties::from_iter(AGENT)).await;
    let pool = Arc::new(Mutex::new(Pool { exists: true, ..Pool::new() }));
    for _ in 0..2 {
        assert_eq!(remove(&pool).await, Ok(()));
        assert!(!pool.lock().unwrap().exists);
    }
    let pool = Arc::new(Mutex::new(Pool { exists: true, fail: "AdminDeleteUser", ..Pool::new() }));
    assert_eq!(remove(&pool).await.unwrap_err().to_string(), REFUSED);
}

#[test]
fn a_totp_is_the_one_cognito_expects() {
    // The SHA-1 vectors of RFC 6238, cut to six digits.
    let vectors = [
        (59, "287082"),
        (1_111_111_109, "081804"),
        (1_234_567_890, "005924"),
        (2_000_000_000, "279037"),
        (20_000_000_000, "353130"),
    ];
    for (at, code) in vectors {
        assert_eq!(totp(TOTP_SECRET, at).unwrap(), code, "at {at}");
    }
    assert_eq!(totp(&(TOTP_SECRET.to_lowercase() + "=="), 59).unwrap(), "287082");
}

/// Cognito's secrets are 32 bytes, whose last base32 character has four bits more than they need.
#[test]
fn the_unused_bits_of_a_totp_secret_do_not_matter() {
    let secret = |last| "GEZDGNBVGY3TQOJQ".repeat(3) + "GEZ" + last;
    let expected = totp(&secret("A"), 59);
    assert!(expected.is_ok());
    assert_eq!(totp(&secret("P"), 59), expected);
}

#[test]
fn a_password_has_every_class_and_its_length() {
    let mut seen = HashSet::new();
    for _ in 0..200 {
        let password = new_password(24).unwrap();
        assert_eq!(password.len(), 24);
        for class in PASSWORD_CLASSES {
            assert!(password.contains(|character| class.contains(character)), "no character of {class}");
        }
        assert!(password.chars().all(|character| PASSWORD_CLASSES.concat().contains(character)));
        assert!(seen.insert(password), "a password was given twice");
    }
}
