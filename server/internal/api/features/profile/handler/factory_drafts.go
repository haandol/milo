package profilehandler

import (
	"context"
	"encoding/json"
	"math"
	"strings"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// FactoryDraftMax is the longest draft taken, in code points: a definition's front matter and its body
// together.
const FactoryDraftMax = 200_000

// SecretDraftProblem is why a draft holding a secret-shaped value is refused.
const SecretDraftProblem = "비밀로 보이는 값이 있습니다. 비밀은 연결 입력으로만 넘깁니다."

// DraftRejected is a draft refused before anything is stored: an invalid_input failure (it wraps one, so
// domain.Safe answers it) with the reasons the definition parser gives. They name keys and rules, never the
// draft's values.
type DraftRejected struct {
	Problems []string
}

// Error is the text people read: the refusal and its reasons.
func (r *DraftRejected) Error() string {
	return "팩토리 정의 초안을 받지 않았습니다. " + strings.Join(r.Problems, " ")
}

// Unwrap is the invalid_input failure the refusal is.
func (r *DraftRejected) Unwrap() error { return domain.NewError(domain.InvalidInput) }

// FactoryDraftID is the project's one draft record.
func FactoryDraftID(projectID string) string {
	return platform.Hash(jsjson.Obj("factoryDraft", projectID))[:32]
}

// FactoryDraftAt is the draft as stored at revision, or nil when that revision is not kept.
func FactoryDraftAt(ctx context.Context, s platform.StateStore, projectID string, revision int64) (*cstore.FactoryDraft, error) {
	revisions, err := s.Revisions(ctx, "factoryDrafts", FactoryDraftID(projectID), projectID, revision-1, 1)
	if err != nil || len(revisions) == 0 {
		return nil, err
	}
	var draft cstore.FactoryDraft
	if err := cstore.Decode("factoryDrafts", revisions[0], &draft); err != nil {
		return nil, err
	}
	if int64(draft.Revision) != revision {
		return nil, nil
	}
	return &draft, nil
}

// FactoryDrafts are a project's factory-definition draft: the text an administrator (or the installation
// agent acting as one) submits for a repository whose branch may have no MILO.md yet. It is untrusted input.
// Storing it changes nothing else — no profile, run, permission, approval or budget: a baseline run admitted
// afterwards verifies it in Milo's isolation and proposes the definition of the checks that passed through
// the reviewed initialization pull request, and only what an administrator merges there and activates as a
// profile ever applies.
type FactoryDrafts struct {
	ctx *platform.Context
}

// NewFactoryDrafts makes the draft service over the context.
func NewFactoryDrafts(c *platform.Context) *FactoryDrafts { return &FactoryDrafts{ctx: c} }

// Get is the current draft as stored, with its text, for an administrator; nil when the project has none.
func (d *FactoryDrafts) Get(ctx context.Context, actor *cstore.User, projectID string) (json.RawMessage, error) {
	if _, err := d.ctx.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	return d.ctx.Store.Get(ctx, "factoryDrafts", FactoryDraftID(projectID))
}

// draftInput is a draft write: the draft revision the writer read (0 for a project without one) and the text.
type draftInput struct {
	revision int64
	text     string
}

// readDraftInput reads a draft write (a jsjson value) exactly: an object of a whole, non-negative revision and
// a text of 1 to FactoryDraftMax code points, nothing else; anything else is invalid_input.
func readDraftInput(raw any) (draftInput, error) {
	invalid := domain.NewError(domain.InvalidInput)
	object, ok := raw.(*jsjson.Object)
	if !ok {
		return draftInput{}, invalid
	}
	for _, key := range object.Keys() {
		if key != "revision" && key != "text" {
			return draftInput{}, invalid
		}
	}
	revision, ok := object.Number("revision")
	if !ok || revision != math.Trunc(revision) || revision < 0 || revision > maxSafeInteger {
		return draftInput{}, invalid
	}
	text, ok := object.String("text")
	if count := jsjson.CodePoints(text); !ok || count < 1 || count > FactoryDraftMax {
		return draftInput{}, invalid
	}
	return draftInput{revision: int64(revision), text: text}, nil
}

// maxSafeInteger is JavaScript's Number.MAX_SAFE_INTEGER.
const maxSafeInteger = 9007199254740991

// Put stores a new draft revision over the one the writer read and answers it as stored. It must pass the
// repository definition's own rules — syntax, known keys, value ranges and template — and hold nothing shaped
// like a secret (DraftRejected) nor any of the project's secrets (invalid_input); otherwise it is refused and
// the stored draft stays as it was. A revision other than the stored one is a conflict. The same text again
// over the same revision stores nothing new.
func (d *FactoryDrafts) Put(ctx context.Context, actor *cstore.User, projectID string, raw any) (json.RawMessage, error) {
	input, err := readDraftInput(raw)
	if err != nil {
		return nil, err
	}
	if _, err := d.ctx.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	if _, problems := profiledomain.ParseFactoryDefinition(input.text, cstore.Product); problems != nil {
		return nil, &DraftRejected{Problems: problems}
	}
	if profiledomain.SecretShaped(input.text) {
		return nil, &DraftRejected{Problems: []string{SecretDraftProblem}}
	}
	id := FactoryDraftID(projectID)
	digest := platform.Hash(input.text)
	stored, err := d.current(ctx, id)
	if err != nil {
		return nil, err
	}
	if stored != nil {
		revision, _ := stored.Number("revision")
		storedDigest, _ := stored.String("digest")
		if int64(revision) == input.revision && storedDigest == digest {
			return jsjson.MustStringify(stored), nil
		}
	}
	var saved json.RawMessage
	err = d.ctx.Write(ctx, actor.ID, projectID, "factory_draft.saved", id, func(ctx context.Context) error {
		if _, err := d.ctx.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		if err := platform.AssertNoProjectSecret(ctx, d.ctx.Store, projectID, input.text); err != nil {
			return err
		}
		current, err := d.current(ctx, id)
		if err != nil {
			return err
		}
		var revision float64
		if current != nil {
			revision, _ = current.Number("revision")
		}
		if int64(revision) != input.revision {
			return domain.NewError(domain.Conflict)
		}
		record := current
		if record == nil {
			entity, err := d.ctx.Entity(projectID, id)
			if err != nil {
				return err
			}
			record = entity.Object()
		}
		record = record.Clone().Set("text", input.text).Set("digest", digest).Set("submittedBy", actor.ID).
			Set("updatedAt", d.ctx.Now())
		saved, err = d.ctx.Store.Put(ctx, "factoryDrafts", jsjson.MustStringify(record), int64(revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return saved, nil
}

// current is the stored draft in its key order, nil when there is none.
func (d *FactoryDrafts) current(ctx context.Context, id string) (*jsjson.Object, error) {
	raw, err := d.ctx.Store.Get(ctx, "factoryDrafts", id)
	if err != nil || raw == nil {
		return nil, err
	}
	return storedObject(raw)
}

// storedObject is a stored record as a JSON object in its stored key order.
func storedObject(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}
