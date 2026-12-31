use persistence::Environment;

use crate::listen_address;
use crate::local::check_listener;

#[test]
fn the_address_is_an_argument_a_variable_or_a_loopback_port() {
    let address = |arguments: &[&str], variables: &[(&str, &str)]| {
        let arguments: Vec<_> = arguments.iter().map(|argument| argument.to_string()).collect();
        let environment: Environment = variables.iter().copied().collect();
        listen_address(&arguments, &environment).ok()
    };
    let set = [("MILO_API_LISTEN", "127.0.0.1:4321")];
    assert_eq!(address(&[], &[]).unwrap(), "127.0.0.1:4320");
    assert_eq!(address(&[], &set).unwrap(), "127.0.0.1:4321");
    for stated in [&["--listen", "[::1]:1"][..], &["-listen", "[::1]:1"], &["--listen=[::1]:1"]] {
        assert_eq!(address(stated, &set).unwrap(), "[::1]:1");
    }
    for refused in [&["--listen"][..], &["--listener=[::1]:1"], &["serve"], &["listen", "[::1]:1"]] {
        assert_eq!(address(refused, &[]), None, "{refused:?}");
    }
}

#[test]
fn a_listener_other_machines_reach_needs_an_https_address() {
    for listen in ["127.0.0.1:4320", "localhost:4320", "[::1]:4320"] {
        check_listener(listen, "http://127.0.0.1:4310").unwrap();
    }
    for listen in ["0.0.0.0:4320", ":4320", "[::]:4320", "192.0.2.1:4320", "milo.example:4320"] {
        assert!(check_listener(listen, "http://127.0.0.1:4310").is_err(), "{listen}");
        check_listener(listen, "https://milo.example").unwrap();
    }
    for listen in ["", "127.0.0.1", "::1:4320", "[::1:4320"] {
        assert!(check_listener(listen, "https://milo.example").is_err(), "{listen}");
    }
}
