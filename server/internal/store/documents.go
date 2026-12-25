package store

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"maps"
	"slices"
	"strings"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/table"
)

var errStoredBody = errors.New("store: a stored body is not JSON")

func sha256Hex(value []byte) string {
	sum := sha256.Sum256(value)
	return hex.EncodeToString(sum[:])
}

func (s *Store) decode(ctx context.Context, body string) (json.RawMessage, error) {
	if !strings.HasPrefix(body, blobMarker) {
		if !json.Valid([]byte(body)) {
			return nil, errStoredBody
		}
		return json.RawMessage(body), nil
	}
	if s.blobs == nil {
		return nil, fail(domain.NotReady)
	}
	var reference BodyBlob
	if err := json.Unmarshal([]byte(body[len(blobMarker):]), &reference); err != nil {
		return nil, errStoredBody
	}
	text, err := s.blobs.Read(ctx, reference)
	if err != nil {
		return nil, err
	}
	if int64(len(text)) != reference.Bytes || sha256Hex(text) != reference.SHA256 {
		return nil, fail(domain.NotReady)
	}
	if !json.Valid(text) {
		return nil, errStoredBody
	}
	return json.RawMessage(text), nil
}

// known is a stored body of kind as the store's record contract knows it: a later release's fields are left
// out, so no reader sees them and no rewrite carries them.
func (s *Store) known(kind Kind, body json.RawMessage) json.RawMessage {
	if s.records == nil {
		return body
	}
	return s.records.Known(string(kind), body)
}

func (s *Store) encode(ctx context.Context, stored []byte) (string, error) {
	if len(stored) <= InlineBodyBytes {
		return string(stored), nil
	}
	if s.blobs == nil {
		return "", fail(domain.NotReady)
	}
	reference, err := s.blobs.Write(ctx, stored)
	if err != nil {
		return "", err
	}
	var encoded bytes.Buffer
	encoder := json.NewEncoder(&encoded)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(reference); err != nil {
		return "", err
	}
	return blobMarker + strings.TrimSuffix(encoded.String(), "\n"), nil
}

// bodies decodes the items' bodies of kind, each as the store's record contract knows it.
func (s *Store) bodies(ctx context.Context, kind Kind, items []item) ([]json.RawMessage, error) {
	values := make([]json.RawMessage, 0, len(items))
	for _, stored := range items {
		value, err := s.decode(ctx, stored.Text(table.Body))
		if err != nil {
			return nil, err
		}
		values = append(values, s.known(kind, value))
	}
	return values, nil
}

// latest is the last recorded revision of a document, nil when it never existed. It holds the document's current
// body unless the document was removed.
func (s *Store) latest(ctx context.Context, kind Kind, id string) (item, error) {
	state, err := s.transactionOf(ctx)
	if err != nil {
		return nil, err
	}
	partition := table.RevisionPartition(string(kind), id)
	if state != nil {
		if read, ok := state.read(partition); ok {
			return read, nil
		}
	}
	found, err := s.query(ctx, selection{partition: partition, descending: true, limit: 1})
	if err != nil {
		return nil, err
	}
	var latest item
	if len(found) > 0 {
		latest = found[0]
	}
	if state != nil {
		state.remember(partition, latest)
	}
	return latest, nil
}

// Get returns the document of kind with id as stored (as the record contract knows it), or nil when there is none.
func (s *Store) Get(ctx context.Context, kind Kind, id string) (json.RawMessage, error) {
	found, err := s.latest(ctx, kind, id)
	if err != nil || found == nil || found.Has(table.Removed) {
		return nil, err
	}
	values, err := s.bodies(ctx, kind, []item{found})
	if err != nil {
		return nil, err
	}
	return values[0], nil
}

// Require returns the document of kind with id, failing with not_found when there is none.
func (s *Store) Require(ctx context.Context, kind Kind, id string) (json.RawMessage, error) {
	value, err := s.Get(ctx, kind, id)
	if err == nil && value == nil {
		err = fail(domain.NotFound)
	}
	return value, err
}

// Page returns up to limit (1 to PageSize) documents of kind whose id sorts after after, in the byte order of
// their ids: those of one project, or of every project when projectID is nil.
func (s *Store) Page(ctx context.Context, kind Kind, projectID *string, after string, limit int) ([]json.RawMessage, error) {
	if limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	found, err := s.documents(ctx, kind, projectID, after, limit)
	if err != nil {
		return nil, err
	}
	return s.bodies(ctx, kind, found)
}

// List returns every document of kind, in the byte order of their ids.
func (s *Store) List(ctx context.Context, kind Kind, projectID *string) ([]json.RawMessage, error) {
	found, err := s.documents(ctx, kind, projectID, "", 0)
	if err != nil {
		return nil, err
	}
	return s.bodies(ctx, kind, found)
}

// documents selects documents of kind whose id sorts after after, at most limit unless it is 0. The table keeps
// them by project, so those of every project are read whole and table.Ordered here.
func (s *Store) documents(ctx context.Context, kind Kind, projectID *string, after string, limit int) ([]item, error) {
	partition := table.DocumentPartition(string(kind))
	if projectID != nil {
		return s.query(ctx, selection{partition: partition, prefix: *projectID + "#", after: after, limit: limit,
			keep: func(document item) bool { return document.Text(table.Project) == *projectID }})
	}
	found, err := s.query(ctx, selection{partition: partition,
		keep: func(document item) bool { return table.DocumentID(document) > after }})
	if err != nil {
		return nil, err
	}
	slices.SortFunc(found, func(a, b item) int { return strings.Compare(table.DocumentID(a), table.DocumentID(b)) })
	if limit > 0 && len(found) > limit {
		found = found[:limit]
	}
	return found, nil
}

// Put stores value (a JSON object with string id and projectId) as the document's next revision and returns
// it as stored. expected is the revision the caller read; 0 creates a document that must not exist. A
// re-created document (a removed membership) continues after its last recorded revision, so earlier history is
// kept, not replaced. Put needs a transaction; a document changed since expected fails with conflict.
func (s *Store) Put(ctx context.Context, kind Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	if _, err := s.requireTransaction(ctx); err != nil {
		return nil, err
	}
	id, projectID, err := identity(value)
	if err != nil {
		return nil, err
	}
	latest, err := s.latest(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	exists := latest != nil && !latest.Has(table.Removed)
	if expected == 0 && exists ||
		expected != 0 && (!exists || latest.Number(table.Revision) != expected || latest.Text(table.Project) != projectID) {
		return nil, fail(domain.Conflict)
	}
	revision := latest.Number(table.Revision) + 1
	stored, err := withRevision(value, revision)
	if err != nil {
		return nil, err
	}
	if s.records != nil {
		if err := s.records.Check(string(kind), stored); err != nil {
			return nil, fail(domain.InternalError)
		}
	}
	body, err := s.encode(ctx, stored)
	if err != nil {
		return nil, err
	}
	document := item{table.Project: table.Text(projectID), table.Revision: table.Number(revision), table.Body: table.Text(body)}
	if err := s.put(ctx, table.DocumentKey(string(kind), projectID, id), document); err != nil {
		return nil, err
	}
	if err := s.putRevision(ctx, kind, id, revision, document); err != nil {
		return nil, err
	}
	noteChange(ctx, kind)
	return json.RawMessage(stored), nil
}

// putRevision writes a document's last revision.
func (s *Store) putRevision(ctx context.Context, kind Kind, id string, revision int64, value item) error {
	state, err := s.requireTransaction(ctx)
	if err != nil {
		return err
	}
	partition := table.RevisionPartition(string(kind), id)
	if err := s.put(ctx, table.RevisionKey(string(kind), id, revision), value); err != nil {
		return err
	}
	state.remember(partition, value)
	return nil
}

// Revisions returns up to limit (1 to PageSize) revisions of the project's document after the revision after,
// oldest first.
func (s *Store) Revisions(ctx context.Context, kind Kind, id, projectID string, after int64, limit int) ([]json.RawMessage, error) {
	if after < 0 || limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	found, err := s.query(ctx, selection{partition: table.RevisionPartition(string(kind), id), after: table.Ordered(after), limit: limit,
		keep: func(revision item) bool { return revision.Text(table.Project) == projectID }})
	if err != nil {
		return nil, err
	}
	return s.bodies(ctx, kind, found)
}

// RemoveMembership deletes the membership document; its revisions stay. It needs a transaction.
func (s *Store) RemoveMembership(ctx context.Context, id string) error {
	if _, err := s.requireTransaction(ctx); err != nil {
		return err
	}
	latest, err := s.latest(ctx, "memberships", id)
	if err != nil || latest == nil || latest.Has(table.Removed) {
		return err
	}
	removed := maps.Clone(latest)
	removed[table.Removed] = &types.AttributeValueMemberBOOL{Value: true}
	if err := s.putRevision(ctx, "memberships", id, latest.Number(table.Revision), removed); err != nil {
		return err
	}
	return s.remove(ctx, table.DocumentKey("memberships", latest.Text(table.Project), id))
}
