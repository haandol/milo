package forge

import (
	"math"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/connectors/values"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// maxPullComments is how many comments of a pull request are kept, the newest.
const maxPullComments = 50

// maxCommentBody is the longest comment body kept, in UTF-16 code units.
const maxCommentBody = 4000

// human reports a comment a person wrote: not a bot's, with text, and not Milo's own tier comment, which is
// Milo's display, never human feedback.
func human(item any) (bool, error) {
	user, err := childOf(item, "user")
	if err != nil {
		return false, err
	}
	if js.StrictEqual(values.Member(user, "type"), "Bot") {
		return false, nil
	}
	body, _ := member(item, "body")
	text, ok := body.(string)
	return ok && jsjson.Trim(text) != "" && !strings.Contains(text, reviewtier.TierCommentMarker), nil
}

// commentTime is a comment's time in milliseconds, 0 when the provider gives none readable.
func commentTime(value any) float64 {
	time := js.DateParse(js.String(orElse(value, "")))
	if math.IsNaN(time) || math.IsInf(time, 0) {
		return 0
	}
	return time
}

func comment(item any, prefix string, kind cstore.PullCommentKind, stateKey, timeKey string) (cstore.PullComment, error) {
	user, err := childOf(item, "user")
	if err != nil {
		return cstore.PullComment{}, err
	}
	id, _ := member(item, "id")
	body, _ := member(item, "body")
	at, _ := member(item, timeKey)
	entry := cstore.PullComment{
		ID:     prefix + js.String(id),
		Author: js.String(orElse(values.Member(user, "login"), "unknown")),
		Kind:   kind,
		Body:   js.SliceUTF16(js.String(body), 0, maxCommentBody),
		At:     commentTime(at),
	}
	if stateKey != "" {
		if state, _ := member(item, stateKey); isString(state) {
			s := state.(string)
			entry.State = &s
		}
	}
	return entry, nil
}

// githubComments is the human review bodies and conversation comments of a pull request, oldest first and
// bounded to the newest maxPullComments; bot accounts are excluded.
func githubComments(reviews, conversation []any) ([]cstore.PullComment, error) {
	comments := []cstore.PullComment{}
	for _, review := range reviews {
		if ok, err := human(review); err != nil {
			return nil, err
		} else if ok {
			entry, err := comment(review, "review-", cstore.PullCommentKindReview, "state", "submitted_at")
			if err != nil {
				return nil, err
			}
			comments = append(comments, entry)
		}
	}
	for _, item := range conversation {
		if ok, err := human(item); err != nil {
			return nil, err
		} else if ok {
			entry, err := comment(item, "comment-", cstore.Comment, "", "created_at")
			if err != nil {
				return nil, err
			}
			comments = append(comments, entry)
		}
	}
	slices.SortStableFunc(comments, func(a, b cstore.PullComment) int {
		switch {
		case a.At < b.At:
			return -1
		case a.At > b.At:
			return 1
		}
		return js.LocaleCompare(a.ID, b.ID)
	})
	if len(comments) > maxPullComments {
		comments = comments[len(comments)-maxPullComments:]
	}
	return comments, nil
}
