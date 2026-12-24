package improvement

import (
	"encoding/json"
	"os"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

func at(t *testing.T, iso string) int64 {
	t.Helper()
	parsed, err := time.Parse(time.RFC3339, iso)
	if err != nil {
		t.Fatal(err)
	}
	return parsed.UnixMilli()
}

func ptr[T any](value T) *T { return &value }

func slot(t *testing.T, schedule runtime.PatternSchedule, now int64) int64 {
	t.Helper()
	got, err := LatestSlot(schedule, now)
	if err != nil {
		t.Fatal(err)
	}
	return got
}

// pattern-schedule.test.ts: finds the latest daily slot in the schedule time zone.
func TestLatestDailySlotInTheScheduleZone(t *testing.T) {
	daily := runtime.PatternSchedule{Unit: runtime.Day, Time: "09:00", Timezone: "Asia/Seoul"}
	// 09:00 in Seoul is 00:00 UTC.
	if got := slot(t, daily, at(t, "2026-11-25T00:00:00Z")); got != at(t, "2026-11-25T00:00:00Z") {
		t.Errorf("at the slot: %d", got)
	}
	if got := slot(t, daily, at(t, "2026-11-24T23:59:59Z")); got != at(t, "2026-11-24T00:00:00Z") {
		t.Errorf("before the slot: %d", got)
	}
}

// pattern-schedule.test.ts: finds the latest weekly and monthly slots, across a year boundary.
func TestLatestWeeklyAndMonthlySlots(t *testing.T) {
	weekly := runtime.PatternSchedule{Unit: runtime.Week, Time: "18:30", Timezone: "UTC", Weekday: ptr[int64](1)}
	// 2026-11-25 is a Wednesday; the latest Monday 18:30 is 2026-11-23.
	if got := slot(t, weekly, at(t, "2026-11-25T12:00:00Z")); got != at(t, "2026-11-23T18:30:00Z") {
		t.Errorf("weekly: %d", got)
	}
	if got := slot(t, weekly, at(t, "2026-11-23T18:29:00Z")); got != at(t, "2026-11-16T18:30:00Z") {
		t.Errorf("weekly before the slot: %d", got)
	}
	monthly := runtime.PatternSchedule{Unit: runtime.Month, Time: "08:00", Timezone: "UTC", MonthDay: ptr[int64](10)}
	if got := slot(t, monthly, at(t, "2027-01-05T00:00:00Z")); got != at(t, "2026-12-10T08:00:00Z") {
		t.Errorf("monthly across the year: %d", got)
	}
	if got := slot(t, monthly, at(t, "2027-01-10T08:00:00Z")); got != at(t, "2027-01-10T08:00:00Z") {
		t.Errorf("monthly at the slot: %d", got)
	}
}

// pattern-schedule.test.ts: resolves a skipped daylight-saving time after the gap and a repeated one to its first
// occurrence.
func TestDaylightSavingTimes(t *testing.T) {
	// New York skips 02:00–03:00 on 2026-03-08 and repeats 01:00–02:00 on 2026-11-01.
	skipped := runtime.PatternSchedule{Unit: runtime.Day, Time: "02:30", Timezone: "America/New_York"}
	if got := slot(t, skipped, at(t, "2026-03-08T12:00:00Z")); got != at(t, "2026-03-08T07:30:00Z") {
		t.Errorf("skipped: %d", got)
	}
	repeated := runtime.PatternSchedule{Unit: runtime.Day, Time: "01:30", Timezone: "America/New_York"}
	if got := slot(t, repeated, at(t, "2026-11-01T12:00:00Z")); got != at(t, "2026-11-01T05:30:00Z") {
		t.Errorf("repeated: %d", got)
	}
}

// pattern-schedule.test.ts: is due once per slot, and never for a slot before the schedule was set.
func TestReviewDueOncePerSlot(t *testing.T) {
	schedule := Schedule{
		PatternSchedule: runtime.PatternSchedule{Unit: runtime.Day, Time: "09:00", Timezone: "UTC"},
		SetAt:           at(t, "2026-11-25T10:00:00Z"),
	}
	due := func(last *int64, now string) *int64 {
		t.Helper()
		got, err := ReviewDue(schedule, last, at(t, now))
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	// Set after today's slot: nothing runs until tomorrow's.
	if got := due(nil, "2026-11-25T11:00:00Z"); got != nil {
		t.Errorf("due before the next slot: %d", *got)
	}
	slot := at(t, "2026-11-26T09:00:00Z")
	if got := due(nil, "2026-11-26T09:00:30Z"); got == nil || *got != slot {
		t.Errorf("not due at the slot: %v", got)
	}
	if got := due(&slot, "2026-11-26T15:00:00Z"); got != nil {
		t.Errorf("due twice: %d", *got)
	}
}

// pattern-schedule.test.ts: accepts only complete schedules in a known time zone. The pattern schedule contract
// document judges them, and the slot computation refuses a zone it cannot read.
func TestOnlyCompleteSchedulesInAKnownZone(t *testing.T) {
	valid := map[string]any{"unit": "week", "time": "07:05", "timezone": "Asia/Tokyo", "weekday": 0}
	check := func(value map[string]any) error {
		raw, err := json.Marshal(value)
		if err != nil {
			t.Fatal(err)
		}
		return runtime.Validate("patternSchedule", raw)
	}
	if err := check(valid); err != nil {
		t.Errorf("a valid schedule is refused: %v", err)
	}
	with := func(key string, value any) map[string]any {
		out := map[string]any{}
		for k, v := range valid {
			out[k] = v
		}
		if value == nil {
			delete(out, key)
		} else {
			out[key] = value
		}
		return out
	}
	for _, invalid := range []map[string]any{
		with("timezone", "Mars/Olympus"),
		with("weekday", nil),
		with("unit", "day"),
		with("time", "24:00"),
		{"unit": "month", "time": "07:05", "timezone": "UTC", "monthDay": 29},
		with("extra", true),
	} {
		if check(invalid) == nil {
			t.Errorf("%v is accepted", invalid)
		}
	}
	if _, err := LatestSlot(runtime.PatternSchedule{Unit: runtime.Day, Time: "07:05", Timezone: "Mars/Olympus"}, 0); err == nil {
		t.Error("a slot in an unknown zone")
	}
	if _, err := LatestSlot(runtime.PatternSchedule{Unit: runtime.Week, Time: "07:05", Timezone: "UTC"}, 0); err == nil {
		t.Error("a weekly slot without its weekday")
	}
}

// testdata/schedules.json holds the slots the TypeScript computes with Intl for schedules around every
// daylight-saving change of 2026 in many zones, and around month ends, year ends and the 2028 leap day, and the
// offsets Intl's time zone database gives each zone over those dates. In every zone this process's time zone
// database reads with the same offsets, every slot the Go computation finds is the same instant. A zone the
// database reads differently (another tz version) is reported and its slots are not compared, since they are
// meant to follow the database.
func TestSlotsAsJavaScript(t *testing.T) {
	data, err := os.ReadFile("testdata/schedules.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture struct {
		TZ      string `json:"tz"`
		Offsets struct {
			From, To int64
			Zones    map[string]struct {
				Start   int64     `json:"start"`
				Changes [][]int64 `json:"changes"`
			}
		} `json:"offsets"`
		Cases []struct {
			Schedule runtime.PatternSchedule `json:"schedule"`
			From     int64                   `json:"from"`
			Nows     []int64                 `json:"nows"`
			Before   []int64                 `json:"before"`
		} `json:"cases"`
	}
	if err := json.Unmarshal(data, &fixture); err != nil {
		t.Fatal(err)
	}
	const minute = 60_000
	read := map[string]bool{}
	for name, table := range fixture.Offsets.Zones {
		location, err := zone(name)
		if err != nil {
			t.Errorf("%s: %v", name, err)
			continue
		}
		expected := func(at int64) int64 {
			seconds := table.Start
			for _, change := range table.Changes {
				if change[0]*minute <= at {
					seconds = change[1]
				}
			}
			return seconds * 1000
		}
		same := true
		samples := []int64{}
		for at := fixture.Offsets.From * minute; at < fixture.Offsets.To*minute; at += 60 * minute {
			samples = append(samples, at)
		}
		for _, change := range table.Changes {
			samples = append(samples, change[0]*minute, change[0]*minute-minute)
		}
		for _, at := range samples {
			if offset(at, location) != expected(at) {
				same = false
				t.Logf("%s: this time zone database gives %+d s at %s, Intl (tz %s) %+d s", name, offset(at, location)/1000,
					time.UnixMilli(at).UTC().Format(time.RFC3339), fixture.TZ, expected(at)/1000)
				break
			}
		}
		read[name] = same
	}
	compared := 0
	for _, c := range fixture.Cases {
		if !read[c.Schedule.Timezone] {
			continue
		}
		for i, delta := range c.Nows {
			now := (c.From + delta) * minute
			want := now - c.Before[i]*minute
			got, err := LatestSlot(c.Schedule, now)
			if err != nil {
				t.Errorf("%+v at %d: %v", c.Schedule, now, err)
				continue
			}
			compared++
			if got != want {
				t.Errorf("%+v at %s: %s, TypeScript %s", c.Schedule, time.UnixMilli(now).UTC().Format(time.RFC3339),
					time.UnixMilli(got).UTC().Format(time.RFC3339), time.UnixMilli(want).UTC().Format(time.RFC3339))
			}
		}
	}
	if compared == 0 {
		t.Error("no slot was compared")
	}
}
