//! Alarms as work.

use cruntime::{EventKind, TicketEvent};
use cstore::{EventReceipt, RequestSourceProvider, WorkRequest, WorkRequestState};
use jsjson::{arr, obj};
use platform::Dependencies;
use records::listed;
use replaytest::failure;
use store::Kind;
use tickets::Intake;

use crate::support::{World, as_recorded, context, dependencies, id};

const CONNECTION: &str = "alarm-connection";
const ALARM: &str = "arn:aws:cloudwatch:ap-northeast-1:000000000000:alarm:orders-5xx";
const ORIGIN: &str = "https://monitoring.ap-northeast-1.amazonaws.com";

/// The recorded project with a CloudWatch connection of the alarms named `orders-…`, owned by its administrator.
async fn with_alarms() -> Option<World> {
    let world = World::start(as_recorded).await?;
    let mut connection = world.object(Kind::EventConnections, &id("connection")).await;
    connection.delete("writeAccess");
    let connection = connection
        .with("id", CONNECTION)
        .with("revision", 1)
        .with("provider", "cloudwatch")
        .with("origin", ORIGIN)
        .with("scope", "orders-")
        .with("allowedKinds", arr!["alarm", "recovered"]);
    world.put(Kind::EventConnections, connection, 0).await;
    Some(world)
}

/// Takes in that the alarm fired at the instant.
async fn fire(world: &World, at: i64) {
    fire_as(world, &at.to_string(), at).await;
}

/// The same, as the source revision.
async fn fire_as(world: &World, revision: &str, at: i64) {
    let event = TicketEvent {
        object_id: ALARM.to_owned(),
        revision: revision.to_owned(),
        occurred_at: at as f64,
        title: "orders-5xx".to_owned(),
        body: "Threshold Crossed: 3 datapoints were greater than 1.".to_owned(),
        ..TicketEvent::new(EventKind::Alarm)
    };
    Intake::new(world.context.clone(), None).receive(&world.ctx, CONNECTION, &event).await.unwrap();
}

async fn alarm_requests(world: &World) -> Vec<WorkRequest> {
    let requests = listed::<WorkRequest>(&world.ctx, &*world.context.store, Some(&id("project"))).await.unwrap();
    let requests = requests.into_iter().map(|request| request.value);
    requests.filter(|request| request.source.provider == RequestSourceProvider::Cloudwatch).collect()
}

/// An alarm that keeps firing while its request is open stays that one request: every time it fires is taken in and names
/// it. Once the request ended, the alarm firing again starts its next revision.
#[tokio::test]
async fn an_alarm_that_fires_again_joins_its_open_request() {
    let Some(world) = with_alarms().await else { return };
    for at in [1_000, 2_000, 3_000] {
        fire(&world, at).await;
    }
    let requests = alarm_requests(&world).await;
    let [open] = &*requests else { panic!("{} requests, not the alarm's one", requests.len()) };
    let receipts = listed::<EventReceipt>(&world.ctx, &*world.context.store, Some(&id("project"))).await.unwrap();
    let receipts = receipts.into_iter().map(|receipt| receipt.value);
    let receipts = receipts.filter(|receipt| receipt.connection_id == CONNECTION);
    let named: Vec<Option<String>> = receipts.map(|receipt| receipt.request_id).collect();
    assert_eq!(named, vec![Some(open.id.clone()); 3]);

    let cancelled = world.object(Kind::Requests, &open.id).await;
    let cancelled = cancelled.with("state", WorkRequestState::Cancelled.as_str());
    world.put(Kind::Requests, cancelled, open.revision as i64).await;
    fire(&world, 4_000).await;
    let requests = alarm_requests(&world).await;
    let next: Vec<&WorkRequest> = requests.iter().filter(|request| request.id != open.id).collect();
    let [next] = &*next else { panic!("{} new requests, not the alarm's next revision", next.len()) };
    assert_eq!(next.predecessor_id.as_ref(), Some(&open.id));
}

/// An event that is not newer than the newest one recorded is recorded and changes no request, also when it is newer than
/// the one recorded last. The alarm's request ended, so a newer one would start the next revision.
#[tokio::test]
async fn a_late_alarm_is_only_recorded() {
    let Some(world) = with_alarms().await else { return };
    fire(&world, 4_000).await;
    let requests = alarm_requests(&world).await;
    let [request] = &*requests else { panic!("{} requests, not the alarm's one", requests.len()) };
    let ended = world.object(Kind::Requests, &request.id).await;
    let ended = ended.with("state", WorkRequestState::Cancelled.as_str());
    world.put(Kind::Requests, ended, request.revision as i64).await;
    let before = alarm_requests(&world).await;

    for (revision, at) in [("late", 2_000), ("newer than the late one", 3_000), ("at the same time", 4_000)] {
        fire_as(&world, revision, at).await;
        assert_eq!(alarm_requests(&world).await, before, "{revision}");
    }
    let receipts = listed::<EventReceipt>(&world.ctx, &*world.context.store, Some(&id("project"))).await.unwrap();
    assert_eq!(receipts.iter().filter(|receipt| receipt.value.connection_id == CONNECTION).count(), 4);
}

/// A connection whose prefix can match the installation's own alarms is refused and nothing is stored; one of other
/// alarms is taken.
#[tokio::test]
async fn a_connection_to_the_installations_own_alarms_is_refused() {
    let Some(world) = World::start(as_recorded).await else { return };
    let project_id = id("project");
    let intake = Intake::new(
        context(Dependencies {
            origins: vec![ORIGIN.to_owned()],
            namespace: "milo".to_owned(),
            ..dependencies(world.store.clone())
        }),
        None,
    );
    let connect = async |prefix: &str| {
        let input =
            obj! { "provider" => "cloudwatch", "origin" => ORIGIN, "scope" => prefix, "token" => "ambient" };
        intake.create(&world.ctx, "admin", &project_id, &input.into()).await
    };
    let connections =
        async || world.store.list(&world.ctx, Kind::EventConnections, Some(&project_id)).await.unwrap().len();
    let before = connections().await;
    for prefix in ["milo-", "milo", "m", "milo-dispatcher"] {
        let refused = connect(prefix).await.map(|_| ()).unwrap_err();
        assert_eq!(failure(&refused), "invalid_input", "{prefix}");
    }
    assert_eq!(connections().await, before);
    for prefix in ["orders-", "milord-"] {
        connect(prefix).await.unwrap_or_else(|error| panic!("{prefix}: {error}"));
    }
    assert_eq!(connections().await, before + 2);
}
