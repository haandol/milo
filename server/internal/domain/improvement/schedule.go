package improvement

import (
	"errors"
	"regexp"
	"strconv"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/tz"
)

// Schedule is when a project's pattern review runs on its own: the `schedule` of the project's active factory
// loop definition, and when the administrator activated that definition (milliseconds since the epoch); no slot
// before then runs.
type Schedule struct {
	runtime.PatternSchedule
	SetAt int64
}

// ErrSchedule is returned for a schedule the pattern schedule contract refuses: an unknown time zone, a time
// that is not HH:MM, or a weekly or monthly schedule without its day.
var ErrSchedule = errors.New("improvement: invalid pattern schedule")

var utcOffset = regexp.MustCompile(`^([+-])([01]\d|2[0-3])(?::?([0-5]\d))?$`)

var zones sync.Map

// zone loads a schedule's time zone as the contract's timeZone rule reads it: a UTC offset such as +05:30, +0530
// or +05, or an IANA name as the time zone database writes it, from the system's database or the embedded one.
func zone(name string) (*time.Location, error) {
	if cached, ok := zones.Load(name); ok {
		return cached.(*time.Location), nil
	}
	var location *time.Location
	if parts := utcOffset.FindStringSubmatch(name); parts != nil {
		hours, _ := strconv.Atoi(parts[2])
		minutes := 0
		if parts[3] != "" {
			minutes, _ = strconv.Atoi(parts[3])
		}
		seconds := hours*3600 + minutes*60
		if parts[1] == "-" {
			seconds = -seconds
		}
		location = time.FixedZone(name, seconds)
	} else {
		if name == "" || name == "Local" {
			return nil, ErrSchedule
		}
		loaded, err := tz.Load(name)
		if err != nil {
			return nil, ErrSchedule
		}
		location = loaded
	}
	zones.Store(name, location)
	return location, nil
}

// offset is how far the zone's wall clock is ahead of UTC at `at`, in milliseconds.
func offset(at int64, location *time.Location) int64 {
	_, seconds := time.UnixMilli(at).In(location).Zone()
	return int64(seconds) * 1000
}

type localDate struct{ year, month, day int }

// wallClock is the wall-clock time as if it were UTC, in milliseconds since the epoch; days and months out of
// range carry over as Date.UTC carries them.
func wallClock(date localDate, hour, minute int) int64 {
	return time.Date(date.year, time.Month(date.month), date.day, hour, minute, 0, 0, time.UTC).UnixMilli()
}

// instant is the instant a wall-clock time occurs in the zone. A time repeated by a daylight-saving change
// resolves to its first occurrence; a time the change skips resolves to the later candidate, after the gap.
func instant(date localDate, hour, minute int, location *time.Location) int64 {
	wall := wallClock(date, hour, minute)
	first := wall - offset(wall, location)
	candidates := [2]int64{first, wall - offset(first, location)}
	exact, found := int64(0), false
	for _, candidate := range candidates {
		if candidate+offset(candidate, location) == wall && (!found || candidate < exact) {
			exact, found = candidate, true
		}
	}
	if found {
		return exact
	}
	return max(candidates[0], candidates[1])
}

// parseTime reads the schedule's HH:MM time of day.
func parseTime(clock string) (int, int, bool) {
	if len(clock) != 5 || clock[2] != ':' {
		return 0, 0, false
	}
	hour, errHour := strconv.Atoi(clock[:2])
	minute, errMinute := strconv.Atoi(clock[3:])
	if errHour != nil || errMinute != nil || hour < 0 || hour > 23 || minute < 0 || minute > 59 {
		return 0, 0, false
	}
	return hour, minute, true
}

// LatestSlot is the latest slot of the schedule at or before `now`, in milliseconds since the epoch: the
// schedule's time of day in its time zone on the latest day that is today or earlier (daily), the latest of its
// weekday (weekly, 0 is Sunday), or its day of this month or else of the previous month (monthly).
func LatestSlot(schedule runtime.PatternSchedule, now int64) (int64, error) {
	location, err := zone(schedule.Timezone)
	if err != nil {
		return 0, err
	}
	hour, minute, ok := parseTime(schedule.Time)
	if !ok {
		return 0, ErrSchedule
	}
	local := time.UnixMilli(now).In(location)
	year, month, day := local.Date()
	today := localDate{year, int(month), day}
	switch schedule.Unit {
	case runtime.Month:
		if schedule.MonthDay == nil || *schedule.MonthDay < 1 || *schedule.MonthDay > 28 {
			return 0, ErrSchedule
		}
		day := int(*schedule.MonthDay)
		if current := instant(localDate{today.year, today.month, day}, hour, minute, location); current <= now {
			return current, nil
		}
		previous := localDate{today.year, today.month - 1, day}
		if today.month == 1 {
			previous = localDate{today.year - 1, 12, day}
		}
		return instant(previous, hour, minute, location), nil
	case runtime.Week:
		if schedule.Weekday == nil || *schedule.Weekday < 0 || *schedule.Weekday > 6 {
			return 0, ErrSchedule
		}
	case runtime.Day:
	default:
		return 0, ErrSchedule
	}
	weekday := int(local.Weekday())
	for back := 0; back <= 8; back++ {
		if schedule.Unit == runtime.Week && int64((weekday-back+14)%7) != *schedule.Weekday {
			continue
		}
		date := time.Date(today.year, time.Month(today.month), today.day-back, 0, 0, 0, 0, time.UTC)
		slot := instant(localDate{date.Year(), int(date.Month()), date.Day()}, hour, minute, location)
		if slot <= now {
			return slot, nil
		}
	}
	return 0, errors.New("improvement: no pattern review slot found")
}

// ReviewDue returns the slot a scheduled pattern review is due for, if one is: the latest slot at or before
// `now`, when it passed after the schedule was set and after the last period ended (lastPeriodEnd nil when
// there was none). A slot is due once: the period it opens ends at it.
func ReviewDue(schedule Schedule, lastPeriodEnd *int64, now int64) (*int64, error) {
	slot, err := LatestSlot(schedule.PatternSchedule, now)
	if err != nil {
		return nil, err
	}
	if slot > schedule.SetAt && (lastPeriodEnd == nil || slot > *lastPeriodEnd) {
		return &slot, nil
	}
	return nil, nil
}
