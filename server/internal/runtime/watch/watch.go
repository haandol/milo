// Package watch reports how long the model process that runs now has written nothing, for the conductor step
// to judge a stall by.
//
// A watched process is a turn in progress or a one-shot model invocation; between turns, while checks run, no
// process waits. The runtime never times a stall itself: the conductor step that follows the work reads the
// quiet time and, once it reaches the run's stall time, orders the process stopped as stalled. The order stops
// only a process that stayed quiet at least as long, so output written just before it arrived keeps the
// process running.
package watch

import (
	"sync"
	"time"
)

// Event is what a watched model process did.
type Event string

const (
	// Waiting means a model process began waiting for output.
	Waiting Event = "waiting"
	// Output means the waiting process wrote something.
	Output Event = "output"
	// Idle means the process stopped waiting: its turn completed or it ended.
	Idle Event = "idle"
)

type entry struct {
	stop func(minimum time.Duration)
}

// Watch holds the quiet time of the model process that waits now. It is safe for concurrent use.
type Watch struct {
	mu         sync.Mutex
	quietSince time.Time
	current    *entry
	report     func(Event)
	now        func() time.Time
}

// New returns a watch that passes each event to report as it happens, for a watch that mirrors this one in
// another process; report may be nil and must not call back into the watch. now is the time source; nil
// means time.Now, whose monotonic reading the quiet time is measured with.
func New(report func(Event), now func() time.Time) *Watch {
	if now == nil {
		now = time.Now
	}
	return &Watch{report: report, now: now}
}

func (w *Watch) emit(event Event) {
	if w.report != nil {
		w.report(event)
	}
}

// Begin records that a model process began waiting for output; stop ends it as stalled with the order's
// minimum quiet time, and may be called again until it has. The returned function ends the wait — the turn
// completed, the process ended — and does nothing once a later wait began or the wait already ended.
func (w *Watch) Begin(stop func(minimum time.Duration)) (end func()) {
	e := &entry{stop: stop}
	w.mu.Lock()
	w.current = e
	w.quietSince = w.now()
	w.emit(Waiting)
	w.mu.Unlock()
	return func() {
		w.mu.Lock()
		defer w.mu.Unlock()
		if w.current != e {
			return
		}
		w.current = nil
		w.emit(Idle)
	}
}

// Output records that the waiting process wrote something; it does nothing while no process waits.
func (w *Watch) Output() {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.current == nil {
		return
	}
	w.quietSince = w.now()
	w.emit(Output)
}

func (w *Watch) quiet() (time.Duration, bool) {
	if w.current == nil {
		return 0, false
	}
	return max(0, w.now().Sub(w.quietSince).Truncate(time.Millisecond)), true
}

// Quiet reports how long the waiting process has written nothing, in whole milliseconds, and false while no
// process waits.
func (w *Watch) Quiet() (time.Duration, bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.quiet()
}

// Stall stops the waiting process as stalled if it wrote nothing for at least minimum, and reports whether
// it did. The process's stop runs outside the watch's lock, so it may end the wait.
func (w *Watch) Stall(minimum time.Duration) bool {
	w.mu.Lock()
	quiet, waiting := w.quiet()
	current := w.current
	w.mu.Unlock()
	if !waiting || quiet < minimum {
		return false
	}
	current.stop(minimum)
	return true
}

// stopper is a timer that can be stopped before it fires.
type stopper interface{ Stop() bool }

func afterFunc(d time.Duration, f func()) stopper { return time.AfterFunc(d, f) }

// Reported returns the watch of a child process that a parent mirrors: events go to send as they happen, but
// output at most once per interval and the last output of each interval always, so the parent's quiet time
// trails the child's by under an interval and never runs ahead of it. An interval of zero or less means one
// second.
func Reported(send func(Event), interval time.Duration) *Watch {
	if interval <= 0 {
		interval = time.Second
	}
	return reported(send, interval, afterFunc)
}

func reported(send func(Event), interval time.Duration, after func(time.Duration, func()) stopper) *Watch {
	var (
		mu      sync.Mutex
		timer   stopper
		pending bool
		// generation tells a timer that fired after it was replaced or stopped to do nothing.
		generation int
	)
	var schedule func()
	schedule = func() {
		generation++
		mine := generation
		timer = after(interval, func() {
			mu.Lock()
			defer mu.Unlock()
			if mine != generation {
				return
			}
			timer = nil
			if !pending {
				return
			}
			pending = false
			send(Output)
			schedule()
		})
	}
	return New(func(event Event) {
		mu.Lock()
		defer mu.Unlock()
		switch {
		case event != Output:
			if timer != nil {
				timer.Stop()
			}
			timer = nil
			generation++
			pending = false
			send(event)
		case timer != nil:
			pending = true
		default:
			send(Output)
			schedule()
		}
	}, nil)
}
