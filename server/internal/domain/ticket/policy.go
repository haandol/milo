package ticket

import (
	"math"
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

// Tracker is the ticket selection a profile's factory settings make: the states that start and end work, the
// labels work needs, and the states Milo writes for its stages.
type Tracker = cstore.ProfileFactoryTracker

// Activity is where a ticket's current state places its work under the profile's selection.
type Activity string

// The places a ticket state can have.
const (
	// Unrestricted: the profile names no active states, so every received ticket is eligible.
	Unrestricted Activity = "unrestricted"
	Active       Activity = "active"
	Terminal     Activity = "terminal"
	Inactive     Activity = "inactive"
)

// TicketActivity places a ticket's state under the profile's selection. With no active states every state is
// unrestricted except a terminal one, and no state at all is unrestricted too. With active states a missing
// state is inactive. A terminal state wins over an active one when a profile lists a state in both. Names are
// compared trimmed and without case.
func TicketActivity(state *string, tracker *Tracker) Activity {
	var active, terminal []string
	if tracker != nil {
		active, terminal = tracker.ActiveStates, tracker.TerminalStates
	}
	if len(active) == 0 {
		if state != nil && listed(terminal, *state) {
			return Terminal
		}
		return Unrestricted
	}
	if state == nil {
		return Inactive
	}
	if listed(terminal, *state) {
		return Terminal
	}
	if listed(active, *state) {
		return Active
	}
	return Inactive
}

func listed(names []string, state string) bool {
	return slices.ContainsFunc(names, func(name string) bool { return sameName(name, state) })
}

func sameName(a, b string) bool { return domain.NormalizeName(a) == domain.NormalizeName(b) }

// Routable reports whether a ticket carries every label the profile requires. A blank required label matches
// no ticket; no required label routes every ticket.
func Routable(labels []string, tracker *Tracker) bool {
	var required []string
	if tracker != nil {
		required = tracker.RequiredLabels
	}
	carried := make(map[string]bool, len(labels))
	for _, label := range labels {
		carried[domain.NormalizeName(label)] = true
	}
	for _, label := range required {
		name := domain.NormalizeName(label)
		if name == "" || !carried[name] {
			return false
		}
	}
	return true
}

// NormalizeLabels returns the labels trimmed and lowercase, without blanks or duplicates, in their first order.
func NormalizeLabels(labels []string) []string {
	out := []string{}
	seen := map[string]bool{}
	for _, label := range labels {
		name := domain.NormalizeName(label)
		if name != "" && !seen[name] {
			seen[name] = true
			out = append(out, name)
		}
	}
	return out
}

// CompareWorkPriority orders waiting work for dispatch, negative when a goes first: priority 1 to 4 first and
// lower first, then every other or missing priority; then the older ticket, a missing creation time last; then
// the identifier, by UTF-16 code units. Work without a ticket (nil) has no priority, creation time or
// identifier.
func CompareWorkPriority(a, b *cstore.TicketSnapshot) int {
	if byPriority := rank(a) - rank(b); byPriority != 0 {
		return sign(float64(byPriority))
	}
	left, right := created(a), created(b)
	if left != right {
		// A missing creation time is infinitely late: the dated ticket goes first.
		return sign(left - right)
	}
	return js.CompareUTF16(identifier(a), identifier(b))
}

func rank(ticket *cstore.TicketSnapshot) int {
	if ticket == nil || ticket.Priority == nil {
		return 5
	}
	p := *ticket.Priority
	if p != math.Trunc(p) || p < 1 || p > 4 {
		return 5
	}
	return int(p)
}

func created(ticket *cstore.TicketSnapshot) float64 {
	if ticket == nil || ticket.CreatedAt == nil {
		return math.Inf(1)
	}
	return *ticket.CreatedAt
}

func identifier(ticket *cstore.TicketSnapshot) string {
	if ticket == nil || ticket.Identifier == nil {
		return ""
	}
	return *ticket.Identifier
}

func sign(x float64) int {
	switch {
	case x < 0:
		return -1
	case x > 0:
		return 1
	}
	return 0
}

// RetryDelayMS is the wait before the next attempt after `failures` consecutive infrastructure failures:
// 10 s × 2^(n − 1), n at least 1, capped by capMS, or by the default cap when the profile sets none.
func RetryDelayMS(failures int, capMS *float64) float64 {
	limit := domain.FactoryRetryBackoffMS.Default
	if capMS != nil {
		limit = *capMS
	}
	n := max(1, failures)
	return math.Min(domain.RetryBaseMS*math.Pow(2, float64(min(n-1, 30))), limit)
}
