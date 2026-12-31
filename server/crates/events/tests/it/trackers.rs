use cstore::EventProvider::{self, Cloudwatch, Github, Jira, Linear};
use events::{Capabilities, Port};

use crate::fakes::{Tracker, capabilities, connector};

#[test]
fn answers_what_each_tracker_declares_and_nothing_for_one_without_an_adapter() {
    let connector = connector(vec![
        Box::new(Tracker::full(Github, "YYYYYYYYY")),
        Box::new(Tracker::full(Jira, "YYYYYYNYY")),
        Box::new(Tracker { polls: true, ..Tracker::new(Cloudwatch, capabilities("YYYNNNNNN")) }),
    ])
    .unwrap();
    assert_eq!(connector.capabilities(Github), capabilities("YYYYYYYYY"));
    assert_eq!(connector.capabilities(Jira), capabilities("YYYYYYNYY"));
    assert_eq!(connector.capabilities(Cloudwatch), capabilities("YYYNNNNNN"));
    assert_eq!(connector.capabilities(Linear), capabilities("NNNNNNNNN"));
}

#[test]
fn refuses_a_second_adapter_of_a_tracker() {
    let github = || Box::new(Tracker::full(Github, "YYYYYYYYY"));
    let refused = connector(vec![github(), github()]).err().unwrap();
    assert!(refused.to_string().contains("already registered"), "{refused}");
}

#[test]
fn refuses_a_declaration_that_the_operations_cannot_serve() {
    const PROVIDER: EventProvider = Github;
    let refused = |problem: &str, tracker: Tracker| {
        let refusal = connector(vec![Box::new(tracker)]).err().unwrap().to_string();
        assert!(refusal.contains(&format!("\"{problem}\"")), "{refusal} is not about {problem}");
    };
    let none = Capabilities::default();
    let nothing = |declared| Tracker::new(PROVIDER, declared);
    let polling = |declared| Tracker { polls: true, ..nothing(declared) };
    refused("poll", nothing(Capabilities { poll: true, ..none }));
    refused("poll", polling(none));
    refused("reread", polling(Capabilities { poll: true, reread: true, tickets: true, ..none }));
    refused("writeBack", polling(Capabilities { poll: true, write_back: true, tickets: true, ..none }));
    refused("intake", nothing(Capabilities { intake: true, ..none }));
    refused("creatable", polling(Capabilities { creatable: true, poll: true, ..none }));
    let rereading = Capabilities { poll: true, reread: true, ..none };
    refused("tickets", Tracker { fetches: true, ..polling(rereading) });
    refused("labelProgress", nothing(Capabilities { label_progress: true, ..none }));

    // The ticket review section is declared exactly with the operation that writes it, and only beside write-back. The
    // ticket review label goes only where the section does.
    let writing = Capabilities { poll: true, tickets: true, write_back: true, ..none };
    let with_section = Capabilities { ticket_review_section: true, ..writing };
    let writes = |declared| Tracker { writes: true, ..polling(declared) };
    let reviews = |declared| Tracker { reviews: true, ..writes(declared) };
    refused("ticketReviewSection", writes(with_section));
    refused("ticketReviewSection", reviews(writing));
    let without_write_back = Capabilities { write_back: false, ..with_section };
    refused("ticketReviewSection", Tracker { reviews: true, ..polling(without_write_back) });
    refused("ticketReviewLabel", writes(Capabilities { ticket_review_label: true, ..writing }));

    for accepted in [reviews(with_section), polling(capabilities("YYYNNNNNN"))] {
        let declared = accepted.declared;
        assert_eq!(connector(vec![Box::new(accepted)]).unwrap().capabilities(PROVIDER), declared);
    }
}
