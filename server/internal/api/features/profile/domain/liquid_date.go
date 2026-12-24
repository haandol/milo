package profiledomain

import (
	"math"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/tz"
)

// The date filters, as the TypeScript engine computes them on a server whose time zone is UTC and whose locale
// is en-US (the Lambda runtime's).

const maxTimeMs = 8.64e15

func timeClip(t float64) float64 {
	if math.IsNaN(t) || math.Abs(t) > maxTimeMs {
		return math.NaN()
	}
	return math.Trunc(t) + 0
}

// daysFromCivil counts days from 1970-01-01 to a proleptic Gregorian date (month 1 to 12).
func daysFromCivil(y, m, d float64) float64 {
	if m <= 2 {
		y--
	}
	era := math.Floor(y / 400)
	yoe := y - era*400
	mp := math.Mod(m+9, 12)
	doy := math.Floor((153*mp+2)/5) + d - 1
	doe := yoe*365 + math.Floor(yoe/4) - math.Floor(yoe/100) + doy
	return era*146097 + doe - 719468
}

func civilFromDays(z float64) (y, m, d float64) {
	z += 719468
	era := math.Floor(z / 146097)
	doe := z - era*146097
	yoe := math.Floor((doe - math.Floor(doe/1460) + math.Floor(doe/36524) - math.Floor(doe/146096)) / 365)
	y = yoe + era*400
	doy := doe - (365*yoe + math.Floor(yoe/4) - math.Floor(yoe/100))
	mp := math.Floor((5*doy + 2) / 153)
	d = doy - math.Floor((153*mp+2)/5) + 1
	if mp < 10 {
		m = mp + 3
	} else {
		m = mp - 9
	}
	if m <= 2 {
		y++
	}
	return y, m, d
}

// makeDay is MakeDay(year, month (0-based), day).
func makeDay(year, month, day float64) float64 {
	ym := year + math.Floor(month/12)
	mn := math.Mod(month, 12)
	if mn < 0 {
		mn += 12
	}
	return daysFromCivil(ym, mn+1, 1) + day - 1
}

// fields are a time value's UTC calendar fields.
type fields struct {
	year, month, date, day, hours, minutes, seconds, ms float64
}

func fieldsOf(t float64) fields {
	days := math.Floor(t / 86400000)
	within := t - days*86400000
	y, m, d := civilFromDays(days)
	weekday := math.Mod(days+4, 7)
	if weekday < 0 {
		weekday += 7
	}
	return fields{
		year: y, month: m - 1, date: d, day: weekday,
		hours:   math.Floor(within / 3600000),
		minutes: math.Mod(math.Floor(within/60000), 60),
		seconds: math.Mod(math.Floor(within/1000), 60),
		ms:      math.Mod(within, 1000),
	}
}

// newDate is new Date(init) for an engine value.
func newDate(init any) float64 {
	switch x := init.(type) {
	case float64:
		return timeClip(x)
	case string:
		return dateParse(x)
	}
	p := toPrimitive(init, "default")
	if s, ok := p.(string); ok {
		return dateParse(s)
	}
	return timeClip(toNumber(p))
}

type liquidDate struct {
	date          float64 // the time value
	display       float64 // the time value shifted so that its UTC fields read as the display zone's
	offset        any     // minutes behind UTC, as Date#getTimezoneOffset counts
	timezoneFixed bool
	timezoneName  string
}

func newLiquidDate(init any, timezone any) (*liquidDate, error) {
	d := &liquidDate{date: newDate(init)}
	localOffset := 0.0
	if math.IsNaN(d.date) {
		localOffset = math.NaN()
	}
	d.timezoneFixed = timezone != nil
	switch tz := timezone.(type) {
	case nil:
		d.offset = localOffset
	case string:
		offset, err := zoneOffset(tz, d.date)
		if err != nil {
			return nil, err
		}
		d.offset = offset
		d.timezoneName = tz
	default:
		d.offset = timezone
	}
	diff := (localOffset - toNumber(d.offset)) * 60000
	d.display = timeClip(d.date + diff)
	return d, nil
}

// zoneOffset is the engine's offset of a named zone at a time, in minutes behind UTC: the difference of the
// zone's and UTC's wall clocks to the second. A name the zone database does not have fails, as Intl does.
func zoneOffset(name string, t float64) (float64, error) {
	location, err := loadZone(name)
	if err != nil {
		return 0, errRender
	}
	if math.IsNaN(t) {
		return math.NaN(), nil
	}
	_, seconds := time.UnixMilli(int64(t)).In(location).Zone()
	return -float64(seconds) / 60, nil
}

// loadZone finds a named zone as Intl does: an IANA name in any letter case, or a UTC offset (+09:00, -0530,
// +09).
func loadZone(name string) (*time.Location, error) {
	if location, ok := offsetZone(name); ok {
		return location, nil
	}
	if name == "" || name == "Local" || strings.HasPrefix(name, "/") || strings.Contains(name, "..") ||
		strings.ContainsAny(name, "\\\x00") {
		return nil, errRender
	}
	for _, candidate := range []string{name, strings.ToUpper(name), titleZone(name)} {
		if strings.EqualFold(candidate, "local") {
			continue
		}
		if location, err := tz.Load(candidate); err == nil {
			return location, nil
		}
	}
	return nil, errRender
}

// offsetZone reads an offset time zone: a sign, two hour digits and optionally two minute digits.
func offsetZone(name string) (*time.Location, bool) {
	if len(name) < 3 || (name[0] != '+' && name[0] != '-') {
		return nil, false
	}
	digits := strings.Replace(name[1:], ":", "", 1)
	if (len(digits) != 2 && len(digits) != 4) || (len(name) == 6 && name[3] != ':') || !allDigits(digits) {
		return nil, false
	}
	hours := int(digits[0]-'0')*10 + int(digits[1]-'0')
	minutes := 0
	if len(digits) == 4 {
		minutes = int(digits[2]-'0')*10 + int(digits[3]-'0')
	}
	if hours > 23 || minutes > 59 {
		return nil, false
	}
	seconds := hours*3600 + minutes*60
	if name[0] == '-' {
		seconds = -seconds
	}
	return time.FixedZone(name, seconds), true
}

// titleZone is the IANA spelling of a zone name written in another case: each word capitalized, the GMT,
// UTC and UCT abbreviations in capitals.
func titleZone(name string) string {
	var b strings.Builder
	start := true
	for _, r := range strings.ToLower(name) {
		if start && r >= 'a' && r <= 'z' {
			r -= 'a' - 'A'
		}
		start = r == '/' || r == '_' || r == '-'
		b.WriteRune(r)
	}
	title := b.String()
	for _, abbreviation := range []string{"Gmt", "Utc", "Uct"} {
		title = strings.ReplaceAll(title, abbreviation, strings.ToUpper(abbreviation))
	}
	return title
}

func (d *liquidDate) valid() bool { return !math.IsNaN(d.display) }

func (d *liquidDate) f() fields { return fieldsOf(d.display) }

var (
	monthNames = []string{"January", "February", "March", "April", "May", "June", "July", "August", "September",
		"October", "November", "December"}
	dayNames = []string{"Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"}
)

func padStart(s string, length float64, ch string) string {
	n := length - float64(length16(s))
	if !(n > 0) {
		return s
	}
	return strings.Repeat(ch, int(n)) + s
}

func padEnd(s string, length float64, ch string) string {
	n := length - float64(length16(s))
	if !(n > 0) {
		return s
	}
	return s + strings.Repeat(ch, int(n))
}

func isLeapYear(y float64) bool {
	yi := int64(y)
	return yi&3 == 0 && (math.Mod(y, 100) != 0 || math.Mod(y, 400) == 0 && y != 0)
}

func dayOfYear(f fields) float64 {
	days := []float64{31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31}
	if isLeapYear(f.year) {
		days[1] = 29
	}
	n := 0.0
	for i := 0; i < int(f.month); i++ {
		n += days[i]
	}
	return n + f.date
}

func weekOfYear(f fields, startDay float64) string {
	since := math.Mod(f.day-startDay+7, 7)
	return numberString(math.Floor((dayOfYear(f) - 1 - since + 7) / 7))
}

func hour12(h float64) float64 {
	if r := math.Mod(h, 12); r != 0 {
		return r
	}
	return 12
}

// localeDate and localeTime are toLocaleDateString and toLocaleTimeString in en-US.
func localeDate(f fields) string {
	return numberString(f.month+1) + "/" + numberString(f.date) + "/" + numberString(f.year)
}

func localeTime(f fields) string {
	suffix := "AM"
	if f.hours >= 12 {
		suffix = "PM"
	}
	return numberString(hour12(f.hours)) + ":" + padStart(numberString(f.minutes), 2, "0") + ":" +
		padStart(numberString(f.seconds), 2, "0") + " " + suffix
}

func (d *liquidDate) offsetText(colon bool) string {
	n := math.Abs(toNumber(d.offset))
	h := math.Floor(n / 60)
	m := math.Mod(n, 60)
	sign := "+"
	if jsGreater(d.offset, 0.0) {
		sign = "-"
	}
	sep := ""
	if colon {
		sep = ":"
	}
	return sign + padStart(numberString(h), 2, "0") + sep + padStart(numberString(m), 2, "0")
}

var padWidths = map[byte]float64{'C': 2, 'd': 2, 'e': 2, 'H': 2, 'I': 2, 'j': 3, 'k': 2, 'l': 2, 'L': 3,
	'm': 2, 'M': 2, 'S': 2, 'U': 2, 'W': 2, 'y': 2, 'Y': 4}

const padSpaceChars = "aAbBceklpP"

// convert is one strftime conversion's text, and whether the conversion exists.
func (d *liquidDate) convert(c uint16, flags string, width string, memory *limiter) (string, bool, error) {
	f := d.f()
	switch c {
	case 'a':
		return dayNames[int(f.day)][:3], true, nil
	case 'A':
		return dayNames[int(f.day)], true, nil
	case 'b', 'h':
		return monthNames[int(f.month)][:3], true, nil
	case 'B':
		return monthNames[int(f.month)], true, nil
	case 'c':
		return localeDate(f) + ", " + localeTime(f), true, nil
	case 'C':
		return numberString(math.Floor(f.year / 100)), true, nil
	case 'd', 'e':
		return numberString(f.date), true, nil
	case 'H', 'k':
		return numberString(f.hours), true, nil
	case 'I', 'l':
		return numberString(hour12(f.hours)), true, nil
	case 'j':
		return numberString(dayOfYear(f)), true, nil
	case 'L':
		return numberString(f.ms), true, nil
	case 'm':
		return numberString(f.month + 1), true, nil
	case 'M':
		return numberString(f.minutes), true, nil
	case 'N':
		w := stringToNumber(width)
		if w == 0 || math.IsNaN(w) {
			w = 9
		}
		s := padStart(numberString(f.ms), 3, "0")
		if u := u16(s); float64(len(u)) > w {
			s = fromU16(u[:int(math.Max(w, 0))])
		}
		if err := memory.use(w - float64(length16(s))); err != nil {
			return "", true, err
		}
		return padEnd(s, w, "0"), true, nil
	case 'p':
		if f.hours < 12 {
			return "AM", true, nil
		}
		return "PM", true, nil
	case 'P':
		if f.hours < 12 {
			return "am", true, nil
		}
		return "pm", true, nil
	case 'q':
		switch {
		case f.date == 11 || f.date == 12 || f.date == 13:
			return "th", true, nil
		case math.Mod(f.date, 10) == 1:
			return "st", true, nil
		case math.Mod(f.date, 10) == 2:
			return "nd", true, nil
		case math.Mod(f.date, 10) == 3:
			return "rd", true, nil
		}
		return "th", true, nil
	case 's':
		return numberString(math.Floor(d.date / 1000)), true, nil
	case 'S':
		return numberString(f.seconds), true, nil
	case 'u':
		if f.day == 0 {
			return "7", true, nil
		}
		return numberString(f.day), true, nil
	case 'U':
		return weekOfYear(f, 0), true, nil
	case 'w':
		return numberString(f.day), true, nil
	case 'W':
		return weekOfYear(f, 1), true, nil
	case 'x':
		return localeDate(f), true, nil
	case 'X':
		return localeTime(f), true, nil
	case 'y':
		return numberString(math.Mod(math.Mod(f.year, 100)+100, 100)), true, nil
	case 'Y':
		return numberString(f.year), true, nil
	case 'z':
		return d.offsetText(strings.Contains(flags, ":")), true, nil
	case 'Z':
		if d.timezoneFixed {
			if d.timezoneName != "" {
				return d.timezoneName, true, nil
			}
			return d.offsetText(strings.Contains(flags, ":")), true, nil
		}
		return "UTC", true, nil
	case 't':
		return "\t", true, nil
	case 'n':
		return "\n", true, nil
	case '%':
		return "%", true, nil
	}
	return "", false, nil
}

func changeCase(s string) string {
	for _, r := range s {
		if r >= 'a' && r <= 'z' {
			return upper(s)
		}
	}
	return lower(s)
}

func isLineTerminator(c uint16) bool { return c == '\n' || c == '\r' || c == 0x2028 || c == 0x2029 }

func isFlag(c uint16) bool {
	return c == '-' || c == '_' || c == '0' || c == '^' || c == '#' || c == ':'
}

// formatMatch finds /%([-_0^#:]+)?(\d+)?([EO])?(.)/ at position i (a '%'), backtracking as the expression
// does; it answers the end of the match and its groups.
func formatMatch(u []uint16, i int) (end int, flags, width []uint16, conversion uint16, ok bool) {
	j := i + 1
	maxFlags := 0
	for j+maxFlags < len(u) && isFlag(u[j+maxFlags]) {
		maxFlags++
	}
	for nf := maxFlags; nf >= 0; nf-- {
		k := j + nf
		maxDigits := 0
		for k+maxDigits < len(u) && u[k+maxDigits] >= '0' && u[k+maxDigits] <= '9' {
			maxDigits++
		}
		for nd := maxDigits; nd >= 0; nd-- {
			m := k + nd
			for _, modifier := range []bool{true, false} {
				p := m
				if modifier {
					if p >= len(u) || (u[p] != 'E' && u[p] != 'O') {
						continue
					}
					p++
				}
				if p < len(u) && !isLineTerminator(u[p]) {
					return p + 1, u[j : j+nf], u[k : k+nd], u[p], true
				}
			}
		}
	}
	return 0, nil, nil, 0, false
}

func (d *liquidDate) strftime(format string, memory *limiter) (string, error) {
	u := u16(format)
	var out []uint16
	pos := 0
	for {
		start := -1
		var end int
		var flags, width []uint16
		var conversion uint16
		for i := pos; i < len(u); i++ {
			if u[i] != '%' {
				continue
			}
			if e, fl, w, c, ok := formatMatch(u, i); ok {
				start, end, flags, width, conversion = i, e, fl, w, c
				break
			}
		}
		if start < 0 {
			break
		}
		out = append(out, u[pos:start]...)
		pos = end
		text, err := d.format(u[start:end], fromU16(flags), fromU16(width), conversion, memory)
		if err != nil {
			return "", err
		}
		out = append(out, u16(text)...)
	}
	out = append(out, u[pos:]...)
	return fromU16(out), nil
}

func (d *liquidDate) format(input []uint16, flags, width string, conversion uint16, memory *limiter) (string, error) {
	ret, ok, err := d.convert(conversion, flags, width, memory)
	if err != nil {
		return "", err
	}
	if !ok {
		return fromU16(input), nil
	}
	padChar := "0"
	if conversion < 128 && strings.IndexByte(padSpaceChars, byte(conversion)) >= 0 {
		padChar = " "
	}
	padWidth := stringToNumber(width)
	if width == "" || padWidth == 0 || math.IsNaN(padWidth) {
		padWidth = 0
		if conversion < 128 {
			padWidth = padWidths[byte(conversion)]
		}
	}
	switch {
	case strings.Contains(flags, "^"):
		ret = upper(ret)
	case strings.Contains(flags, "#"):
		ret = changeCase(ret)
	}
	switch {
	case strings.Contains(flags, "_"):
		padChar = " "
	case strings.Contains(flags, "0"):
		padChar = "0"
	}
	if strings.Contains(flags, "-") {
		padWidth = 0
	}
	if err := memory.use(padWidth - float64(length16(ret))); err != nil {
		return "", err
	}
	if padChar == "0" && strings.HasPrefix(ret, "-") {
		return "-" + padStart(ret[1:], padWidth-1, padChar), nil
	}
	return padStart(ret, padWidth, padChar), nil
}

func allDigits(s string) bool {
	if s == "" {
		return false
	}
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return false
		}
	}
	return true
}

// parseDate is the engine's reading of a filter's input as a date: undefined when it is none.
func (c *renderCtx) parseDate(v any, timezone any) (*liquidDate, error) {
	if isNil(timezone) {
		timezone = nil
	}
	v = toValue(v)
	var d *liquidDate
	var err error
	switch x := v.(type) {
	case nil, *nullValue:
		return nil, nil
	case string:
		switch {
		case x == "now" || x == "today":
			d, err = newLiquidDate(float64(c.now().UnixMilli()), timezone)
		case allDigits(x):
			d, err = newLiquidDate(stringToNumber(x)*1000, timezone)
		default:
			d, err = newLiquidDate(x, timezone)
		}
	case float64:
		d, err = newLiquidDate(x*1000, timezone)
	default:
		d, err = newLiquidDate(v, timezone)
	}
	if err != nil {
		return nil, err
	}
	if !d.valid() {
		return nil, nil
	}
	return d, nil
}

func lengthNumber(v any) float64 {
	if n, ok := lengthOf(v).(float64); ok {
		return n
	}
	return 0
}

const defaultDateFormat = "%A, %B %-e, %Y at %-l:%M %P %z"

func filterDate(c *renderCtx, v any, args []any) (any, error) {
	return c.date(v, arg(args, 0), arg(args, 1))
}

func (c *renderCtx) date(v any, format any, timezone any) (any, error) {
	if err := c.memory.use(lengthNumber(v) + lengthNumber(timezone)); err != nil {
		return nil, err
	}
	d, err := c.parseDate(v, timezone)
	if err != nil {
		return nil, err
	}
	if d == nil {
		return v, nil
	}
	format = toValue(format)
	text := defaultDateFormat
	if !isNil(format) {
		text = stringify(format)
	}
	if err := c.memory.use(float64(length16(text))); err != nil {
		return nil, err
	}
	return d.strftime(text, c.memory)
}

func filterDateToXMLSchema(c *renderCtx, v any, _ []any) (any, error) {
	return c.date(v, "%Y-%m-%dT%H:%M:%S%:z", nil)
}

func filterDateToRFC822(c *renderCtx, v any, _ []any) (any, error) {
	d, err := c.parseDate(v, nil)
	if err != nil || d == nil {
		return v, err
	}
	return d.strftime("%a, %d %b %Y %H:%M:%S %z", c.memory)
}

func filterDateToString(month string) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		d, err := c.parseDate(v, nil)
		if err != nil || d == nil {
			return v, err
		}
		if strictEquals(arg(args, 0), "ordinal") {
			day := numberString(d.f().date)
			if strictEquals(arg(args, 1), "US") {
				return d.strftime(month+" "+day+"%q, %Y", c.memory)
			}
			return d.strftime(day+"%q "+month+" %Y", c.memory)
		}
		return d.strftime("%d "+month+" %Y", c.memory)
	}
}

// toISOString is Date#toISOString; ok is false for an invalid time.
func toISOString(t float64) (string, bool) {
	t = timeClip(t)
	if math.IsNaN(t) {
		return "", false
	}
	return js.ISOString(t), true
}
