use std::future::{pending, ready};
use std::net::{Ipv4Addr, Ipv6Addr};

use tokio::time::{Instant, sleep};

use super::*;

const FOUR: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
const SIX: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1));

fn failed() -> io::Error {
    io::ErrorKind::Other.into()
}

#[tokio::test(start_paused = true)]
async fn a_family_that_fails_or_has_no_address_does_not_hide_the_other() {
    assert_eq!(either(ready(Ok(vec![FOUR])), ready(Ok(vec![SIX]))).await.unwrap(), [FOUR, SIX]);
    for nothing in [|| Err(failed()), || Ok(vec![])] {
        assert_eq!(either(ready(Ok(vec![FOUR])), ready(nothing())).await.unwrap(), [FOUR]);
        assert_eq!(either(ready(nothing()), ready(Ok(vec![SIX]))).await.unwrap(), [SIX]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_name_without_an_address_is_an_error() {
    assert!(either(ready(Ok(vec![])), ready(Ok(vec![]))).await.is_err());
    assert!(either(ready(Err(failed())), ready(Ok(vec![]))).await.is_err());
    assert!(either(ready(Ok(vec![])), ready(Err(failed()))).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_silent_ipv6_answer_holds_an_ipv4_address_up_only_shortly() {
    let start = Instant::now();
    assert_eq!(either(ready(Ok(vec![FOUR])), pending()).await.unwrap(), [FOUR]);
    assert_eq!(start.elapsed(), RESOLUTION_DELAY);

    let late = async {
        sleep(Duration::from_secs(4)).await;
        Ok(vec![SIX])
    };
    assert_eq!(either(ready(Ok(vec![])), late).await.unwrap(), [SIX]);
}

#[tokio::test]
async fn the_system_knows_the_loopback_address_and_no_invalid_name() {
    let local = addresses("localhost").await.unwrap();
    assert_eq!(local[0], IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(local.iter().all(IpAddr::is_loopback));
    assert!(addresses("a\0b").await.is_err());
}
