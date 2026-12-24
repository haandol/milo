package profiledomain

import "strings"

// SecretShaped reports whether text holds what looks like a credential: an OpenAI, GitHub or GitLab token
// prefix (sk-, ghp_, glpat-) or a private key header (BEGIN ... PRIVATE KEY on one line), letters matched
// without regard to ASCII case. Such text is refused wherever a person's or a model's text would be stored as
// a definition or a profile.
func SecretShaped(text string) bool {
	lowered := asciiLower(text)
	if strings.Contains(lowered, "sk-") || strings.Contains(lowered, "ghp_") || strings.Contains(lowered, "glpat-") {
		return true
	}
	for _, line := range strings.FieldsFunc(lowered, func(r rune) bool {
		return r == '\n' || r == '\r' || r == 0x2028 || r == 0x2029
	}) {
		if begin := strings.Index(line, "begin"); begin >= 0 && strings.Contains(line[begin+len("begin"):], "private key") {
			return true
		}
	}
	return false
}

// asciiLower lowers only ASCII letters, as a case-insensitive JavaScript expression without the u flag
// compares them.
func asciiLower(s string) string {
	b := []byte(s)
	for i, c := range b {
		if c >= 'A' && c <= 'Z' {
			b[i] = c + 'a' - 'A'
		}
	}
	return string(b)
}
