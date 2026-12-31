----------------------------- MODULE MergeGate -----------------------------
(***************************************************************************)
(* Milo's conditional merge of one pull request while people and other     *)
(* passes act (server/crates: automation/src/merge.rs merge, and the merge *)
(* of forge/src/merge.rs and of codecommit/src/landing.rs).                *)
(*                                                                         *)
(* A merge checks every condition, admits its receipt under a guard,       *)
(* counts approvals again, reads the provider again, authorizes the        *)
(* transmission under the same guard and sends the merge of exactly the    *)
(* head it checked.  Anyone may act between any two of those.  Outcomes    *)
(* that stay unclear are ExternalWrite.tla's; judging tiers is not here.   *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
  Merges,      \* passes that merge the pull request, each with its own receipt key
  MaxHead,     \* heads people may push
  Protect,     \* approvals the provider itself requires (branch protection, or
               \* CodeCommit's approval rule, which is the tier's own count)
  Enforced,    \* TRUE: the code -- Milo merges only what the provider's own count holds to
               \* the tier.  FALSE: before the fix (README, merge-finding-withdrawn-approval)
  Mutation

VARIABLES
  head, upToDate, ci, approvals,  \* provider: the head, whether it holds the target tip,
                                  \* its required CI, the approvals of it that stand
  apply, held, required,          \* canonical: mode, the request's hold, the tier's count
  pc, seen, receipt,              \* each merge: step, what it checked, its receipt
  merged                          \* what landed, as it was when it landed
vars == <<head, upToDate, ci, approvals, apply, held, required, pc, seen, receipt, merged>>

Nothing == [by |-> "nobody"]
Init ==
  /\ head = 1 /\ upToDate = TRUE /\ ci = TRUE /\ approvals = 0
  /\ apply = TRUE /\ held = FALSE /\ required = 1
  /\ pc = [m \in Merges |-> "idle"] /\ receipt = [m \in Merges |-> "none"]
  /\ seen = [m \in Merges |-> [head |-> 0, required |-> 0, authorized |-> FALSE]]
  /\ merged = Nothing
TypeOK == /\ head \in 1..MaxHead /\ approvals \in 0..2 /\ required \in 1..2
          /\ pc \in [Merges -> {"idle", "admit", "recount", "read", "authorize", "send", "done"}]
          /\ receipt \in [Merges -> {"none", "sent", "failed", "confirmed"}]

provider == <<head, upToDate, ci, approvals>>
canonical == <<apply, held, required>>
People ==
  /\ merged = Nothing
  /\ \/ /\ head < MaxHead /\ head' = head + 1 /\ approvals' = 0 /\ ci' = FALSE
        /\ UNCHANGED <<upToDate, canonical>>
     \/ ci' = ~ci /\ UNCHANGED <<head, upToDate, approvals, canonical>>
     \/ approvals < 2 /\ approvals' = approvals + 1 /\ UNCHANGED <<head, upToDate, ci, canonical>>
     \/ approvals > 0 /\ approvals' = approvals - 1 /\ UNCHANGED <<head, upToDate, ci, canonical>>
     \/ upToDate' = FALSE /\ UNCHANGED <<head, ci, approvals, canonical>>    \* the target moved
     \/ apply' = ~apply /\ UNCHANGED <<provider, held, required>>
     \/ held' = ~held /\ UNCHANGED <<provider, apply, required>>
     \/ required' = 3 - required /\ UNCHANGED <<provider, apply, held>>      \* raised or lowered
  /\ UNCHANGED <<pc, seen, receipt, merged>>

TierHeld(count) == Enforced => Protect >= count
Goto(m, p) == pc' = [pc EXCEPT ![m] = p]
Check(m) ==
  /\ pc[m] = "idle" /\ merged = Nothing
  /\ upToDate /\ ci /\ approvals >= required /\ approvals >= Protect /\ apply /\ ~held
  /\ TierHeld(required)
  /\ seen' = [seen EXCEPT ![m] = [head |-> head, required |-> required, authorized |-> FALSE]]
  /\ Goto(m, "admit") /\ UNCHANGED <<provider, canonical, receipt, merged>>

\* The guard of the write (MergeWrite), in one transaction with the receipt.
Guard(m) ==
  /\ apply /\ ~held /\ required = seen[m].required /\ TierHeld(required)
  /\ \/ Mutation = "no_unclear_check"
     \/ \A o \in Merges \ {m} : ~(receipt[o] = "sent" /\ seen[o].head = seen[m].head)
Stop(m) == /\ Goto(m, "done")
           /\ receipt' = [receipt EXCEPT ![m] = IF @ = "sent" THEN "failed" ELSE @]
Admit(m) ==
  /\ pc[m] = "admit"
  /\ IF Guard(m) THEN receipt' = [receipt EXCEPT ![m] = "sent"] /\ Goto(m, "recount") ELSE Stop(m)
  /\ UNCHANGED <<provider, canonical, seen, merged>>
Recount(m) ==
  /\ pc[m] = "recount"
  /\ IF head = seen[m].head /\ approvals >= seen[m].required
       THEN Goto(m, "read") /\ UNCHANGED receipt ELSE Stop(m)
  /\ UNCHANGED <<provider, canonical, seen, merged>>
Read(m) ==
  /\ pc[m] = "read"
  /\ IF head = seen[m].head /\ upToDate /\ ci /\ approvals >= Protect /\ merged = Nothing
       THEN Goto(m, "authorize") /\ UNCHANGED receipt ELSE Stop(m)
  /\ UNCHANGED <<provider, canonical, seen, merged>>
Authorize(m) ==
  /\ pc[m] = "authorize"
  /\ IF Guard(m) \/ Mutation = "no_final_guard"
       THEN /\ Goto(m, "send") /\ UNCHANGED receipt
            /\ seen' = [seen EXCEPT ![m].authorized =
                                 apply /\ ~held /\ required = seen[m].required]
       ELSE Stop(m) /\ UNCHANGED seen
  /\ UNCHANGED <<provider, canonical, merged>>

\* The provider applies the merge under its own rules: the sha it was given is the
\* head, strict protection holds the head to the target tip, required checks pass.
Accepts(m) == /\ merged = Nothing
              /\ head = seen[m].head \/ Mutation = "no_sha"
              /\ upToDate \/ Mutation = "not_strict"
              /\ ci /\ approvals >= Protect
Land(m) ==
  /\ pc[m] = "send" /\ Goto(m, "done")
  /\ IF Accepts(m)
       THEN /\ merged' = [by |-> m, head |-> head, upToDate |-> upToDate, approvals |-> approvals]
            /\ receipt' = [receipt EXCEPT ![m] = "confirmed"]
       ELSE UNCHANGED merged /\ receipt' = [receipt EXCEPT ![m] = "failed"]
  /\ UNCHANGED <<provider, canonical, seen>>

Next == People \/ \E m \in Merges :
          Check(m) \/ Admit(m) \/ Recount(m) \/ Read(m) \/ Authorize(m) \/ Land(m)
Spec == Init /\ [][Next]_vars

Landed == merged # Nothing
CheckedHead == Landed => merged.head = seen[merged.by].head
CheckedTarget == Landed => merged.upToDate
\* Mode, hold and tier held when the transmission was authorized.
Authorized == Landed => seen[merged.by].authorized
\* As many approvals as the tier requires still stand when the merge lands.
ApprovedAtLanding == Landed => merged.approvals >= seen[merged.by].required
\* No second merge of a head is sent while an earlier one may land.  A merge sent for an
\* earlier head may overlap one of the new head: the provider refuses it by its sha.
OneMergeSent == \A h \in 1..MaxHead :
                  Cardinality({m \in Merges : pc[m] = "send" /\ seen[m].head = h}) <= 1
\* Reachability: must be violated, or nothing ever merges.
NeverMerged == ~Landed
=============================================================================
