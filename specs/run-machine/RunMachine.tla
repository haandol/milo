----------------------------- MODULE RunMachine -----------------------------
(***************************************************************************)
(* Milo's run state machine and the coordination around it: the dispatcher *)
(* passes, the per-run conductor (one Step Functions execution each), the  *)
(* conductor step invocations (Lambda), the Code Runtime executions and    *)
(* the people who cancel work or move its ticket.                          *)
(*                                                                         *)
(* Sources (paths in the repository):                                      *)
(*   server/crates/control (the dispatcher's passes and their schedule)    *)
(*   server/crates/runs                                                    *)
(*     advance, step_plan, reassign, release_conductor                     *)
(*     judge_stops, judge_stop                                             *)
(*     dispatch, claim_queued, start_conductor, conductors_ended           *)
(*     execute (the termination grace), started                            *)
(*     cancel, resume, confirm_ends                                        *)
(*   server/crates/runtime-client/src/jobs.rs (send_and_follow, reattach)  *)
(*   server/crates/ports/src/conductors.rs (time constants)                *)
(*   packages/infra/src/compute.ts (the conductor state machine)           *)
(*   packages/infra/src/contracts.ts (CONDUCTOR_WAIT_SECONDS)              *)
(*                                                                         *)
(* ABSTRACTIONS (what this model leaves out or simplifies)                 *)
(*                                                                         *)
(* Time.  A discrete clock.  One Tick is one time unit (the .cfg picks the *)
(* unit; RunMachine.cfg uses 15 s).  Nothing stores absolute instants:     *)
(* every instant is kept relative to now, as an age (time since) or a      *)
(* countdown (time until), capped where the cap no longer changes any      *)
(* decision.  That keeps the state space finite without bounding how long  *)
(* a behaviour runs.  Timers with an upper bound (the schedule's minute,   *)
(* the Step Functions Wait states, a conductor's first step, a pass that   *)
(* stays for a known deadline, a step that must progress) are URGENT: Tick *)
(* is disabled while one of them is due, so they fire no later than their  *)
(* bound.  This is how fairness of the scheduled pass and of conductor     *)
(* steps is expressed, and it turns the bounded-response requirements (the *)
(* 30-second stop guarantee, the next-tick ticket re-read) into state      *)
(* invariants over the ages (Lamport, "Real Time is Really Simple").  A    *)
(* deadlock TLC reports is a time lock: a due action that cannot happen.   *)
(* The takeover delay (CONDUCTOR_TAKEOVER_MS) is not timed: a recorded     *)
(* conductor may become old enough to replace at any time, which allows    *)
(* every replacement the code makes and earlier ones.                      *)
(*                                                                         *)
(* Store.  Every canonical write is one atomic action, conditional on what *)
(* it read, as the store's serializable transactions are                   *)
(* (canonical-commit/CanonicalCommit.tla checks that they are).  A         *)
(* dispatcher tick (judge_stops, confirm_ends, dispatch with its own       *)
(* judge_stops and claim) is one atomic action: each of its writes is      *)
(* conditional, so interleaving a step between two of them adds no outcome *)
(* the conditional writes do not already order.  The ticket re-read lands, *)
(* and claims, in actions of its own, as in the code.  The conductor step, *)
(* whose interleaving the fencing depends on, is split into the phases its *)
(* separate transactions and runtime calls make.                           *)
(*                                                                         *)
(* Identities.  Conductors, step invocations and executions live in a few  *)
(* slots that are reused once nothing refers to them; the code's UUIDs are *)
(* never reused, but an identity nothing refers to cannot be told apart.   *)
(* So rounds, resumes and steps are unbounded; only how many exist at once *)
(* is.                                                                     *)
(*                                                                         *)
(* Scope.  One project, polling interval = the schedule's minute, so every *)
(* scheduled pass ticks the project.  All runs belong to one logical       *)
(* change (one repository writer reservation); each has its own allowance. *)
(* Only cancellation and the ticket's hold stop work: the end of the       *)
(* active-time allowance follows the same judge_stops / grace path as a    *)
(* cancellation whose announcement was lost.  A round's result is one of   *)
(* completed / awaiting_user / failed; rounds, budgets, worker_waiting,    *)
(* usage_unknown, restart recovery, the sweep of orphaned executions,      *)
(* control jobs and tracker polls are not modelled.  Publication is        *)
(* modelled only as the status moves it makes on a finished run            *)
(* (completed/failed <-> awaiting_external).  The running-executions list  *)
(* (ConductorPort::live) is always readable and never lags.  A step        *)
(* invocation that fails, or stalls while it holds the run, is not         *)
(* modelled; a conductor execution that ends abnormally (its invocation,   *)
(* if any, finishing its step), a retried task whose earlier invocation    *)
(* still runs, a step whose writes are lost to contention and a start the  *)
(* Code Runtime refuses are, behind constants.  What makes it refuse, the  *)
(* session's last task, is session-share/SessionShare.tla's.  Contention   *)
(* may go on for ever, so StopBound is not claimed with it: a stop is      *)
(* recorded as soon as a write gets through.                               *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
  Runs,          \* the runs, all of one logical change
  NoRun,         \* a model value: "no run"
  Grace,         \* domain::TERMINATION_GRACE_MS (30 s)
  Wait,          \* CONDUCTOR_WAIT_SECONDS, the Pause state between steps (10 s)
  FirstStep,     \* ports::CONDUCTOR_FIRST_STEP_MS (10 s)
  Rejudge,       \* ports::LISTED_REJUDGE_MS (10 s)
  Poll,          \* control's SCHEDULE_MS = the polling interval (60 s)
  Handoff,       \* control's HANDOFF_MS (5 s)
  RetryWait,     \* the first infrastructure retry delay (10 s)
  Conds,         \* slots for conductors, step invocations and executions: how
  Invs,          \* many of each may exist at once (a slot is reused once
  Execs,         \* nothing refers to it any more; see Bounds)
  NoC, NoI, NoE, \* model values: no conductor, no invocation, no execution
  MaxLosses,     \* conductor executions that may end abnormally in one behaviour
  WatchDeadlines, \* TRUE: the code (fixed for README finding 2) -- a judgement that
                 \* hands work to a conductor it (re)started judges again, as for a
                 \* listed one, and a pass a notification starts that learns of a
                 \* stop or grace end stays until the scheduled pass after it;
                 \* FALSE: the code before that fix
  Retries,       \* whether Step Functions may retry a task whose invocation still runs
  Tickets,       \* whether people move the ticket in and out of the work states
  Publication,   \* whether finished runs move through publication outcomes
  Contention,    \* whether the canonical writes of a step may lose every attempt to other
                 \* writers (domain::WriteContention): the step leaves the run as it stands and
                 \* the next one goes on; a completed change is published by the step that
                 \* completed it or by a later one
  Refusals,      \* whether the Code Runtime may refuse a start before it runs (a confirmed
                 \* rejection): the step settles the record as never started and retries the run
  Mutation,      \* "none", or the name of a deliberately broken rule (see README)
  StartGuard     \* TRUE: the code (fixed for README finding 1) -- a step marks its
                 \* Prepared record Sent, and sends it, only while that record is
                 \* still Prepared, the step the run's current one and the run still
                 \* running it, and a step's late failure never rewrites a run that
                 \* ended; FALSE: the code before that fix, whose Sent write had no
                 \* such condition

ASSUME Grace > Wait /\ FirstStep <= Grace /\ Poll > Grace

None == 999                \* an absent age (judged)
Statuses == {"absent", "queued", "running", "awaiting_user", "awaiting_external",
             "completed", "failed", "cancelled", "unknown"}
Ended == {"completed", "failed", "cancelled"}   \* domain::ENDED_STATUSES
Outcomes == {"ok", "lost", "fail"}              \* a Step Functions start: confirmed,
                                                \* started with its answer lost, not started
StopCap == Poll + Handoff + Grace + 2           \* ages beyond this decide nothing
Min(a, b) == IF a < b THEN a ELSE b
Max(a, b) == IF a > b THEN a ELSE b

VARIABLES
  run,       \* the canonical run records
  sfn,       \* conductors: their Step Functions executions
  inv,       \* conductor step invocations (Lambda)
  exec,      \* Code Runtime execution records and whether the work runs
  overflow,  \* an allocation found no free slot (the state is not expanded)
  sched,     \* time until the next scheduled dispatcher pass
  spass,     \* the scheduled pass while it stays for a known deadline
  npass,     \* a notified pass while it stays (one at a time: an abstraction)
  notice,    \* a change announcement on its way (Cancel announces)
  endNotice, \* conductor executions whose end event is on its way
  ticket,    \* the source ticket: out of the work states, and whether a
             \* scheduled pass came since it left them
  stale,     \* latched: a step that was not the run's current one wrote the run
  reads,     \* the scheduled pass's ticket re-read: "idle", "out" (under way), "landed"
  losses     \* conductor executions that ended abnormally so far

vars == <<run, sfn, inv, exec, overflow, sched, spass, npass,
          notice, endNotice, ticket, stale, reads, losses>>

RunInit == [st |-> "absent", cancel |-> FALSE, hold |-> FALSE, stopAge |-> 0,
            judged |-> None, cond |-> NoC, conf |-> FALSE, cend |-> FALSE, step |-> NoI,
            old |-> FALSE, workId |-> NoE, retry |-> FALSE, retryDue |-> 0, unpub |-> FALSE]
SfnInit == [st |-> "none", t |-> 0, run |-> NoRun, inv |-> NoI]
InvInit == [c |-> NoC, ph |-> "idle", e |-> NoE, timely |-> FALSE, dl |-> 0]
Done == [InvInit EXCEPT !.ph = "done"]   \* a finished invocation keeps nothing
\* rec "refused" is a record stored as Sent whose start the runtime refused: nothing of it runs.
ExecInit == [run |-> NoRun, rec |-> "unused", live |-> FALSE]

TypeOK ==
  /\ \A r \in Runs : run[r].st \in Statuses /\ run[r].cond \in Conds \cup {NoC}
                     /\ run[r].workId \in Execs \cup {NoE} /\ run[r].step \in Invs \cup {NoI}
  /\ \A c \in Conds : sfn[c].st \in {"none", "starting", "stepping", "pause", "waituntil", "done"}
  /\ \A i \in Invs : inv[i].ph \in {"idle", "take", "plan", "rec", "create", "mark",
                                    "attach", "follow", "stopwait", "refused", "retry", "publish",
                                    "end", "done"}
  /\ \A e \in Execs : exec[e].rec \in {"unused", "none", "prepared", "sent", "refused", "finished"}

Init ==
  /\ run = [r \in Runs |-> RunInit]
  /\ sfn = [c \in Conds |-> SfnInit]
  /\ inv = [i \in Invs |-> InvInit]
  /\ exec = [e \in Execs |-> ExecInit]
  /\ overflow = FALSE
  /\ sched = Poll
  /\ spass = [on |-> FALSE, wake |-> 0]
  /\ npass = [on |-> FALSE, wake |-> 0, left |-> 0, age |-> 0]
  /\ notice = FALSE /\ endNotice = {}
  /\ ticket = [out |-> FALSE, ticked |-> FALSE]
  /\ stale = FALSE
  /\ reads = "idle"
  /\ losses = 0

-----------------------------------------------------------------------------
(* Shared judgements of the canonical record                               *)

\* occupies_slot: running work and work whose end is unconfirmed keep the
\* logical change's single write reservation (and their place).
Occupies(R) == R.st = "running" \/ (R.st = "unknown" /\ Mutation # "no_unknown_reservation")
WriterBusy(R0, r) == \E r2 \in Runs : r2 # r /\ Occupies(R0[r2])
\* must_stop: conducted running work whose recorded stop has come.
MustStop(R) == R.st = "running" /\ R.cond # NoC /\ R.cancel
\* A recorded stop: the person's cancellation clears a hold; the hold's
\* stop never replaces an earlier one (rules::budget::cancellation_requested).
Stopped(R, byHold) ==
  IF R.cancel THEN [R EXCEPT !.hold = byHold /\ R.hold]
  ELSE [R EXCEPT !.cancel = TRUE, !.hold = byHold, !.stopAge = 0, !.judged = None]
\* How stopped work ends: cancelled (stage held when only the hold stopped it).
EndCancelled(R) == [R EXCEPT !.st = "cancelled", !.retry = FALSE]
Listed(S, c) == S[c].st \notin {"none", "done"}    \* ConductorPort::live

\* A run record with the fields that no longer decide anything reset: stop
\* ages once the run neither runs nor waits for its end to be confirmed, the
\* execution it names once it no longer executes (a claim clears it before
\* it is used again), the conductor's flags once no conductor is recorded.
\* Every run write goes through it; it merges states no behaviour tells apart.
Canon(R) ==
  LET R1 == IF R.st \in {"running", "unknown"} THEN R
            ELSE [R EXCEPT !.stopAge = 0, !.judged = None, !.workId = NoE]
  IN IF R1.cond = NoC THEN [R1 EXCEPT !.conf = FALSE, !.cend = FALSE, !.step = NoI, !.old = FALSE] ELSE R1
CanonAll(F) == [r \in Runs |-> Canon(F[r])]

\* Identities are never reused in the code (UUIDs).  A slot here is reused
\* only once nothing refers to it any more, which no behaviour can tell apart.
Active(i) == inv[i].ph \notin {"idle", "done"}
FreeC(W) == {c \in Conds : W.sfn[c].st \in {"none", "done"} /\ c \notin endNotice
                           /\ \A r \in Runs : W.run[r].cond # c
                           /\ \A i \in Invs : Active(i) => inv[i].c # c}
FreeI == {i \in Invs : ~Active(i) /\ \A r \in Runs : run[r].step # i
                      /\ \A c \in Conds : sfn[c].inv # i}
FreeE == {e \in Execs : ~exec[e].live /\ \A r \in Runs : run[r].workId # e
                       /\ \A i \in Invs : Active(i) => inv[i].e # e}
Least(S) == CHOOSE x \in S : TRUE   \* which free slot is irrelevant (SYMMETRY)

-----------------------------------------------------------------------------
(* The dispatcher, as functions of a world W = [run, sfn, overflow, due]. *)
(* A tick composes them; o is the outcome of the starts it makes.          *)

\* start_conductor: start (idempotent for a running execution, an error for
\* a closed one), then confirm it on the run if the run still names it.
StartC(W, r, c, o) ==
  LET started == W.sfn[c].st = "none" /\ o \in {"ok", "lost"}
      exists == W.sfn[c].st \notin {"none", "done"}
      confirm == o = "ok" /\ (started \/ exists) /\ W.run[r].cond = c
  IN [W EXCEPT !.sfn[c] = IF started THEN [@ EXCEPT !.st = "starting", !.t = FirstStep] ELSE @,
               !.run[r].conf = IF confirm THEN TRUE ELSE @]

\* new_conductor + start_conductor (reassign, or a claim).
Recorded(W, r) ==
  IF FreeC(W) = {} THEN [W EXCEPT !.overflow = TRUE]
  ELSE LET c == Least(FreeC(W)) IN
       [W EXCEPT !.run[r].cond = c, !.run[r].conf = FALSE, !.run[r].cend = FALSE,
                 !.run[r].step = NoI, !.run[r].old = FALSE, !.sfn[c] = [SfnInit EXCEPT !.run = r]]
Reassign(W, r, o) ==
  LET W1 == Recorded(W, r) IN IF W1.overflow THEN W1 ELSE StartC(W1, r, W1.run[r].cond, o)

\* judge_stops for one run (judge_stop).  H is the horizon: how long until
\* the dispatcher surely judges again (0 for dispatch's own).
\* W.due keeps the earliest next judgement the run asks for (its answer).
Due(W, d) == [W EXCEPT !.due = Min(@, d)]
JudgeRun(W, r, H, o) ==
  LET R == W.run[r]
      c == R.cond
      j == IF R.judged = None THEN 0 ELSE R.judged     \* judged_stop: recorded once
      W1 == [W EXCEPT !.run[r].judged = j]
      graceLeft == Grace - R.stopAge                   \* graceEnd - now
      \* The deadline: the grace end, or 30 s after a first judgement at or after it
      \* (the mutation deadline_from_judgement always counts from the judgement).
      deadlineLeft == IF R.stopAge - j >= Grace \/ Mutation = "deadline_from_judgement" THEN Grace - j ELSE graceLeft
      startable == deadlineLeft >= FirstStep           \* a new conductor's first step comes in time
      Unfollowed(W2) ==                                \* nobody follows it: marked once its grace ends before the horizon
        IF graceLeft > H THEN Due(W2, graceLeft)
        ELSE [W2 EXCEPT !.run[r].st = "unknown", !.run[r].retry = FALSE]
      Again(W2) == Due(W2, IF deadlineLeft > 0 THEN Min(Rejudge, deadlineLeft) ELSE Rejudge)
      \* Followed by a conductor this judgement (re)started: the code judges it
      \* again only once a later judgement finds it listed (finding 2).
      Handed(W2) == IF WatchDeadlines THEN Again(W2) ELSE W2
  IN
  IF ~MustStop(R) THEN W
  ELSE IF ~R.conf THEN
         LET W2 == IF startable THEN StartC(W1, r, c, o) ELSE W1
         IN IF W2.run[r].conf THEN Handed(W2) ELSE Unfollowed(W2)
  ELSE IF R.cend \/ ~Listed(W.sfn, c) THEN
         LET W2 == IF startable THEN Reassign(W1, r, o) ELSE W1
         IN IF W2.overflow THEN W2
            ELSE IF startable /\ W2.run[r].conf THEN Handed(W2) ELSE Unfollowed(W2)
  \* A conductor the running executions list follows it; judged again soon.
  ELSE Again(W1)

RECURSIVE Fold(_, _, _)
Fold(Op(_, _), W, S) == IF S = {} THEN W
                        ELSE LET r == CHOOSE x \in S : TRUE IN Fold(Op, Op(W, r), S \ {r})

JudgeStops(W, H, o) == Fold(LAMBDA W0, r : JudgeRun(W0, r, H, o), [W EXCEPT !.due = None], Runs)
\* A scheduled pass's own judgement (the mutation no_scheduled_judge drops it).
SJudge(W, H, o) == IF Mutation = "no_scheduled_judge" THEN [W EXCEPT !.due = None] ELSE JudgeStops(W, H, o)

\* conductors_ended: the end event of a conductor execution is recorded.
EndsRecorded(W, ended) ==
  [W EXCEPT !.run = [r \in Runs |-> IF W.run[r].cond \in ended THEN [W.run[r] EXCEPT !.cend = TRUE]
                                    ELSE W.run[r]]]

\* confirm_ends: work whose end was unconfirmed ends once no execution of it
\* runs (ended_record; an administrator's settlement has the same guard).
ConfirmEnds(W) ==
  [W EXCEPT !.run = [r \in Runs |->
     IF W.run[r].st = "unknown"
        /\ (Mutation = "confirm_without_end" \/ \A e \in Execs : exec[e].run = r => ~exec[e].live)
     THEN (IF W.run[r].cancel THEN EndCancelled(W.run[r]) ELSE [W.run[r] EXCEPT !.st = "awaiting_user"])
     ELSE W.run[r]]]

\* The runner settles the Prepared records of the run it observes as Finished,
\* never started (runtime-client's observe_record), before confirm_ends ends
\* the run.  The pass applies this to exec with the run's world.
Settled(W) ==
  [e \in Execs |-> IF exec[e].rec = "prepared" /\ exec[e].run # NoRun /\ W.run[exec[e].run].st = "unknown"
                     THEN [exec[e] EXCEPT !.rec = "finished"] ELSE exec[e]]

\* dispatch's pass over recorded conductors: unconfirmed starts are repeated,
\* and a confirmed conductor recorded long enough ago (old) that no longer runs is
\* replaced (or dropped for work that no longer needs one).  Work that has to
\* stop is left to judge_stops.
DispatchRun(W, r, o) ==
  LET R == W.run[r] IN
  IF R.cond = NoC THEN W
  ELSE IF ~R.conf THEN (IF MustStop(R) THEN W ELSE StartC(W, r, R.cond, o))
  ELSE IF ~R.old \/ MustStop(R) THEN W
  ELSE IF ~R.cend /\ Listed(W.sfn, R.cond) THEN W
  \* Work that goes on, or a completed change still to be published (is_unpublished).
  ELSE IF R.st = "running" \/ (R.st = "queued" /\ R.retry) \/ (R.unpub /\ Mutation # "drop_unpublished")
       THEN Reassign(W, r, o)
  ELSE [W EXCEPT !.run[r].cond = NoC, !.run[r].conf = FALSE, !.run[r].cend = FALSE, !.run[r].step = NoI]

\* dispatch before its claim: the conductors, then its own judge_stops (now),
\* whose answer is the pass's next judgement; queued work without a
\* conductor whose cancellation is recorded ends.
Dispatched(W, o1, o2) ==
  LET W1 == Fold(LAMBDA W0, x : DispatchRun(W0, x, o2), W, Runs)
      W2 == JudgeStops(W1, 0, o1)
  IN [W2 EXCEPT !.run = [x \in Runs |->
        IF W2.run[x].st = "queued" /\ W2.run[x].cond = NoC /\ W2.run[x].cancel
        THEN EndCancelled(W2.run[x]) ELSE W2.run[x]]]

\* claim_queued: one eligible run is claimed for a new conductor, after a fresh
\* read of its ticket, within the logical change's writer reservation.
Claimable(W, r) ==
  LET R == W.run[r] IN
  R.st = "queued" /\ R.cond = NoC /\ ~(R.retry /\ R.retryDue > 0) /\ ~R.cancel /\ ~ticket.out
  /\ ~WriterBusy(W.run, r)
ClaimCands(W) == LET cs == {r \in Runs : Claimable(W, r)} IN IF cs = {} THEN {NoRun} ELSE cs
Claim(W, r, o) ==
  IF r = NoRun THEN W
  ELSE Reassign([W EXCEPT !.run[r].st = "running", !.run[r].workId = NoE, !.run[r].retry = FALSE], r, o)

\* The ticket re-read of a scheduled pass: a ticket out of the work states
\* holds its work (stop intent on what has not ended); a ticket back in the
\* work states releases held work, which resumes (resume_held).
TicketRead(W) ==
  IF Mutation = "no_ticket_reread" THEN W
  ELSE [W EXCEPT !.run = [r \in Runs |->
    LET R == W.run[r] IN
    IF ticket.out /\ R.st \in {"queued", "running", "unknown"} THEN Stopped(R, TRUE)
    ELSE IF ~ticket.out /\ R.st = "cancelled" /\ R.hold
         THEN [R EXCEPT !.st = "queued", !.cancel = FALSE, !.hold = FALSE, !.cond = NoC, !.cend = FALSE,
                        !.conf = FALSE, !.step = NoI, !.retry = FALSE, !.stopAge = 0, !.judged = None]
    ELSE R]]

\* The longest a pass a notification starts stays with WatchDeadlines: its
\* grace-long stay and a schedule minute more (control's expect_stop).
PassCap == Grace + Handoff + Poll + Handoff

Off == [on |-> FALSE, wake |-> 0]
NOff == [on |-> FALSE, wake |-> 0, left |-> 0, age |-> 0]
World == [run |-> run, sfn |-> sfn, overflow |-> overflow, due |-> None]
Apply(W) == /\ run' = CanonAll(W.run) /\ sfn' = W.sfn /\ overflow' = W.overflow

\* A scheduled pass (dispatch_pass, not notified): one tick of the due
\* project -- the ticket re-read, judge_stops, confirm_ends, dispatch -- then
\* it stays only for a deadline its last judgement knows of before the next
\* scheduled pass, and ends.
ScheduledPass ==
  /\ sched = 0
  /\ \E o1, o2 \in Outcomes :
       LET W1 == SJudge(World, Poll + Handoff, o1)
           W2 == ConfirmEnds(W1)
           W3 == Dispatched(W2, o1, o2)
       IN \E r \in ClaimCands(W3) :
            LET W4 == Claim(W3, r, o2)
                wake == W3.due
                stays == IF Mutation = "idle_pass_waits" THEN TRUE ELSE wake < Poll
            IN /\ Apply(W4)
               /\ exec' = Settled(W1)
               /\ spass' = IF stays THEN [on |-> TRUE, wake |-> IF wake < Poll THEN wake ELSE Poll - 1] ELSE Off
  /\ sched' = Poll
  /\ reads' = IF Mutation = "no_ticket_reread" THEN "idle" ELSE "out"
  /\ ticket' = [ticket EXCEPT !.ticked = @ \/ ticket.out]
  /\ UNCHANGED <<inv, npass, notice, endNotice, stale>>

\* The re-read of the tickets with work, which the pass started beside its
\* tick, lands: its writes (TicketRead), then, when it changed work, a tick
\* of its own that judges and claims.
ReadLands ==
  /\ reads = "out"
  /\ LET W1 == TicketRead(World) IN
     /\ Apply(W1)
     /\ reads' = IF W1.run = run THEN "idle" ELSE "landed"
  /\ UNCHANGED <<inv, exec, sched, spass, npass, notice, endNotice, ticket, stale>>

ClaimTick ==
  /\ reads = "landed"
  /\ \E o1, o2 \in Outcomes :
       LET W1 == Dispatched(SJudge(World, sched + Handoff, o1), o1, o2) IN
       \E r \in ClaimCands(W1) :
         LET wake == W1.due
             stays == IF Mutation = "idle_pass_waits" THEN sched > 1 ELSE wake < sched
         IN /\ Apply(Claim(W1, r, o2))
            /\ spass' = IF stays THEN [on |-> TRUE, wake |-> IF wake < sched THEN wake ELSE Max(sched - 1, 0)] ELSE Off
  /\ reads' = "idle"
  /\ UNCHANGED <<inv, exec, sched, npass, notice, endNotice, ticket, stale>>

\* The staying scheduled pass judges each stop or grace end when it comes.
ScheduledJudge ==
  /\ spass.on /\ spass.wake = 0
  /\ \E o \in Outcomes :
       LET W1 == SJudge(World, sched + Handoff, o)
           wake == W1.due
           stays == IF Mutation = "idle_pass_waits" THEN sched > 1 ELSE wake < sched
       IN /\ Apply(W1)
          /\ spass' = IF stays THEN [on |-> TRUE, wake |-> IF wake < sched THEN wake ELSE Max(sched - 1, 0)] ELSE Off
  /\ UNCHANGED <<inv, exec, sched, npass, notice, endNotice, ticket, stale, reads>>

\* A notification starts a pass of one tick without project ticks (the
\* conductor step serves it), which stays judging for a grace and a handoff.
NotifiedPass ==
  /\ notice \/ endNotice # {}
  /\ \E o1, o2 \in Outcomes :
       LET W0 == JudgeStops(EndsRecorded(World, endNotice), Poll + Handoff, o1)
           W1 == ConfirmEnds(W0)
           W2 == Dispatched(W1, o1, o2)
       IN \E r \in ClaimCands(W2) :
            LET W3 == Claim(W2, r, o2)
                wake == W2.due
                \* How long the pass may stay: a grace and a handoff, and with WatchDeadlines,
                \* once it knows of a stop or grace end, until the scheduled pass after now
                \* (control's expect_stop: now + SCHEDULE_MS + HANDOFF_MS, never past PassCap).
                life == IF WatchDeadlines /\ wake # None THEN Max(Grace + Handoff, Min(Poll + Handoff, PassCap))
                        ELSE Grace + Handoff
                stays == IF Mutation = "idle_pass_waits" THEN TRUE ELSE wake < life
            IN /\ Apply(W3)
               /\ exec' = Settled(W0)
               /\ npass' = IF stays THEN [on |-> TRUE, left |-> life, age |-> 0,
                                         wake |-> IF wake < life THEN wake ELSE life - 1]
                            ELSE NOff
  /\ notice' = FALSE /\ endNotice' = {}
  /\ UNCHANGED <<inv, sched, spass, ticket, stale>>

NotifiedJudge ==
  /\ npass.on /\ npass.wake = 0 /\ npass.left > 0
  /\ \E o \in Outcomes :
       \* Its horizon: the next minute of its own schedule (phase: its start) and a handoff.
       LET W1 == JudgeStops(World, Poll * ((npass.age \div Poll) + 1) - npass.age + Handoff, o)
           wake == W1.due
           life == IF WatchDeadlines /\ wake # None THEN Max(npass.left, Min(Poll + Handoff, PassCap - npass.age))
                   ELSE npass.left
           stays == IF Mutation = "idle_pass_waits" THEN npass.left > 1 ELSE wake < life
       IN /\ Apply(W1)
          /\ npass' = IF stays THEN [npass EXCEPT !.left = life,
                                                 !.wake = IF wake < life THEN wake ELSE Max(life - 1, 0)]
                       ELSE NOff
  /\ UNCHANGED <<inv, exec, sched, spass, notice, endNotice, ticket, stale>>

NotifiedEnds ==
  /\ npass.on /\ npass.left = 0
  /\ npass' = NOff
  /\ UNCHANGED <<run, sfn, inv, exec, overflow, sched, spass, notice,
                 endNotice, ticket, stale>>

\* EventBridge may lose any notification (the announcement, the end event).
LoseNotice ==
  /\ notice \/ endNotice # {}
  /\ \/ notice /\ notice' = FALSE /\ UNCHANGED endNotice
     \/ \E c \in endNotice : endNotice' = endNotice \ {c} /\ UNCHANGED notice
  /\ UNCHANGED <<run, sfn, inv, exec, overflow, sched, spass, npass,
                 ticket, stale>>

-----------------------------------------------------------------------------
(* The conductor: a Step Functions execution per claimed run (compute.ts):  *)
(* Step -> Route -> Pause (Wait) | WaitUntil (retry due) | Done.            *)

\* Step Functions invokes the conductor step (first step, after a Pause or a
\* WaitUntil).  The first step comes within FirstStep of the start.
Invoke(c) ==
  /\ \/ sfn[c].st = "starting"
     \/ sfn[c].st \in {"pause", "waituntil"} /\ sfn[c].t = 0
  /\ IF FreeI = {} THEN overflow' = TRUE /\ UNCHANGED <<sfn, inv>>
     ELSE LET i == Least(FreeI) IN
          /\ sfn' = [sfn EXCEPT ![c].st = "stepping", ![c].inv = i]
          /\ inv' = [inv EXCEPT ![i] = [InvInit EXCEPT !.c = c, !.ph = "take", !.timely = TRUE]]
          /\ UNCHANGED overflow
  /\ UNCHANGED <<run, exec, sched, spass, npass, notice, endNotice,
                 ticket, stale>>

\* A retried state machine task: a second invocation of the same step while
\* the first still runs elsewhere (Lambda.ServiceException and the like).
RetriedTask(c) ==
  /\ Retries
  /\ sfn[c].st = "stepping" /\ FreeI # {}
  /\ LET i == Least(FreeI) IN
     /\ sfn' = [sfn EXCEPT ![c].inv = i]
     /\ inv' = [inv EXCEPT ![sfn[c].inv].timely = FALSE,
                           ![i] = [InvInit EXCEPT !.c = c, !.ph = "take", !.timely = TRUE]]
  /\ UNCHANGED <<run, exec, overflow, sched, spass, npass, notice, endNotice,
                 ticket, stale>>

\* A conductor execution ends abnormally (aborted, or failed in Step
\* Functions); its end is announced.  An invocation it was waiting for goes
\* on running in Lambda and finishes its step (a step that itself fails is
\* not modelled), but nothing routes its answer any more.
ConductorLost(c) ==
  /\ sfn[c].st \in {"starting", "stepping", "pause", "waituntil"}
  \* Not in the very instant its due step starts: on a discrete clock that
  \* coincidence is common, in real time it has no duration (an end just
  \* before the step is an end in the instant before, which this allows).
  /\ ~(sfn[c].st \in {"starting", "pause", "waituntil"} /\ sfn[c].t = 0)
  /\ losses < MaxLosses
  /\ sfn' = [sfn EXCEPT ![c].st = "done", ![c].t = 0, ![c].inv = NoI]
  /\ endNotice' = endNotice \cup {c}
  /\ UNCHANGED <<run, inv, exec, overflow, sched, spass, npass, notice, ticket, stale>>

-----------------------------------------------------------------------------
(* A conductor step invocation (advance), phase by phase.                  *)

RunOf(i) == sfn[inv[i].c].run
\* own: the run names this conductor and this invocation took it last.
Own(i) == run[RunOf(i)].cond = inv[i].c /\ run[RunOf(i)].step = i
\* A step invocation that must progress: the one Step Functions awaits, or
\* one that holds the run (a step that stalls holding it is a failed step,
\* which is not modelled).  A superseded invocation that does not hold the
\* run may act arbitrarily late.
Pressing(i) == Active(i) /\ (inv[i].timely \/ Own(i))

\* Every canonical write of a step checks own inside its transaction.
Guard(i) == Mutation = "no_fence" \/ Own(i)

\* The invocation answers; only the invocation a running conductor execution
\* awaits routes it.
Finish(i, next, until) ==
  LET c == inv[i].c IN
  /\ inv' = [inv EXCEPT ![i] = Done]
  /\ IF sfn[c].st = "stepping" /\ sfn[c].inv = i
     THEN /\ sfn' = [sfn EXCEPT ![c].st = CASE next = "continue" -> "pause"
                                            [] next = "wait" -> "waituntil"
                                            [] OTHER -> "done",
                                ![c].t = CASE next = "continue" -> Wait
                                           [] next = "wait" -> until
                                           [] OTHER -> 0,
                                ![c].inv = NoI]
          /\ endNotice' = IF next = "end" THEN endNotice \cup {c} ELSE endNotice
     ELSE UNCHANGED <<sfn, endNotice>>

\* A step whose check refuses it: another invocation of its conductor took
\* the run (it continues it), or the run no longer names its conductor.
Bail(i) == Finish(i, IF run[RunOf(i)].cond = inv[i].c THEN "continue" ELSE "end", 0)

\* A step write of the run (guarded); a write by a step that is not the
\* current one is latched in stale.
StepWrite(i, R) ==
  /\ run' = [run EXCEPT ![RunOf(i)] = Canon(R)]
  /\ stale' = (stale \/ ~Own(i))

\* record_failed_end: with StartGuard an end someone else recorded stands.
FailedEnd(i, R, R2) ==
  IF StartGuard /\ R.st \in Ended THEN UNCHANGED <<run, stale>> ELSE StepWrite(i, R2)

Frame == <<exec, overflow, sched, spass, npass, notice, ticket>>

\* Take: the invocation records itself as the step that advances the run.
Take(i) ==
  /\ inv[i].ph = "take"
  /\ LET r == RunOf(i) IN
     IF run[r].cond = inv[i].c
     THEN /\ run' = [run EXCEPT ![r].step = i]
          /\ inv' = [inv EXCEPT ![i].ph = "plan"]
          /\ UNCHANGED <<sfn, endNotice, stale>>
     ELSE /\ Finish(i, "end", 0) /\ UNCHANGED <<run, stale>>
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket>>

\* step_plan: how the step continues the run as it stands.
Plan(i) ==
  /\ inv[i].ph = "plan"
  /\ LET r == RunOf(i)
         R == run[r]
     IN
     IF ~Guard(i) THEN Bail(i) /\ UNCHANGED <<run, stale>>
     ELSE IF R.st = "queued" /\ R.retry THEN
       IF R.retryDue > 0 THEN Finish(i, "wait", R.retryDue) /\ UNCHANGED <<run, stale>>
       \* before_retry reads the ticket; the conductor's own claim then honours it.
       ELSE IF R.cancel \/ ticket.out
            THEN /\ StepWrite(i, EndCancelled(IF R.cancel THEN R ELSE Stopped(R, TRUE)))
                 /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
       ELSE IF WriterBusy(run, r)
            THEN inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<run, sfn, endNotice, stale>>
       ELSE /\ StepWrite(i, [R EXCEPT !.st = "running", !.retry = FALSE, !.workId = NoE])
            /\ inv' = [inv EXCEPT ![i].ph = "rec"] /\ UNCHANGED <<sfn, endNotice>>
     ELSE IF R.st = "running" THEN
       IF R.workId # NoE THEN inv' = [inv EXCEPT ![i].ph = "attach"] /\ UNCHANGED <<run, sfn, endNotice, stale>>
       \* Asked to stop before an execution was sent: it ends as its stop says.
       ELSE IF R.cancel THEN /\ StepWrite(i, EndCancelled(R))
                             /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
       ELSE inv' = [inv EXCEPT ![i].ph = "rec"] /\ UNCHANGED <<run, sfn, endNotice, stale>>
     \* An earlier step completed the change and ended before its publication left an outcome.
     ELSE inv' = [inv EXCEPT ![i].ph = IF R.unpub THEN "publish" ELSE "end"]
          /\ UNCHANGED <<run, sfn, endNotice, stale>>
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket>>

\* StepCallbacks::started: admission, cancellation and running status are
\* checked and the execution's identity is recorded on the run before it is sent.
Rec(i) ==
  /\ inv[i].ph = "rec"
  /\ LET r == RunOf(i)
         R == run[r]
     IN
     IF Guard(i) /\ R.st = "running" /\ ~R.cancel THEN
       IF FreeE = {} THEN /\ overflow' = TRUE
                          /\ UNCHANGED <<run, sfn, inv, exec, endNotice, stale>>
       ELSE LET e == Least(FreeE) IN
            /\ StepWrite(i, [R EXCEPT !.workId = e])
            /\ exec' = [exec EXCEPT ![e] = [run |-> r, rec |-> "none", live |-> FALSE]]
            /\ inv' = [inv EXCEPT ![i].ph = "create", ![i].e = e]
            /\ UNCHANGED <<sfn, endNotice, overflow>>
     ELSE IF Guard(i) /\ R.st = "running" /\ R.cancel THEN
       /\ StepWrite(i, EndCancelled(R))
       /\ inv' = [inv EXCEPT ![i].ph = "end"]
       /\ UNCHANGED <<exec, sfn, endNotice, overflow>>
     ELSE IF Guard(i) THEN /\ inv' = [inv EXCEPT ![i].ph = "end"]
                           /\ UNCHANGED <<run, exec, sfn, endNotice, overflow, stale>>
     ELSE /\ Bail(i) /\ UNCHANGED <<run, exec, overflow, stale>>
  /\ UNCHANGED <<sched, spass, npass, notice, ticket>>

\* The runner creates the execution record (Prepared) in the step's
\* transaction, which the step's check guards.
Create(i) ==
  /\ inv[i].ph = "create"
  /\ IF Guard(i)
     THEN /\ exec' = [exec EXCEPT ![inv[i].e].rec = "prepared"]
          /\ inv' = [inv EXCEPT ![i].ph = "mark"]
          /\ UNCHANGED <<sfn, endNotice>>
     ELSE Bail(i) /\ UNCHANGED exec
  /\ UNCHANGED <<run, overflow, sched, spass, npass, notice, ticket, stale>>

\* The runner records the execution as Sent and sends the start: the work
\* runs.  With StartGuard (runtime-client's mark_sent) the write is made
\* only on the Prepared record, under the step's check and the run's
\* (StepCallbacks::sending: running, naming this execution); otherwise nothing
\* is sent (StartRefused) and the step's failure is recorded as
\* record_failed_end records it.  Without it (the code before the fix) the
\* write went through whatever the record, step or run.
Sendable(i) ==
  LET R == run[RunOf(i)] e == inv[i].e IN
  exec[e].rec = "prepared" /\ Own(i) /\ R.st = "running" /\ R.workId = e
Mark(i) ==
  /\ inv[i].ph = "mark"
  /\ LET e == inv[i].e
         R == run[RunOf(i)]
     IN
     IF ~StartGuard \/ Sendable(i)
     THEN /\ \/ /\ exec' = [exec EXCEPT ![e].rec = "sent", ![e].live = TRUE]
                /\ inv' = [inv EXCEPT ![i].ph = "follow"]
             \/ /\ Refusals
                /\ exec' = [exec EXCEPT ![e].rec = "refused"]
                /\ inv' = [inv EXCEPT ![i].ph = "refused"]
          /\ UNCHANGED <<sfn, endNotice, run, stale>>
     \* Refused: the conflict is recorded as the step's failure while it is the
     \* current step of a run that has not ended (failed; cancelled when its stop
     \* is recorded), and nothing at all otherwise.
     ELSE /\ IF Own(i) /\ R.st \notin Ended
             THEN StepWrite(i, IF R.cancel THEN EndCancelled(R) ELSE [R EXCEPT !.st = "failed", !.retry = FALSE])
             ELSE UNCHANGED <<run, stale>>
          /\ inv' = [inv EXCEPT ![i].ph = "end"]
          /\ UNCHANGED <<exec, sfn, endNotice>>
  /\ UNCHANGED <<overflow, sched, spass, npass, notice, ticket>>

\* An infrastructure failure: schedule_retry parks the run for a retry, or,
\* when its stop is recorded, it ends as its stop says.
Retry(i) ==
  LET R == run[RunOf(i)] IN
  IF ~Guard(i) THEN Bail(i) /\ UNCHANGED <<run, stale>>
  ELSE IF R.cancel THEN /\ FailedEnd(i, R, EndCancelled(R))
                        /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
  ELSE /\ StepWrite(i, [R EXCEPT !.st = "queued", !.retry = TRUE, !.retryDue = RetryWait])
       /\ Finish(i, "wait", RetryWait)

\* The runtime refused the start before anything ran (send_and_follow, rejection; an
\* earlier task still in the session is one such refusal).  The record is settled as
\* Finished, whoever holds the run by now (clean_up, save, outside_step), and then the run
\* is parked for a retry as after any infrastructure failure.  A settling write that is
\* lost is not repeated.
Refused(i) ==
  /\ inv[i].ph = "refused"
  /\ \/ exec' = [exec EXCEPT ![inv[i].e].rec = "finished"]
     \/ Contention /\ UNCHANGED exec
  /\ inv' = [inv EXCEPT ![i].ph = "retry"]
  /\ UNCHANGED <<run, stale, sfn, endNotice, overflow, sched, spass, npass, notice, ticket>>
RetryRefused(i) ==
  /\ inv[i].ph = "retry"
  /\ LET R == run[RunOf(i)] IN
     IF Mutation = "refusal_fails" /\ Guard(i) /\ R.st \notin Ended /\ ~R.cancel
     THEN /\ StepWrite(i, [R EXCEPT !.st = "failed", !.retry = FALSE])
          /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
     ELSE Retry(i)
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket>>

\* A later step follows the execution an earlier step recorded (reattach):
\* never created -> retry; Prepared -> settled as Finished, never started
\* (close_unsent, outside_step), then retry; Sent -> followed.
Attach(i) ==
  /\ inv[i].ph = "attach"
  /\ LET e == run[RunOf(i)].workId IN
     IF e = NoE THEN Bail(i) /\ UNCHANGED <<run, exec, stale>>
     ELSE IF exec[e].rec \in {"none", "finished"} THEN Retry(i) /\ UNCHANGED exec
     ELSE IF exec[e].rec = "prepared"
          THEN /\ exec' = [exec EXCEPT ![e].rec = "finished"]
               /\ Retry(i)
     ELSE /\ inv' = [inv EXCEPT ![i].ph = "follow", ![i].e = e]
          /\ UNCHANGED <<run, sfn, exec, endNotice, stale>>
  /\ UNCHANGED <<overflow, sched, spass, npass, notice, ticket>>

\* Follow: the step looks at the run first.  A recorded stop aborts the work
\* (its grace counts from the stop, or from a first judgement after it); an
\* ended execution's result is accepted once; running work is left running
\* for the next step (a glance).
Follow(i) ==
  /\ inv[i].ph = "follow"
  /\ LET r == RunOf(i)
         R == run[r]
         e == inv[i].e
         late == R.judged # None /\ (R.stopAge - R.judged > Grace \/ Mutation = "deadline_from_judgement")
     IN
     IF ~Guard(i) THEN Bail(i) /\ UNCHANGED <<run, stale>>
     ELSE IF R.cancel THEN
       /\ inv' = [inv EXCEPT ![i].ph = "stopwait",
                             ![i].dl = IF late THEN Max(Grace - R.judged, 0) ELSE Max(Grace - R.stopAge, 0)]
       /\ UNCHANGED <<run, sfn, endNotice, stale>>
     \* A refused start, still recorded as Sent or settled since: a later step reads that the
     \* runtime has no such work, at once or in a later look, and retries the run.
     ELSE IF exec[e].rec \in {"refused", "finished"} /\ R.st = "running" THEN
       \/ Retry(i)
       \/ Finish(i, "continue", 0) /\ UNCHANGED <<run, stale>>
     ELSE IF ~exec[e].live /\ R.st = "running" THEN
       \E out \in {"completed", "awaiting_user", "failed"} :
         /\ StepWrite(i, [R EXCEPT !.st = out, !.unpub = Contention /\ out = "completed"])
         /\ inv' = [inv EXCEPT ![i].ph = IF Contention /\ out = "completed" THEN "publish" ELSE "end"]
         /\ UNCHANGED <<sfn, endNotice>>
     ELSE IF ~exec[e].live THEN inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<run, sfn, endNotice, stale>>
     ELSE Finish(i, "continue", 0) /\ UNCHANGED <<run, stale>>
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket>>

\* The step waits for the stopped work to end, until its grace is over:
\* ended -> cancelled (held); grace over -> unknown (termination_unknown),
\* record_failed_end.  Time passes only here.
StopWait(i) ==
  /\ inv[i].ph = "stopwait"
  /\ LET R == run[RunOf(i)] IN
     IF ~Guard(i) THEN Bail(i) /\ UNCHANGED <<run, stale>>
     ELSE IF ~exec[inv[i].e].live THEN /\ FailedEnd(i, R, EndCancelled(R))
                                       /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
     ELSE IF inv[i].dl = 0 THEN /\ FailedEnd(i, R, [R EXCEPT !.st = "unknown", !.retry = FALSE])
                                /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
     ELSE FALSE
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket>>

\* publish_change: the publication of a completed change leaves an outcome.  What it
\* writes outside, once, is ExternalWrite.tla's.
PublishChange(i) ==
  /\ inv[i].ph = "publish"
  /\ LET R == run[RunOf(i)] IN
     IF ~Guard(i) THEN Bail(i) /\ UNCHANGED <<run, stale>>
     ELSE /\ StepWrite(i, [R EXCEPT !.unpub = FALSE])
          /\ inv' = [inv EXCEPT ![i].ph = "end"] /\ UNCHANGED <<sfn, endNotice>>
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket>>

\* The step's next canonical write lost every attempt: nothing of it is stored, and
\* the step answers "continue" for the next one to go on from the run as it stands
\* (execute, advance).
Contended(i) ==
  /\ Contention
  /\ \/ inv[i].ph \in {"plan", "rec", "create", "mark", "attach", "follow", "retry", "publish"}
     \/ inv[i].ph = "stopwait" /\ (inv[i].dl = 0 \/ ~exec[inv[i].e].live)
  /\ Bail(i)
  /\ UNCHANGED <<run, stale, exec, overflow, sched, spass, npass, notice, ticket>>

\* The step ends the conductor: release_conductor (only the current step).
EndStep(i) ==
  /\ inv[i].ph = "end"
  /\ LET r == RunOf(i) IN
     run' = IF Own(i) THEN CanonAll([run EXCEPT ![r].cond = NoC]) ELSE run
  /\ Finish(i, "end", 0)
  /\ UNCHANGED <<exec, overflow, sched, spass, npass, notice, ticket, stale>>

\* A superseded step (a retried task's earlier invocation) may be slow --
\* nothing urges it, so it may act late -- or just stop.
Vanish(i) ==
  /\ inv[i].ph \notin {"idle", "done"} /\ ~Pressing(i)
  /\ inv' = [inv EXCEPT ![i] = Done]
  /\ UNCHANGED <<run, sfn, exec, overflow, sched, spass, npass, notice,
                 endNotice, ticket, stale>>

StepAction(i) == Take(i) \/ Plan(i) \/ Rec(i) \/ Create(i) \/ Mark(i) \/ Attach(i)
                 \/ Follow(i) \/ StopWait(i) \/ Refused(i) \/ RetryRefused(i) \/ PublishChange(i) \/ Contended(i) \/ EndStep(i)

-----------------------------------------------------------------------------
(* People, the ticket, the Code Runtime                                    *)

Enqueue(r) ==
  /\ run[r].st = "absent"
  /\ run' = [run EXCEPT ![r].st = "queued"]
  /\ UNCHANGED <<sfn, inv, exec, overflow, sched, spass, npass, notice,
                 endNotice, ticket, stale>>

\* cancel: running work moves to stopping with its stop
\* recorded; unknown work records it; other unfinished work ends at once.
\* The change is announced, and the announcement may be lost.
Cancel(r) ==
  /\ run[r].st \notin Ended \cup {"absent"}
  /\ ~(run[r].cancel /\ ~run[r].hold)
  /\ run' = CanonAll([run EXCEPT ![r] = IF @.st \in {"running", "unknown"} THEN Stopped(@, FALSE)
                                        ELSE EndCancelled([@ EXCEPT !.cancel = TRUE, !.hold = FALSE])])
  /\ notice' = TRUE
  /\ UNCHANGED <<sfn, inv, exec, overflow, sched, spass, npass, endNotice,
                 ticket, stale>>

\* resume: stopped work is queued again, without a conductor, while its
\* ticket is in the work states.
Resume(r) ==
  /\ run[r].st \in {"cancelled", "failed", "awaiting_user"}
     \/ (Mutation = "resume_unknown" /\ run[r].st = "unknown")
  /\ ~ticket.out
  /\ run' = CanonAll([run EXCEPT ![r].st = "queued", ![r].cancel = FALSE, ![r].hold = FALSE,
                                 ![r].cond = NoC, ![r].retry = FALSE])
  /\ UNCHANGED <<sfn, inv, exec, overflow, sched, spass, npass, notice, endNotice,
                 ticket, stale>>

\* Publication of a finished change run (outside this model's focus).
Publish(r) ==
  /\ Publication /\ ~run[r].unpub
  /\ \/ run[r].st \in {"completed", "failed"} /\ run' = CanonAll([run EXCEPT ![r].st = "awaiting_external"])
     \/ run[r].st = "awaiting_external"
        /\ \E s \in {"completed", "failed"} : run' = CanonAll([run EXCEPT ![r].st = s])
  /\ UNCHANGED <<sfn, inv, exec, overflow, sched, spass, npass, notice,
                 endNotice, ticket, stale>>

TicketMoves ==
  /\ Tickets
  /\ ticket' = [out |-> ~ticket.out, ticked |-> FALSE]
  /\ UNCHANGED <<run, sfn, inv, exec, overflow, sched, spass, npass, notice,
                 endNotice, stale>>

\* CONDUCTOR_TAKEOVER_MS (120 s) passes for a recorded conductor.  The delay is
\* abstracted: it may pass at any time after the record, which allows every
\* replacement the code makes and some earlier ones.
Matures(r) ==
  /\ run[r].cond # NoC /\ ~run[r].old
  /\ run' = [run EXCEPT ![r].old = TRUE]
  /\ UNCHANGED <<sfn, inv, exec, overflow, sched, spass, npass, notice, endNotice, ticket, stale>>

\* The work ends, on its own or after it was told to stop -- or never: a
\* termination that fails is a behaviour where this never happens.
ExecEnds(e) ==
  /\ exec[e].live
  /\ exec' = [exec EXCEPT ![e].live = FALSE]
  /\ UNCHANGED <<run, sfn, inv, overflow, sched, spass, npass, notice,
                 endNotice, ticket, stale>>

-----------------------------------------------------------------------------
(* Time                                                                    *)

\* What may not wait: due timers and the steps that must progress.
Urgent ==
  \/ sched = 0
  \/ reads # "idle"
  \/ spass.on /\ spass.wake = 0
  \/ npass.on /\ (npass.wake = 0 \/ npass.left = 0)
  \/ notice \/ endNotice # {}
  \/ \E c \in Conds : sfn[c].st \in {"starting", "pause", "waituntil"} /\ sfn[c].t = 0
  \/ \E i \in Invs : Pressing(i) /\ inv[i].ph \notin {"stopwait"}
  \/ \E i \in Invs : Pressing(i) /\ inv[i].ph = "stopwait"
                     /\ (inv[i].dl = 0 \/ ~exec[inv[i].e].live \/ ~Guard(i))

Dec(x) == IF x > 0 THEN x - 1 ELSE 0
Age(x, cap) == IF x < cap THEN x + 1 ELSE cap

Tick ==
  /\ ~Urgent
  /\ sched' = sched - 1
  /\ spass' = IF spass.on THEN [spass EXCEPT !.wake = Dec(@)] ELSE spass
  /\ npass' = IF npass.on THEN [npass EXCEPT !.wake = Dec(@), !.left = Dec(@), !.age = Min(@ + 1, PassCap)] ELSE npass
  /\ sfn' = [c \in Conds |-> IF sfn[c].st \in {"starting", "pause", "waituntil"}
                             THEN [sfn[c] EXCEPT !.t = Dec(@)] ELSE sfn[c]]
  /\ inv' = [i \in Invs |-> IF inv[i].ph = "stopwait" THEN [inv[i] EXCEPT !.dl = Dec(@)] ELSE inv[i]]
  /\ run' = [r \in Runs |->
               LET R == run[r] IN
               [R EXCEPT !.stopAge = IF R.st = "running" /\ R.cancel THEN Age(@, StopCap) ELSE @,
                         !.judged = IF R.st = "running" /\ R.judged # None THEN Age(@, StopCap) ELSE @,
                         !.retryDue = IF R.retry THEN Dec(@) ELSE 0]]
  /\ UNCHANGED <<exec, overflow, notice, endNotice, ticket, stale>>

\* The names below are the ones TLC prints in a counterexample.
Dropped == LoseNotice /\ UNCHANGED <<reads, losses>>
Elapse == Tick /\ UNCHANGED <<reads, losses>>
Pass == /\ \/ (ScheduledPass \/ ReadLands \/ ClaimTick \/ ScheduledJudge)
           \/ (NotifiedPass \/ NotifiedJudge \/ NotifiedEnds) /\ UNCHANGED reads
        /\ UNCHANGED losses
Conductor(c) == /\ \/ (Invoke(c) \/ RetriedTask(c)) /\ UNCHANGED losses
                   \/ ConductorLost(c) /\ losses' = losses + 1
                /\ UNCHANGED reads
Step(i) == (StepAction(i) \/ Vanish(i)) /\ UNCHANGED <<reads, losses>>
Person(r) == (Enqueue(r) \/ Cancel(r) \/ Resume(r) \/ Publish(r) \/ Matures(r)) /\ UNCHANGED <<reads, losses>>
Ticket == TicketMoves /\ UNCHANGED <<reads, losses>>
Runtime(e) == ExecEnds(e) /\ UNCHANGED <<reads, losses>>

Next ==
  \/ Dropped \/ Elapse \/ Pass \/ Ticket
  \/ \E c \in Conds : Conductor(c)
  \/ \E i \in Invs : Step(i)
  \/ \E r \in Runs : Person(r)
  \/ \E e \in Execs : Runtime(e)

Spec == Init /\ [][Next]_vars

\* Slots of one kind are interchangeable, and so are the runs: every
\* property treats them alike, and only safety is checked.
Symmetry == Permutations(Conds) \cup Permutations(Invs) \cup Permutations(Execs) \cup Permutations(Runs)

\* The explored state space: a state that used up an id bound is checked but
\* not expanded (TLC CONSTRAINT).
Bounds == ~overflow

-----------------------------------------------------------------------------
(* Properties (see README.md for the ADR sentence each one checks)         *)

\* P1 Fencing: no step that is not the run's current one ever wrote the run.
FencedWrites == ~stale

\* P1b A late step changes nothing: an execution record a current step
\* settled as never started (Finished) is never revived (its slot is only
\* reused for a new execution that a run records).
NoRevival ==
  [][\A e \in Execs : (exec[e].rec = "finished" /\ exec'[e].rec = "sent")
                       => \E r \in Runs : run'[r].workId = e /\ run[r].workId # e]_<<exec, run>>

\* P1c A refused start costs the run nothing but the retry: the step it was refused to never
\* records it as the run's failure.
RefusalRetried ==
  [][\A i \in Invs : (inv[i].ph = "retry" /\ Own(i) /\ run[RunOf(i)].st = "running")
                       => run'[RunOf(i)].st # "failed"]_<<run, inv, sfn>>

\* P2 One writer: at most one Code Runtime execution of the logical change
\* is active at any time.
OneWriter == Cardinality({e \in Execs : exec[e].live}) <= 1

\* P3 The 30-second stop guarantee.  Running work whose stop is recorded has
\* stopped (or is marked unknown) within Grace of the stop.  Only when no
\* pass judged it before its grace ended -- the stop's announcement and the
\* conductor end events lost or late -- the next tick judges it, at most one
\* polling interval after the stop, and the work has stopped or is marked
\* within Grace of that first judgement.
StopBound ==
  \A r \in Runs :
    LET R == run[r] IN
    (R.st = "running" /\ R.cancel) =>
      \/ R.stopAge <= Grace
      \/ IF R.judged = None THEN R.stopAge <= Poll + Handoff
         ELSE /\ R.stopAge - R.judged >= Grace
              /\ R.judged <= Grace /\ R.stopAge - R.judged <= Poll + Handoff

\* P3b A ticket moved out of the work states stops its running work at the
\* next tick: once the scheduled pass after the move has read the ticket
\* again, its running work has its stop recorded.  The pass comes within
\* one polling interval (it is urgent), so the intent is recorded by then.
TicketStops ==
  (ticket.out /\ ticket.ticked /\ reads = "idle") => \A r \in Runs : run[r].st = "running" => run[r].cancel

\* P4 Status transitions are those the code allows; nothing leaves an ended
\* status except a resume (failed, cancelled) and publication outcomes, and
\* unknown work leaves unknown only once no execution of it runs.
Allowed ==
  {<<"absent", "queued">>,
   <<"queued", "running">>, <<"queued", "cancelled">>,
   <<"running", "completed">>, <<"running", "awaiting_user">>, <<"running", "failed">>,
   <<"running", "cancelled">>, <<"running", "unknown">>, <<"running", "queued">>,
   <<"awaiting_user", "queued">>, <<"awaiting_user", "cancelled">>,
   <<"awaiting_external", "completed">>, <<"awaiting_external", "failed">>,
   <<"awaiting_external", "cancelled">>,
   <<"unknown", "cancelled">>, <<"unknown", "awaiting_user">>, <<"unknown", "failed">>,
   <<"completed", "awaiting_external">>,
   <<"failed", "queued">>, <<"failed", "awaiting_external">>,
   <<"cancelled", "queued">>}
Transitions ==
  [][\A r \in Runs : run'[r].st # run[r].st => <<run[r].st, run'[r].st>> \in Allowed]_run
UnknownEndsConfirmed ==
  [][\A r \in Runs : (run[r].st = "unknown" /\ run'[r].st # "unknown")
                       => \A e \in Execs : exec[e].run = r => ~exec'[e].live]_<<run, exec>>

\* P4b A completed change is published however often its writes are lost: until its
\* publication leaves an outcome, the run is completed and names a conductor, which
\* the dispatcher replaces once it no longer runs.
PublicationContinues == \A r \in Runs : run[r].unpub => run[r].st = "completed" /\ run[r].cond # NoC

\* P5 A pass ends after its due work and decides to stay only for a stop or
\* grace deadline it knows of: an idle system (no running work that has to
\* stop) keeps no pass waiting.  A pass that decided to wait keeps waiting
\* for that instant even if a step stopped the work meanwhile, so this is
\* checked at each decision (a pass's state set other than by Tick).
Decided(p, q) == q.on /\ q # p /\ ~(p.on /\ q.wake + 1 = p.wake)
IdlePasses ==
  [][(Decided(spass, spass') \/ Decided(npass, npass')) => \E r \in Runs : MustStop(run'[r])]_vars
=============================================================================
