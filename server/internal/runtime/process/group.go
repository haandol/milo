package process

import (
	"context"
	"errors"
	"os"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// GroupExists reports whether any process of the group led by pid remains; a group it may not signal still
// exists.
func GroupExists(pid int) bool {
	return !errors.Is(syscall.Kill(-pid, 0), syscall.ESRCH)
}

// TerminateGroup kills the group led by pid and waits, at most timeout and never past TerminationGrace or the
// context, until none of its processes remains. A missing process leader alone is not proof that its
// descendants stopped. It reports whether the group is confirmed gone.
func TerminateGroup(ctx context.Context, pid int, timeout time.Duration) bool {
	deadline := time.Now().Add(min(timeout, TerminationGrace))
	if err := syscall.Kill(-pid, syscall.SIGKILL); err != nil {
		return errors.Is(err, syscall.ESRCH)
	}
	for GroupExists(pid) && time.Now().Before(deadline) {
		select {
		case <-ctx.Done():
			return !GroupExists(pid)
		case <-time.After(20 * time.Millisecond):
		}
	}
	return !GroupExists(pid)
}

type processEntry struct {
	parent int
	state  string
}

// processTable reads the parent and run state of every visible process; a process that ends meanwhile is
// skipped.
func processTable() map[int]processEntry {
	table := map[int]processEntry{}
	entries, err := os.ReadDir("/proc")
	if err != nil {
		return table
	}
	for _, entry := range entries {
		pid, err := strconv.Atoi(entry.Name())
		if err != nil || pid < 0 || strconv.Itoa(pid) != entry.Name() {
			continue
		}
		stat, err := os.ReadFile("/proc/" + entry.Name() + "/stat")
		if err != nil {
			continue
		}
		// The command name is parenthesized and may itself contain spaces or parentheses.
		text := string(stat)
		end := strings.LastIndex(text, ")")
		if end < 0 || end+2 > len(text) {
			continue
		}
		fields := strings.Split(text[end+2:], " ")
		if len(fields) < 2 {
			continue
		}
		parent, _ := strconv.Atoi(fields[1])
		table[pid] = processEntry{parent: parent, state: fields[0]}
	}
	return table
}

// processTree is root and every descendant of it in the table.
func processTree(table map[int]processEntry, root int) []int {
	children := map[int][]int{}
	for pid, entry := range table {
		children[entry.parent] = append(children[entry.parent], pid)
	}
	found := map[int]bool{}
	var tree []int
	pending := []int{root}
	for len(pending) > 0 {
		pid := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if _, ok := table[pid]; !ok || found[pid] {
			continue
		}
		found[pid] = true
		tree = append(tree, pid)
		pending = append(pending, children[pid]...)
	}
	return tree
}

// DefaultPausePasses is how many passes PauseTree makes before it gives up on a tree that keeps running.
const DefaultPausePasses = 200

// PauseTree stops every process of the tree rooted at root, so nothing it started can touch the workspace
// while trusted checks run. A sandbox launcher owns its whole PID namespace through that tree, and orphans
// are reparented to the namespace's own init inside it. Stopped processes cannot fork, so repeated passes
// converge; it reports false when the tree did not settle within passes (DefaultPausePasses when zero or
// less), the context ended, or the root is gone.
func PauseTree(ctx context.Context, root int, passes int) bool {
	if passes <= 0 {
		passes = DefaultPausePasses
	}
	for pass := 1; ; pass++ {
		table := processTable()
		if _, ok := table[root]; !ok {
			return false
		}
		running := false
		for _, pid := range processTree(table, root) {
			switch table[pid].state {
			case "T", "t", "Z", "X":
				continue
			}
			running = true
			// A process that ended meanwhile needs no stop.
			_ = syscall.Kill(pid, syscall.SIGSTOP)
		}
		if !running {
			return true
		}
		if pass >= passes {
			return false
		}
		select {
		case <-ctx.Done():
			return false
		case <-time.After(10 * time.Millisecond):
		}
	}
}

// ResumeTree continues every process of the tree that PauseTree stopped.
func ResumeTree(root int) {
	for _, pid := range processTree(processTable(), root) {
		// A process that ended meanwhile needs no continuing.
		_ = syscall.Kill(pid, syscall.SIGCONT)
	}
}
