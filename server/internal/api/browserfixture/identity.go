package main

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"os"

	"github.com/haandol/milo/server/internal/api/auth"
)

// cognito is the Cognito sign-in a test gives the fixture (MILO_FIXTURE_COGNITO, JSON): its pool, browser
// client and public URL, the installation agent's client and subject, and the key set (JWKS) the pool signs
// tokens with, which the fixture answers itself instead of the pool. Without it the fixture signs in with local
// tokens.
type cognito struct {
	Issuer        string          `json:"issuer"`
	ClientID      string          `json:"clientId"`
	Domain        string          `json:"domain"`
	PublicURL     string          `json:"publicUrl"`
	AgentClientID string          `json:"agentClientId"`
	AgentSubject  string          `json:"agentSubject"`
	Keys          json.RawMessage `json:"jwks"`
}

// keySet answers the pool's key set request and refuses every other identity provider request.
type keySet struct {
	url  string
	keys []byte
}

func (k keySet) RoundTrip(r *http.Request) (*http.Response, error) {
	if r.URL.String() != k.url {
		return &http.Response{StatusCode: http.StatusNotFound, Body: io.NopCloser(bytes.NewReader(nil)), Header: http.Header{}, Request: r}, nil
	}
	header := http.Header{}
	header.Set("Content-Type", "application/json")
	return &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(bytes.NewReader(k.keys)), Header: header, Request: r}, nil
}

// identity is the Cognito sign-in the environment names, nil without one.
func (f *fixture) identity() (*auth.Identity, error) {
	configured := os.Getenv("MILO_FIXTURE_COGNITO")
	if configured == "" {
		return nil, nil
	}
	var settings cognito
	if err := json.Unmarshal([]byte(configured), &settings); err != nil {
		return nil, err
	}
	return auth.New(auth.Options{
		Issuer: settings.Issuer, ClientID: settings.ClientID, Domain: settings.Domain, PublicURL: settings.PublicURL,
		OperatorSubjects: []string{}, Agent: &auth.Agent{ClientID: settings.AgentClientID, Subject: settings.AgentSubject},
		Store: f.guards, Now: f.now, Transport: keySet{url: settings.Issuer + "/.well-known/jwks.json", keys: settings.Keys},
	})
}
