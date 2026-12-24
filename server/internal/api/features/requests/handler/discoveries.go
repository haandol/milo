package requestshandler

import (
	"context"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The source marker of a discovered request: what found the work, recorded in its source object id.
const (
	analysisDiscovery = "discovery"
	reviewDiscovery   = "review-discovery"
)

// childBase is the part of a subtask's or discovered request's record its parent p fixes: initiator and
// assignee from the parent, no predecessor, analysis or decisions yet, received, and the parent.
func childBase(object *jsjson.Object, p *cstore.WorkRequest) *jsjson.Object {
	return object.Set("initiatorId", p.InitiatorID).Set("assigneeId", str(p.AssigneeID)).Set("predecessorId", nil).
		Set("analysis", nil).Set("decisionIds", []any{}).Set("state", string(cstore.Received)).Set("parentId", p.ID)
}

// discover creates a discovered request of parent p for each discovered work item, in the caller's transaction.
// Discovered work is one request per title, whatever its case and spacing (SameTitle), whether an analysis or a
// pull request review found it: its parent never creates it twice (existing holds every logical key of the
// project and gains the ones created here), and work the project already has open, from whichever request, is
// not created again; such a skip is recorded with the open request it repeats. marker names what found the work.
func discover(ctx context.Context, c *platform.Context, p *cstore.WorkRequest, discoveries []cstore.AnalysisDiscovery,
	existing map[string]bool, runValues []*cstore.RunsClass, pullValues []*Pull, marker string) error {
	if len(discoveries) == 0 {
		return nil
	}
	redact, err := c.Store.Redactor(ctx, p.ProjectID)
	if err != nil {
		return err
	}
	// Open is every current revision that has not ended, read now, so requests created earlier in the caller's
	// transaction count as they are.
	latest, err := listRecords[cstore.WorkRequest](ctx, c.Store, "requests", inProject(p.ProjectID))
	if err != nil {
		return err
	}
	succeeded := ReplacedRevisions(values(latest))
	merged := mergedRequests(runValues, pullValues)
	open := map[string]string{}
	for _, item := range latest {
		if !succeeded[item.Value.ID] && !unapplied(item.Value) && !endedState(item.Value.State) && !merged[item.Value.ID] {
			open[SameTitle(item.Value.Title)] = item.Value.ID
		}
	}
	revision := jsjson.FormatNumber(p.Revision)
	for _, discovery := range discoveries {
		title := redact(discovery.Title)
		normal := SameTitle(title)
		logicalKey := platform.Hash(p.LogicalKey + ":discovery:" + normal)
		if existing[logicalKey] {
			continue
		}
		existing[logicalKey] = true
		if repeated, ok := open[normal]; ok {
			if err := c.Store.Audit(ctx, p.ProjectID, p.InitiatorID, "request.discovery_duplicate", repeated, c.Now()); err != nil {
				return err
			}
			continue
		}
		summary := redact(discovery.Summary)
		id := platform.Hash(jsjson.Obj("discovery", p.ID, "title", normal))[:36]
		entity, err := c.Entity(p.ProjectID, id)
		if err != nil {
			return err
		}
		object := childBase(entity.Object(), p).Set("title", title).
			Set("body", "Milo 발견 작업: "+summary+"\n\n발견한 요청: "+p.Title).Set("logicalKey", logicalKey).
			Set("source", jsjson.Obj("provider", string(cstore.Direct), "objectId", p.ID+":"+marker+":"+id, "revision", revision, "url", nil)).
			Set("origin", string(cstore.Discovery)).Set("dependsOn", []any{})
		if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests", object, 0); err != nil {
			return err
		}
		if err := c.Store.Audit(ctx, p.ProjectID, p.InitiatorID, "request.discovered", id, c.Now()); err != nil {
			return err
		}
	}
	return nil
}

// DiscoverPreExisting turns the pre-existing defects a pull request review confirmed into discovered requests of
// the request whose change the pull request delivers, in the caller's transaction. The pull request reviews of one
// logical request create at most DiscoveriesMax of them together, counted over its revisions; titles compare and
// repeat as an analysis's discovered work does. A subtask, a discovered request and a factory canary request
// create none: their confirmed pre-existing defects are only shown. A defect without a title creates nothing.
func DiscoverPreExisting(ctx context.Context, c *platform.Context, requestID string, defects []cstore.ReviewDefect) error {
	if requestID == "" || len(defects) == 0 {
		return nil
	}
	stored, err := getRecord[cstore.WorkRequest](ctx, c.Store, "requests", requestID)
	if err != nil || stored == nil {
		return err
	}
	p := stored.Value
	if parentID(p) != "" || truthyString(p.Origin) || p.Canary != nil {
		return nil
	}
	requests, runs, pulls, err := projectWork(ctx, c.Store, p.ProjectID)
	if err != nil {
		return err
	}
	all := values(requests)
	existing := map[string]bool{}
	revisions := map[string]bool{}
	for _, item := range all {
		existing[item.LogicalKey] = true
		if item.LogicalKey == p.LogicalKey {
			revisions[item.ID] = true
		}
	}
	made := 0
	for _, item := range all {
		if revisions[parentID(item)] && strings.Contains(item.Source.ObjectID, ":"+reviewDiscovery+":") {
			made++
		}
	}
	var discoveries []cstore.AnalysisDiscovery
	seen := map[string]bool{}
	for _, defect := range defects {
		if made+len(discoveries) >= DiscoveriesMax {
			break
		}
		if defect.Title == nil || jsjson.Trim(*defect.Title) == "" {
			continue
		}
		key := platform.Hash(p.LogicalKey + ":discovery:" + SameTitle(*defect.Title))
		if existing[key] || seen[key] {
			continue
		}
		seen[key] = true
		summary := defect.Summary
		if defect.Path != nil && *defect.Path != "" {
			summary += " (" + *defect.Path + ")"
		}
		discoveries = append(discoveries, cstore.AnalysisDiscovery{Title: *defect.Title, Summary: summary})
	}
	return discover(ctx, c, p, discoveries, existing, values(runs), values(pulls), reviewDiscovery)
}
