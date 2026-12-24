package watch

import (
	"reflect"
	"sort"
	"sync"
	"testing"
	"time"
)

// clock is a settable time source for a watch.
type clock struct{ ms int64 }

func (c *clock) now() time.Time { return time.UnixMilli(c.ms) }

func TestQuietTimeCountsFromLastOutputWhileWaitingAndFromNothingOnceEnded(t *testing.T) {
	c := &clock{}
	w := New(nil, c.now)
	if _, waiting := w.Quiet(); waiting {
		t.Fatal("a watch with no waiting process reports a quiet time")
	}
	var stops []time.Duration
	end := w.Begin(func(minimum time.Duration) { stops = append(stops, minimum) })
	c.ms = 4_000
	w.Output()
	c.ms = 9_000
	if quiet, waiting := w.Quiet(); !waiting || quiet != 5_000*time.Millisecond {
		t.Fatalf("quiet = %v, %v; want 5s, true", quiet, waiting)
	}
	// Quiet for less than the order's bound: the process keeps running.
	if w.Stall(6_000 * time.Millisecond) {
		t.Fatal("a process quiet for less than the order's bound was stopped")
	}
	if len(stops) != 0 {
		t.Fatalf("stop was called: %v", stops)
	}
	c.ms = 10_000
	if !w.Stall(6_000 * time.Millisecond) {
		t.Fatal("a process quiet for the order's bound was not stopped")
	}
	if !reflect.DeepEqual(stops, []time.Duration{6_000 * time.Millisecond}) {
		t.Fatalf("stop calls = %v; want [6s]", stops)
	}
	end()
	if _, waiting := w.Quiet(); waiting {
		t.Fatal("an ended wait still reports a quiet time")
	}
	if w.Stall(0) {
		t.Fatal("a stall stopped a process after its wait ended")
	}
}

func TestOnlyTheCurrentProcessEndsItsWait(t *testing.T) {
	c := &clock{}
	w := New(nil, c.now)
	first := w.Begin(func(time.Duration) {})
	c.ms = 1_000
	w.Begin(func(time.Duration) {})
	first()
	c.ms = 3_000
	if quiet, waiting := w.Quiet(); !waiting || quiet != 2_000*time.Millisecond {
		t.Fatalf("quiet = %v, %v; want 2s, true", quiet, waiting)
	}
}

func TestQuietTimeIsWholeMilliseconds(t *testing.T) {
	at := time.Unix(0, 0)
	w := New(nil, func() time.Time { return at })
	w.Begin(func(time.Duration) {})
	at = at.Add(1_999 * time.Microsecond)
	if quiet, _ := w.Quiet(); quiet != time.Millisecond {
		t.Fatalf("quiet = %v; want 1ms", quiet)
	}
}

// fakeTimers runs timer callbacks only when the test advances its time.
type fakeTimers struct {
	mu      sync.Mutex
	now     time.Duration
	pending []*fakeTimer
}

type fakeTimer struct {
	at      time.Duration
	f       func()
	stopped bool
}

func (t *fakeTimer) Stop() bool {
	stopped := !t.stopped
	t.stopped = true
	return stopped
}

func (f *fakeTimers) after(d time.Duration, fn func()) stopper {
	f.mu.Lock()
	defer f.mu.Unlock()
	timer := &fakeTimer{at: f.now + d, f: fn}
	f.pending = append(f.pending, timer)
	return timer
}

func (f *fakeTimers) advance(d time.Duration) {
	f.mu.Lock()
	target := f.now + d
	f.mu.Unlock()
	for {
		f.mu.Lock()
		sort.SliceStable(f.pending, func(i, j int) bool { return f.pending[i].at < f.pending[j].at })
		var next *fakeTimer
		for len(f.pending) > 0 {
			candidate := f.pending[0]
			if candidate.stopped {
				f.pending = f.pending[1:]
				continue
			}
			if candidate.at <= target {
				next = candidate
				f.pending = f.pending[1:]
				f.now = candidate.at
			}
			break
		}
		if next == nil {
			f.now = target
			f.mu.Unlock()
			return
		}
		next.stopped = true
		f.mu.Unlock()
		next.f()
	}
}

func TestReportsOutputToAMirrorAtMostOnceASecondWithTheLastOutputOfThatSecond(t *testing.T) {
	timers := &fakeTimers{}
	var sent []Event
	w := reported(func(event Event) { sent = append(sent, event) }, time.Second, timers.after)
	end := w.Begin(func(time.Duration) {})
	w.Output()
	w.Output()
	w.Output()
	if want := []Event{Waiting, Output}; !reflect.DeepEqual(sent, want) {
		t.Fatalf("sent = %v; want %v", sent, want)
	}
	timers.advance(time.Second)
	if want := []Event{Waiting, Output, Output}; !reflect.DeepEqual(sent, want) {
		t.Fatalf("sent = %v; want %v", sent, want)
	}
	timers.advance(time.Second)
	if len(sent) != 3 {
		t.Fatalf("sent = %v; want 3 events", sent)
	}
	// An end drops output still held back, so the mirror never sees output after the wait ended.
	w.Output()
	w.Output()
	end()
	timers.advance(2 * time.Second)
	if want := []Event{Waiting, Output, Output, Output, Idle}; !reflect.DeepEqual(sent, want) {
		t.Fatalf("sent = %v; want %v", sent, want)
	}
}

func TestReportedWatchSendsWithRealTimers(t *testing.T) {
	var mu sync.Mutex
	var sent []Event
	w := Reported(func(event Event) {
		mu.Lock()
		sent = append(sent, event)
		mu.Unlock()
	}, 20*time.Millisecond)
	end := w.Begin(func(time.Duration) {})
	w.Output()
	w.Output()
	deadline := time.Now().Add(2 * time.Second)
	for {
		mu.Lock()
		n := len(sent)
		mu.Unlock()
		if n == 3 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("held-back output was not sent: %v", sent)
		}
		time.Sleep(5 * time.Millisecond)
	}
	end()
	mu.Lock()
	defer mu.Unlock()
	if want := []Event{Waiting, Output, Output, Idle}; !reflect.DeepEqual(sent, want) {
		t.Fatalf("sent = %v; want %v", sent, want)
	}
}
