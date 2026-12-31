use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ctx::Ctx;
use jsjson::{Value, arr, obj};
use rt_browser::cdp::{Emulation, Failure, Key, Navigation, Node};

use crate::pipes::{MESSAGE_BYTES, Pipes, Scripted, ended};
use crate::soon;

#[tokio::test(start_paused = true)]
async fn a_flattened_page_opens_in_a_browser_context_of_its_own() {
    let browser = Scripted::new(&[
        ("Browser.getVersion", r#"{"product":"HeadlessChrome/140.0","protocolVersion":"1.3"}"#),
        ("Target.createBrowserContext", r#"{"browserContextId":"C1"}"#),
        ("Target.createTarget", r#"{"targetId":"T1"}"#),
        ("Target.attachToTarget", r#"{"sessionId":"S1"}"#),
        ("Target.getTargetInfo", r#"{"targetInfo":{"targetId":"T1","url":"http://127.0.0.1:3000/dashboard"}}"#),
    ]);
    let (connection, ctx) = (&browser.connection, &Ctx::background());
    assert_eq!(connection.product(ctx).await.unwrap(), "HeadlessChrome/140.0");
    assert_eq!(connection.create_browser_context(ctx).await.unwrap(), "C1");
    assert_eq!(connection.create_target(ctx, "C1", "about:blank").await.unwrap(), "T1");
    assert_eq!(connection.attach(ctx, "T1").await.unwrap(), "S1");
    assert_eq!(connection.url(ctx, "T1").await.unwrap(), "http://127.0.0.1:3000/dashboard");
    connection.dispose_browser_context(ctx, "C1").await.unwrap();

    let received = browser.received();
    let sent: Vec<_> = received.iter().map(|command| (&*command.method, command.params.clone())).collect();
    assert_eq!(
        sent,
        [
            ("Browser.getVersion", None),
            ("Target.createBrowserContext", Some(obj! {})),
            ("Target.createTarget", Some(obj! { "url" => "about:blank", "browserContextId" => "C1" })),
            ("Target.attachToTarget", Some(obj! { "targetId" => "T1", "flatten" => true })),
            ("Target.getTargetInfo", Some(obj! { "targetId" => "T1" })),
            ("Target.disposeBrowserContext", Some(obj! { "browserContextId" => "C1" })),
        ]
    );
    assert!(received.iter().all(|command| command.session_id.is_none()), "they go to the browser itself");
}

#[tokio::test(start_paused = true)]
async fn an_id_the_browser_left_out_is_malformed() {
    let browser = Scripted::new(&[("DOM.getDocument", r#"{"root":{}}"#)]);
    let (connection, ctx) = (&browser.connection, &Ctx::background());
    let malformed = |method| Failure::Malformed(method);
    let context = connection.create_browser_context(ctx).await;
    assert_eq!(context.unwrap_err(), malformed("Target.createBrowserContext"));
    let target = connection.create_target(ctx, "C", "about:blank").await;
    assert_eq!(target.unwrap_err(), malformed("Target.createTarget"));
    assert_eq!(connection.attach(ctx, "T").await.unwrap_err(), malformed("Target.attachToTarget"));
    assert_eq!(connection.document(ctx, "S").await.unwrap_err(), malformed("DOM.getDocument"));
}

#[tokio::test(start_paused = true)]
async fn a_page_is_prepared_with_its_domains_and_the_fixed_emulation() {
    let browser = Scripted::new(&[]);
    let ctx = &Ctx::background();
    browser.connection.enable_page(ctx, "S").await.unwrap();
    let emulation = Emulation {
        width: 1280,
        height: 800,
        device_scale_factor: 1.0,
        reduced_motion: true,
        timezone: "UTC",
        locale: "en-US",
    };
    browser.connection.emulate(ctx, "S", &emulation).await.unwrap();

    let received = browser.received();
    assert!(received.iter().all(|command| command.session_id.as_deref() == Some("S")));
    let sent: Vec<_> = received.into_iter().map(|command| (command.method, command.params)).collect();
    let screen = obj! { "width" => 1280, "height" => 800, "deviceScaleFactor" => 1, "mobile" => false };
    let motion = obj! { "features" => arr![obj! { "name" => "prefers-reduced-motion", "value" => "reduce" }] };
    let expected = [
        ("Page.enable", None),
        ("Page.setLifecycleEventsEnabled", Some(obj! { "enabled" => true })),
        ("DOM.enable", None),
        ("Accessibility.enable", None),
        ("Emulation.setDeviceMetricsOverride", Some(screen)),
        ("Emulation.setEmulatedMedia", Some(motion)),
        ("Emulation.setTimezoneOverride", Some(obj! { "timezoneId" => "UTC" })),
        ("Emulation.setLocaleOverride", Some(obj! { "locale" => "en-US" })),
    ];
    assert_eq!(sent, expected.map(|(method, params)| (method.to_owned(), params)));
}

#[tokio::test(start_paused = true)]
async fn a_navigation_waits_for_the_load_of_its_own_loader() {
    // The loads of an earlier page and of this navigation both come before the navigation's reply.
    let loads = [
        r#"{"method":"Page.lifecycleEvent","params":{"name":"load","loaderId":"L1"},"sessionId":"S"}"#,
        r#"{"method":"Page.lifecycleEvent","params":{"name":"DOMContentLoaded","loaderId":"L2"},"sessionId":"S"}"#,
        r#"{"method":"Page.lifecycleEvent","params":{"name":"load","loaderId":"L2"},"sessionId":"S"}"#,
    ];
    let browser = Scripted::with_events(
        &[("Page.navigate", r#"{"frameId":"F","loaderId":"L2"}"#)],
        &loads.map(|event| ("Page.navigate", event)),
    );
    let (connection, ctx) = (&browser.connection, &Ctx::background());
    let navigation = connection.navigate(ctx, "S", "http://127.0.0.1:3000/login").await.unwrap();
    assert_eq!(navigation, Navigation::Loading("L2".to_owned()));
    assert_eq!(browser.received()[0].params, Some(obj! { "url" => "http://127.0.0.1:3000/login" }));

    assert_eq!(connection.wait_lifecycle(ctx, "S", "load", Some("L2")).await, Ok(()));
    let again = connection.wait_lifecycle(&ended(), "S", "load", Some("L2")).await;
    assert_eq!(again, Err(Failure::Ended), "one load answers one wait");
    assert_eq!(connection.wait_lifecycle(&ended(), "S", "load", None).await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_navigation_that_fails_or_stays_in_the_page_loads_nothing() {
    for (result, navigation) in [
        (r#"{"frameId":"F","loaderId":"L","errorText":"net::ERR_CONNECTION_REFUSED"}"#, Navigation::Failed),
        (r#"{"frameId":"F"}"#, Navigation::WithinPage),
    ] {
        let browser = Scripted::new(&[("Page.navigate", result)]);
        let answer = browser.connection.navigate(&Ctx::background(), "S", "http://127.0.0.1:1/").await;
        assert_eq!(answer, Ok(navigation));
    }
}

#[tokio::test(start_paused = true)]
async fn distinct_nodes_are_found_that_the_trees_do_not_ignore() {
    let browser = Scripted::new(&[
        ("DOM.getDocument", r#"{"root":{"nodeId":1,"backendNodeId":10}}"#),
        (
            "Accessibility.queryAXTree",
            r#"{"nodes":[
                {"nodeId":"a","backendDOMNodeId":21},
                {"nodeId":"b","backendDOMNodeId":21},
                {"nodeId":"c","ignored":true,"backendDOMNodeId":22},
                {"nodeId":"d"},
                {"nodeId":"t","role":{"type":"role","value":"StaticText"},"backendDOMNodeId":24},
                {"nodeId":"i","role":{"type":"role","value":"InlineTextBox"},"backendDOMNodeId":25},
                {"nodeId":"e","role":{"type":"role","value":"button"},"backendDOMNodeId":23}]}"#,
        ),
        ("DOM.querySelectorAll", r#"{"nodeIds":[5,5,0,6]}"#),
        (
            "Accessibility.getFullAXTree",
            r#"{"nodes":[
                {"name":{"type":"computedString","value":"Welcome back"}},
                {"ignored":true,"name":{"type":"computedString","value":"hidden"}},
                {"name":{"type":"computedString","value":""}},
                {"name":{"type":"number","value":3}},
                {},
                {"name":{"type":"computedString","value":"Sign out"}}]}"#,
        ),
    ]);
    let (connection, ctx) = (&browser.connection, &Ctx::background());
    let root = connection.document(ctx, "S").await.unwrap();
    assert_eq!(root, Node::Id(1));
    let elements = [Node::Backend(21), Node::Backend(23)];
    let by_role = connection.query_accessible(ctx, "S", root, Some("button"), "Sign in").await;
    assert_eq!(by_role.unwrap(), elements);
    let by_name = connection.query_accessible(ctx, "S", root, None, "Email").await;
    assert_eq!(by_name.unwrap(), elements);
    let selector = r#"[data-testid="save"]"#;
    let by_test_id = connection.query_selector_all(ctx, "S", root, selector).await;
    assert_eq!(by_test_id.unwrap(), [Node::Id(5), Node::Id(6)]);
    assert_eq!(connection.accessible_names(ctx, "S").await.unwrap(), ["Welcome back", "Sign out"]);

    let received = browser.received();
    let params = |at: usize| received[at].params.clone().unwrap();
    assert_eq!(params(1), obj! { "nodeId" => 1, "accessibleName" => "Sign in", "role" => "button" });
    assert_eq!(params(2), obj! { "nodeId" => 1, "accessibleName" => "Email" });
    assert_eq!(params(3), obj! { "nodeId" => 1, "selector" => selector });

    let unnumbered = connection.query_selector_all(ctx, "S", Node::Backend(10), "a").await;
    assert!(unnumbered.is_err());
    assert_eq!(browser.received().len(), received.len(), "a query below a node without a number is not sent");
}

#[tokio::test(start_paused = true)]
async fn a_box_with_a_number_beyond_the_range_of_a_double_is_malformed() {
    let browser = Scripted::new(&[("DOM.getContentQuads", r#"{"quads":[[0,0,1e999,0,1,1,0,1]]}"#)]);
    let quads = browser.connection.content_quads(&Ctx::background(), "S", Node::Backend(21)).await;
    assert_eq!(quads.unwrap_err(), Failure::Malformed("DOM.getContentQuads"));
}

#[tokio::test(start_paused = true)]
async fn a_nodes_box_is_clicked_at_its_center_and_typed_into() {
    // Only four corners are a box.
    let quads = r#"{"quads":[[1,2,3],[10,20,30,20,30,40,10,40]]}"#;
    let browser = Scripted::new(&[("DOM.getContentQuads", quads)]);
    let (connection, ctx) = (&browser.connection, &Ctx::background());
    let node = Node::Backend(21);
    connection.scroll_into_view(ctx, "S", node).await.unwrap();
    let quads = connection.content_quads(ctx, "S", node).await.unwrap();
    assert_eq!(quads.len(), 1);
    assert_eq!(quads[0].center(), (20.0, 30.0));
    assert!(quads[0].takes_room());
    connection.click(ctx, "S", quads[0].center()).await.unwrap();
    connection.focus(ctx, "S", Node::Id(5)).await.unwrap();
    connection.insert_text(ctx, "S", "member@example.test").await.unwrap();

    let received = browser.received();
    let sent: Vec<_> = received.iter().map(|command| (&*command.method, command.params.clone().unwrap())).collect();
    let mouse = |kind: &str, buttons: i32| {
        let event = obj! {
            "type" => kind, "x" => 20, "y" => 30, "button" => "left", "buttons" => buttons, "clickCount" => 1,
        };
        ("Input.dispatchMouseEvent", event)
    };
    assert_eq!(
        sent,
        [
            ("DOM.scrollIntoViewIfNeeded", obj! { "backendNodeId" => 21 }),
            ("DOM.getContentQuads", obj! { "backendNodeId" => 21 }),
            ("Input.dispatchMouseEvent", obj! { "type" => "mouseMoved", "x" => 20, "y" => 30 }),
            mouse("mousePressed", 1),
            mouse("mouseReleased", 0),
            ("DOM.focus", obj! { "nodeId" => 5 }),
            ("Input.insertText", obj! { "text" => "member@example.test" }),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_box_without_area_takes_no_room() {
    let quads = r#"{"quads":[[10,20,30,20,30,20,10,20],[0,0,0,40,30,40,30,0]]}"#;
    let browser = Scripted::new(&[("DOM.getContentQuads", quads)]);
    let quads = browser.connection.content_quads(&Ctx::background(), "S", Node::Id(1)).await.unwrap();
    // The second runs the other way round, as the box of a mirrored element does.
    assert_eq!(quads.iter().map(|quad| quad.takes_room()).collect::<Vec<_>>(), [false, true]);
}

#[tokio::test(start_paused = true)]
async fn keys_are_pressed_and_released_and_control_a_selects_all() {
    let browser = Scripted::new(&[]);
    let ctx = &Ctx::background();
    let named = [
        (Key::ENTER, "Enter", "Enter", 13, Some("\r")),
        (Key::TAB, "Tab", "Tab", 9, None),
        (Key::ESCAPE, "Escape", "Escape", 27, None),
        (Key::BACKSPACE, "Backspace", "Backspace", 8, None),
        (Key::SPACE, " ", "Space", 32, Some(" ")),
        (Key::ARROW_UP, "ArrowUp", "ArrowUp", 38, None),
        (Key::ARROW_DOWN, "ArrowDown", "ArrowDown", 40, None),
        (Key::ARROW_LEFT, "ArrowLeft", "ArrowLeft", 37, None),
        (Key::ARROW_RIGHT, "ArrowRight", "ArrowRight", 39, None),
    ];
    for (key, ..) in &named {
        browser.connection.press(ctx, "S", key).await.unwrap();
    }
    browser.connection.press(ctx, "S", &Key::SELECT_ALL).await.unwrap();

    let received = browser.received();
    assert_eq!(received.len(), 2 * (named.len() + 1));
    for command in &received {
        assert_eq!((&*command.method, command.session_id.as_deref()), ("Input.dispatchKeyEvent", Some("S")));
    }
    let event = |kind: &str, modifiers: i32, name: &str, code: &str, number: i32| {
        obj! {
            "type" => kind, "modifiers" => modifiers, "key" => name, "code" => code,
            "windowsVirtualKeyCode" => number, "nativeVirtualKeyCode" => number,
        }
    };
    let mut events = received.into_iter().map(|command| command.params.unwrap());
    for (_, name, code, number, text) in named {
        let down = match text {
            Some(text) => event("keyDown", 0, name, code, number).with("text", text).with("unmodifiedText", text),
            None => event("rawKeyDown", 0, name, code, number),
        };
        assert_eq!(events.next().unwrap(), down);
        assert_eq!(events.next().unwrap(), event("keyUp", 0, name, code, number));
    }
    // With control held, A types nothing.
    let down = event("rawKeyDown", 2, "a", "KeyA", 65).with("commands", arr!["selectAll"]);
    assert_eq!(events.next().unwrap(), down);
    assert_eq!(events.next().unwrap(), event("keyUp", 2, "a", "KeyA", 65));
}

#[tokio::test(start_paused = true)]
async fn a_capture_is_the_viewports_decoded_bytes() {
    let png = b"\x89PNG\r\n\x1a\nimage";
    let result = Value::from(obj! { "data" => STANDARD.encode(png) }).to_json();
    let browser = Scripted::new(&[("Page.captureScreenshot", &result)]);
    assert_eq!(browser.connection.screenshot(&Ctx::background(), "S").await.unwrap(), png);
    assert_eq!(browser.received()[0].param("format"), "png".into());

    for result in [r#"{"data":"not base64!"}"#, r#"{"data":""}"#, "{}"] {
        let browser = Scripted::new(&[("Page.captureScreenshot", result)]);
        let capture = browser.connection.screenshot(&Ctx::background(), "S").await;
        assert_eq!(capture, Err(Failure::Malformed("Page.captureScreenshot")), "{result}");
    }
}

#[tokio::test(start_paused = true)]
async fn closing_the_browser_succeeds_also_when_it_closes_its_pipe_first() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let connection = pipes.connection.clone();
    let closed = tokio::spawn(async move { connection.close_browser(&Ctx::background()).await });
    assert_eq!(pipes.next().await.method, "Browser.close");
    drop(pipes.replies);
    assert_eq!(soon(closed).await.unwrap(), Ok(()));

    let answered = Scripted::new(&[]);
    assert_eq!(answered.connection.close_browser(&Ctx::background()).await, Ok(()));
}

/// Elements named by a text beside the glyph of an icon font, and by the glyph alone.
const WITH_GLYPHS: &str = r#"{"nodes":[
    {"name":{"type":"computedString","value":"Start "},"ignored":true,"backendDOMNodeId":30},
    {"name":{"type":"computedString","value":"Start  \ue936"},"backendDOMNodeId":31},
    {"name":{"type":"computedString","value":"Start \ue936"},"role":{"type":"role","value":"StaticText"},"backendDOMNodeId":32},
    {"name":{"type":"computedString","value":"Start again \ue936"},"backendDOMNodeId":33},
    {"name":{"type":"computedString","value":"\ue936"},"backendDOMNodeId":34}]}"#;

#[tokio::test(start_paused = true)]
async fn a_name_is_found_beside_the_glyph_of_an_icon_only_when_no_element_has_it_exactly() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let connection = pipes.connection.clone();
    let mut find = async |role: Option<&'static str>, name: &'static str, answers: &[&str]| {
        let connection = connection.clone();
        let found = tokio::spawn(async move {
            connection.query_accessible(&Ctx::background(), "S", Node::Id(1), role, name).await
        });
        let mut asked = Vec::new();
        for answer in answers {
            let command = pipes.next().await;
            // Neither a name nor a role would ask for the whole page.
            let role = command.param("role");
            assert!(!role.is_nullish() || !command.param("accessibleName").is_nullish());
            asked.push(role);
            pipes.reply(command.id, answer).await;
        }
        (soon(found).await.unwrap().unwrap(), asked)
    };
    let button: Value = "button".into();
    const NONE: &str = r#"{"nodes":[]}"#;
    let of_role = Some("button");
    let both = vec![button.clone(), button.clone()];
    assert_eq!(find(of_role, "Start", &[NONE, WITH_GLYPHS]).await, (vec![Node::Backend(31)], both.clone()));
    let exact = r#"{"nodes":[{"backendDOMNodeId":7}]}"#;
    assert_eq!(find(of_role, "Start", &[exact]).await, (vec![Node::Backend(7)], both[..1].to_vec()));
    assert_eq!(find(of_role, "Stop", &[NONE, WITH_GLYPHS]).await, (Vec::new(), both.clone()));
    // A name of glyphs alone would otherwise name every element without a name.
    assert_eq!(find(of_role, "\u{e000}", &[NONE]).await, (Vec::new(), both[..1].to_vec()));
    let (found, asked) = find(None, "Start", &[&[NONE, WITH_GLYPHS][..], &[NONE; 18]].concat()).await;
    assert_eq!(found, [Node::Backend(31)]);
    assert_eq!((&asked[0], &asked[1]), (&Value::Undefined, &button));
}
