package profiledomain

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"math"
	"math/rand/v2"
	"strings"
	"unicode"
	"unicode/utf8"

	"golang.org/x/text/cases"
	"golang.org/x/text/language"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The engine's own filters (liquidjs 10.30.1), each as its TypeScript implementation behaves. A filter receives
// the evaluated arguments in order; a keyword argument arrives as a [name, value] array.

type filterFunc func(c *renderCtx, v any, args []any) (any, error)

var filterTable map[string]filterFunc

// filterNames are the filters a body may name: exactly the engine's.
var filterNames = map[string]bool{}

func init() {
	filterTable = map[string]filterFunc{
		// html
		"escape": filterEscape, "xml_escape": filterEscape, "escape_once": filterEscapeOnce,
		"newline_to_br": filterNewlineToBr, "strip_html": filterStripHTML,
		// math
		"abs":   numeric(func(n []float64) float64 { return math.Abs(n[0]) }),
		"ceil":  numeric(func(n []float64) float64 { return math.Ceil(n[0]) }),
		"floor": numeric(func(n []float64) float64 { return math.Floor(n[0]) }),
		"at_least": numeric(func(n []float64) float64 {
			m := n[0]
			for _, x := range n[1:] {
				m = jsMax(m, x)
			}
			return m
		}),
		"at_most": numeric(func(n []float64) float64 {
			m := n[0]
			for _, x := range n[1:] {
				m = jsMin(m, x)
			}
			return m
		}),
		"divided_by": numeric(func(n []float64) float64 {
			divisor, integer := at(n, 1), len(n) > 2 && n[2] != 0 && !math.IsNaN(n[2])
			if integer {
				return math.Floor(n[0] / divisor)
			}
			return n[0] / divisor
		}),
		"minus":  numeric(func(n []float64) float64 { return n[0] - at(n, 1) }),
		"plus":   numeric(func(n []float64) float64 { return n[0] + at(n, 1) }),
		"times":  numeric(func(n []float64) float64 { return n[0] * at(n, 1) }),
		"modulo": numeric(func(n []float64) float64 { a := at(n, 1); return math.Mod(math.Mod(n[0], a)+a, a) }),
		"round":  filterRound,
		// url
		"url_decode": filterURLDecode, "url_encode": filterURLEncode, "cgi_escape": filterCGIEscape,
		"uri_escape": filterURIEscape, "slugify": filterSlugify,
		// array
		"join": filterJoin, "last": filterLast, "first": filterFirst, "reverse": filterReverse,
		"sort": filterSort(false), "sort_natural": filterSort(true), "size": filterSize, "map": filterMap,
		"sum": filterSum, "compact": filterCompact, "concat": filterConcat, "push": filterPush,
		"unshift": filterUnshift, "pop": filterPop, "shift": filterShift, "slice": filterSlice,
		"where": filterWhere(true), "reject": filterWhere(false), "where_exp": filterWhereExp(true),
		"reject_exp": filterWhereExp(false), "group_by": filterGroupBy, "group_by_exp": filterGroupByExp,
		"has": filterSearch("has"), "has_exp": filterSearchExp("has"), "find_index": filterSearch("index"),
		"find_index_exp": filterSearchExp("index"), "find": filterSearch("item"),
		"find_exp": filterSearchExp("item"), "uniq": filterUniq, "sample": filterSample,
		// date
		"date": filterDate, "date_to_xmlschema": filterDateToXMLSchema, "date_to_rfc822": filterDateToRFC822,
		"date_to_string": filterDateToString("%b"), "date_to_long_string": filterDateToString("%B"),
		// string
		"append": filterAppend(false), "prepend": filterAppend(true), "lstrip": filterLstrip,
		"downcase": filterDowncase, "upcase": filterUpcase, "remove": filterRemove,
		"remove_first": filterRemoveFirst, "remove_last": filterRemoveLast, "rstrip": filterRstrip,
		"split": filterSplit, "strip": filterStrip, "strip_newlines": filterStripNewlines, "squish": filterSquish,
		"capitalize": filterCapitalize, "replace": filterReplace, "replace_first": filterReplaceFirst,
		"replace_last": filterReplaceLast, "truncate": filterTruncate, "truncatewords": filterTruncatewords,
		"normalize_whitespace": filterNormalizeWhitespace, "number_of_words": filterNumberOfWords,
		"array_to_sentence_string": filterArrayToSentence,
		// base64, crypto
		"base64_encode": filterBase64Encode, "base64_decode": filterBase64Decode, "sha256": filterSHA256,
		"hmac_sha256": filterHMAC,
		// misc
		"default": filterDefault, "raw": func(_ *renderCtx, v any, _ []any) (any, error) { return v, nil },
		"jsonify": filterJSON, "json": filterJSON, "inspect": filterJSON,
		"to_integer": func(_ *renderCtx, v any, _ []any) (any, error) { return toNumber(v), nil },
	}
	for name := range filterTable {
		filterNames[name] = true
	}
}

func arg(args []any, i int) any {
	if i < len(args) {
		return args[i]
	}
	return nil
}

func at(n []float64, i int) float64 {
	if i < len(n) {
		return n[i]
	}
	// A missing argument is undefined, which arithmetic reads as NaN.
	return math.NaN()
}

func jsMax(a, b float64) float64 {
	if math.IsNaN(a) || math.IsNaN(b) {
		return math.NaN()
	}
	return math.Max(a, b)
}

func jsMin(a, b float64) float64 {
	if math.IsNaN(a) || math.IsNaN(b) {
		return math.NaN()
	}
	return math.Min(a, b)
}

// numeric is argumentsToNumber: the value and every given argument as the engine's numbers.
func numeric(fn func([]float64) float64) filterFunc {
	return func(_ *renderCtx, v any, args []any) (any, error) {
		n := make([]float64, 1+len(args))
		n[0] = liquidNumber(v)
		for i, a := range args {
			n[i+1] = liquidNumber(a)
		}
		return fn(n), nil
	}
}

// jsRound is Math.round: the nearest integer, a half rounding up.
func jsRound(x float64) float64 {
	if math.IsNaN(x) || math.IsInf(x, 0) {
		return x
	}
	r := math.Floor(x)
	if x-r >= 0.5 {
		r++
	}
	if r == 0 && math.Signbit(x) {
		return math.Copysign(0, -1)
	}
	return r
}

func shiftDecimal(n, exponent float64) float64 {
	mantissa, power, found := strings.Cut(numberString(n), "e")
	if !found {
		power = "0"
	}
	return stringToNumber(mantissa + "e" + numberString(stringToNumber(power)+exponent))
}

func filterRound(_ *renderCtx, v any, args []any) (any, error) {
	n := liquidNumber(v)
	digits := liquidNumber(arg(args, 0))
	scaled := shiftDecimal(math.Abs(n), digits)
	if !(scaled <= 9007199254740991) {
		return n, nil
	}
	rounded := shiftDecimal(jsRound(scaled), -digits)
	if n < 0 {
		return -rounded, nil
	}
	return rounded, nil
}

// html

func replaceAll(s string, pairs ...string) string { return strings.NewReplacer(pairs...).Replace(s) }

func filterEscape(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return replaceAll(s, "&", "&amp;", "<", "&lt;", ">", "&gt;", `"`, "&#34;", "'", "&#39;"), nil
}

func unescapeHTML(c *renderCtx, v any) (string, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return "", err
	}
	return replaceAll(s, "&amp;", "&", "&lt;", "<", "&gt;", ">", "&#34;", `"`, "&#39;", "'"), nil
}

func filterEscapeOnce(c *renderCtx, v any, _ []any) (any, error) {
	s, err := unescapeHTML(c, v)
	if err != nil {
		return nil, err
	}
	return filterEscape(c, s, nil)
}

func filterNewlineToBr(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return strings.ReplaceAll(strings.ReplaceAll(s, "\r\n", "\n"), "\n", "<br />\n"), nil
}

func filterStripHTML(c *renderCtx, v any, _ []any) (any, error) {
	str := stringify(v)
	if err := c.memory.use(float64(length16(str))); err != nil {
		return nil, err
	}
	type block struct{ opener, closer string }
	blocks := []block{{"<script", "</script>"}, {"<style", "</style>"}, {"<!--", "-->"}, {"<", ">"}}
	var out strings.Builder
	i := 0
	for i < len(str) {
		lt := strings.IndexByte(str[i:], '<')
		if lt < 0 {
			return out.String() + str[i:], nil
		}
		lt += i
		out.WriteString(str[i:lt])
		for k := 0; k < len(blocks); k++ {
			b := blocks[k]
			if !strings.HasPrefix(str[lt:], b.opener) {
				continue
			}
			if e := strings.Index(str[lt+len(b.opener):], b.closer); e >= 0 {
				i = lt + len(b.opener) + e + len(b.closer)
				break
			}
			blocks = append(blocks[:k:k], blocks[k+1:]...)
			k--
		}
		if i <= lt {
			return out.String() + str[lt:], nil
		}
	}
	return out.String(), nil
}

// url

const uriUnreserved = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()"

// encodeURI is encodeURIComponent, or encodeURI with its reserved characters kept; a lone surrogate fails.
func encodeURI(s string, keep string) (string, error) {
	u := u16(s)
	var b strings.Builder
	for i := 0; i < len(u); i++ {
		c := u[i]
		if c < 128 && (strings.IndexByte(uriUnreserved, byte(c)) >= 0 || strings.IndexByte(keep, byte(c)) >= 0) {
			b.WriteByte(byte(c))
			continue
		}
		r := rune(c)
		if c >= 0xDC00 && c <= 0xDFFF {
			return "", errRender
		}
		if c >= 0xD800 && c <= 0xDBFF {
			if i+1 >= len(u) || u[i+1] < 0xDC00 || u[i+1] > 0xDFFF {
				return "", errRender
			}
			r = codePointAt(u, i)
			i++
		}
		var buf [4]byte
		n := utf8.EncodeRune(buf[:], r)
		for _, x := range buf[:n] {
			b.WriteString("%" + strings.ToUpper(hex.EncodeToString([]byte{x})))
		}
	}
	return b.String(), nil
}

func hexDigit(c byte) (byte, bool) {
	switch {
	case c >= '0' && c <= '9':
		return c - '0', true
	case c >= 'a' && c <= 'f':
		return c - 'a' + 10, true
	case c >= 'A' && c <= 'F':
		return c - 'A' + 10, true
	}
	return 0, false
}

// decodeURIComponent decodes every escape; a malformed one fails.
func decodeURIComponent(s string) (string, error) {
	readByte := func(i int) (byte, bool) {
		if i+2 >= len(s) || s[i] != '%' {
			return 0, false
		}
		h, ok1 := hexDigit(s[i+1])
		l, ok2 := hexDigit(s[i+2])
		return h<<4 | l, ok1 && ok2
	}
	var out []byte
	for i := 0; i < len(s); {
		if s[i] != '%' {
			out = append(out, s[i])
			i++
			continue
		}
		first, ok := readByte(i)
		if !ok {
			return "", errRender
		}
		i += 3
		if first < 0x80 {
			out = append(out, first)
			continue
		}
		n := 0
		switch {
		case first&0xE0 == 0xC0:
			n = 2
		case first&0xF0 == 0xE0:
			n = 3
		case first&0xF8 == 0xF0:
			n = 4
		default:
			return "", errRender
		}
		seq := []byte{first}
		for k := 1; k < n; k++ {
			next, ok := readByte(i)
			if !ok || next&0xC0 != 0x80 {
				return "", errRender
			}
			seq = append(seq, next)
			i += 3
		}
		r, size := utf8.DecodeRune(seq)
		if r == utf8.RuneError || size != n {
			return "", errRender
		}
		out = append(out, seq...)
	}
	return string(out), nil
}

func filterURLDecode(_ *renderCtx, v any, _ []any) (any, error) {
	return decodeURIComponent(strings.ReplaceAll(stringify(v), "+", " "))
}

func filterURLEncode(_ *renderCtx, v any, _ []any) (any, error) {
	s, err := encodeURI(stringify(v), "")
	return strings.ReplaceAll(s, "%20", "+"), err
}

func filterCGIEscape(_ *renderCtx, v any, _ []any) (any, error) {
	s, err := encodeURI(stringify(v), "")
	s = strings.ReplaceAll(s, "%20", "+")
	return replaceAll(s, "!", "%21", "'", "%27", "(", "%28", ")", "%29", "*", "%2A"), err
}

func filterURIEscape(_ *renderCtx, v any, _ []any) (any, error) {
	s, err := encodeURI(stringify(v), ";,/?:@&=+$#")
	return replaceAll(s, "%5B", "[", "%5D", "]"), err
}

func letterMarkDigit(r rune) bool {
	return unicode.In(r, unicode.M, unicode.L, unicode.Nd)
}

// replaceRuns replaces each run of code points that keep() refuses with one hyphen.
func replaceRuns(s string, keep func(rune) bool) string {
	u := u16(s)
	var out []uint16
	inRun := false
	for i := 0; i < len(u); {
		r := codePointAt(u, i)
		size := 1
		if r > 0xFFFF {
			size = 2
		}
		if keep(r) {
			out = append(out, u[i:i+size]...)
			inRun = false
		} else if !inRun {
			out = append(out, '-')
			inRun = true
		}
		i += size
	}
	return fromU16(out)
}

var latinAccents = strings.NewReplacer(
	"à", "a", "á", "a", "â", "a", "ã", "a", "ä", "a", "å", "a", "æ", "ae", "ç", "c", "è", "e", "é", "e", "ê", "e",
	"ë", "e", "ì", "i", "í", "i", "î", "i", "ï", "i", "ð", "d", "ñ", "n", "ò", "o", "ó", "o", "ô", "o", "õ", "o",
	"ö", "o", "ø", "o", "ù", "u", "ú", "u", "û", "u", "ü", "u", "ý", "y", "ÿ", "y", "ß", "ss", "œ", "oe", "þ", "th",
	"ẞ", "SS", "Œ", "OE", "Þ", "TH")

func filterSlugify(_ *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	mode := arg(args, 0)
	if mode == nil {
		mode = "default"
	}
	key := propertyKey(mode)
	replaced := true
	switch key {
	case "raw":
		str = replaceSpaceRuns(str, '-')
	case "default", "latin":
		if key == "latin" && strictEquals(mode, "latin") {
			str = latinAccents.Replace(str)
		}
		str = replaceRuns(str, letterMarkDigit)
	case "pretty":
		str = replaceRuns(str, func(r rune) bool {
			return letterMarkDigit(r) || strings.ContainsRune("._~!$&'()+,;=@", r)
		})
	case "ascii":
		str = replaceRuns(str, func(r rune) bool {
			return r < 128 && (r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9')
		})
	default:
		if objectPrototype[key] {
			// An inherited member of the replacer table: a function (or Object.prototype), which replace
			// searches for as its text.
			pattern := "function " + key + "() { [native code] }"
			switch key {
			case "constructor":
				pattern = "function Object() { [native code] }"
			case "__proto__":
				pattern = "[object Object]"
			}
			str = strings.Replace(str, pattern, "-", 1)
		} else {
			replaced = false
		}
	}
	if replaced {
		u := u16(str)
		start, end := 0, len(u)
		if end > 0 && u[0] == '-' {
			start = 1
		}
		if end > start && u[end-1] == '-' {
			end--
		}
		str = fromU16(u[start:end])
	}
	if truthy(arg(args, 1)) {
		return str, nil
	}
	return lower(str), nil
}

// array

func toArray(v any) *jsArray {
	v = toValue(v)
	if isNil(v) {
		return newArray()
	}
	if a, ok := v.(*jsArray); ok {
		return a
	}
	return newArray(v)
}

func filterJoin(c *renderCtx, v any, args []any) (any, error) {
	array := toArray(v)
	sepValue := toValue(arg(args, 0))
	sep := " "
	if !isNil(sepValue) {
		sep = stringify(sepValue)
	}
	size := float64(length16(sep) * max(len(array.items)-1, 0))
	for _, item := range array.items {
		size += float64(length16(toStr(item)))
	}
	if err := c.memory.use(size); err != nil {
		return nil, err
	}
	return arrayJoin(array, sep), nil
}

// lengthOf is v.length for the values that have one.
func lengthOf(v any) any {
	switch x := v.(type) {
	case string:
		return float64(length16(x))
	case *jsArray:
		return float64(len(x.items))
	case *jsjson.Object, *drop:
		return getOwn(x, "length")
	}
	return nil
}

func readElement(v any, index float64) any {
	switch x := v.(type) {
	case *jsArray:
		return readArrayElement(x, index)
	case string:
		u := u16(x)
		if index < 0 {
			index += float64(len(u))
		}
		if index < 0 || index >= float64(len(u)) {
			return nil
		}
		return fromU16(u[int(index) : int(index)+1])
	}
	if index < 0 {
		if n, ok := lengthOf(v).(float64); ok {
			index += n
		}
	}
	return getOwn(v, propertyKey(index))
}

func arrayLike(v any) bool {
	if !truthy(v) {
		return false
	}
	_, ok := lengthOf(v).(float64)
	return ok
}

func filterLast(_ *renderCtx, v any, _ []any) (any, error) {
	v = toValue(v)
	if arrayLike(v) {
		return readElement(v, -1), nil
	}
	return "", nil
}

func filterFirst(_ *renderCtx, v any, _ []any) (any, error) {
	v = toValue(v)
	if arrayLike(v) {
		return readElement(v, 0), nil
	}
	return "", nil
}

func filterReverse(c *renderCtx, v any, _ []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	reversed := make([]any, len(array.items))
	for i, item := range array.items {
		reversed[len(reversed)-1-i] = item
	}
	return newArray(reversed...), nil
}

func orderedCompare(a, b any) int {
	switch {
	case isNil(a) && isNil(b):
		return 0
	case isNil(a):
		return 1
	case isNil(b):
		return -1
	case jsLess(a, b):
		return -1
	case jsGreater(a, b):
		return 1
	}
	return 0
}

func caseInsensitiveCompare(a, b any) int {
	switch {
	case isNil(a) && isNil(b):
		return 0
	case isNil(a):
		return 1
	case isNil(b):
		return -1
	}
	la, lb := lower(toStr(a)), lower(toStr(b))
	return js.CompareUTF16(la, lb)
}

func filterSort(natural bool) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		array := toArray(v)
		if err := c.memory.use(float64(len(array.items))); err != nil {
			return nil, err
		}
		property := arg(args, 0)
		type pair struct{ item, key any }
		pairs := make([]pair, len(array.items))
		for i, item := range array.items {
			key := item
			if truthy(property) {
				k, err := c.getFromScope(item, pathOf(stringify(property)))
				if err != nil {
					return nil, err
				}
				key = k
			}
			pairs[i] = pair{item, key}
		}
		compare := orderedCompare
		if natural {
			compare = caseInsensitiveCompare
		}
		order := make([]int, len(pairs))
		for i := range order {
			order[i] = i
		}
		timSort(order, func(i, j int) int { return compare(pairs[i].key, pairs[j].key) })
		sorted := make([]any, len(pairs))
		for i, k := range order {
			sorted[i] = pairs[k].item
		}
		return newArray(sorted...), nil
	}
}

func filterSize(_ *renderCtx, v any, _ []any) (any, error) {
	if !truthy(v) {
		return 0.0, nil
	}
	if n := lengthOf(v); truthy(n) {
		return n, nil
	}
	return 0.0, nil
}

func filterMap(c *renderCtx, v any, args []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	property := stringify(arg(args, 0))
	results := make([]any, len(array.items))
	for i, item := range array.items {
		value, err := c.getFromScope(item, pathOf(property))
		if err != nil {
			return nil, err
		}
		results[i] = value
	}
	return newArray(results...), nil
}

func filterSum(c *renderCtx, v any, args []any) (any, error) {
	property := arg(args, 0)
	sum := 0.0
	for _, item := range toArray(v).items {
		value := item
		if truthy(property) {
			x, err := c.getFromScope(item, pathOf(stringify(property)))
			if err != nil {
				return nil, err
			}
			value = x
		}
		if n := toNumber(value); !math.IsNaN(n) {
			sum += n
		}
	}
	return sum, nil
}

func filterCompact(c *renderCtx, v any, _ []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	var kept []any
	for _, item := range array.items {
		if !isNil(toValue(item)) {
			kept = append(kept, item)
		}
	}
	return newArray(kept...), nil
}

func concat(c *renderCtx, v, other any) (any, error) {
	lhs, rhs := toArray(v), toArray(other)
	if err := c.memory.use(float64(len(lhs.items) + len(rhs.items))); err != nil {
		return nil, err
	}
	items := append(append([]any{}, lhs.items...), rhs.items...)
	return newArray(items...), nil
}

func filterConcat(c *renderCtx, v any, args []any) (any, error) {
	other := arg(args, 0)
	if other == nil {
		other = newArray()
	}
	return concat(c, v, other)
}

func filterPush(c *renderCtx, v any, args []any) (any, error) {
	return concat(c, v, newArray(arg(args, 0)))
}

func filterUnshift(c *renderCtx, v any, args []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	return newArray(append([]any{arg(args, 0)}, array.items...)...), nil
}

func filterPop(c *renderCtx, v any, _ []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	if len(array.items) == 0 {
		return newArray(), nil
	}
	return newArray(append([]any{}, array.items[:len(array.items)-1]...)...), nil
}

func filterShift(c *renderCtx, v any, _ []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	if len(array.items) == 0 {
		return newArray(), nil
	}
	return newArray(append([]any{}, array.items[1:]...)...), nil
}

// advanceCodePoints moves count code points forward from a UTF-16 index (count compared as JavaScript does).
func advanceCodePoints(u []uint16, from int, count any) int {
	index := from
	for i := 0; jsLess(float64(i), count) && index < len(u); i++ {
		if codePointAt(u, index) > 0xFFFF {
			index += 2
		} else {
			index++
		}
	}
	return index
}

func codePointLength(u []uint16) int {
	n := 0
	for i := 0; i < len(u); i = advanceCodePoints(u, i, 1.0) {
		n++
	}
	return n
}

func filterSlice(c *renderCtx, v any, args []any) (any, error) {
	v = toValue(v)
	if isNil(v) {
		return newArray(), nil
	}
	array, isArr := v.(*jsArray)
	var units []uint16
	if !isArr {
		units = u16(stringify(v))
	}
	begin := arg(args, 0)
	length := arg(args, 1)
	if length == nil {
		length = 1.0
	}
	if jsLess(begin, 0.0) {
		n := codePointLength(units)
		if isArr {
			n = len(array.items)
		}
		begin = jsAdd(float64(n), begin)
	}
	if jsLess(begin, 0.0) || jsLess(length, 0.0) {
		if isArr {
			return newArray(), nil
		}
		return "", nil
	}
	if err := c.memory.use(toNumber(length)); err != nil {
		return nil, err
	}
	if isArr {
		return sliceArray(array, begin, jsAdd(begin, length)), nil
	}
	start := advanceCodePoints(units, 0, begin)
	end := advanceCodePoints(units, start, length)
	return fromU16(units[start:end]), nil
}

func (c *renderCtx) matches(value, expected any) bool {
	if expected == nil {
		return !falsy(value)
	}
	return liquidEquals(value, expected)
}

func filterWhere(include bool) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		array := toArray(v)
		if err := c.memory.use(float64(len(array.items))); err != nil {
			return nil, err
		}
		t, err := reader(stringify(arg(args, 0))).readScopeValue()
		if err != nil {
			return nil, errRender
		}
		var result []any
		for _, item := range array.items {
			value, err := c.spawn(item).evalToken(t)
			if err != nil {
				return nil, err
			}
			if c.matches(value, arg(args, 1)) == include {
				result = append(result, item)
			}
		}
		return newArray(result...), nil
	}
}

// expressionValue parses a filter's expression argument as a value of the engine.
func expressionValue(exp any) (*valueExpr, error) {
	t, err := reader(stringify(exp)).readFilteredValue()
	if err != nil {
		return nil, errRender
	}
	value, err := newValue(t)
	if err != nil {
		return nil, errRender
	}
	return value, nil
}

func (c *renderCtx) withElement(name any, item any, value *valueExpr) (any, error) {
	scope := &scopeObj{vars: map[string]any{propertyKey(name): item}, proto: true}
	c.push(scope)
	defer c.pop()
	return c.value(value)
}

func filterWhereExp(include bool) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		value, err := expressionValue(arg(args, 1))
		if err != nil {
			return nil, err
		}
		array := toArray(v)
		if err := c.memory.use(float64(len(array.items))); err != nil {
			return nil, err
		}
		var result []any
		for _, item := range array.items {
			got, err := c.withElement(arg(args, 0), item, value)
			if err != nil {
				return nil, err
			}
			if b, ok := got.(bool); ok && b == include {
				result = append(result, item)
			}
		}
		return newArray(result...), nil
	}
}

func groups(keys []any, items []any) *jsArray {
	type group struct {
		key   any
		items []any
	}
	var gs []*group
	for i, key := range keys {
		var found *group
		for _, g := range gs {
			if sameValueZero(g.key, key) {
				found = g
				break
			}
		}
		if found == nil {
			found = &group{key: key}
			gs = append(gs, found)
		}
		found.items = append(found.items, items[i])
	}
	result := make([]any, len(gs))
	for i, g := range gs {
		result[i] = jsjson.Obj("name", g.key, "items", newArray(g.items...))
	}
	return newArray(result...)
}

func filterGroupBy(c *renderCtx, v any, args []any) (any, error) {
	items := toEnumerable(v)
	t, err := reader(stringify(arg(args, 0))).readScopeValue()
	if err != nil {
		return nil, errRender
	}
	if err := c.memory.use(float64(len(items))); err != nil {
		return nil, err
	}
	keys := make([]any, len(items))
	for i, item := range items {
		if keys[i], err = c.spawn(item).evalToken(t); err != nil {
			return nil, err
		}
	}
	return groups(keys, items), nil
}

func filterGroupByExp(c *renderCtx, v any, args []any) (any, error) {
	value, err := expressionValue(arg(args, 1))
	if err != nil {
		return nil, err
	}
	items := toEnumerable(v)
	if err := c.memory.use(float64(len(items))); err != nil {
		return nil, err
	}
	keys := make([]any, len(items))
	for i, item := range items {
		if keys[i], err = c.withElement(arg(args, 0), item, value); err != nil {
			return nil, err
		}
	}
	return groups(keys, items), nil
}

func searchResult(kind string, index int, item any, found bool) any {
	switch kind {
	case "has":
		return found
	case "index":
		if found {
			return float64(index)
		}
		return nil
	}
	if found {
		return item
	}
	return nil
}

func filterSearch(kind string) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		t, err := reader(stringify(arg(args, 0))).readScopeValue()
		if err != nil {
			return nil, errRender
		}
		for index, item := range toArray(v).items {
			value, err := c.spawn(item).evalToken(t)
			if err != nil {
				return nil, err
			}
			if c.matches(value, arg(args, 1)) {
				return searchResult(kind, index, item, true), nil
			}
		}
		return searchResult(kind, 0, nil, false), nil
	}
}

func filterSearchExp(kind string) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		value, err := expressionValue(arg(args, 1))
		if err != nil {
			return nil, err
		}
		for index, item := range toArray(v).items {
			got, err := c.withElement(arg(args, 0), item, value)
			if err != nil {
				return nil, err
			}
			if truthy(got) {
				return searchResult(kind, index, item, true), nil
			}
		}
		return searchResult(kind, 0, nil, false), nil
	}
}

func filterUniq(c *renderCtx, v any, _ []any) (any, error) {
	array := toArray(v)
	if err := c.memory.use(float64(len(array.items))); err != nil {
		return nil, err
	}
	var kept []any
	for _, item := range array.items {
		seen := false
		for _, k := range kept {
			if sameValueZero(k, item) {
				seen = true
				break
			}
		}
		if !seen {
			kept = append(kept, item)
		}
	}
	return newArray(kept...), nil
}

func filterSample(c *renderCtx, v any, args []any) (any, error) {
	v = toValue(v)
	if isNil(v) {
		return newArray(), nil
	}
	var items []any
	if a, ok := v.(*jsArray); ok {
		items = append(items, a.items...)
		if err := c.memory.use(float64(len(items))); err != nil {
			return nil, err
		}
	} else {
		s := stringify(v)
		if err := c.memory.use(float64(length16(s))); err != nil {
			return nil, err
		}
		u := u16(s)
		for i := 0; i < len(u); {
			next := advanceCodePoints(u, i, 1.0)
			items = append(items, fromU16(u[i:next]))
			i = next
		}
	}
	rand.Shuffle(len(items), func(i, j int) { items[i], items[j] = items[j], items[i] })
	count := arg(args, 0)
	if count == nil || strictEquals(count, 1.0) {
		if len(items) == 0 {
			return nil, nil
		}
		return items[0], nil
	}
	return sliceArray(newArray(items...), 0.0, count), nil
}

// string

// mapCase applies a case mapping to a JavaScript string, leaving lone surrogates as they are.
func mapCase(s string, caser cases.Caser) string {
	if !jsjson.HasLoneSurrogate(s) {
		return caser.String(s)
	}
	u := u16(s)
	var out []uint16
	start := 0
	flush := func(end int) {
		if end > start {
			out = append(out, u16(caser.String(fromU16(u[start:end])))...)
		}
	}
	for i := 0; i < len(u); i++ {
		c := u[i]
		if c >= 0xD800 && c <= 0xDBFF && i+1 < len(u) && u[i+1] >= 0xDC00 && u[i+1] <= 0xDFFF {
			i++
			continue
		}
		if c >= 0xD800 && c <= 0xDFFF {
			flush(i)
			out = append(out, c)
			start = i + 1
		}
	}
	flush(len(u))
	return fromU16(out)
}

// lower and upper are String#toLowerCase and String#toUpperCase: the full, language-independent mappings.
func lower(s string) string { return mapCase(s, cases.Lower(language.Und)) }

func upper(s string) string { return mapCase(s, cases.Upper(language.Und)) }

func filterAppend(prepend bool) filterFunc {
	return func(c *renderCtx, v any, args []any) (any, error) {
		if len(args) != 1 {
			return nil, errRender
		}
		lhs, rhs := stringify(v), stringify(args[0])
		if err := c.memory.use(float64(length16(lhs) + length16(rhs))); err != nil {
			return nil, err
		}
		if prepend {
			return rhs + lhs, nil
		}
		return lhs + rhs, nil
	}
}

// codePointSet is new Set(text): its code points (a lone surrogate as itself).
func codePointSet(text string) map[string]bool {
	set := map[string]bool{}
	u := u16(text)
	for i := 0; i < len(u); {
		next := advanceCodePoints(u, i, 1.0)
		set[fromU16(u[i:next])] = true
		i = next
	}
	return set
}

func trimStart(u []uint16, chars map[string]bool) int {
	start := 0
	for start < len(u) {
		next := advanceCodePoints(u, start, 1.0)
		if !chars[fromU16(u[start:next])] {
			break
		}
		start = next
	}
	return start
}

func trimEnd(u []uint16, chars map[string]bool, start int) int {
	end := len(u)
	for end > start {
		size := 1
		if end-start >= 2 && codePointAt(u, end-2) > 0xFFFF {
			size = 2
		}
		if !chars[fromU16(u[end-size:end])] {
			break
		}
		end -= size
	}
	return end
}

func filterLstrip(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	if err := c.memory.use(float64(length16(str))); err != nil {
		return nil, err
	}
	if chars := arg(args, 0); truthy(chars) {
		text := stringify(chars)
		if err := c.memory.use(float64(length16(text))); err != nil {
			return nil, err
		}
		u := u16(str)
		return fromU16(u[trimStart(u, codePointSet(text)):]), nil
	}
	return fromU16(u16(jsjson.TrimStart(str))), nil
}

func filterRstrip(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	if err := c.memory.use(float64(length16(str))); err != nil {
		return nil, err
	}
	if chars := arg(args, 0); truthy(chars) {
		text := stringify(chars)
		if err := c.memory.use(float64(length16(text))); err != nil {
			return nil, err
		}
		u := u16(str)
		return fromU16(u[:trimEnd(u, codePointSet(text), 0)]), nil
	}
	return fromU16(u16(jsjson.TrimEnd(str))), nil
}

func filterStrip(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	if err := c.memory.use(float64(length16(str))); err != nil {
		return nil, err
	}
	if chars := arg(args, 0); truthy(chars) {
		set := codePointSet(stringify(chars))
		if err := c.memory.use(float64(len(set))); err != nil {
			return nil, err
		}
		u := u16(str)
		start := trimStart(u, set)
		return fromU16(u[start:trimEnd(u, set, start)]), nil
	}
	return jsjson.Trim(str), nil
}

func filterDowncase(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return lower(s), nil
}

func filterUpcase(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return upper(s), nil
}

func filterRemove(c *renderCtx, v any, args []any) (any, error) {
	str, pattern := stringify(v), stringify(arg(args, 0))
	if err := c.memory.use(float64(length16(str) + length16(pattern))); err != nil {
		return nil, err
	}
	return strings.Join(splitString(str, pattern), ""), nil
}

// replaceFirst is String#replace with a text pattern and a literal replacement.
func replaceFirst(str, pattern, replacement string) string {
	us, up := u16(str), u16(pattern)
	i := indexUnits(us, up, 0)
	if i < 0 {
		return str
	}
	out := append(append(append([]uint16{}, us[:i]...), u16(replacement)...), us[i+len(up):]...)
	return fromU16(out)
}

func replaceLast(str, pattern, replacement string) string {
	us, up := u16(str), u16(pattern)
	i := lastIndexUnits(us, up)
	if i < 0 {
		return str
	}
	out := append(append(append([]uint16{}, us[:i]...), u16(replacement)...), us[i+len(up):]...)
	return fromU16(out)
}

func filterRemoveFirst(c *renderCtx, v any, args []any) (any, error) {
	str, pattern := stringify(v), stringify(arg(args, 0))
	if err := c.memory.use(float64(length16(str) + length16(pattern))); err != nil {
		return nil, err
	}
	return replaceFirst(str, pattern, ""), nil
}

func filterRemoveLast(c *renderCtx, v any, args []any) (any, error) {
	str, pattern := stringify(v), stringify(arg(args, 0))
	if err := c.memory.use(float64(length16(str) + length16(pattern))); err != nil {
		return nil, err
	}
	return replaceLast(str, pattern, ""), nil
}

func filterSplit(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	if err := c.memory.use(float64(length16(str))); err != nil {
		return nil, err
	}
	var parts []string
	if str != "" || stringify(arg(args, 0)) != "" {
		parts = splitString(str, stringify(arg(args, 0)))
	}
	for len(parts) > 0 && parts[len(parts)-1] == "" {
		parts = parts[:len(parts)-1]
	}
	return stringsToArray(parts), nil
}

// replaceNewlines is replace(/\r?\n/g, with).
func replaceNewlines(s, with string) string {
	return strings.ReplaceAll(strings.ReplaceAll(s, "\r\n", "\n"), "\n", with)
}

func filterStripNewlines(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return replaceNewlines(s, ""), nil
}

// collapseSpaces is replace(/\s+/g, ' ').
func collapseSpaces(s string) string { return replaceSpaceRuns(s, ' ') }

// replaceSpaceRuns replaces each run of whitespace code units with one character.
func replaceSpaceRuns(s string, with uint16) string {
	u := u16(s)
	var out []uint16
	inRun := false
	for _, c := range u {
		if jsjson.IsSpace(rune(c)) {
			if !inRun {
				out = append(out, with)
			}
			inRun = true
			continue
		}
		inRun = false
		out = append(out, c)
	}
	return fromU16(out)
}

// splitSpaces is split(/\s+/).
func splitSpaces(s string) []string {
	u := u16(s)
	var parts []string
	start := 0
	for i := 0; i < len(u); {
		if !jsjson.IsSpace(rune(u[i])) {
			i++
			continue
		}
		j := i
		for j < len(u) && jsjson.IsSpace(rune(u[j])) {
			j++
		}
		parts = append(parts, fromU16(u[start:i]))
		start, i = j, j
	}
	return append(parts, fromU16(u[start:]))
}

func filterSquish(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return jsjson.Trim(collapseSpaces(s)), nil
}

func filterNormalizeWhitespace(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return collapseSpaces(s), nil
}

func filterCapitalize(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	u := u16(s)
	if len(u) == 0 {
		return "", nil
	}
	return upper(fromU16(u[:1])) + lower(fromU16(u[1:])), nil
}

func filterReplace(c *renderCtx, v any, args []any) (any, error) {
	str, pattern, replacement := stringify(v), stringify(arg(args, 0)), stringify(arg(args, 1))
	parts := splitString(str, pattern)
	size := float64(length16(str)) + float64(len(parts)-1)*float64(length16(replacement)-length16(pattern))
	if err := c.memory.use(size); err != nil {
		return nil, err
	}
	return strings.Join(parts, replacement), nil
}

func filterReplaceFirst(c *renderCtx, v any, args []any) (any, error) {
	str, pattern, replacement := stringify(v), stringify(arg(args, 0)), stringify(arg(args, 1))
	if err := c.memory.use(float64(length16(str) + length16(pattern) + length16(replacement))); err != nil {
		return nil, err
	}
	return replaceFirst(str, pattern, replacement), nil
}

func filterReplaceLast(c *renderCtx, v any, args []any) (any, error) {
	str, pattern, replacement := stringify(v), stringify(arg(args, 0)), stringify(arg(args, 1))
	if err := c.memory.use(float64(length16(str) + length16(pattern) + length16(replacement))); err != nil {
		return nil, err
	}
	return replaceLast(str, pattern, replacement), nil
}

func filterTruncate(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	l := arg(args, 0)
	if l == nil {
		l = 50.0
	}
	o := "..."
	if len(args) > 1 && args[1] != nil {
		o = stringify(args[1])
	}
	if err := c.memory.use(float64(length16(str) + length16(o))); err != nil {
		return nil, err
	}
	u := u16(str)
	if jsLessEqual(float64(len(u)), l) || advanceCodePoints(u, 0, l) >= len(u) {
		return v, nil
	}
	keep := jsMax(toNumber(l)-float64(codePointLength(u16(o))), 0)
	return fromU16(u[:advanceCodePoints(u, 0, keep)]) + o, nil
}

func filterTruncatewords(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	words := arg(args, 0)
	if words == nil {
		words = 15.0
	}
	o := "..."
	if len(args) > 1 && args[1] != nil {
		o = stringify(args[1])
	}
	if err := c.memory.use(float64(length16(str) + length16(o))); err != nil {
		return nil, err
	}
	arr := stringsToArray(splitSpaces(jsjson.TrimStart(str)))
	if jsLessEqual(words, 0.0) {
		words = 1.0
	}
	ret := arrayJoin(sliceArray(arr, 0.0, words), " ")
	if jsGreaterEqual(float64(len(arr.items)), words) {
		ret += o
	}
	return ret, nil
}

func cjk(r rune) bool {
	return (r >= 0x4E00 && r <= 0x9FFF) || (r >= 0xF900 && r <= 0xFAFF) || (r >= 0x3400 && r <= 0x4DBF) ||
		(r >= 0x3040 && r <= 0x309F) || (r >= 0x30A0 && r <= 0x30FF) || (r >= 0xAC00 && r <= 0xD7AF)
}

// countCJK counts the CJK code points and the runs of code points that are neither CJK nor whitespace.
func countCJK(s string) (int, int) {
	u := u16(s)
	chars, runs := 0, 0
	inRun := false
	for i := 0; i < len(u); {
		r := codePointAt(u, i)
		size := 1
		if r > 0xFFFF {
			size = 2
		}
		switch {
		case cjk(r):
			chars++
			inRun = false
		case jsjson.IsSpace(r):
			inRun = false
		default:
			if !inRun {
				runs++
			}
			inRun = true
		}
		i += size
	}
	return chars, runs
}

func filterNumberOfWords(c *renderCtx, v any, args []any) (any, error) {
	str := stringify(v)
	if err := c.memory.use(float64(length16(str))); err != nil {
		return nil, err
	}
	input := jsjson.Trim(str)
	if input == "" {
		return 0.0, nil
	}
	mode := arg(args, 0)
	chars, runs := countCJK(input)
	switch {
	case strictEquals(mode, "cjk"):
		return float64(chars + runs), nil
	case strictEquals(mode, "auto") && chars > 0:
		return float64(chars + runs), nil
	}
	return float64(len(splitSpaces(input))), nil
}

func filterArrayToSentence(c *renderCtx, v any, args []any) (any, error) {
	array := toArray(v)
	connector := "and"
	if c := arg(args, 0); c != nil {
		connector = stringify(c)
	}
	size := float64(length16(connector) + len(array.items)*2)
	for _, item := range array.items {
		size += float64(length16(stringify(item)))
	}
	if err := c.memory.use(size); err != nil {
		return nil, err
	}
	items := array.items
	switch len(items) {
	case 0:
		return "", nil
	case 1:
		return items[0], nil
	case 2:
		return toStr(items[0]) + " " + connector + " " + toStr(items[1]), nil
	}
	head := arrayJoin(newArray(items[:len(items)-1]...), ", ")
	return head + ", " + connector + " " + toStr(items[len(items)-1]), nil
}

// base64, crypto

func filterBase64Encode(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	return base64.StdEncoding.EncodeToString([]byte(jsjson.WellFormed(s))), nil
}

func filterBase64Decode(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	compact := strings.Map(func(r rune) rune {
		switch r {
		case '\t', '\n', '\f', '\r', ' ':
			return -1
		}
		return r
	}, s)
	body := compact
	if len(body)%4 == 0 {
		body = strings.TrimSuffix(strings.TrimSuffix(body, "="), "=")
	}
	if len(body)%4 == 1 {
		return nil, errRender
	}
	for i := 0; i < len(body); i++ {
		ch := body[i]
		if !(ch >= 'A' && ch <= 'Z' || ch >= 'a' && ch <= 'z' || ch >= '0' && ch <= '9' || ch == '+' || ch == '/') {
			return nil, errRender
		}
	}
	return jsjson.DecodeUTF8(js.DecodeBase64(s)), nil
}

func filterSHA256(c *renderCtx, v any, _ []any) (any, error) {
	s := stringify(v)
	if err := c.memory.use(float64(length16(s))); err != nil {
		return nil, err
	}
	sum := sha256.Sum256([]byte(jsjson.WellFormed(s)))
	return hex.EncodeToString(sum[:]), nil
}

func filterHMAC(c *renderCtx, v any, args []any) (any, error) {
	s, key := stringify(v), stringify(arg(args, 0))
	if err := c.memory.use(float64(length16(s) + length16(key))); err != nil {
		return nil, err
	}
	mac := hmac.New(sha256.New, []byte(jsjson.WellFormed(key)))
	mac.Write([]byte(jsjson.WellFormed(s)))
	return hex.EncodeToString(mac.Sum(nil)), nil
}

// misc

func filterDefault(c *renderCtx, v any, args []any) (any, error) {
	value := toValue(v)
	fallback := arg(args, 0)
	switch x := value.(type) {
	case *jsArray:
		if len(x.items) > 0 {
			return value, nil
		}
		return fallback, nil
	case string:
		if x != "" {
			return value, nil
		}
		return fallback, nil
	}
	if b, ok := value.(bool); ok && !b && len(args) > 1 {
		allow, err := mapGet(args[1:], "allow_false")
		if err != nil {
			return nil, err
		}
		if truthy(allow) {
			return false, nil
		}
	}
	if falsy(value) {
		return fallback, nil
	}
	return value, nil
}

// mapGet is new Map(entries).get(key): each entry an object whose 0 and 1 are its key and value; a primitive
// entry fails.
func mapGet(entries []any, key string) (any, error) {
	var found any
	for _, entry := range entries {
		if !isObject(entry) {
			return nil, errRender
		}
		k := readElement(entry, 0)
		if sameValueZero(k, key) {
			found = readElement(entry, 1)
		}
	}
	return found, nil
}

func filterJSON(c *renderCtx, v any, args []any) (any, error) {
	if err := c.memory.use(jsonCharge(v)); err != nil {
		return nil, err
	}
	space := arg(args, 0)
	if space == nil {
		space = 0.0
	}
	text, ok := jsonStringify(v, jsonGap(space))
	if !ok {
		return nil, nil
	}
	return text, nil
}
