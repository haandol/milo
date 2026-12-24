package factory

import (
	"math"
	"regexp"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The definition schema: Milo's keys plus the Symphony keys Milo honours, in Symphony's own spelling. Every key
// may be left out to keep the active profile's value or written empty (null, an empty list or map) to clear it.

var (
	routePattern     = regexp.MustCompile(`^/[A-Za-z0-9._~!$&'()*+,;=:@%/?#-]*$`)
	versionPattern   = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9.+-]*$`)
	digitPattern     = regexp.MustCompile(`[0-9]`)
	toolNamePattern  = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]{0,63}$`)
	timePattern      = regexp.MustCompile(`^([01][0-9]|2[0-3]):[0-5][0-9]$`)
	uiRolePattern    = regexp.MustCompile(`^[a-z]{1,40}$`)
	uiTestIDPattern  = regexp.MustCompile(`^[A-Za-z0-9_.:-]{1,100}$`)
	accountPattern   = regexp.MustCompile(`^[a-z][a-z0-9-]{0,31}$`)
	fixturePattern   = regexp.MustCompile(`^[^\x00-\x1f\x7f]+$`)
	digitsPattern    = jsPattern(`^\s*-?[0-9]+\s*$`)
	definitionSchema = buildDefinitionSchema()
)

// jsPattern compiles an expression whose `\s` is JavaScript's white space.
func jsPattern(source string) *regexp.Regexp {
	const space = `[\t\n\v\f\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]`
	return regexp.MustCompile(strings.ReplaceAll(source, `\s`, space))
}

func stateName() *schema { return zString().with(trim(), minLength(1, ""), maxLength(100, "")) }

func within(b domain.Bounds) *schema {
	return zNumber().with(integer(), atLeast(float64(b.Min), ""), atMost(float64(b.Max), ""))
}

func hookScript() *schema { return zString().with(minLength(1, ""), maxLength(hookMax, "")) }

// emptied reads an empty list or map as null: a definition's way to clear a setting.
func emptied(v any) any {
	switch v.(type) {
	case *jsjson.Object, *opaque, []any:
		if len(ownKeys(v)) == 0 {
			return nil
		}
	}
	return v
}

func clearable(s *schema) *schema { return optional(preprocess(emptied, nullable(s))) }

// names also reads Symphony's comma-separated string of names; a string naming nothing stays invalid. Blank
// parts are dropped unless keep, where a blank name has a meaning of its own.
func names(item *schema, keep bool) *schema {
	return preprocess(func(v any) any {
		s, ok := v.(string)
		if !ok {
			return v
		}
		parts := strings.Split(s, ",")
		some := false
		for _, part := range parts {
			if jsjson.Trim(part) != "" {
				some = true
			}
		}
		if !some {
			return v
		}
		list := []any{}
		for _, part := range parts {
			if part = jsjson.Trim(part); keep || part != "" {
				list = append(list, part)
			}
		}
		return list
	}, zArray(item).with(maxLength(listMax, "")))
}

// integerOf reads Symphony's integer written as a string of digits; anything else is returned as it is.
func integerOf(v any) any {
	if s, ok := v.(string); ok && digitsPattern.MatchString(s) {
		return stringToNumber(s)
	}
	return v
}

func digits(s *schema) *schema { return preprocess(integerOf, s) }

// symphonyWithin is a Symphony integer setting: only a value Symphony refuses fails here, since reading a
// definition moves one outside Milo's range to the nearest bound.
func symphonyWithin(b domain.Bounds) *schema {
	return digits(zNumber().with(integer(), atLeast(float64(b.Min), "must be a positive integer"),
		atMost(float64(b.Max), "must be at most "+strconv.FormatInt(b.Max, 10))))
}

// isInteger is Number.isInteger.
func isInteger(v any) (float64, bool) {
	f, ok := v.(float64)
	return f, ok && isFinite(f) && f == math.Trunc(f)
}

func toolsSchema() *schema {
	version := zString().with(
		maxLength(64, ""),
		pattern(versionPattern, "", `a version holds only letters, digits, ".", "+" and "-"`),
		refine(func(v any) bool { s, _ := v.(string); return digitPattern.MatchString(s) },
			"a version names explicit numbers, never an alias such as latest"),
	)
	version.errorMessage = `a version is a quoted string such as "3.13"`
	return zRecord(zString(), version).with(check{run: func(p *payload) {
		tools, _ := p.value.(*jsjson.Object)
		keys := tools.Keys()
		if len(keys) > FactoryToolsMax {
			p.add(issue{code: "custom", message: "at most " + strconv.Itoa(FactoryToolsMax) + " tools", cont: continues})
		}
		for _, name := range keys {
			if !toolNamePattern.MatchString(name) {
				p.add(issue{code: "custom", path: []string{name}, cont: continues,
					message: "a tool is a mise registry name such as python, never a backend, URL or path"})
			}
		}
	}})
}

func scheduleSchema() *schema {
	return zObject(
		field{"unit", zEnum("day", "week", "month")},
		field{"time", zString().with(pattern(timePattern, `/^([01]\d|2[0-3]):[0-5]\d$/`, ""))},
		field{"timezone", zString().with(minLength(1, ""), maxLength(64, ""))},
		field{"weekday", optional(within(domain.Bounds{Min: 0, Max: 6}))},
		field{"monthDay", optional(within(domain.Bounds{Min: 1, Max: 28}))},
	).with(check{run: func(p *payload) {
		schedule, _ := p.value.(*jsjson.Object)
		zone, _ := schedule.String("timezone")
		if !ValidTimeZone(zone) {
			p.add(issue{code: "custom", path: []string{"timezone"}, message: "Unknown time zone.", cont: continues})
		}
		unit, _ := schedule.String("unit")
		if (unit == "week") != schedule.Has("weekday") {
			p.add(issue{code: "custom", path: []string{"weekday"}, message: "A weekly schedule names exactly its weekday.", cont: continues})
		}
		if (unit == "month") != schedule.Has("monthDay") {
			p.add(issue{code: "custom", path: []string{"monthDay"}, message: "A monthly schedule names exactly its day.", cont: continues})
		}
	}})
}

func commandSchema() *schema {
	return zArray(zString().with(minLength(1, ""), maxLength(4000, ""))).with(minLength(1, ""), maxLength(100, ""))
}

func routeSchema() *schema {
	return zString().with(maxLength(500, ""), pattern(routePattern, "", "a route is an absolute path such as /orders"))
}

// AccountName reports whether name may name a UI test account: lowercase letters, digits and "-", starting with a
// letter, and never constructor, which as an object key would name a prototype member.
func AccountName(name string) bool { return accountPattern.MatchString(name) && name != "constructor" }

// uiTarget is the element a UI step or the declared login operates or checks: by accessible role and name, by
// accessible name, or by data-testid.
func uiTarget() *schema {
	name := func() *schema { return zString().with(minLength(1, ""), maxLength(200, "")) }
	return zDiscriminated("by", map[string]*schema{
		"role": zObject(field{"by", zEnum("role")},
			field{"role", zString().with(pattern(uiRolePattern, "/^[a-z]{1,40}$/", ""))}, field{"name", name()}),
		"name": zObject(field{"by", zEnum("name")}, field{"name", name()}),
		"testId": zObject(field{"by", zEnum("testId")},
			field{"testId", zString().with(pattern(uiTestIDPattern, "/^[A-Za-z0-9_.:-]{1,100}$/", ""))}),
	})
}

// uiAssert is what a step checks: an element shown or hidden, a text on the page, or the page's path.
func uiAssert() *schema {
	shown := func() *schema { return zObject(field{"kind", zEnum("visible", "hidden")}, field{"target", uiTarget()}) }
	return zDiscriminated("kind", map[string]*schema{
		"visible": shown(),
		"hidden":  shown(),
		"text":    zObject(field{"kind", zEnum("text")}, field{"text", zString().with(minLength(1, ""), maxLength(1000, ""))}),
		"path":    zObject(field{"kind", zEnum("path")}, field{"route", routeSchema()}),
	})
}

// accountsSchema are a UI test's local seed accounts by name, each a username and a password that hold no
// control character.
func accountsSchema() *schema {
	fixture := func() *schema {
		return zString().with(minLength(1, ""), maxLength(domain.UITestFixtureMax, ""),
			pattern(fixturePattern, "", "a value holds no control characters"))
	}
	account := zObject(field{"username", fixture()}, field{"password", fixture()})
	return zRecord(zString(), account).with(check{run: func(p *payload) {
		accounts, _ := p.value.(*jsjson.Object)
		names := accounts.Keys()
		if len(names) > domain.UITestAccountsMax {
			p.add(issue{code: "custom", message: "at most " + strconv.Itoa(domain.UITestAccountsMax) + " accounts", cont: continues})
		}
		for _, name := range names {
			if !AccountName(name) {
				p.add(issue{code: "custom", path: []string{name}, cont: continues,
					message: `an account name is lowercase letters, digits and "-"`})
			}
		}
	}})
}

// loginSchema is the administrator's sign-in the runner performs before a UI test that names an account.
func loginSchema() *schema {
	return zObject(
		field{"route", routeSchema()},
		field{"username", uiTarget()},
		field{"password", uiTarget()},
		field{"submit", uiTarget()},
		field{"success", optional(uiAssert())},
	)
}

// uiTestSchema is the UI test report lane over the preview: one value, replaced whole.
func uiTestSchema() *schema {
	return zObject(
		field{"seed", optional(commandSchema())},
		field{"seedSeconds", optional(within(domain.UITestSeedSeconds))},
		field{"accounts", optional(accountsSchema())},
		field{"login", optional(loginSchema())},
	)
}

func buildDefinitionSchema() *schema {
	check := zObject(
		field{"name", zString().with(minLength(1, ""), maxLength(200, ""))},
		field{"command", zArray(zString().with(maxLength(4000, ""))).with(minLength(1, ""), maxLength(100, ""))},
		field{"kind", optional(zEnum(checkKinds...))},
		field{"timeoutMs", optional(within(domain.CheckTimeoutMS))},
	)
	command := commandSchema()
	route := routeSchema()
	label := zString().with(trim(), maxLength(100, ""))
	return zObject(
		field{"name", clearable(zString().with(trim(), minLength(1, ""), maxLength(200, "")))},
		field{"checks", clearable(zArray(check).with(maxLength(30, "")))},
		field{"requiredCi", clearable(zArray(zString().with(minLength(1, ""), maxLength(200, ""))).with(maxLength(100, "")))},
		field{"limits", clearable(zObject(
			field{"rounds", clearable(within(domain.Bounds{Min: 1, Max: FactoryMaxRounds}))},
			field{"activeMinutes", clearable(within(domain.Bounds{Min: 1, Max: domain.FactoryMaxActiveMinutes}))},
			field{"tokens", clearable(within(domain.Bounds{Min: 1, Max: domain.MaxTokenLimit}))},
		))},
		field{"tracker", clearable(zObject(
			field{"writeBack", clearable(zBoolean())},
			field{"states", clearable(zObject(
				field{"ticketReviewed", clearable(stateName())},
				field{"started", clearable(stateName())},
				field{"review", clearable(stateName())},
				field{"done", clearable(stateName())},
			))},
			field{"active_states", clearable(names(stateName(), false))},
			field{"terminal_states", clearable(names(stateName(), false))},
			field{"required_labels", clearable(names(label, true))},
		))},
		field{"landing", clearable(zObject(
			field{"enabled", clearable(zBoolean())},
			field{"ciRetries", clearable(within(domain.Bounds{Min: 0, Max: 1}))},
		))},
		field{"preview", clearable(zObject(
			field{"command", clearable(command)},
			field{"port", clearable(within(domain.Bounds{Min: 1024, Max: 65535}))},
			field{"routes", clearable(zArray(route).with(minLength(1, ""), maxLength(5, "")))},
			field{"readySeconds", clearable(within(domain.Bounds{Min: 1, Max: 120}))},
		))},
		field{"uiTest", clearable(uiTestSchema())},
		field{"polling", clearable(zObject(field{"interval_ms", clearable(symphonyWithin(FactoryPollMS))}))},
		field{"agent", clearable(zObject(
			field{"max_concurrent_agents", clearable(symphonyWithin(concurrencyBounds))},
			field{byState, clearable(zRecord(stateName(), digits(within(concurrencyBounds))))},
			field{"max_turns", clearable(symphonyWithin(domain.FactoryTurns))},
			field{"max_retry_backoff_ms", clearable(symphonyWithin(FactoryRetryBackoffMS))},
		))},
		field{"codex", clearable(zObject(
			field{"stall_timeout_ms", clearable(digits(zUnion(zZero(), within(domain.FactoryStallMS))))},
			field{"turn_timeout_ms", clearable(symphonyWithin(FactoryTurnTimeoutMS))},
			field{"read_timeout_ms", clearable(symphonyWithin(domain.FactoryReadTimeoutMS))},
		))},
		field{"hooks", clearable(zObject(
			field{"after_create", clearable(hookScript())},
			field{"before_run", clearable(hookScript())},
			field{"after_run", clearable(hookScript())},
			field{"before_remove", clearable(hookScript())},
			field{"timeout_ms", clearable(symphonyWithin(domain.FactoryHookTimeoutMS))},
		))},
		field{"tools", clearable(toolsSchema())},
		field{"schedule", clearable(scheduleSchema())},
		field{"metrics", clearable(zObject(
			field{"goal", clearable(zEnum("completion_rate", "ci_first_pass"))},
			field{"tension", clearable(zEnum("cost", "rounds"))},
			field{"window_days", clearable(symphonyWithin(FactoryMetricWindowDays))},
		))},
	)
}
