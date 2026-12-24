package gateway

import (
	"context"
	"errors"
	"io"
	"math/rand/v2"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// The gateway is the only layer that retries a model request: Codex is configured with no request or stream
// retries of its own, so retries never multiply. A request is tried again only while nothing of its answer
// has reached Codex, and only when the provider refused it transiently (throttling or a server error) or the
// transport failed before any answer. Forwarded requests set store to false, so a repeated request leaves no
// provider state behind.
//
// The budget is at most five attempts, and the waits between them end within one minute of the first
// attempt. Bedrock's tokens-per-minute quota refills within a minute, so a minute of backoff spans the window
// a throttled run is waiting for, while Codex, which hears nothing during the waits, stays far below the
// five-minute stall judgement. Each wait grows from one second (about 1, 2, 4 and 8 seconds), takes a random
// share of its upper half so concurrent runs refused together do not return together, and follows a
// provider's Retry-After when that is longer, never waiting more than twenty seconds at once.
const (
	retryAttempts = 5
	retryBudget   = time.Minute
	retryBase     = time.Second
	retryMaxWait  = 20 * time.Second
	// refusalDrainBytes bounds how much of a refused answer is read, to reuse its connection; it is never
	// kept or logged.
	refusalDrainBytes = 64 * 1024
)

// retryPolicy is how the gateway retries a transiently refused model request; tests replace its clock, wait
// and randomness.
type retryPolicy struct {
	now func() time.Time
	// wait pauses for d or until ctx ends, returning ctx's error then.
	wait func(ctx context.Context, d time.Duration) error
	// jitter is a random duration from 0 to d.
	jitter func(d time.Duration) time.Duration
}

var defaultRetry = retryPolicy{
	now:  time.Now,
	wait: sleep,
	jitter: func(d time.Duration) time.Duration {
		if d <= 0 {
			return 0
		}
		return rand.N(d + 1)
	},
}

// respond sends body through the backend, trying it again within the retry budget while the provider
// refuses it transiently. It returns the first answer that is not such a refusal, or the last refusal once
// the budget is spent; every refusal it does not return is drained and closed. Each attempt is a fresh
// backend call, so it is authenticated anew. A 2xx answer is returned at once and never retried.
func (g *Gateway) respond(ctx context.Context, body []byte) (*http.Response, error) {
	p := g.retry
	deadline := p.now().Add(retryBudget)
	for attempt := 1; ; attempt++ {
		upstream, err := g.backend.Respond(ctx, body)
		after, transient := refusedTransiently(upstream, err, p.now())
		if !transient || attempt >= retryAttempts || ctx.Err() != nil {
			return upstream, err
		}
		delay := p.delay(attempt, after)
		if p.now().Add(delay).After(deadline) {
			return upstream, err
		}
		discard(upstream)
		if err := p.wait(ctx, delay); err != nil {
			return nil, err
		}
	}
}

// delay is the wait after the attempt-th refusal: a jittered exponential backoff, or the provider's
// Retry-After when that is longer, at most retryMaxWait.
func (p retryPolicy) delay(attempt int, after time.Duration) time.Duration {
	nominal := retryMaxWait
	if shift := attempt - 1; shift < 30 && retryBase<<shift < retryMaxWait {
		nominal = retryBase << shift
	}
	delay := nominal/2 + p.jitter(nominal/2)
	return min(max(delay, after), retryMaxWait)
}

// refusedTransiently reports whether an attempt failed in a way worth trying again, and the wait the
// provider asked for. A transport failure before any answer is transient; an error that came with an answer
// (a refused redirect) or from outside the transport (credentials, signing, an ended request) is not. An
// answer is transient when it is throttled or a server error.
func refusedTransiently(upstream *http.Response, err error, now time.Time) (time.Duration, bool) {
	if err != nil {
		var transport *url.Error
		return 0, upstream == nil && errors.As(err, &transport)
	}
	switch upstream.StatusCode {
	case http.StatusTooManyRequests, http.StatusInternalServerError, http.StatusBadGateway,
		http.StatusServiceUnavailable, http.StatusGatewayTimeout:
		return retryAfter(upstream.Header.Get("Retry-After"), now), true
	}
	return 0, false
}

// retryAfter is the wait a Retry-After header asks for, in seconds or until an HTTP date; zero when it is
// absent, unreadable or past.
func retryAfter(value string, now time.Time) time.Duration {
	value = strings.TrimSpace(value)
	if value == "" {
		return 0
	}
	if seconds, err := strconv.ParseInt(value, 10, 64); err == nil {
		if seconds <= 0 {
			return 0
		}
		// Anything past a day is far beyond any wait the gateway makes.
		return time.Duration(min(seconds, 86_400)) * time.Second
	}
	if at, err := http.ParseTime(value); err == nil && at.After(now) {
		return at.Sub(now)
	}
	return 0
}

// discard drains a bounded part of a refused answer, never keeping it, and closes it.
func discard(upstream *http.Response) {
	if upstream == nil || upstream.Body == nil {
		return
	}
	_, _ = io.Copy(io.Discard, io.LimitReader(upstream.Body, refusalDrainBytes))
	_ = upstream.Body.Close()
}

// sleep waits for d, or until ctx ends.
func sleep(ctx context.Context, d time.Duration) error {
	timer := time.NewTimer(d)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}
