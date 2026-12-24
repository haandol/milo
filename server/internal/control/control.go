// Package control is Milo's control plane over the composed API services: the control jobs that run long
// remote and model operations a request asked for (see Jobs), the dispatcher's pass of ticks (see DispatchPass),
// each run's conductor step that its Step Functions execution invokes (see ConductorStep), the Lambda entries of
// both (see Dispatch and Advance) and the local worker process that does their work in development (see
// RunWorker).
//
// Every write of the control plane is made under a lease the process holds in the canonical store: a tick's
// under the installation's controller lease, the work beside the ticks under the background lease, what the
// tracker reads beside the ticks land under the reads lease, and a conductor step's under its run's fence.
package control

import (
	observabilityhandler "github.com/haandol/milo/server/internal/api/features/observability/handler"
	"github.com/haandol/milo/server/internal/api/platform/ports"
)

// The leases of the control plane.
const (
	// ControllerLease is the lease a tick holds while its own steps run.
	ControllerLease = "controller"
	// BackgroundLease is the lease the work ticks start beside themselves — control jobs, factory-definition reads,
	// ticket write-back — holds while it runs, without the controller lease: only one process runs such work at a
	// time, and only a process that takes this lease afresh recovers the jobs an ended one left, while the ticks
	// of every process go on beside it.
	BackgroundLease = "controller-background"
	// ReadsLease is the lease a scheduled pass holds while it runs, for what the tracker reads beside its ticks
	// land: neither a tick nor the work beside the ticks of another process holds those writes back, and they hold
	// back neither. A pass that cannot take it, and a pass a notification starts, writes what its reads landed in
	// its next tick instead.
	ReadsLease = "controller-reads"
)

// The timing of the control plane, in milliseconds.
const (
	// LeaseMS is how long each acquisition or renewal of a lease holds it.
	LeaseMS = 60_000
	// RenewMS is how often a held lease is renewed.
	RenewMS = 10_000
	// LeaseWaitMS is how long a tick waits for the controller lease while another tick holds it — one an
	// announcement started, say, which holds it for its own steps only.
	LeaseWaitMS = 30_000
	// LeaseRetryMS is how often a tick asks for the controller lease again while it waits for it.
	LeaseRetryMS = 250
	// DispatchPassMS is how long, in all, a pass that has no tick left to run lets the work its ticks started
	// beside themselves go on before it detaches what can continue later and waits for the rest to end.
	DispatchPassMS = 120_000
	// ScheduleMS is the schedule's interval: EventBridge Scheduler starts a pass this often, and no project is
	// polled more often (domain/factory.FactoryPollMS), so a scheduled pass runs only the ticks due by its instant
	// and ends.
	ScheduleMS = 60_000
	// HandoffMS is how long before the next scheduled pass a pass ends at the latest — the reads beside its ticks
	// and the work it started beside them included — so its telemetry and the lease's release come before the
	// schedule invokes the dispatcher again, which its reserved concurrency of one would hold back; and how late
	// after its scheduled instant the next pass's first tick, which judges stops, comes at most.
	HandoffMS = 5_000
	// BusyJudgeMS is how often, at least, work that has to stop is judged beside a tick that holds the lease for
	// long — its provider reads — or a pass that waits for the work beside its ticks, and at each stop or grace end
	// it knows of.
	BusyJudgeMS = 10_000
	// OrphanAgeMS is how long an execution no step followed runs before it is ended: its run stopped while the
	// work kept running.
	OrphanAgeMS = 5 * 60_000
	// TerminationGraceMS is how long work told to stop has before its stop is judged unconfirmed, and how long a
	// process lets its jobs drain as it closes.
	TerminationGraceMS = 30_000
	// AnnounceWaitMS is how long a pass waits for the event bus to take its announcement.
	AnnounceWaitMS = 2_000
)

// HandoverSteps is how many steps a conductor takes before it hands its run to a new conductor, well inside the
// per-execution history limit of a Standard state machine (25,000 events, about nine per step).
const HandoverSteps = 2_000

// StepSliceMS is how long, at most, a conductor step follows its run's work before it ends and leaves the work
// running (see ports.StepSliceMS).
const StepSliceMS = ports.StepSliceMS

// TelemetryWait is how long an invocation waits for its queued telemetry to be sent before it returns.
const TelemetryWait = observabilityhandler.TelemetryWait
