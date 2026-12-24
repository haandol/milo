package ticketsdomain

import (
	"crypto/sha256"
	"encoding/hex"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// TicketKey is the logical key of the requests a connection's ticket starts: the SHA-256, in hex, of
// `<connectionId>:<objectId>` as UTF-8 (a lone surrogate as U+FFFD).
func TicketKey(connectionID, objectID string) string {
	sum := sha256.Sum256([]byte(jsjson.WellFormed(connectionID + ":" + objectID)))
	return hex.EncodeToString(sum[:])
}

// TicketGroup is the requests of one of a connection's tickets.
type TicketGroup struct {
	// ObjectID is the ticket's object id at its tracker.
	ObjectID string
	// Requests are the ticket's requests, in the order given.
	Requests []cstore.WorkRequest
}

// TicketGroups are the requests of each of the connection's tickets, by the ticket's object id, groups in the
// order their first request is met and requests in the order given: a request belongs to the ticket when it
// came from the connection's provider under the connection's key for its object id.
func TicketGroups(connection cstore.EventConnection, requests []cstore.WorkRequest) []TicketGroup {
	var groups []TicketGroup
	index := map[string]int{}
	for _, request := range requests {
		if string(request.Source.Provider) != string(connection.Provider) ||
			request.LogicalKey != TicketKey(connection.ID, request.Source.ObjectID) {
			continue
		}
		at, ok := index[request.Source.ObjectID]
		if !ok {
			at = len(groups)
			index[request.Source.ObjectID] = at
			groups = append(groups, TicketGroup{ObjectID: request.Source.ObjectID})
		}
		groups[at].Requests = append(groups[at].Requests, request)
	}
	return groups
}
