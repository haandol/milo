//! Which requests wake the pass that reads the work list.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use apptest::{ADMIN_TOKEN, Installation, Setup, delete, get, post, project_input, put};
use jsjson::obj;

#[tokio::test]
async fn only_a_change_of_the_work_list_is_announced() {
    let count = Arc::new(AtomicUsize::new(0));
    let wake: httpapp::Wake = Arc::new({
        let count = count.clone();
        move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(()) })
        }
    });
    let Some(installation) = Installation::new(Setup { wake: Some(wake), ..Setup::default() }).await else {
        return;
    };
    // How often the calls since the last one asked for a pass.
    let announced = || count.swap(0, Ordering::Relaxed);

    installation.send(post("/session").json(obj! { "token" => ADMIN_TOKEN })).await.expect(200, "");
    installation.send(delete("/session")).await.expect(200, "");
    assert_eq!(announced(), 0, "signing in and out");

    let project = installation.send(post("/projects").json(project_input("Orders", "team/orders"))).await;
    let project = format!("/projects/{}", project.expect(201, "").object().text("id"));
    assert_eq!(announced(), 1, "a new project");
    installation.send(get(&format!("{project}/state"))).await.expect(200, "");
    assert_eq!(announced(), 0, "a read");

    // A membership moves the project's authority epoch, which the pass reads.
    installation.user("contributor").await;
    let member = || put(&format!("{project}/members/contributor")).json(obj! { "role" => "contributor" });
    installation.send(member()).await.expect(200, "");
    assert_eq!(announced(), 1, "a membership");
    installation.send(member().by("contributor")).await.expect(403, "forbidden");
    assert_eq!(announced(), 0, "a refusal");
}
