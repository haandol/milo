package control

import (
	"context"
	"runtime"
	"runtime/pprof"
	"strings"
	"sync"
	"testing"
	"time"
)

// ownGoroutines labels the calling goroutine, and so every goroutine started from it, as the test's own, so that a
// test that judges what its services are doing by their stacks (testStacks) sees no other test's.
func ownGoroutines(t *testing.T) {
	pprof.SetGoroutineLabels(pprof.WithLabels(context.Background(), pprof.Labels("test", t.Name())))
}

// testStacks are the stacks of the goroutines of the calling goroutine's test, its own included.
func testStacks() []string {
	own := stackLabels(stackText(false))
	if own == "" {
		panic("a goroutine of no test's world judges the goroutines of its test")
	}
	var stacks []string
	for stack := range strings.SplitSeq(everyStack(), "\n\n") {
		if stackLabels(stack) == own {
			stacks = append(stacks, stack)
		}
	}
	return stacks
}

// stackReaders are the callers that wait for the next reading of every stack, and whether one is under way.
var stackReaders struct {
	sync.Mutex
	waiting []chan string
	reading bool
}

// everyStack are the stacks of every goroutine of the process, read after the call began. A reading stops every
// goroutine, so the tests that judge at the same time share one, and the readings leave the tests time to go on.
func everyStack() string {
	answer := make(chan string, 1)
	stackReaders.Lock()
	stackReaders.waiting = append(stackReaders.waiting, answer)
	reading := stackReaders.reading
	stackReaders.reading = true
	stackReaders.Unlock()
	if !reading {
		go readStacks()
	}
	return <-answer
}

// readStacks answers the waiting readers until none waits. It is no goroutine of the test that started it.
func readStacks() {
	pprof.SetGoroutineLabels(context.Background())
	for {
		stackReaders.Lock()
		waiting := stackReaders.waiting
		stackReaders.waiting = nil
		stackReaders.reading = len(waiting) > 0
		stackReaders.Unlock()
		if len(waiting) == 0 {
			return
		}
		stacks := stackText(true)
		for _, answer := range waiting {
			answer <- stacks
		}
		time.Sleep(time.Millisecond)
	}
}

// stackText is the stack of the calling goroutine, or of every goroutine of the process.
func stackText(all bool) string {
	for size := 1 << 16; ; size *= 2 {
		buffer := make([]byte, size)
		if n := runtime.Stack(buffer, all); n < size {
			return string(buffer[:n])
		}
	}
}

// stackLabels are the labels in a stack's header, "goroutine 7 [running] {test: TestName}:", empty without any.
func stackLabels(stack string) string {
	header, _, _ := strings.Cut(stack, "\n")
	_, labels, _ := strings.Cut(header, "] ")
	return strings.TrimSuffix(labels, ":")
}

func TestATestSeesOnlyItsOwnGoroutines(t *testing.T) {
	t.Parallel()
	block := make(chan struct{})
	defer close(block)
	started := make(chan struct{})
	for _, name := range []string{"this", "another"} {
		t.Run(name, func(t *testing.T) {
			ownGoroutines(t)
			// A goroutine started by a goroutine of the test is the test's too.
			go func() {
				go func() {
					started <- struct{}{}
					<-block
				}()
			}()
			<-started
			waiting := 0
			for _, stack := range testStacks() {
				if strings.Contains(stack, "TestATestSeesOnlyItsOwnGoroutines.func1.1.1") {
					waiting++
				}
			}
			if waiting != 1 {
				t.Fatalf("the test sees %d goroutines that wait, want its own one", waiting)
			}
		})
	}
}
