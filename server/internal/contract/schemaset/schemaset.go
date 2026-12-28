// Package schemaset validates values against a contract's JSON Schema documents, as `bun run contracts` generates
// them, and holds the value types its generated Go types use: Nullable for a field that may be absent or null,
// and Record for an object whose keys are data.
package schemaset

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"strings"
	"sync"

	"github.com/dlclark/regexp2"
	"github.com/santhosh-tekuri/jsonschema/v6"
	"golang.org/x/text/message"

	"github.com/haandol/milo/server/internal/jsjson"
)

// base is where a set's documents are placed for the validator: a name no file or network address has, so
// errors read the same wherever the server runs.
const base = "https://contracts.milo.invalid/"

// Rule reports whether a value, as JSON decodes it, keeps a contract rule JSON Schema cannot state; a value of
// another shape is left to the document's other keywords.
type Rule func(value any) bool

// Set is one contract's documents. A document is named by its path within the set without the `.json`
// suffix, such as "runtimeControl" or "definitions/Run", and references others by relative path.
type Set struct {
	documents fs.FS
	rules     map[string]Rule

	once     sync.Once
	compiler *jsonschema.Compiler
	err      error
	// compiling serializes the compiler, which is not safe for concurrent use; compiled schemas are.
	compiling sync.Mutex
	compiled  sync.Map
}

// New is the set of the documents in fsys, checking the rules the documents name in `x-milo-rules` with the
// given implementations. A document naming a rule the set does not implement does not compile.
func New(fsys fs.FS, rules map[string]Rule) *Set {
	return &Set{documents: fsys, rules: rules}
}

func (s *Set) load() (*jsonschema.Compiler, error) {
	s.once.Do(func() {
		c := jsonschema.NewCompiler()
		// The defining schemas' patterns are ECMAScript regular expressions, so they are matched as such.
		c.UseRegexpEngine(ecmaScript)
		// Formats are part of the contract, and so are the rules it names for code.
		c.AssertFormat()
		c.RegisterVocabulary(ruleVocabulary(s.rules))
		c.AssertVocabs()
		// Every document is in the set; a reference to anything else is an error, never a read of a file.
		c.UseLoader(noLoader{})
		s.err = fs.WalkDir(s.documents, ".", func(path string, entry fs.DirEntry, err error) error {
			if err != nil || entry.IsDir() || !strings.HasSuffix(path, ".json") {
				return err
			}
			raw, err := fs.ReadFile(s.documents, path)
			if err != nil {
				return err
			}
			document, err := jsonschema.UnmarshalJSON(bytes.NewReader(raw))
			if err != nil {
				return fmt.Errorf("contract document %s: %w", path, err)
			}
			return c.AddResource(base+path, document)
		})
		s.compiler = c
	})
	return s.compiler, s.err
}

// Names are the documents of the set, by path without the `.json` suffix.
func (s *Set) Names() ([]string, error) {
	var names []string
	err := fs.WalkDir(s.documents, ".", func(path string, entry fs.DirEntry, err error) error {
		if err == nil && !entry.IsDir() && strings.HasSuffix(path, ".json") {
			names = append(names, strings.TrimSuffix(path, ".json"))
		}
		return err
	})
	return names, err
}

// Compile compiles the named document and every document it references.
func (s *Set) Compile(name string) (*jsonschema.Schema, error) {
	c, err := s.load()
	if err != nil {
		return nil, err
	}
	if value, ok := s.compiled.Load(name); ok {
		return value.(*jsonschema.Schema), nil
	}
	if _, err := fs.Stat(s.documents, name+".json"); err != nil {
		return nil, fmt.Errorf("contract %s: no such document", name)
	}
	s.compiling.Lock()
	defer s.compiling.Unlock()
	if value, ok := s.compiled.Load(name); ok {
		return value.(*jsonschema.Schema), nil
	}
	schema, err := c.Compile(base + name + ".json")
	if err != nil {
		return nil, fmt.Errorf("contract %s: %w", name, err)
	}
	value, _ := s.compiled.LoadOrStore(name, schema)
	return value.(*jsonschema.Schema), nil
}

// Validate reports whether raw is a valid instance of the named document. It checks the structure, values and
// limits the contract states, including the rules it names for code in `x-milo-rules`.
func (s *Set) Validate(name string, raw []byte) error {
	schema, err := s.Compile(name)
	if err != nil {
		return err
	}
	instance, err := jsonschema.UnmarshalJSON(bytes.NewReader(raw))
	if err != nil {
		return fmt.Errorf("not JSON: %w", err)
	}
	return schema.Validate(instance)
}

// Decode validates raw against the named document and then decodes it into out.
func (s *Set) Decode(name string, raw []byte, out any) error {
	if err := s.Validate(name, raw); err != nil {
		return err
	}
	return json.Unmarshal(raw, out)
}

type noLoader struct{}

func (noLoader) Load(url string) (any, error) {
	return nil, errors.New("not a contract document: " + url)
}

type ecmaPattern struct{ re *regexp2.Regexp }

func (p ecmaPattern) MatchString(s string) bool {
	matched, err := p.re.MatchString(s)
	return err == nil && matched
}

func (p ecmaPattern) String() string { return p.re.String() }

func ecmaScript(pattern string) (jsonschema.Regexp, error) {
	re, err := regexp2.Compile(pattern, regexp2.ECMAScript|regexp2.Unicode)
	if err != nil {
		return nil, err
	}
	return ecmaPattern{re}, nil
}

// The vocabulary that checks `x-milo-rules`. A document naming a rule the set does not implement does not
// compile, so a rule added to the contract cannot go unchecked here.
func ruleVocabulary(rules map[string]Rule) *jsonschema.Vocabulary {
	return &jsonschema.Vocabulary{
		URL: "https://milo.dev/contract/rules",
		Compile: func(_ *jsonschema.CompilerContext, object map[string]any) (jsonschema.SchemaExt, error) {
			value, ok := object["x-milo-rules"]
			if !ok {
				return nil, nil
			}
			names, ok := value.([]any)
			if !ok {
				return nil, fmt.Errorf("x-milo-rules is not a list")
			}
			var checks ruleChecks
			for _, name := range names {
				text, _ := name.(string)
				check, ok := rules[text]
				if !ok {
					build, shared := schemaRules[text]
					if !shared {
						return nil, fmt.Errorf("contract rule %q is not implemented", text)
					}
					var err error
					if check, err = build(object); err != nil {
						return nil, fmt.Errorf("contract rule %s: %w", text, err)
					}
				}
				checks = append(checks, ruleCheck{text, check})
			}
			return checks, nil
		},
	}
}

// schemaRules are the contract rules every set implements, each built from the schema that names it.
var schemaRules = map[string]func(schema map[string]any) (Rule, error){
	"utf16Length": utf16Length,
}

// utf16Length: the schema's minLength and maxLength count a string's UTF-16 code units, as JavaScript's
// String length does, where JSON Schema counts its code points. A string within the UTF-16 bounds is within
// the code-point bounds too, so the two keep the bounds together.
func utf16Length(schema map[string]any) (Rule, error) {
	bound := func(keyword string) (int, bool, error) {
		value, ok := schema[keyword]
		if !ok {
			return 0, false, nil
		}
		var number float64
		switch value := value.(type) {
		case json.Number:
			parsed, err := value.Float64()
			if err != nil {
				return 0, false, err
			}
			number = parsed
		case float64:
			number = value
		default:
			return 0, false, fmt.Errorf("%s is not a number", keyword)
		}
		return int(number), true, nil
	}
	least, hasLeast, err := bound("minLength")
	if err != nil {
		return nil, err
	}
	most, hasMost, err := bound("maxLength")
	if err != nil {
		return nil, err
	}
	if !hasLeast && !hasMost {
		return nil, errors.New("the schema has no minLength or maxLength")
	}
	return func(value any) bool {
		text, ok := value.(string)
		if !ok {
			return true
		}
		units := jsjson.DecodedLength(text)
		return (!hasLeast || units >= least) && (!hasMost || units <= most)
	}, nil
}

type ruleCheck struct {
	name  string
	check Rule
}

type ruleChecks []ruleCheck

func (checks ruleChecks) Validate(ctx *jsonschema.ValidatorContext, value any) {
	for _, rule := range checks {
		if !rule.check(value) {
			ctx.AddError(brokenRule(rule.name))
		}
	}
}

// brokenRule is the error of a value that breaks a named contract rule.
type brokenRule string

func (b brokenRule) KeywordPath() []string { return []string{"x-milo-rules"} }

func (b brokenRule) LocalizedString(*message.Printer) string {
	return fmt.Sprintf("breaks the contract rule %s", string(b))
}
