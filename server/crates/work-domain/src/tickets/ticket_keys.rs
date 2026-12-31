use std::collections::HashMap;

use cstore::{EventConnection, WorkRequest};
use sha2::{Digest, Sha256};

/// The logical key of the requests a connection's ticket starts: the SHA-256, in hex, of `<connection id>:<object id>`.
pub fn ticket_key(connection_id: &str, object_id: &str) -> String {
    hex::encode(Sha256::digest(format!("{connection_id}:{object_id}")))
}

/// The requests of one of a connection's tickets.
#[derive(Clone, Debug)]
pub struct TicketGroup<'a> {
    /// The ticket's object id at its tracker.
    pub object_id: &'a str,
    /// The ticket's requests, in the order given; never empty.
    pub requests: Vec<&'a WorkRequest>,
}

/// The requests of each of the connection's tickets, in the order each ticket's first request is met. A request belongs
/// to the ticket when it came from the connection's provider under the connection's key for its object id.
pub fn ticket_groups<'a>(
    connection: &EventConnection,
    requests: impl IntoIterator<Item = &'a WorkRequest>,
) -> Vec<TicketGroup<'a>> {
    let mut groups: Vec<TicketGroup<'a>> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for request in requests {
        let object_id = request.source.object_id.as_str();
        if request.source.provider != *connection.provider.as_str()
            || request.logical_key != ticket_key(&connection.id, object_id)
        {
            continue;
        }
        let place = *places.entry(object_id).or_insert_with(|| {
            groups.push(TicketGroup { object_id, requests: Vec::new() });
            groups.len() - 1
        });
        groups[place].requests.push(request);
    }
    groups
}
