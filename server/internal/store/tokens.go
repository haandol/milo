package store

import (
	"context"
	"encoding/json"

	"github.com/jackc/pgx/v5"

	"github.com/haandol/milo/server/internal/jsjson"
)

// maxTokenLength is the longest token, in UTF-16 code units, the store looks up.
const maxTokenLength = 8192

func tokenHash(token string) string { return sha256Hex([]byte(token)) }

// AddToken records a session token of the user by its SHA-256 hash, valid until expiresAt (milliseconds) or
// without end when nil; it needs a transaction. The token becomes a redacted value.
func (s *Store) AddToken(ctx context.Context, token, userID string, expiresAt *int64) error {
	s.RegisterSensitiveValue(token)
	_, err := s.write(ctx, "INSERT INTO tokens(hash,user_id,expires_at) VALUES($1,$2,$3)", tokenHash(token), userID, expiresAt)
	return err
}

// Authenticate returns the enabled user a token unexpired at now belongs to, or nil.
func (s *Store) Authenticate(ctx context.Context, token string, now int64) (json.RawMessage, error) {
	if token == "" || jsjson.DecodedLength(token) > maxTokenLength {
		return nil, nil
	}
	var users []string
	if err := s.rows(ctx, "SELECT user_id FROM tokens WHERE hash=$1 AND (expires_at IS NULL OR expires_at>$2)",
		[]any{tokenHash(token), now}, func(rows pgx.Rows) error {
			var user string
			err := rows.Scan(&user)
			users = append(users, user)
			return err
		}); err != nil {
		return nil, err
	}
	if len(users) == 0 {
		return nil, nil
	}
	user, err := s.Get(ctx, "users", users[0])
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
		_, err := s.write(ctx, "DELETE FROM tokens WHERE hash=$1", tokenHash(token))
		return err
	})
}

// TokenExists reports whether the token is recorded, expired or not.
func (s *Store) TokenExists(ctx context.Context, token string) (bool, error) {
	count := 0
	err := s.rows(ctx, "SELECT hash FROM tokens WHERE hash=$1", []any{tokenHash(token)}, func(pgx.Rows) error {
		count++
		return nil
	})
	return count == 1, err
}
