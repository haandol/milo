package prompts

import "testing"

func TestDataIsWrittenAsJavaScriptWritesIt(t *testing.T) {
	text, err := stringify(object{
		{"text", "<b>&</b> \u2028 \u2029 \\u2028 \"quoted\" \x01"},
		{"number", 1e21},
		{"small", 1e-7},
		{"list", []string(nil)},
	})
	if err != nil {
		t.Fatal(err)
	}
	// HTML characters and the line separators stay as they are; an escaped backslash before u2028 stays an
	// escaped backslash; numbers use JavaScript's exponent form.
	want := `{"text":"<b>&</b> ` + "\u2028 \u2029" + ` \\u2028 \"quoted\" \u0001","number":1e+21,"small":1e-7,"list":null}`
	if text != want {
		t.Errorf("got  %s\nwant %s", text, want)
	}
}
