---------------------------- MODULE SessionShare ----------------------------
(***************************************************************************)
(* The one work session that a request's modifying rounds share            *)
(* (server/crates/runtime-client: session_for, run, clean_up, stopped_use, *)
(* stop_token; server/crates/rt-app/src/runtime.rs start).                 *)
(*                                                                         *)
(* The session's compute holds the task of one start until it is stopped,  *)
(* and refuses any other start as a conflict.  Each attempt ends by        *)
(* asking for a stop, which may be lost.  AgentCore answers a stop whose   *)
(* client token it already processed without stopping anything.            *)
(*                                                                         *)
(* Step Functions may invoke a step again while its earlier invocation     *)
(* still runs.  Until an attempt is recorded as sent, the later step may   *)
(* begin an attempt of its own in the same session (RunMachine.tla has the *)
(* fencing that lets only the current one send).  Once it is sent, later   *)
(* steps follow it, and one overtaken there may ask for the same stop      *)
(* again at any later time.                                                *)
(*                                                                         *)
(* Outside the model: a start whose answer is lost, a failed probe, the    *)
(* session's idle timeout (which only frees it earlier), the removal of    *)
(* its workspace, sweep, and a step overtaken between the refusal of its   *)
(* start and its stop.                                                     *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  Rounds,        \* rounds the request needs
  MaxLosses,     \* stops that are lost
  MaxOvertakes,  \* steps overtaken before their start is sent
  Lingers,       \* whether a stop whose caller gave up on it may still be processed later
  PerUse,        \* TRUE: the code, one token per attempt.  FALSE: before the fix (README,
                 \* session-finding-one-token), one token per session
  Retried,       \* TRUE: the code, a start the held session refuses is retried.  FALSE: before
                 \* the fix (README, session-finding-held-session), it fails the run
  OwnStop,       \* TRUE: the code, an attempt overtaken before its start leaves the session
                 \* alone.  FALSE: before the fix (README, session-finding-overtaken-stop)
  Mutation       \* "none", or the rule to break

\* Enough only while each lost stop and each overtaken step costs one attempt more.
Attempts == 1..(Rounds + MaxLosses + MaxOvertakes)

VARIABLES
  run, rounds,         \* "ready" for an attempt, "busy", "completed", "failed"; rounds accepted
  used, cur,           \* attempts begun; the one the run waits for, or 0
  pc, how,             \* each attempt: step, and how it ended
  slot, alive,         \* compute: the attempt whose task it holds, or 0; whether that runs
  out,                 \* attempts whose output is stored
  tokens,              \* stop tokens AgentCore processed
  late,                \* attempts whose stop may (again) arrive
  losses, overtakes,
  freed,               \* ghost: a stop was answered since the last start
  killed, stuck        \* ghosts: a stop ended running work; a start was refused although freed

vars == <<run, rounds, used, cur, pc, how, slot, alive, out, tokens, late, losses,
          overtakes, freed, killed, stuck>>
attempts == <<run, rounds, used, cur, pc, how>>
compute == <<slot, alive, tokens, killed>>

TypeOK ==
  /\ run \in {"ready", "busy", "completed", "failed"} /\ rounds \in 0..Rounds
  /\ used \in 0..(Rounds + MaxLosses + MaxOvertakes) /\ cur \in 0..used
  /\ pc \in [Attempts -> {"idle", "probed", "sent", "following", "cleanup", "done"}]
  /\ how \in [Attempts -> {"none", "finished", "refused", "overtaken"}]
  /\ slot \in 0..used /\ out \subseteq Attempts /\ late \subseteq Attempts
  /\ tokens \subseteq (Attempts \cup {0})
  /\ losses \in 0..MaxLosses /\ overtakes \in 0..MaxOvertakes
  /\ {alive, freed, killed, stuck} \subseteq BOOLEAN

Init ==
  /\ run = "ready" /\ rounds = 0 /\ used = 0 /\ cur = 0
  /\ pc = [a \in Attempts |-> "idle"] /\ how = [a \in Attempts |-> "none"]
  /\ slot = 0 /\ alive = FALSE /\ out = {} /\ tokens = {} /\ late = {}
  /\ losses = 0 /\ overtakes = 0 /\ freed = FALSE /\ killed = FALSE /\ stuck = FALSE

\* A step of the run probes the session for a new attempt.
Begin ==
  /\ run = "ready" /\ used + 1 \in Attempts
  /\ used' = used + 1 /\ cur' = used + 1 /\ run' = "busy"
  /\ pc' = [pc EXCEPT ![used + 1] = "probed"]
  /\ UNCHANGED <<rounds, how, compute, out, late, losses, overtakes, freed, stuck>>

\* A later step took the run before the attempt was recorded, or settled its record as never sent.
Overtake ==
  /\ run = "busy" /\ pc[cur] = "probed" /\ overtakes < MaxOvertakes
  /\ overtakes' = overtakes + 1 /\ run' = "ready" /\ cur' = 0
  /\ UNCHANGED <<rounds, used, pc, how, compute, out, late, losses, freed, stuck>>

\* StepCallbacks::started and mark_sent: only the attempt the run waits for is sent.
Admit(a) ==
  /\ pc[a] = "probed"
  /\ IF cur = a THEN pc' = [pc EXCEPT ![a] = "sent"] /\ UNCHANGED how
                ELSE pc' = [pc EXCEPT ![a] = "cleanup"] /\ how' = [how EXCEPT ![a] = "overtaken"]
  /\ UNCHANGED <<run, rounds, used, cur, compute, out, late, losses, overtakes, freed, stuck>>

Start(a) ==
  /\ pc[a] = "sent"
  /\ IF slot = 0
     THEN /\ slot' = a /\ alive' = TRUE /\ freed' = FALSE
          /\ pc' = [pc EXCEPT ![a] = "following"] /\ UNCHANGED <<how, stuck>>
     ELSE /\ pc' = [pc EXCEPT ![a] = "cleanup"] /\ how' = [how EXCEPT ![a] = "refused"]
          /\ stuck' = (stuck \/ freed) /\ UNCHANGED <<slot, alive, freed>>
  /\ UNCHANGED <<run, rounds, used, cur, tokens, killed, out, late, losses, overtakes>>

Work == /\ alive /\ alive' = FALSE /\ out' = out \cup {slot}
        /\ UNCHANGED <<attempts, slot, tokens, killed, late, losses, overtakes, freed, stuck>>

Collect(a) ==
  /\ pc[a] = "following" /\ a \in out
  /\ pc' = [pc EXCEPT ![a] = "cleanup"] /\ how' = [how EXCEPT ![a] = "finished"]
  /\ UNCHANGED <<run, rounds, used, cur, compute, out, late, losses, overtakes, freed, stuck>>

\* AgentCore processes attempt a's stop: whatever the compute holds then is gone.
Process(a) ==
  LET token == IF PerUse THEN a ELSE 0 IN
  IF token \in tokens /\ Mutation # "new_token_each_time" THEN UNCHANGED compute
  ELSE /\ tokens' = tokens \cup {token} /\ slot' = 0 /\ alive' = FALSE
       /\ killed' = (killed \/ alive)

\* The step ends: it records what became of the round, unless another step has the run.
Settled(a) ==
  /\ pc' = [pc EXCEPT ![a] = "done"]
  /\ rounds' = IF cur = a /\ how[a] = "finished" THEN rounds + 1 ELSE rounds
  /\ run' = IF cur # a THEN run
            ELSE IF how[a] = "refused" THEN (IF Retried THEN "ready" ELSE "failed")
            ELSE IF rounds + 1 = Rounds THEN "completed" ELSE "ready"
  /\ cur' = IF cur = a THEN 0 ELSE cur
  /\ UNCHANGED <<used, how, out, overtakes, stuck>>

Leave(a) ==
  /\ pc[a] = "cleanup" /\ OwnStop /\ how[a] = "overtaken" /\ Settled(a)
  /\ UNCHANGED <<compute, late, losses, freed>>

Stop(a) ==
  /\ pc[a] = "cleanup" /\ ~(OwnStop /\ how[a] = "overtaken") /\ Settled(a)
  /\ \/ /\ Process(a) /\ freed' = TRUE /\ UNCHANGED losses
        /\ late' \in {late, late \cup {a}}
     \/ /\ losses < MaxLosses /\ losses' = losses + 1 /\ UNCHANGED <<compute, freed>>
        /\ late' \in IF Lingers THEN {late, late \cup {a}} ELSE {late}

Arrive(a) ==
  /\ a \in late /\ late' = late \ {a} /\ Process(a)
  /\ UNCHANGED <<attempts, out, losses, overtakes, freed, stuck>>

Ended == run \in {"completed", "failed"} /\ UNCHANGED vars

Step == Begin \/ Work \/ \E a \in Attempts : Admit(a) \/ Start(a) \/ Collect(a) \/ Leave(a) \/ Stop(a)
Next == Step \/ Overtake \/ (\E a \in Attempts : Arrive(a)) \/ Ended
Spec == Init /\ [][Next]_vars /\ WF_vars(Step)

\* No stop ends work that runs: the platform/runtime ADR's step retry never stops a session in progress.
RunningWorkKept == ~killed
\* A session still holding its last task is no failure of the work.
HeldSessionRetried == run # "failed"
\* A stop that was answered frees the session for the next start.
AnsweredStopFrees == ~stuck
\* Every round is accepted, at one attempt more for each lost stop and each overtaken step.
Completes == <>(run = "completed")
\* Reachability: must be violated, or no start ever meets a held session.
NeverRefused == \A a \in Attempts : how[a] # "refused"
=============================================================================
