// Package ticketshandler holds the tickets feature's services: the review of a ticket request's content — the
// one record of each content, recovering it from the ticket's own section once Milo lost it, and the label
// that gates a passed ticket.
package ticketshandler

import (
	"context"
	"encoding/json"
	"math"
	"slices"

	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

func fail(code domain.Code) error { return domain.NewError(code) }

func decode[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

func record(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, fail(domain.InternalError)
	}
	return object, nil
}

// truthy reports whether a recorded time is set as JavaScript judges it: present, not null, not 0.
func truthy(value cstore.Nullable[float64]) bool {
	at, ok := value.Get()
	return ok && at != 0 && !math.IsNaN(at)
}

// capabilities are what the tracker of the provider can do; nothing without tracker connectors.
func capabilities(c *platform.Context, provider string) events.Capabilities {
	if c.Events == nil {
		return events.NoCapabilities
	}
	return c.Events.Capabilities(provider)
}

// LabelSignal reports whether Milo's ticket review label is a signal on the connection: Milo can write it there
// — the tracker takes the label and the section, write-back is on for the connection and the factory
// definition, and the credential's write permission is confirmed. Only there does the label gate a passed
// ticket: an edit while it is on is recorded but not used, taking it off reviews the ticket again, and a passed
// section is recovered only with it. Elsewhere there is no such signal, and a changed content is reviewed again
// as for any ticket.
func LabelSignal(c *platform.Context, connection *cstore.EventConnection, tracker *ticket.Tracker) bool {
	declared := capabilities(c, string(connection.Provider))
	access, ok := connection.WriteAccess.Get()
	return connection.Enabled && declared.WriteBack && declared.TicketReviewSection && declared.TicketReviewLabel &&
		c.Events != nil && (connection.WriteBack == nil || *connection.WriteBack) &&
		(tracker == nil || tracker.WriteBack == nil || *tracker.WriteBack) &&
		ok && access.State == cstore.EventConnectionWriteAccessStateConfirmed
}

// WorkRevision is the revision of a ticket's logical request that work goes by: the newest one, leaving aside
// the edits recorded while Milo's label gated the ticket (WorkRequest.Unapplied), the first of those taken in
// last. Nil for no revision.
func WorkRevision(group []*cstore.WorkRequest) *cstore.WorkRequest {
	var latest *cstore.WorkRequest
	for _, request := range group {
		if request.Unapplied != nil && *request.Unapplied {
			continue
		}
		if latest == nil || request.CreatedAt > latest.CreatedAt {
			latest = request
		}
	}
	return latest
}

// LabelledPass reports whether a review is a pass whose label Milo confirmed on the ticket and nobody has taken
// off since.
func LabelledPass(review *cstore.TicketReview) bool {
	return review != nil && review.Status == cstore.TicketTicketReviewStatusPassed && truthy(review.LabelConfirmedAt) &&
		!truthy(review.WithdrawnAt)
}

// ApplyEdits makes the edits recorded while Milo's label gated the ticket work input again, inside the caller's
// transaction: the newest of them becomes the ticket's work revision and replaces the earlier ones, so it is
// reviewed. Done once the label is taken off, or no longer a signal, or before a newer edit is taken in as work
// input. Answers whether there was any such edit.
func ApplyEdits(ctx context.Context, c *platform.Context, group []*cstore.WorkRequest) (bool, error) {
	applied := false
	for _, request := range group {
		if request.Unapplied == nil || !*request.Unapplied {
			continue
		}
		raw, err := c.Store.Require(ctx, "requests", request.ID)
		if err != nil {
			return false, err
		}
		current, err := decode[cstore.WorkRequest]("requests", raw)
		if err != nil {
			return false, err
		}
		if current.Unapplied == nil || !*current.Unapplied {
			continue
		}
		object, err := record(raw)
		if err != nil {
			return false, err
		}
		object = object.Clone().Set("unapplied", false).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(object), int64(current.Revision)); err != nil {
			return false, err
		}
		applied = true
	}
	return applied, nil
}

// ReleaseReviewHold releases, inside the caller's transaction, the `review` hold of the revisions of a ticket's
// logical request once its content passed the review that taking Milo's label off started, each release in the
// project's audit log as the actor's. Holds for the ticket's state stay.
func ReleaseReviewHold(ctx context.Context, c *platform.Context, request *cstore.WorkRequest, actorID string) error {
	raws, err := c.Store.List(ctx, "requests", &request.ProjectID)
	if err != nil {
		return err
	}
	for _, raw := range raws {
		held, err := decode[cstore.WorkRequest]("requests", raw)
		if err != nil {
			return err
		}
		hold, ok := held.Hold.Get()
		if held.LogicalKey != request.LogicalKey || !ok || hold.Reason != cstore.WorkRequestHoldReasonReview {
			continue
		}
		object, err := record(raw)
		if err != nil {
			return err
		}
		object = object.Clone().Set("hold", nil).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(object), int64(held.Revision)); err != nil {
			return err
		}
		if err := c.Store.Audit(ctx, request.ProjectID, actorID, "request.released", held.ID, c.Now()); err != nil {
			return err
		}
	}
	return nil
}

// TicketReviewDigest is the digest a ticket content is reviewed by: its title and the body without Milo's
// ticket review section.
func TicketReviewDigest(title, body string) string {
	return platform.Hash(jsjson.Obj("title", title, "body", body))[:32]
}

// TicketReviewSealed is what a review's seal binds: the reviewed content, the verdict, the record its section
// carries (nil for none) and the ticket.
type TicketReviewSealed struct {
	Digest       string
	Status       cstore.TicketTicketReviewStatus
	Payload      *string
	ConnectionID string
	ObjectID     string
	ProjectID    string
}

// TicketReviewSeal is the seal Milo writes into a ticket's review section: keyed by the installation's data
// key, so a section a person made, one whose verdict or record was edited, and one Milo wrote for other content
// or another ticket never matches it.
func TicketReviewSeal(c *platform.Context, sealed TicketReviewSealed) string {
	var payload any
	if sealed.Payload != nil {
		payload = *sealed.Payload
	}
	bound := jsjson.Obj("digest", sealed.Digest, "status", string(sealed.Status), "payload", payload,
		"connectionId", sealed.ConnectionID, "objectId", sealed.ObjectID, "projectId", sealed.ProjectID)
	return c.Store.Fingerprint("ticket-review", string(jsjson.MustStringify(bound)))[:32]
}

// TicketReviewID is the id of the one review record of a ticket's content, whichever input revision carries it.
// The ids have their own namespace: the earlier separate review model kept records of another shape under
// `{ ticketReview, digest }`, and those are never read.
func TicketReviewID(logicalKey, digest string) string {
	return platform.Hash(jsjson.Obj("ticketReviewOfAnalysis", logicalKey, "digest", digest))[:32]
}

// TicketReviewContent is what a ticket request's review is about: its title and the body it was taken in with,
// recorded answers aside.
func TicketReviewContent(request *cstore.WorkRequest) (title, body string) {
	if request.SourceBody != nil {
		return request.Title, *request.SourceBody
	}
	return request.Title, request.Body
}

// reviewedContent is the digest a ticket request's content is reviewed by and the id of the one review record
// of that content.
func reviewedContent(request *cstore.WorkRequest) (digest, id string) {
	digest = TicketReviewDigest(TicketReviewContent(request))
	return digest, TicketReviewID(request.LogicalKey, digest)
}

// NeedsTicketReview reports whether a request is a ticket request, whose analysis is its ticket's review: one a
// ticket connection took in. Alarms, direct requests and the subtasks and discoveries Milo made are analysed
// without one.
func NeedsTicketReview(c *platform.Context, request *cstore.WorkRequest) bool {
	_, derived := request.Origin.Get()
	return !derived && request.Source.Provider != cstore.Direct && capabilities(c, string(request.Source.Provider)).Tickets
}

func getReview(ctx context.Context, c *platform.Context, id string) (*cstore.TicketReview, error) {
	raw, err := c.Store.Get(ctx, "ticketReviews", id)
	if err != nil || raw == nil {
		return nil, err
	}
	return decode[cstore.TicketReview]("ticketReviews", raw)
}

// TicketReviewOf is the review of the request's ticket content as recorded now; nil when there is none yet, or
// when a person took Milo's label off its pass, which withdrew it until the content is reviewed again.
func TicketReviewOf(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (*cstore.TicketReview, error) {
	_, id := reviewedContent(request)
	review, err := getReview(ctx, c, id)
	if err != nil || review == nil || truthy(review.WithdrawnAt) {
		return nil, err
	}
	return review, nil
}

// PassedTicketReview is the passed review of a ticket request's content, whose items its work receives; nil
// for any other request.
func PassedTicketReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (*cstore.TicketReview, error) {
	if !NeedsTicketReview(c, request) {
		return nil, nil
	}
	review, err := TicketReviewOf(ctx, c, request)
	if err != nil || review == nil || review.Status != cstore.TicketTicketReviewStatusPassed {
		return nil, err
	}
	return review, nil
}

// FixedReview is what a ticket request's analysis keeps as it is of the passed review its content already has.
type FixedReview struct {
	Items     cstore.TicketReviewItems
	Scenarios []cstore.TicketReviewScenario
}

// FixedTicketReview is the items and scenarios a ticket request's analysis keeps as they are: those of the
// passed review its content already has, so a re-analysis — after a baseline or business-model change, or to
// rebuild what a recovered review does not carry — never reviews it again. Nil when the analysis reviews the
// content.
func FixedTicketReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (*FixedReview, error) {
	review, err := PassedTicketReview(ctx, c, request)
	if err != nil || review == nil {
		return nil, err
	}
	return &FixedReview{Items: review.Items, Scenarios: review.Scenarios}, nil
}

// RedactedReview is a review's texts with the project's secrets removed, as every model output Milo keeps: each
// item's text, each scenario's criterion, input, expected outcome and check method detail, and the questions.
func RedactedReview(redact func(string) string, review ticket.PayloadRecord) ticket.PayloadRecord {
	item := func(value *cstore.TicketReviewItem) *cstore.TicketReviewItem {
		if value == nil {
			return nil
		}
		return &cstore.TicketReviewItem{Text: redact(value.Text), Source: value.Source}
	}
	redacted := ticket.PayloadRecord{
		Items: cstore.TicketReviewItems{Intent: item(review.Items.Intent), Goal: item(review.Items.Goal),
			Kpi: item(review.Items.Kpi), Tension: item(review.Items.Tension)},
		Scenarios: make([]cstore.TicketReviewScenario, len(review.Scenarios)),
		Missing:   slices.Clone(review.Missing),
		Questions: make([]string, len(review.Questions)),
	}
	if redacted.Missing == nil {
		redacted.Missing = []cstore.TicketReviewRequiredItem{}
	}
	for i, scenario := range review.Scenarios {
		scenario.Criterion, scenario.Input, scenario.ExpectedOutcome = redact(scenario.Criterion), redact(scenario.Input), redact(scenario.ExpectedOutcome)
		scenario.Verification.Detail = redact(scenario.Verification.Detail)
		redacted.Scenarios[i] = scenario
	}
	for i, question := range review.Questions {
		redacted.Questions[i] = redact(question)
	}
	return redacted
}

// reviewMembers are a review's items, scenarios, missing items and questions as a record keeps them: items
// intent, goal, kpi, tension, each text then source; each scenario's id, criterion, input, expected outcome,
// behavior, source and check method source, kind and detail.
func reviewMembers(object *jsjson.Object, review ticket.PayloadRecord) *jsjson.Object {
	items := jsjson.NewObject()
	for _, key := range ticket.ItemKeys {
		if item := ticket.Item(&review.Items, key); item != nil {
			items.Set(string(key), jsjson.Obj("text", item.Text, "source", string(item.Source)))
		} else {
			items.Set(string(key), nil)
		}
	}
	scenarios := make([]any, len(review.Scenarios))
	for i, scenario := range review.Scenarios {
		var behavior any
		if scenario.Behavior != nil {
			behavior = string(*scenario.Behavior)
		}
		scenarios[i] = jsjson.Obj("id", scenario.ID, "criterion", scenario.Criterion, "input", scenario.Input,
			"expectedOutcome", scenario.ExpectedOutcome, "behavior", behavior, "source", string(scenario.Source),
			"verification", jsjson.Obj("source", string(scenario.Verification.Source), "kind", string(scenario.Verification.Kind),
				"detail", scenario.Verification.Detail))
	}
	missing := make([]any, len(review.Missing))
	for i, key := range review.Missing {
		missing[i] = string(key)
	}
	questions := make([]any, len(review.Questions))
	for i, question := range review.Questions {
		questions[i] = question
	}
	return object.Set("items", items).Set("scenarios", scenarios).Set("missing", missing).Set("questions", questions)
}

// ticketConnection is the ticket connection a ticket request came through; nil once it is gone.
func ticketConnection(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (*cstore.EventConnection, error) {
	raws, err := c.Store.List(ctx, "eventConnections", &request.ProjectID)
	if err != nil {
		return nil, err
	}
	for _, raw := range raws {
		connection, err := decode[cstore.EventConnection]("eventConnections", raw)
		if err != nil {
			return nil, err
		}
		if string(connection.Provider) == string(request.Source.Provider) &&
			ticketsdomain.TicketKey(connection.ID, request.Source.ObjectID) == request.LogicalKey {
			return connection, nil
		}
	}
	return nil, nil
}

// reviewRecord is a review of the request's content as stored: the entity, the ticket and the content, the
// verdict with the review's texts redacted, and where it came from.
func reviewRecord(ctx context.Context, c *platform.Context, request *cstore.WorkRequest, id, digest, connectionID string,
	status cstore.TicketTicketReviewStatus, review ticket.PayloadRecord, basis cstore.TicketReviewBasis, runID any,
	labelConfirmedAt any) (*jsjson.Object, error) {
	entity, err := c.Entity(request.ProjectID, id)
	if err != nil {
		return nil, err
	}
	redact, err := c.Store.Redactor(ctx, request.ProjectID)
	if err != nil {
		return nil, err
	}
	object := entity.Object().Set("logicalKey", request.LogicalKey).Set("connectionId", connectionID).
		Set("objectId", request.Source.ObjectID).Set("digest", digest).Set("status", string(status))
	return reviewMembers(object, RedactedReview(redact, review)).Set("basis", string(basis)).Set("runId", runID).
		Set("labelConfirmedAt", labelConfirmedAt).Set("withdrawnAt", nil), nil
}

// RecordTicketReview records the verdict the analysis runID reached on a ticket request's content, inside the
// caller's transaction, the texts with the project's secrets removed, and audits it as `ticket_review.<status>`.
// The content had no record, or only one a person withdrew by taking Milo's label off, which this review
// replaces: a verdict is written once and never changes (conflict). Answers the review as stored.
func RecordTicketReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest, runID string, review ticket.Shown) (json.RawMessage, error) {
	digest, id := reviewedContent(request)
	withdrawn, err := getReview(ctx, c, id)
	if err != nil {
		return nil, err
	}
	connection, err := ticketConnection(ctx, c, request)
	if err != nil {
		return nil, err
	}
	connectionID := ""
	if connection != nil {
		connectionID = connection.ID
	}
	object, err := reviewRecord(ctx, c, request, id, digest, connectionID, review.Status,
		ticket.PayloadRecord{Items: review.Items, Scenarios: review.Scenarios, Missing: review.Missing, Questions: review.Questions},
		cstore.TicketReviewBasisAnalysis, runID, nil)
	if err != nil {
		return nil, err
	}
	expected := int64(0)
	if withdrawn != nil && truthy(withdrawn.WithdrawnAt) {
		expected = int64(withdrawn.Revision)
	}
	recorded, err := c.Store.Put(ctx, "ticketReviews", jsjson.MustStringify(object), expected)
	if err != nil {
		return nil, err
	}
	if err := c.Store.Audit(ctx, request.ProjectID, "system", "ticket_review."+string(review.Status), id, c.Now()); err != nil {
		return nil, err
	}
	return recorded, nil
}

// SettleTicketReview settles what a ticket request's content needs before its analysis starts, inside the
// caller's transaction:
//
//   - With no record of the content, the ticket's own review section is its record when Milo wrote it for this
//     very content, verdict, record and ticket — its seal says so — and, for a pass on a connection where
//     Milo's label is a signal (see LabelSignal), the ticket carries that label. A recovered record is kept with
//     basis `ticket` and audited as `ticket_review.recovered`.
//   - A record a person withdrew by taking Milo's label off is no record, and the section that shows it is no
//     basis either: the content is reviewed again.
//   - A failed content is not reviewed again: the request waits for the requester to edit the ticket
//     (needs_clarification) without an analysis. The request is the revision as read; one changed since is a
//     conflict.
//
// Answers the content's record, or nil when it has none and the analysis reviews it.
func SettleTicketReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (*cstore.TicketReview, error) {
	digest, id := reviewedContent(request)
	review, err := getReview(ctx, c, id)
	if err != nil {
		return nil, err
	}
	if review != nil && truthy(review.WithdrawnAt) {
		return nil, nil
	}
	if review == nil {
		found, err := recoveredReview(ctx, c, request, id, digest)
		if err != nil {
			return nil, err
		}
		if found != nil {
			raw, err := c.Store.Put(ctx, "ticketReviews", jsjson.MustStringify(found), 0)
			if err != nil {
				return nil, err
			}
			if review, err = decode[cstore.TicketReview]("ticketReviews", raw); err != nil {
				return nil, err
			}
			if err := c.Store.Audit(ctx, request.ProjectID, "system", "ticket_review.recovered", id, c.Now()); err != nil {
				return nil, err
			}
			c.Log("ticket_review_recovered", platform.LogKeys{ProjectID: request.ProjectID, RequestID: request.ID})
		}
	}
	if review != nil && review.Status == cstore.TicketTicketReviewStatusFailed && request.State != cstore.NeedsClarification {
		raw, err := c.Store.Require(ctx, "requests", request.ID)
		if err != nil {
			return nil, err
		}
		current, err := record(raw)
		if err != nil {
			return nil, err
		}
		// The record as read is the request, unless it changed since.
		if revision, _ := current.Number("revision"); revision != request.Revision {
			return nil, fail(domain.Conflict)
		}
		current = current.Clone().Set("state", string(cstore.NeedsClarification)).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(current), int64(request.Revision)); err != nil {
			return nil, err
		}
	}
	return review, nil
}

// recoveredReview is the record the ticket's own review section holds for this content, when Milo has none:
// the section the body carried when the request revision was taken in, whose machine-readable record reads as
// one and whose seal is Milo's own for this content, verdict, record and ticket, and for a pass on a connection
// where Milo's label is a signal, the label on the ticket as last read — which then counts as Milo's confirmed
// label of the pass. Nil when there is no such section.
func recoveredReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest, id, digest string) (*jsjson.Object, error) {
	section, ok := request.TicketReviewSection.Get()
	if !ok || section.Payload == nil || *section.Payload == "" || request.Source.Provider == cstore.Direct {
		return nil, nil
	}
	payload := ticket.ReadPayload(section.Status, *section.Payload)
	if payload == nil {
		return nil, nil
	}
	connection, err := ticketConnection(ctx, c, request)
	if err != nil || connection == nil {
		return nil, err
	}
	seal := TicketReviewSeal(c, TicketReviewSealed{Digest: digest, Status: section.Status, Payload: section.Payload,
		ConnectionID: connection.ID, ObjectID: request.Source.ObjectID, ProjectID: request.ProjectID})
	if section.Seal != seal {
		return nil, nil
	}
	raw, err := c.Store.Require(ctx, "projects", request.ProjectID)
	if err != nil {
		return nil, err
	}
	project, err := decode[cstore.Project]("projects", raw)
	if err != nil {
		return nil, err
	}
	if raw, err = c.Store.Require(ctx, "profiles", project.ProfileID); err != nil {
		return nil, err
	}
	profile, err := decode[cstore.Profile]("profiles", raw)
	if err != nil {
		return nil, err
	}
	var tracker *ticket.Tracker
	if profile.Factory != nil {
		tracker = profile.Factory.Tracker
	}
	signal := section.Status == cstore.TicketTicketReviewStatusPassed && LabelSignal(c, connection, tracker)
	snapshot, read := request.Ticket.Get()
	if signal && (!read || !slices.Contains(snapshot.Labels, ticket.ReviewLabel)) {
		return nil, nil
	}
	var confirmed any
	if signal {
		confirmed = c.Now()
	}
	return reviewRecord(ctx, c, request, id, digest, connection.ID, section.Status, *payload, cstore.TicketReviewBasisTicket, nil, confirmed)
}

// ReopenMiloCausedReview withdraws, inside the caller's transaction, a failed review of a ticket request's
// content that is no verdict of the requester's (see ticket.MiloCausedFailure) and puts the request back to
// received with no analysis, so its content is reviewed again without an edit once its premise is ready; the
// withdrawal is audited as `ticket_review.withdrawn` by the system. A request that is no ticket request, that
// does not wait for clarification, or whose failed review asks the requester anything is left as it is.
// Answers whether it reopened the review. The request is the revision as read; one changed since is a conflict.
func ReopenMiloCausedReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (bool, error) {
	review, err := miloCausedReview(ctx, c, request)
	if err != nil || review == nil {
		return false, err
	}
	stored, err := requireStored[cstore.TicketReview](ctx, c, "ticketReviews", review.ID)
	if err != nil {
		return false, err
	}
	now := c.Now()
	if _, err := putStored[cstore.TicketReview](ctx, c, "ticketReviews", stored.object.Clone().Set("withdrawnAt", now).Set("updatedAt", now),
		stored.value.Revision); err != nil {
		return false, err
	}
	current, err := requireStored[cstore.WorkRequest](ctx, c, "requests", request.ID)
	if err != nil {
		return false, err
	}
	if current.value.Revision != request.Revision {
		return false, fail(domain.Conflict)
	}
	if _, err := putStored[cstore.WorkRequest](ctx, c, "requests", current.object.Clone().Set("state", string(cstore.Received)).
		Set("analysis", nil).Set("updatedAt", now), current.value.Revision); err != nil {
		return false, err
	}
	if err := c.Store.Audit(ctx, request.ProjectID, "system", "ticket_review.withdrawn", review.ID, now); err != nil {
		return false, err
	}
	return true, nil
}

// miloCausedReview is the failed review of a ticket request waiting for clarification that asks the requester
// nothing (see ticket.MiloCausedFailure); nil for any other request.
func miloCausedReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (*cstore.TicketReview, error) {
	if !NeedsTicketReview(c, request) || request.State != cstore.NeedsClarification {
		return nil, nil
	}
	review, err := TicketReviewOf(ctx, c, request)
	if err != nil || !ticket.MiloCausedFailure(review) {
		return nil, err
	}
	return review, nil
}

// MiloCausedReview reports whether the request is a ticket request waiting for clarification whose failed review
// asks the requester nothing, which ReopenMiloCausedReview reopens. It writes nothing.
func MiloCausedReview(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) (bool, error) {
	review, err := miloCausedReview(ctx, c, request)
	return review != nil, err
}
