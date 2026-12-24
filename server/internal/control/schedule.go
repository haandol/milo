package control

import (
	"context"
	"math"
	"sync"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/services"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

// ScheduledTick is when a project's next tick is due (milliseconds since the epoch; -Inf for at once), as its last
// tick scheduled it, and the polling interval it was scheduled by.
type ScheduledTick struct {
	Due      float64
	Interval float64
}

// projectTicks are each project's next tick, by the services the ticks ran on, as the process that runs the ticks
// scheduled them (see Ticked): once scheduled, a tick keeps its time whatever polling interval a MILO.md change
// applies later; that interval schedules the tick after it (Symphony SPEC 5.3.2, 16.2: the interval in effect as a
// tick ends schedules the next).
var projectTicks = struct {
	mu    sync.Mutex
	ticks map[*services.Services]map[string]ScheduledTick
}{ticks: map[*services.Services]map[string]ScheduledTick{}}

func scheduled(s *services.Services, projectID string) (ScheduledTick, bool) {
	projectTicks.mu.Lock()
	defer projectTicks.mu.Unlock()
	tick, ok := projectTicks.ticks[s][projectID]
	return tick, ok
}

func schedule(s *services.Services, projectID string, tick ScheduledTick) {
	projectTicks.mu.Lock()
	defer projectTicks.mu.Unlock()
	if projectTicks.ticks[s] == nil {
		projectTicks.ticks[s] = map[string]ScheduledTick{}
	}
	projectTicks.ticks[s][projectID] = tick
}

// NextTick is the next tick of the project as it was scheduled; for a project this process never ticked, at once
// (-Inf), by the polling interval in effect now.
func NextTick(ctx context.Context, s *services.Services, projectID string) (ScheduledTick, error) {
	if tick, ok := scheduled(s, projectID); ok {
		return tick, nil
	}
	operations, err := projectshandler.ProjectOperations(ctx, s.Ctx, projectID)
	if err != nil {
		return ScheduledTick{}, err
	}
	return ScheduledTick{Due: math.Inf(-1), Interval: operations.PollIntervalMS}, nil
}

// DueProjects are the active projects whose tick comes due before before — a project this process never ticked
// is due at once. A scheduled pass asks with the next scheduled pass's instant: a tick due before then would come
// late at that pass, so it runs now, and a project's ticks are never more than its polling interval apart (see
// DispatchPass).
func DueProjects(ctx context.Context, s *services.Services, before float64) (map[string]bool, error) {
	due := map[string]bool{}
	raws, err := s.Ctx.Store.List(ctx, "projects", nil)
	if err != nil {
		return due, err
	}
	var active, unscheduled []string
	for _, raw := range raws {
		var project cstore.Project
		if err := cstore.Decode("projects", raw, &project); err != nil {
			return due, err
		}
		if project.Status != cstore.ProjectStatusActive {
			continue
		}
		active = append(active, project.ID)
		if _, ok := scheduled(s, project.ID); !ok {
			unscheduled = append(unscheduled, project.ID)
		}
	}
	// The projects this process never ticked read their polling intervals at once (see NextTick).
	var current map[string]factory.EffectiveOperations
	if len(unscheduled) > 0 {
		if current, err = projectshandler.ProjectsOperations(ctx, s.Ctx, unscheduled); err != nil {
			return due, err
		}
	}
	for _, projectID := range active {
		tick, ok := scheduled(s, projectID)
		if !ok {
			tick = ScheduledTick{Due: math.Inf(-1), Interval: current[projectID].PollIntervalMS}
		}
		if tick.Due < before {
			due[projectID] = true
		}
	}
	return due, nil
}

// Ticked records that the projects due ticked for at — the scheduled instant of the pass that ran their tick — once
// their tick ran, and schedules each one's next tick one polling interval on, by the interval in effect now: a tick
// that could not take the lease is not recorded, so it stays due. Counting the scheduled instant rather than when
// the tick ran keeps a latency from stretching the interval. It is recorded after the tick's own steps, so an
// interval a MILO.md change applied by then times the next tick, and one applied later the tick after that.
func Ticked(ctx context.Context, s *services.Services, due []string, at float64) error {
	if len(due) == 0 {
		return nil
	}
	current, err := projectshandler.ProjectsOperations(ctx, s.Ctx, due)
	if err != nil {
		return err
	}
	for _, projectID := range due {
		operations := current[projectID]
		schedule(s, projectID, ScheduledTick{Due: at + operations.PollIntervalMS, Interval: operations.PollIntervalMS})
	}
	return nil
}
