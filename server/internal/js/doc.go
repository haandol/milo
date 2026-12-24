// Package js holds the JavaScript semantics the server reproduces so it computes what JavaScript computes:
// Node.js's lenient base64 decoding, string order and slicing by UTF-16 code units, localeCompare,
// String#toLowerCase, ===, Object.values, Date.parse, encodeURIComponent and JavaScript regular expressions
// run by Go's engine. Strings are JavaScript strings kept as jsjson keeps them: WTF-8, a lone surrogate as its
// three-byte encoding.
package js
