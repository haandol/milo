package store

import (
	"context"
	"encoding/json"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store/table"
)

// maxTokenLength is the longest token, in UTF-16 code units, the store looks up.
const maxTokenLength = 8192

func tokenHash(token string) string { return sha256Hex([]byte(token)) }

// AddToken records a session token of the user by its SHA-256 hash, valid until expiresAt (milliseconds) or
// without end when nil; it needs a transaction. The token becomes a redacted value.
func (s *Store) AddToken(ctx context.Context, token, userID string, expiresAt *int64) error {
	s.RegisterSensitiveValue(token)
	if _, err := s.requireTransaction(ctx); err != nil {
		return err
	}
	recorded, err := s.TokenExists(ctx, token)
	if err != nil {
		return err
	}
	if recorded {
		return fail(domain.Conflict)
	}
	session := item{table.User: table.Text(userID)}
	if expiresAt != nil {
		session[table.ExpiresAt] = table.Number(*expiresAt)
	}
	return s.put(ctx, table.TokenKey(tokenHash(token)), session)
}

// Authenticate returns the enabled user a token unexpired at now belongs to, or nil.
func (s *Store) Authenticate(ctx context.Context, token string, now int64) (json.RawMessage, error) {
	if token == "" || jsjson.DecodedLength(token) > maxTokenLength {
		return nil, nil
	}
	session, err := s.get(ctx, table.TokenKey(tokenHash(token)))
	if err != nil || session == nil || session.Has(table.ExpiresAt) && session.Number(table.ExpiresAt) <= now {
		return nil, err
	}
	user, err := s.Get(ctx, "users", session.Text(table.User))
	if err != nil {
		return nil, err
	}
	if user != nil && truthy(user, "enabled") {
		s.RegisterSensitiveValue(token)
		return user, nil
	}
	return nil, nil
}

// RevokeToken removes a token in its own transaction (or the caller's).
func (s *Store) RevokeToken(ctx context.Context, token string) error {
	return s.Atomic(ctx, func(ctx context.Context) error {
		return s.remove(ctx, table.TokenKey(tokenHash(token)))
	})
}

// TokenExists reports whether the token is recorded, expired or not.
func (s *Store) TokenExists(ctx context.Context, token string) (bool, error) {
	session, err := s.get(ctx, table.TokenKey(tokenHash(token)))
	return session != nil, err
}
