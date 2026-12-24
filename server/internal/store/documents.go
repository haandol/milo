package store

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/jackc/pgx/v5"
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
	if len(stored) <= InlineBodyBytes || s.blobs == nil {
		if s.mode == ModeDSQL && len(stored) > InlineBodyBytes {
			return "", fail(domain.NotReady)
		}
		return string(stored), nil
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

// bodies reads the bodies of the documents of kind the query selects, each as the store's record contract
// knows it.
func (s *Store) bodies(ctx context.Context, kind Kind, sql string, arguments ...any) ([]json.RawMessage, error) {
	var stored []string
	if err := s.rows(ctx, sql, arguments, func(rows pgx.Rows) error {
		var body string
		if err := rows.Scan(&body); err != nil {
			return err
		}
		stored = append(stored, body)
		return nil
	}); err != nil {
		return nil, err
	}
	values := make([]json.RawMessage, 0, len(stored))
	for _, body := range stored {
		value, err := s.decode(ctx, body)
		if err != nil {
			return nil, err
		}
		values = append(values, s.known(kind, value))
	}
	return values, nil
}

// Get returns the document of kind with id as stored (as the record contract knows it), or nil when there is none.
func (s *Store) Get(ctx context.Context, kind Kind, id string) (json.RawMessage, error) {
	values, err := s.bodies(ctx, kind, "SELECT body FROM documents WHERE kind=$1 AND id=$2", string(kind), id)
	if err != nil || len(values) == 0 {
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

// Page returns up to limit (1 to PageSize) documents of kind whose id sorts after after, in id order: those of
// one project, or of every project when projectID is nil.
func (s *Store) Page(ctx context.Context, kind Kind, projectID *string, after string, limit int) ([]json.RawMessage, error) {
	if limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	if projectID == nil {
		return s.bodies(ctx, kind, "SELECT body FROM documents WHERE kind=$1 AND id>$2 ORDER BY id LIMIT $3",
			string(kind), after, limit)
	}
	return s.bodies(ctx, kind, "SELECT body FROM documents WHERE kind=$1 AND project_id=$2 AND id>$3 ORDER BY id LIMIT $4",
		string(kind), *projectID, after, limit)
}

// List returns every document of kind, in id order, reading it page by page.
func (s *Store) List(ctx context.Context, kind Kind, projectID *string) ([]json.RawMessage, error) {
	values := []json.RawMessage{}
	cursor := ""
	for {
		page, err := s.Page(ctx, kind, projectID, cursor, PageSize)
		if err != nil {
			return nil, err
		}
		values = append(values, page...)
		if len(page) < PageSize {
			return values, nil
		}
		members, _, _ := objectMembers(page[len(page)-1])
		id, ok := stringField(members, page[len(page)-1], "id")
		if !ok {
			return nil, errStoredBody
		}
		cursor = id
	}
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
	revision := expected + 1
	if expected == 0 {
		var latest int64
		if err := s.rows(ctx, "SELECT COALESCE(MAX(revision),0) AS latest FROM revisions WHERE kind=$1 AND id=$2",
			[]any{string(kind), id}, func(rows pgx.Rows) error { return rows.Scan(&latest) }); err != nil {
			return nil, err
		}
		revision = latest + 1
	}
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
	var result interface{ RowsAffected() int64 }
	if expected == 0 {
		result, err = s.write(ctx,
			"INSERT INTO documents(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5) ON CONFLICT (kind,id) DO NOTHING",
			string(kind), id, projectID, revision, body)
	} else {
		result, err = s.write(ctx,
			"UPDATE documents SET body=$1,revision=$2 WHERE kind=$3 AND id=$4 AND project_id=$5 AND revision=$6",
			body, revision, string(kind), id, projectID, expected)
	}
	if err != nil {
		return nil, err
	}
	if result.RowsAffected() != 1 {
		return nil, fail(domain.Conflict)
	}
	if _, err := s.write(ctx, "INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5)",
		string(kind), id, revision, projectID, body); err != nil {
		return nil, err
	}
	noteChange(ctx, kind)
	return json.RawMessage(stored), nil
}

// Revisions returns up to limit (1 to PageSize) revisions of the project's document after the revision after,
// oldest first.
func (s *Store) Revisions(ctx context.Context, kind Kind, id, projectID string, after int64, limit int) ([]json.RawMessage, error) {
	if after < 0 || limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	return s.bodies(ctx, kind,
		"SELECT body FROM revisions WHERE kind=$1 AND id=$2 AND project_id=$3 AND revision>$4 ORDER BY revision LIMIT $5",
		string(kind), id, projectID, after, limit)
}

// RemoveMembership deletes the membership document; its revisions stay. It needs a transaction.
func (s *Store) RemoveMembership(ctx context.Context, id string) error {
	_, err := s.write(ctx, "DELETE FROM documents WHERE kind='memberships' AND id=$1", id)
	return err
}
