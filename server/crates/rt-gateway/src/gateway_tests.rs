//! The end of an answer whose client goes away.

use std::sync::Arc;
use std::task::Poll;

use async_trait::async_trait;
use bytes::Bytes;
use ctx::Ctx;
use futures::stream;
use http::{HeaderValue, Response};
use http_body::Frame;
use http_body_util::StreamBody;
use httpc::Body;

use super::{Backend, Begun, Call, Gateway};

const LAST: &str =
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"status\":\"completed\"}}\n\n";

struct Unasked;

#[async_trait]
impl Backend for Unasked {
    async fn probe(&self, _: &Ctx) -> base::Result<()> {
        unreachable!("nobody probes the model")
    }

    async fn respond(&self, _: &Ctx, _: Bytes) -> base::Result<Response<Body>> {
        unreachable!("nobody sends a request")
    }
}

/// An answer of the last event only, whose end is there once its reader has asked for it so many times in vain.
fn event(mut waits: usize) -> Body {
    let mut event = Some(Frame::data(Bytes::from(LAST)));
    Body::new(StreamBody::new(stream::poll_fn(move |cx| {
        if let Some(event) = event.take() {
            return Poll::Ready(Some(Ok::<_, httpc::Error>(event)));
        }
        if waits == 0 {
            return Poll::Ready(None);
        }
        waits -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    })))
}

#[tokio::test]
async fn an_answer_whose_last_event_arrived_before_its_client_went_away_is_complete() {
    let gateway = Gateway::start(&Ctx::background(), "fixture-model", Arc::new(Unasked)).await.unwrap();
    // Codex goes away with the last event, whether or not the end of the answer is there by then.
    for waits in [0, 1] {
        let (ctx, client) = Ctx::background().with_cancel();
        let mut call = Call::begin(gateway.broker.clone(), br#"{"model":"fixture-model","input":[]}"#);
        call.streaming(true);
        let kind = HeaderValue::from_static("text/event-stream");
        let mut answer = Begun { kind, body: event(waits), call }.relay(ctx, client).into_body();
        assert_eq!(answer.chunk().await.unwrap().unwrap(), LAST);
        drop(answer);
        assert!(!gateway.calls().last().unwrap().failed, "{waits}");
    }
    assert_eq!(gateway.calls().len(), 2);
}
