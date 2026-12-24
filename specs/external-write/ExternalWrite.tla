--------------------------- MODULE ExternalWrite ---------------------------
(***************************************************************************)
(* One external write and its receipt (projects/handler/actions.go         *)
(* Perform, ReadBack, ReleaseUnsentOperations; delivery/handler/           *)
(* settlement.go SettleWrite).                                             *)
(*                                                                         *)
(* Several calls make the same logical write.  Any canonical transaction   *)
(* may fail, a commit may succeed although its caller sees an error, a     *)
(* call may end anywhere, and a request may be lost, or its answer.        *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
  Calls,        \* calls of the same write
  Lingers,      \* whether a request may still land after its call gave up on it
  Conditional,  \* whether the provider refuses the write once it was applied
                \* (the expected head of a commit, an existing branch, a merged pull)
  SettleWaits,  \* TRUE: the code, which settles an unknown receipt as not applied only
                \* once nothing can land any more, as a sent one.  FALSE: before the
                \* fix (README, write-finding-late-landing), which settled it at once
  Mutation      \* "none", or the rule to break

VARIABLES
  rec,      \* the receipt
  pc, my, sentBy,   \* each call: step, receipt revision it holds, it transmitted
  flight,   \* requests at the provider that may still land
  landed,   \* calls whose request the provider applied
  applied,  \* how often the provider applied the write
  admin     \* the administrator's settlement: revision read, or 0

vars == <<rec, pc, my, sentBy, flight, landed, applied, admin>>

None == [st |-> "none", rev |-> 0, ts |-> FALSE, settled |-> FALSE, refused |-> FALSE]
TypeOK ==
  /\ rec.st \in {"none", "sent", "unknown", "confirmed", "failed"}
  /\ pc \in [Calls -> {"idle", "admit", "authorize", "abort", "send", "wait", "confirm",
                       "refuse", "unknown", "reconcile", "confirmRead", "done"}]
  /\ flight \subseteq Calls /\ landed \subseteq Calls /\ applied \in Nat

Init == /\ rec = None /\ pc = [c \in Calls |-> "idle"] /\ my = [c \in Calls |-> 0]
        /\ sentBy = [c \in Calls |-> FALSE] /\ flight = {} /\ landed = {}
        /\ applied = 0 /\ admin = 0

\* actions.go MayHaveApplied
MayHaveApplied(r) == r.st # "none" /\ (r.st # "failed" \/ (r.ts /\ ~r.settled /\ ~r.refused))
Goto(c, p) == pc' = [pc EXCEPT ![c] = p]
Put(f) == rec' = [f EXCEPT !.rev = rec.rev + 1]

Enter(c) ==
  /\ pc[c] = "idle"
  /\ IF MayHaveApplied(rec) /\ Mutation # "resend_unknown"
       THEN Goto(c, "reconcile") ELSE Goto(c, "admit")
  /\ my' = [my EXCEPT ![c] = rec.rev]
  /\ UNCHANGED <<rec, sentBy, flight, landed, applied, admin>>

Admit(c) ==
  /\ pc[c] = "admit"
  /\ \/ /\ rec.rev = my[c]
        /\ Put([None EXCEPT !.st = "sent"])
        /\ my' = [my EXCEPT ![c] = rec.rev + 1] /\ Goto(c, "authorize")
     \/ Goto(c, "done") /\ UNCHANGED <<rec, my>>
  /\ UNCHANGED <<sentBy, flight, landed, applied, admin>>

\* Transmission belongs to this admission only.
Holds(c) == rec.st = "sent" /\ (rec.rev = my[c] \/ Mutation = "no_revision")
Authorize(c) ==
  /\ pc[c] = "authorize"
  /\ \/ /\ Holds(c) /\ Put([rec EXCEPT !.ts = TRUE])
        /\ my' = [my EXCEPT ![c] = rec.rev + 1]
        /\ sentBy' = [sentBy EXCEPT ![c] = TRUE] /\ Goto(c, "send")
     \/ \* committed, but the call saw an error
        /\ Holds(c) /\ Put([rec EXCEPT !.ts = TRUE]) /\ Goto(c, "abort") /\ UNCHANGED <<my, sentBy>>
     \/ Goto(c, "abort") /\ UNCHANGED <<rec, my, sentBy>>
  /\ UNCHANGED <<flight, landed, applied, admin>>

\* Nothing was transmitted: the receipt is released if it is still this admission's.
Abort(c) ==
  /\ pc[c] = "abort" /\ Goto(c, "done")
  /\ \/ rec.rev = my[c] /\ ~rec.ts /\ Put([rec EXCEPT !.st = "failed"])
     \/ UNCHANGED rec
  /\ UNCHANGED <<my, sentBy, flight, landed, applied, admin>>

Send(c) == /\ pc[c] = "send" /\ flight' = flight \cup {c} /\ Goto(c, "wait")
           /\ UNCHANGED <<rec, my, sentBy, landed, applied, admin>>

Land(c) ==
  /\ c \in flight /\ flight' = flight \ {c}
  /\ \/ ~(Conditional /\ applied > 0) /\ applied' = applied + 1 /\ landed' = landed \cup {c}
     \/ UNCHANGED <<applied, landed>>    \* lost, or refused
  /\ UNCHANGED <<rec, pc, my, sentBy, admin>>

Answer(c) ==
  /\ pc[c] = "wait"
  /\ \/ c \in landed /\ Goto(c, "confirm")
     \/ c \notin landed /\ c \notin flight /\ Goto(c, "refuse")  \* certainly refused
     \/ (Lingers \/ c \notin flight) /\ Goto(c, "unknown")       \* no answer
  /\ UNCHANGED <<rec, my, sentBy, flight, landed, applied, admin>>

Refuse(c) ==
  /\ pc[c] = "refuse" /\ Goto(c, "done")
  /\ \/ rec.rev = my[c] /\ rec.st = "sent" /\ Put([rec EXCEPT !.st = "failed", !.refused = TRUE])
     \/ UNCHANGED rec
  /\ UNCHANGED <<my, sentBy, flight, landed, applied, admin>>

\* confirm and the unknown write look at the state only, not at the revision.
Confirm(c) ==
  /\ pc[c] \in {"confirm", "confirmRead"}
  /\ \/ /\ Goto(c, "done")
        /\ IF rec.st = "confirmed" THEN UNCHANGED rec ELSE Put([rec EXCEPT !.st = "confirmed"])
     \/ Goto(c, IF pc[c] = "confirm" THEN "unknown" ELSE "done") /\ UNCHANGED rec
  /\ UNCHANGED <<my, sentBy, flight, landed, applied, admin>>

Unknown(c) ==
  /\ pc[c] = "unknown"
  /\ \/ /\ Goto(c, "reconcile")
        /\ IF rec.st = "confirmed" THEN UNCHANGED rec ELSE Put([rec EXCEPT !.st = "unknown"])
     \/ Goto(c, "done") /\ UNCHANGED rec
  /\ UNCHANGED <<my, sentBy, flight, landed, applied, admin>>

Reconcile(c) ==
  /\ pc[c] = "reconcile"
  /\ \/ applied > 0 /\ Goto(c, "confirmRead")
     \/ Goto(c, "done")
  /\ UNCHANGED <<rec, my, sentBy, flight, landed, applied, admin>>

\* A call ends where it is: a timeout or a crash.  Its request may still land.
End(c) == /\ pc[c] \notin {"idle", "done"} /\ Goto(c, "done")
          /\ UNCHANGED <<rec, my, sentBy, flight, landed, applied, admin>>

\* A receipt is settled as not applied only StoppedAdmissionMS (16 min) after it was
\* last written: past the 15 min limit of every invocation, so its call ended.  That
\* its request does not land later than that either is an assumption about the provider.
CallEnded == flight = {} /\ \A c \in Calls : sentBy[c] => pc[c] = "done"
MaySettle == \/ rec.st = "unknown" /\ (~SettleWaits \/ CallEnded)
             \/ rec.st = "sent" /\ (~rec.ts \/ CallEnded \/ Mutation = "settle_at_once")
SettleRead == /\ admin = 0 /\ MaySettle /\ applied = 0 /\ admin' = rec.rev
              /\ UNCHANGED <<rec, pc, my, sentBy, flight, landed, applied>>
SettleWrite ==
  /\ admin # 0 /\ admin' = 0
  /\ IF rec.rev = admin /\ rec.st \in {"sent", "unknown"}
       THEN Put([rec EXCEPT !.st = "failed", !.settled = TRUE]) ELSE UNCHANGED rec
  /\ UNCHANGED <<pc, my, sentBy, flight, landed, applied>>
ReadBack == /\ rec.st \in {"sent", "unknown"} /\ applied > 0
            /\ Put([rec EXCEPT !.st = "confirmed"])
            /\ UNCHANGED <<pc, my, sentBy, flight, landed, applied, admin>>
\* Released at any age here: the revision alone must stop the admission it releases.
Release == /\ rec.st = "sent" /\ ~rec.ts /\ Put([rec EXCEPT !.st = "failed"])
           /\ UNCHANGED <<pc, my, sentBy, flight, landed, applied, admin>>

Next == \/ \E c \in Calls : Enter(c) \/ Admit(c) \/ Authorize(c) \/ Abort(c) \/ Send(c) \/ Land(c)
                            \/ Answer(c) \/ Refuse(c) \/ Confirm(c) \/ Unknown(c) \/ Reconcile(c) \/ End(c)
        \/ SettleRead \/ SettleWrite \/ ReadBack \/ Release
Spec == Init /\ [][Next]_vars
Symmetry == Permutations(Calls)

\* The provider applies one logical write at most once.
AppliedOnce == applied <= 1
\* Confirmed says what happened.
ConfirmedIsApplied == rec.st = "confirmed" => applied > 0
\* Failed, also by a settlement: nothing was applied and nothing can be any more.
FailedIsNotApplied == rec.st = "failed" => (applied = 0 /\ flight = {})
\* Reachability: must be violated, or a settled write is never made again.
NeverSentAgain == ~(\E c, d \in Calls : c # d /\ sentBy[c] /\ sentBy[d] /\ applied = 1)
=============================================================================
