package profiledomain

// timSort sorts a stably as V8's Array#sort does. An array of fewer than 8 elements is one binary insertion
// sort; a longer one is split into natural runs (a descending run reversed), each extended by binary insertion
// sort to the minimum run length, then merged. Below 64 elements this is exactly V8's order, so even an
// inconsistent comparison orders it the same; longer arrays merge stably without V8's galloping, which orders
// them the same whenever the comparison is consistent.
func timSort(a []int, compare func(x, y int) int) {
	n := len(a)
	if n < 2 {
		return
	}
	if n < 8 {
		binaryInsertionSort(a, 0, 0, n, compare)
		return
	}
	minRun := minRunLength(n)
	type run struct{ start, length int }
	var runs []run
	low, remaining := 0, n
	for remaining != 0 {
		length := countAndMakeRun(a, low, low+remaining, compare)
		if length < minRun {
			forced := min(minRun, remaining)
			binaryInsertionSort(a, low, low+length, low+forced, compare)
			length = forced
		}
		runs = append(runs, run{low, length})
		low += length
		remaining -= length
	}
	for len(runs) > 1 {
		var merged []run
		for i := 0; i+1 < len(runs); i += 2 {
			left, right := runs[i], runs[i+1]
			mergeRuns(a, left.start, left.length, right.length, compare)
			merged = append(merged, run{left.start, left.length + right.length})
		}
		if len(runs)%2 == 1 {
			merged = append(merged, runs[len(runs)-1])
		}
		runs = merged
	}
}

func minRunLength(n int) int {
	r := 0
	for n >= 64 {
		r |= n & 1
		n >>= 1
	}
	return n + r
}

func countAndMakeRun(a []int, lowArg, high int, compare func(x, y int) int) int {
	low := lowArg + 1
	if low == high {
		return 1
	}
	length := 2
	descending := compare(a[low], a[low-1]) < 0
	previous := a[low]
	for idx := low + 1; idx < high; idx++ {
		current := a[idx]
		order := compare(current, previous)
		if descending {
			if order >= 0 {
				break
			}
		} else if order < 0 {
			break
		}
		previous = current
		length++
	}
	if descending {
		for i, j := lowArg, lowArg+length-1; i < j; i, j = i+1, j-1 {
			a[i], a[j] = a[j], a[i]
		}
	}
	return length
}

func binaryInsertionSort(a []int, low, startArg, high int, compare func(x, y int) int) {
	start := startArg
	if low == startArg {
		start++
	}
	for ; start < high; start++ {
		left, right := low, start
		pivot := a[start]
		for left < right {
			mid := left + ((right - left) >> 1)
			if compare(pivot, a[mid]) < 0 {
				right = mid
			} else {
				left = mid + 1
			}
		}
		for p := start; p > left; p-- {
			a[p] = a[p-1]
		}
		a[left] = pivot
	}
}

func mergeRuns(a []int, start, leftLength, rightLength int, compare func(x, y int) int) {
	left := append([]int(nil), a[start:start+leftLength]...)
	right := a[start+leftLength : start+leftLength+rightLength]
	right = append([]int(nil), right...)
	i, j, k := 0, 0, start
	for i < len(left) && j < len(right) {
		if compare(right[j], left[i]) < 0 {
			a[k] = right[j]
			j++
		} else {
			a[k] = left[i]
			i++
		}
		k++
	}
	for ; i < len(left); i, k = i+1, k+1 {
		a[k] = left[i]
	}
	for ; j < len(right); j, k = j+1, k+1 {
		a[k] = right[j]
	}
}
