// Package pulldisplay holds how a pull request's state reads to people: what Milo records about its current
// head's failing required CI or integration, whether that record waits for Milo rather than a person, and how a
// person's merge stood against the tier's qualified approvals.
package pulldisplay

import (
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Field names a record Milo keeps about a pull request's head.
type Field string

// The head records.
const (
	// CIRepair is the record of the head's failing required CI.
	CIRepair Field = "ciRepair"
	// Landing is the record of the head's integration with its target branch.
	Landing Field = "landing"
)

// HeadRecord is what Milo records in field about the pull request's current head, if anything (nil): left to
// people, or (outcome_unknown) waiting while Milo reads its own commit on the pull request back. A record of an
// earlier head is none. Both records have the same members, so a landing is answered in the CI repair's shape.
func HeadRecord(pull *cstore.PullsClass, field Field) *cstore.PullCiRepair {
	var record cstore.PullCiRepair
	var ok bool
	if field == Landing {
		var landing cstore.PullLanding
		landing, ok = pull.Landing.Get()
		record = cstore.PullCiRepair(landing)
	} else {
		record, ok = pull.CiRepair.Get()
	}
	if !ok || record.HeadSHA != pull.Remote.HeadSHA {
		return nil
	}
	return &record
}

// ReadingBack reports whether the record waits for Milo's read-back of its own commit rather than for a person;
// false for no record.
func ReadingBack(record *cstore.PullCiRepair) bool {
	return record != nil && record.State == cstore.PullStateOutcomeUnknown
}

// PersonMerge is how a person's merge Milo observed stood against the tier's qualified approvals for the merged
// head, or "" for a merge Milo made or has not attributed: a management screen and the dashboard word those themselves.
func PersonMerge(pull *cstore.PullsClass) string {
	merged, ok := pull.MergedBy.Get()
	if !ok || merged.By == cstore.Milo {
		return ""
	}
	if merged.Required == nil {
		return "사람 병합 · 현재 head의 등급 판정 없음"
	}
	required := jsjson.FormatNumber(*merged.Required)
	if merged.Approved == nil {
		return "사람 병합 · 등급 승인 충족 여부 미확인 (필요 " + required + "명)"
	}
	met := "미충족"
	if *merged.Approved >= *merged.Required {
		met = "충족"
	}
	return "사람 병합 · 등급 승인 " + met + " (자격 승인 " + jsjson.FormatNumber(*merged.Approved) + "/" + required + ")"
}
