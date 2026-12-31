---------------------------- MODULE RoundCommit ----------------------------
(***************************************************************************)
(* How one finished round of a change run is recorded and published while  *)
(* other writers commit to the same store.                                 *)
(*                                                                         *)
(* server/crates/store: every canonical transaction reads the fence, moves *)
(* it and commits only if nobody moved it since.  A transaction that loses *)
(* TRANSACTION_ATTEMPTS times answers WriteContention, a Conflict to its   *)
(* caller as a semantic conflict (a moved branch) is.  server/crates/runs: *)
(* execute records any other failure of the rounds with record_failed_end, *)
(* and without Distinguish this one too; when that write fails, so does    *)
(* the step, which Step Functions retries and a new conductor may replace, *)
(* and the next step follows the recorded execution again.                 *)
(*                                                                         *)
(* Scope: one run, one round, one step at a time (RunMachine.tla covers    *)
(* overlapping steps).  A foreign commit is any other process's canonical  *)
(* transaction: the API, the dispatcher, another run's step, or a login    *)
(* that nobody authenticated.  Only those that hit an open transaction     *)
(* matter, so only those are counted.  The round is one that completes the *)
(* change.  The draft of a change that did not complete is outside the     *)
(* model: contention alone may leave its publication waiting               *)
(* (awaiting_external), which the operations ADR allows.                   *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  MaxAttempts,  \* store's TRANSACTION_ATTEMPTS (5)
  MaxForeign,   \* foreign commits that hit one of the step's open transactions
  CanMove,      \* whether the branch may move away from the run's source
  Distinguish   \* TRUE: the code -- a lost transaction is not a conflict; the write
                \* is left to be made again by a later step or pass.  FALSE: before
                \* the fix (README, round-finding-*)

VARIABLES
  pc,         \* what the step does next
  open, stale, lost,      \* its transaction: open, overtaken, attempts lost
  foreign,    \* foreign commits so far
  moved,      \* the branch moved
  st,         \* run status
  cause,      \* ghost: why the last failure happened
  worked,     \* the model did the round: its tokens are spent
  accepted, evidence,     \* the round's result is the run's, or kept on it
  receipt, published      \* the publication was admitted, and recorded

vars == <<pc, open, stale, lost, foreign, moved, st, cause, worked, accepted,
          evidence, receipt, published>>

\* Each of these is one store::atomic.
TxPcs == {"started", "preserve", "accept", "failedEnd", "admit", "record", "refused"}

TypeOK ==
  /\ pc \in TxPcs \cup {"work", "judge", "stepError", "done"}
  /\ open \in BOOLEAN /\ stale \in BOOLEAN /\ lost \in 0..MaxAttempts
  /\ foreign \in 0..MaxForeign /\ moved \in BOOLEAN
  /\ st \in {"running", "completed", "failed", "awaiting_external"}
  /\ cause \in {"none", "moved", "contention"}
  /\ {worked, accepted, evidence, receipt, published} \subseteq BOOLEAN

Init ==
  /\ pc = "started" /\ open = FALSE /\ stale = FALSE /\ lost = 0
  /\ foreign = 0 /\ moved = FALSE /\ st = "running" /\ cause = "none"
  /\ worked = FALSE /\ accepted = FALSE /\ evidence = FALSE
  /\ receipt = FALSE /\ published = FALSE

Move == /\ CanMove /\ ~moved /\ pc # "done" /\ moved' = TRUE
        /\ UNCHANGED <<pc, open, stale, lost, foreign, st, cause, worked,
                       accepted, evidence, receipt, published>>

\* started and accept_answer read the branch before their transaction.
MovedBeforeStart ==
  /\ pc = "started" /\ ~open /\ moved
  /\ pc' = "failedEnd" /\ cause' = "moved" /\ lost' = 0
  /\ UNCHANGED <<open, stale, foreign, moved, st, worked, accepted, evidence,
                 receipt, published>>

Begin == /\ pc \in TxPcs /\ ~open /\ ~(pc = "started" /\ moved)
         /\ open' = TRUE /\ stale' = FALSE
         /\ UNCHANGED <<pc, lost, foreign, moved, st, cause, worked, accepted,
                        evidence, receipt, published>>

Foreign == /\ open /\ ~stale /\ foreign < MaxForeign
           /\ stale' = TRUE /\ foreign' = foreign + 1
           /\ UNCHANGED <<pc, open, lost, moved, st, cause, worked, accepted,
                          evidence, receipt, published>>

Commit ==
  /\ open /\ ~stale
  /\ open' = FALSE /\ lost' = 0
  /\ CASE pc = "started"  -> /\ pc' = "work"
                             /\ UNCHANGED <<st, accepted, evidence, receipt, published>>
       [] pc = "preserve" -> /\ evidence' = TRUE /\ pc' = "failedEnd"
                             /\ UNCHANGED <<st, accepted, receipt, published>>
       [] pc = "accept"   -> /\ accepted' = TRUE /\ st' = "completed" /\ pc' = "admit"
                             /\ UNCHANGED <<evidence, receipt, published>>
       [] pc = "failedEnd" -> /\ st' = "failed" /\ pc' = "done"
                              /\ UNCHANGED <<accepted, evidence, receipt, published>>
       [] pc = "admit"    -> /\ receipt' = TRUE /\ pc' = "record"
                             /\ UNCHANGED <<st, accepted, evidence, published>>
       [] pc = "record"   -> /\ published' = TRUE /\ pc' = "done"
                             /\ UNCHANGED <<st, accepted, evidence, receipt>>
       [] pc = "refused"  -> /\ st' = "awaiting_external" /\ pc' = "done"
                             /\ UNCHANGED <<accepted, evidence, receipt, published>>
  /\ UNCHANGED <<stale, foreign, moved, cause, worked>>

Lose == /\ open /\ stale /\ lost + 1 < MaxAttempts
        /\ open' = FALSE /\ stale' = FALSE /\ lost' = lost + 1
        /\ UNCHANGED <<pc, foreign, moved, st, cause, worked, accepted,
                       evidence, receipt, published>>

\* The last attempt is lost: atomic answers WriteContention (a plain Conflict before the fix).
Exhaust ==
  /\ open /\ stale /\ lost + 1 = MaxAttempts
  /\ open' = FALSE /\ stale' = FALSE /\ lost' = 0
  /\ IF Distinguish THEN UNCHANGED <<pc, cause>>
     ELSE /\ pc' = CASE pc \in {"started", "preserve", "accept"} -> "failedEnd"
                     [] pc \in {"admit", "record"} -> "refused"
                     [] pc \in {"failedEnd", "refused"} -> "stepError"
          /\ cause' = "contention"
  /\ UNCHANGED <<foreign, moved, st, worked, accepted, evidence, receipt, published>>

Work == /\ pc = "work" /\ worked' = TRUE /\ pc' = "judge"
        /\ UNCHANGED <<open, stale, lost, foreign, moved, st, cause, accepted,
                       evidence, receipt, published>>

\* accept_answer: a round whose source moved is kept as evidence and the run fails.
Judge == /\ pc = "judge"
         /\ IF moved THEN pc' = "preserve" /\ cause' = "moved"
                     ELSE pc' = "accept" /\ cause' = "none"
         /\ UNCHANGED <<open, stale, lost, foreign, moved, st, worked, accepted,
                        evidence, receipt, published>>

\* The step failed; the retried task or a new conductor looks at the run again
\* (step_plan): running work is followed again, a run that ended needs no step.
StepAgain ==
  /\ pc = "stepError"
  /\ pc' = IF st # "running" THEN "done" ELSE IF worked THEN "judge" ELSE "started"
  /\ UNCHANGED <<open, stale, lost, foreign, moved, st, cause, worked, accepted,
                 evidence, receipt, published>>

Finished == pc = "done" /\ UNCHANGED vars

Step == MovedBeforeStart \/ Begin \/ Commit \/ Lose \/ Exhaust \/ Work \/ Judge \/ StepAgain
Next == Step \/ Move \/ Foreign \/ Finished
Spec == Init /\ [][Next]_vars /\ WF_vars(Step)

\* A run fails only for a reason in the work or its source.
NoSpuriousFailure == st = "failed" => cause = "moved"
\* A round the model did stays on the run, as its result or as evidence.
PaidWorkKept == (st = "failed" /\ worked) => (accepted \/ evidence)
\* A publication never waits for a person only because the store was busy.
NoSpuriousWait == st = "awaiting_external" => cause # "contention"
\* A completed run is published, or shows that it is not.
NoSilentDrop == (pc = "done" /\ st = "completed") => published
\* Every run ends, whatever was lost before the foreign commits stop.
Settles == <>(pc = "done")
\* Reachability: must be violated, or the conflict of a moved branch is not modelled.
NeverMovedFailure == ~(st = "failed" /\ cause = "moved" /\ evidence)
=============================================================================
