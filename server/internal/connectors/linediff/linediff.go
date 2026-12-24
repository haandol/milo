// Package linediff computes the unified patch of a file for providers that answer only blob identifiers.
package linediff

import (
	"strconv"
	"strings"
)

const (
	context  = 3
	maxCells = 4_000_000
)

// Patch is a file's unified patch with its added and deleted line counts.
type Patch struct {
	Additions int
	Deletions int
	Patch     string
}

func lines(text string) []string {
	if text == "" {
		return nil
	}
	parts := strings.Split(text, "\n")
	if parts[len(parts)-1] == "" {
		parts = parts[:len(parts)-1]
	}
	return parts
}

type op struct {
	kind    byte
	text    string
	oldLine int
	newLine int
}

// UnifiedPatch is the unified patch from `before` to `after` with three lines of context, over the longest
// common subsequence of their differing middle lines. It returns nil when that comparison exceeds the bounded
// work limit; callers then report the file as unknown.
func UnifiedPatch(before, after string) *Patch {
	a, b := lines(before), lines(after)
	start := 0
	for start < len(a) && start < len(b) && a[start] == b[start] {
		start++
	}
	endA, endB := len(a), len(b)
	for endA > start && endB > start && a[endA-1] == b[endB-1] {
		endA--
		endB--
	}
	n, m := endA-start, endB-start
	if (n+1)*(m+1) > maxCells {
		return nil
	}
	width := m + 1
	table := make([]uint32, (n+1)*width)
	for i := n - 1; i >= 0; i-- {
		for j := m - 1; j >= 0; j-- {
			if a[start+i] == b[start+j] {
				table[i*width+j] = table[(i+1)*width+j+1] + 1
			} else {
				table[i*width+j] = max(table[(i+1)*width+j], table[i*width+j+1])
			}
		}
	}
	ops := make([]op, 0, len(a)+m)
	for k := 0; k < start; k++ {
		ops = append(ops, op{' ', a[k], k, k})
	}
	i, j := 0, 0
	for i < n || j < m {
		switch {
		case i < n && j < m && a[start+i] == b[start+j]:
			ops = append(ops, op{' ', a[start+i], start + i, start + j})
			i++
			j++
		case i < n && (j == m || table[(i+1)*width+j] >= table[i*width+j+1]):
			ops = append(ops, op{'-', a[start+i], start + i, start + j})
			i++
		default:
			ops = append(ops, op{'+', b[start+j], start + i, start + j})
			j++
		}
	}
	for k := 0; k < len(a)-endA; k++ {
		ops = append(ops, op{' ', a[endA+k], endA + k, endB + k})
	}
	result := &Patch{}
	for _, o := range ops {
		switch o.kind {
		case '+':
			result.Additions++
		case '-':
			result.Deletions++
		}
	}
	var hunks []string
	index := 0
	for index < len(ops) {
		if ops[index].kind == ' ' {
			index++
			continue
		}
		first := max(0, index-context)
		last := index
		for probe := index; probe < len(ops); probe++ {
			if ops[probe].kind != ' ' {
				last = probe
			} else if probe-last > context*2 {
				break
			}
		}
		end := min(len(ops), last+context+1)
		slice := ops[first:end]
		oldCount, newCount := 0, 0
		oldStart, newStart := -1, -1
		for _, o := range slice {
			if o.kind != '+' {
				oldCount++
				if oldStart < 0 {
					oldStart = o.oldLine + 1
				}
			}
			if o.kind != '-' {
				newCount++
				if newStart < 0 {
					newStart = o.newLine + 1
				}
			}
		}
		if oldCount == 0 {
			oldStart = slice[0].oldLine
		}
		if newCount == 0 {
			newStart = slice[0].newLine
		}
		var hunk strings.Builder
		hunk.WriteString("@@ -" + strconv.Itoa(oldStart) + "," + strconv.Itoa(oldCount) + " +" +
			strconv.Itoa(newStart) + "," + strconv.Itoa(newCount) + " @@\n")
		for k, o := range slice {
			if k > 0 {
				hunk.WriteByte('\n')
			}
			hunk.WriteByte(o.kind)
			hunk.WriteString(o.text)
		}
		hunks = append(hunks, hunk.String())
		index = end
	}
	result.Patch = strings.Join(hunks, "\n")
	return result
}
