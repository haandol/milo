package profiledomain

import (
	"github.com/haandol/milo/server/internal/jsjson"
	"math"
)

// dateParse is Date.parse as V8 reads a text: the ES date-time format first, then V8's legacy forms
// ("Nov 20 2026", "2026/11/20 10:00 GMT+0900", ...). A time without a zone is local time, which is UTC here.

const dpNone = math.MinInt32

type dateTokenKind int

const (
	dtEnd dateTokenKind = iota
	dtNumber
	dtSymbol
	dtWhiteSpace
	dtKeyword
	dtUnknown
	dtInvalid
)

type keywordType int

const (
	kwInvalid keywordType = iota
	kwMonth
	kwZone
	kwTimeSeparator
	kwAmPm
)

type dateToken struct {
	kind    dateTokenKind
	number  int
	length  int
	symbol  uint16
	keyword keywordType
	value   int
}

func (t dateToken) isNumber() bool                   { return t.kind == dtNumber }
func (t dateToken) isFixedNumber(n int) bool         { return t.kind == dtNumber && t.length == n }
func (t dateToken) isSymbol(c uint16) bool           { return t.kind == dtSymbol && t.symbol == c }
func (t dateToken) isSign() bool                     { return t.isSymbol('+') || t.isSymbol('-') }
func (t dateToken) isKeywordType(k keywordType) bool { return t.kind == dtKeyword && t.keyword == k }
func (t dateToken) isKeywordZ() bool {
	return t.kind == dtKeyword && t.keyword == kwZone && t.length == 1 && t.value == 0
}
func (t dateToken) sign() int {
	if t.symbol == '-' {
		return -1
	}
	return 1
}

var dateKeywords = []struct {
	prefix [3]uint16
	kind   keywordType
	value  int
}{
	{[3]uint16{'j', 'a', 'n'}, kwMonth, 1}, {[3]uint16{'f', 'e', 'b'}, kwMonth, 2},
	{[3]uint16{'m', 'a', 'r'}, kwMonth, 3}, {[3]uint16{'a', 'p', 'r'}, kwMonth, 4},
	{[3]uint16{'m', 'a', 'y'}, kwMonth, 5}, {[3]uint16{'j', 'u', 'n'}, kwMonth, 6},
	{[3]uint16{'j', 'u', 'l'}, kwMonth, 7}, {[3]uint16{'a', 'u', 'g'}, kwMonth, 8},
	{[3]uint16{'s', 'e', 'p'}, kwMonth, 9}, {[3]uint16{'o', 'c', 't'}, kwMonth, 10},
	{[3]uint16{'n', 'o', 'v'}, kwMonth, 11}, {[3]uint16{'d', 'e', 'c'}, kwMonth, 12},
	{[3]uint16{'a', 'm', 0}, kwAmPm, 0}, {[3]uint16{'p', 'm', 0}, kwAmPm, 12},
	{[3]uint16{'u', 't', 0}, kwZone, 0}, {[3]uint16{'u', 't', 'c'}, kwZone, 0},
	{[3]uint16{'z', 0, 0}, kwZone, 0}, {[3]uint16{'g', 'm', 't'}, kwZone, 0},
	{[3]uint16{'c', 'd', 't'}, kwZone, -5}, {[3]uint16{'c', 's', 't'}, kwZone, -6},
	{[3]uint16{'e', 'd', 't'}, kwZone, -4}, {[3]uint16{'e', 's', 't'}, kwZone, -5},
	{[3]uint16{'m', 'd', 't'}, kwZone, -6}, {[3]uint16{'m', 's', 't'}, kwZone, -7},
	{[3]uint16{'p', 'd', 't'}, kwZone, -7}, {[3]uint16{'p', 's', 't'}, kwZone, -8},
	{[3]uint16{'t', 0, 0}, kwTimeSeparator, 0},
}

type dateScanner struct {
	u    []uint16
	pos  int
	next dateToken
}

func (s *dateScanner) ch() int {
	if s.pos < len(s.u) {
		return int(s.u[s.pos])
	}
	return 0
}

func (s *dateScanner) scan() dateToken {
	if s.pos >= len(s.u) {
		return dateToken{kind: dtEnd}
	}
	c := s.ch()
	start := s.pos
	switch {
	case c >= '0' && c <= '9':
		n, i := 0, 0
		for s.ch() == '0' {
			s.pos++
		}
		for s.ch() >= '0' && s.ch() <= '9' {
			if i < 9 {
				n = n*10 + s.ch() - '0'
			}
			i++
			s.pos++
		}
		return dateToken{kind: dtNumber, number: n, length: s.pos - start}
	case c == ':' || c == '-' || c == '+' || c == '.' || c == ')':
		s.pos++
		return dateToken{kind: dtSymbol, symbol: uint16(c)}
	case c >= 'A' && !jsjson.IsSpace(rune(c)):
		var prefix [3]uint16
		n := 0
		for s.pos < len(s.u) && s.ch() >= 'A' && !jsjson.IsSpace(rune(s.ch())) {
			if n < 3 {
				prefix[n] = uint16(s.ch() | 0x20)
			}
			n++
			s.pos++
		}
		for _, k := range dateKeywords {
			if k.prefix == prefix && (n <= 3 || k.kind == kwMonth) {
				return dateToken{kind: dtKeyword, keyword: k.kind, value: k.value, length: n}
			}
		}
		return dateToken{kind: dtKeyword, keyword: kwInvalid, length: n}
	case jsjson.IsSpace(rune(c)):
		for s.pos < len(s.u) && jsjson.IsSpace(rune(s.ch())) {
			s.pos++
		}
		return dateToken{kind: dtWhiteSpace, length: s.pos - start}
	case c == '(':
		balance := 0
		for {
			switch s.ch() {
			case ')':
				balance--
			case '(':
				balance++
			}
			s.pos++
			if !(balance > 0 && s.pos < len(s.u)) {
				break
			}
		}
		return dateToken{kind: dtUnknown}
	}
	s.pos++
	return dateToken{kind: dtUnknown}
}

func newDateScanner(u []uint16) *dateScanner {
	s := &dateScanner{u: u}
	s.next = s.scan()
	return s
}

func (s *dateScanner) Next() dateToken {
	t := s.next
	s.next = s.scan()
	return t
}

func (s *dateScanner) Peek() dateToken { return s.next }

func (s *dateScanner) skipSymbol(c uint16) bool {
	if s.next.isSymbol(c) {
		s.Next()
		return true
	}
	return false
}

func between(x, lo, hi int) bool { return x >= lo && x <= hi }

type dayComposer struct {
	comp       [3]int
	index      int
	namedMonth int
	iso        bool
}

func (d *dayComposer) add(n int) bool {
	if d.index < 3 {
		d.comp[d.index] = n
		d.index++
		return true
	}
	return false
}

func (d *dayComposer) write(out *[8]float64) bool {
	if d.index < 1 {
		return false
	}
	for d.index < 3 {
		d.comp[d.index] = 1
		d.index++
	}
	year, month, day := 0, dpNone, dpNone
	if d.namedMonth == dpNone {
		if d.iso || !between(d.comp[0], 1, 31) {
			year, month, day = d.comp[0], d.comp[1], d.comp[2]
		} else {
			month, day, year = d.comp[0], d.comp[1], d.comp[2]
		}
	} else {
		month = d.namedMonth
		if !between(d.comp[0], 1, 31) {
			year, day = d.comp[0], d.comp[1]
		} else {
			day, year = d.comp[0], d.comp[1]
		}
	}
	if !d.iso {
		if between(year, 0, 49) {
			year += 2000
		} else if between(year, 50, 99) {
			year += 1900
		}
	}
	if !between(month, 1, 12) || !between(day, 1, 31) || year > 1<<30-1 || year < -(1<<30) {
		return false
	}
	out[0], out[1], out[2] = float64(year), float64(month-1), float64(day)
	return true
}

type timeComposer struct {
	comp       [4]int
	index      int
	hourOffset int
}

func (t *timeComposer) empty() bool { return t.index == 0 }

func (t *timeComposer) add(n int) bool {
	if t.index < 4 {
		t.comp[t.index] = n
		t.index++
		return true
	}
	return false
}

func (t *timeComposer) addFinal(n int) bool {
	if !t.add(n) {
		return false
	}
	for t.index < 4 {
		t.comp[t.index] = 0
		t.index++
	}
	return true
}

func (t *timeComposer) expecting(n int) bool {
	return (t.index == 1 && between(n, 0, 59)) || (t.index == 2 && between(n, 0, 59)) ||
		(t.index == 3 && between(n, 0, 999))
}

func (t *timeComposer) write(out *[8]float64) bool {
	for t.index < 4 {
		t.comp[t.index] = 0
		t.index++
	}
	hour, minute, second, ms := t.comp[0], t.comp[1], t.comp[2], t.comp[3]
	if t.hourOffset != dpNone {
		if !between(hour, 0, 12) {
			return false
		}
		hour %= 12
		hour += t.hourOffset
	}
	if !between(hour, 0, 23) || !between(minute, 0, 59) || !between(second, 0, 59) || !between(ms, 0, 999) {
		if hour != 24 || minute != 0 || second != 0 || ms != 0 {
			return false
		}
	}
	out[3], out[4], out[5], out[6] = float64(hour), float64(minute), float64(second), float64(ms)
	return true
}

type zoneComposer struct{ sign, hour, minute int }

func (z *zoneComposer) set(offsetHours int) {
	z.sign = 1
	if offsetHours < 0 {
		z.sign = -1
	}
	z.hour = offsetHours * z.sign
	z.minute = 0
}

func (z *zoneComposer) setSign(sign int) {
	z.sign = 1
	if sign < 0 {
		z.sign = -1
	}
}

func (z *zoneComposer) expecting(n int) bool {
	return z.hour != dpNone && z.minute == dpNone && between(n, 0, 59)
}

func (z *zoneComposer) isUTC() bool { return z.hour == 0 && z.minute == 0 }

func (z *zoneComposer) empty() bool { return z.hour == dpNone }

func (z *zoneComposer) write(out *[8]float64) bool {
	if z.sign != dpNone {
		if z.hour == dpNone {
			z.hour = 0
		}
		if z.minute == dpNone {
			z.minute = 0
		}
		total := uint64(uint32(z.hour))*3600 + uint64(uint32(z.minute))*60
		if total > 1<<30-1 {
			return false
		}
		seconds := float64(total)
		if z.sign < 0 {
			seconds = -seconds
		}
		out[7] = seconds
	} else {
		out[7] = math.NaN()
	}
	return true
}

func readMilliseconds(t dateToken) int {
	number, length := t.number, t.length
	if length < 3 {
		if length == 1 {
			number *= 100
		} else if length == 2 {
			number *= 10
		}
	} else if length > 3 {
		if length > 9 {
			length = 9
		}
		factor := 1
		for {
			factor *= 10
			length--
			if length <= 3 {
				break
			}
		}
		number /= factor
	}
	return number
}

func parseES5(s *dateScanner, day *dayComposer, tm *timeComposer, tz *zoneComposer) dateToken {
	invalid := dateToken{kind: dtInvalid}
	if s.Peek().isSign() {
		signToken := s.Next()
		if !s.Peek().isFixedNumber(6) {
			return signToken
		}
		sign := signToken.sign()
		year := s.Next().number
		if sign < 0 && year == 0 {
			return signToken
		}
		day.add(sign * year)
	} else if s.Peek().isFixedNumber(4) {
		day.add(s.Next().number)
	} else {
		return s.Next()
	}
	if s.skipSymbol('-') {
		if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 1, 12) {
			return s.Next()
		}
		day.add(s.Next().number)
		if s.skipSymbol('-') {
			if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 1, 31) {
				return s.Next()
			}
			day.add(s.Next().number)
		}
	}
	if !s.Peek().isKeywordType(kwTimeSeparator) {
		if s.Peek().kind != dtEnd {
			return s.Next()
		}
	} else {
		s.Next()
		if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 0, 24) {
			return invalid
		}
		hourIs24 := s.Peek().number == 24
		tm.add(s.Next().number)
		if !s.skipSymbol(':') {
			return invalid
		}
		if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 0, 59) || (hourIs24 && s.Peek().number > 0) {
			return invalid
		}
		tm.add(s.Next().number)
		if s.skipSymbol(':') {
			if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 0, 59) || (hourIs24 && s.Peek().number > 0) {
				return invalid
			}
			tm.add(s.Next().number)
			if s.skipSymbol('.') {
				if !s.Peek().isNumber() || (hourIs24 && s.Peek().number > 0) {
					return invalid
				}
				tm.add(readMilliseconds(s.Next()))
			}
		}
		if s.Peek().isKeywordZ() {
			s.Next()
			tz.set(0)
		} else if s.Peek().isSign() {
			tz.setSign(s.Next().sign())
			if s.Peek().isFixedNumber(4) {
				hourmin := s.Next().number
				hour, minute := hourmin/100, hourmin%100
				if !between(hour, 0, 23) || !between(minute, 0, 59) {
					return invalid
				}
				tz.hour, tz.minute = hour, minute
			} else {
				if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 0, 23) {
					return invalid
				}
				tz.hour = s.Next().number
				if !s.skipSymbol(':') {
					return invalid
				}
				if !s.Peek().isFixedNumber(2) || !between(s.Peek().number, 0, 59) {
					return invalid
				}
				tz.minute = s.Next().number
			}
		}
		if s.Peek().kind != dtEnd {
			return invalid
		}
	}
	if tz.empty() && tm.empty() {
		tz.set(0)
	}
	day.iso = true
	return dateToken{kind: dtEnd}
}

func dateParse(text string) float64 {
	s := newDateScanner(u16(text))
	day := &dayComposer{namedMonth: dpNone}
	tm := &timeComposer{hourOffset: dpNone}
	tz := &zoneComposer{sign: dpNone, hour: dpNone, minute: dpNone}
	token := parseES5(s, day, tm, tz)
	if token.kind == dtInvalid {
		return math.NaN()
	}
	hasNumber := day.index > 0
	for ; token.kind != dtEnd; token = s.Next() {
		switch {
		case token.isNumber():
			hasNumber = true
			n := token.number
			if s.skipSymbol(':') {
				if s.skipSymbol(':') {
					if !tm.empty() {
						return math.NaN()
					}
					tm.add(n)
					tm.add(0)
				} else {
					if !tm.add(n) {
						return math.NaN()
					}
					if s.Peek().isSymbol('.') {
						s.Next()
					}
				}
			} else if s.skipSymbol('.') && tm.expecting(n) {
				tm.add(n)
				if !s.Peek().isNumber() {
					return math.NaN()
				}
				ms := readMilliseconds(s.Next())
				if ms < 0 {
					return math.NaN()
				}
				tm.addFinal(ms)
			} else if tz.expecting(n) {
				tz.minute = n
			} else if tm.expecting(n) {
				tm.addFinal(n)
				peek := s.Peek()
				if peek.kind != dtEnd && peek.kind != dtWhiteSpace && !peek.isKeywordZ() && !peek.isSign() {
					return math.NaN()
				}
			} else {
				if !day.add(n) {
					return math.NaN()
				}
				s.skipSymbol('-')
			}
		case token.kind == dtKeyword:
			if token.keyword == kwAmPm && !tm.empty() {
				tm.hourOffset = token.value
			} else if token.keyword == kwMonth {
				day.namedMonth = token.value
				s.skipSymbol('-')
			} else if token.keyword == kwZone && hasNumber {
				tz.set(token.value)
			} else {
				if hasNumber {
					return math.NaN()
				}
				if s.Peek().isNumber() {
					return math.NaN()
				}
			}
		case token.isSign() && (tz.isUTC() || !tm.empty()):
			tz.setSign(token.sign())
			n, length := 0, 0
			if s.Peek().isNumber() {
				next := s.Next()
				length, n = next.length, next.number
			}
			hasNumber = true
			switch {
			case s.Peek().isSymbol(':'):
				tz.hour, tz.minute = n, dpNone
			case length == 1 || length == 2:
				tz.hour, tz.minute = n, 0
			case length == 3 || length == 4:
				tz.hour, tz.minute = n/100, n%100
			default:
				return math.NaN()
			}
		case (token.isSign() || token.isSymbol(')')) && hasNumber:
			return math.NaN()
		}
	}
	var out [8]float64
	if !day.write(&out) || !tm.write(&out) || !tz.write(&out) {
		return math.NaN()
	}
	date := makeDay(out[0], out[1], out[2])*86400000 + out[3]*3600000 + out[4]*60000 + out[5]*1000 + out[6]
	if math.IsNaN(out[7]) {
		if date < -maxTimeMs-864000000 || date > maxTimeMs+864000000 {
			return math.NaN()
		}
	} else {
		date -= out[7] * 1000
		if date < -maxTimeMs || date > maxTimeMs {
			return math.NaN()
		}
	}
	return timeClip(date)
}
