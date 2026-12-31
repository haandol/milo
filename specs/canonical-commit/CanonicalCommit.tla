-------------------------- MODULE CanonicalCommit --------------------------
(***************************************************************************)
(* How the store commits a transaction to the canonical table              *)
(* (server/crates/store/src: attempt in transaction.rs, and commit.rs).    *)
(*                                                                         *)
(* One record, the fence, counts the commits.  A transaction reads it,     *)
(* then its records one by one, and commits its writes in one DynamoDB     *)
(* transaction that holds only while the fence has not moved.  Writes that *)
(* do not fit in one are recorded as a journal, decided by one conditional *)
(* write of the fence that names the journal as pending, and applied part  *)
(* by part.  Whoever begins a transaction finishes a pending commit first, *)
(* and several processes may apply the same one.                           *)
(*                                                                         *)
(* The other models take every canonical write as one atomic action,       *)
(* conditional on what it read.  This one checks that it is.               *)
(*                                                                         *)
(* Two records stand for all, and one record for one part.  A commit       *)
(* writes its number (the epoch it makes) as the value, so a value names   *)
(* the commit it is from.  A process may end at any point, and a request   *)
(* whose caller gave up on it may still land later.                        *)
(*                                                                         *)
(* Outside the model: the audit sequence, leases and step guards (reads of *)
(* the transaction like any other), the removal of a record, a journal     *)
(* that is lost, and DynamoDB itself: its transactions are atomic, its     *)
(* reads of one record strongly consistent, and a request the SDK repeats  *)
(* with its token is answered as the first was.                            *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
  Procs,      \* processes with one transaction each at a time
  Names,      \* journals that may exist at once (the code's names are random; one that
              \* nothing refers to is used again)
  None,
  MaxEpoch,   \* commits explored
  MaxLate,    \* requests that may land after their caller gave up on them
  Mutation    \* "none", or the rule to break

Items == {"x", "y"}
Values == 0..MaxEpoch
Unread == MaxEpoch + 1
Nothing == [x \in Items |-> 0]

VARIABLES
  epoch, pending,   \* the fence
  stored,           \* the records as the table holds them
  ideal,            \* the records after every decided commit, each applied whole
  journal,          \* each journal: the value of each part, 0 for one not recorded
  proc,             \* the processes
  late,             \* decisions sent whose caller no longer waits
  torn              \* latched: a commit or a conclusion rested on records that were never
                    \* together, or no longer current
vars == <<epoch, pending, stored, ideal, journal, proc, late, torn>>

Idle == [ph |-> "idle", began |-> 0, got |-> Nothing, name |-> None, val |-> Nothing,
         todo |-> {}, mine |-> FALSE]
Phases == {"idle", "down", "begin", "read", "record", "undo", "load", "apply", "discard"}

TypeOK ==
  /\ epoch \in Values /\ pending \in Names \cup {None}
  /\ stored \in [Items -> Values] /\ ideal \in [Items -> Values]
  /\ journal \in [Names -> [Items -> Values]]
  /\ \A p \in Procs : proc[p].ph \in Phases /\ proc[p].name \in Names \cup {None}
  /\ Cardinality(late) <= MaxLate

Init ==
  /\ epoch = 0 /\ pending = None
  /\ stored = Nothing /\ ideal = Nothing
  /\ journal = [n \in Names |-> Nothing]
  /\ proc = [p \in Procs |-> Idle]
  /\ late = {} /\ torn = FALSE

Go(p, P) == proc' = [proc EXCEPT ![p] = P]
\* What a transaction read is what the decided commits left.
Current(got) == \A x \in Items : got[x] \in {Unread, ideal[x]}

-----------------------------------------------------------------------------
Start(p) ==
  /\ proc[p].ph \in {"idle", "down"}
  /\ Go(p, [Idle EXCEPT !.ph = "begin"])
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>

\* settled_fence: a pending commit is applied before anything is read.
ReadFence(p) ==
  /\ proc[p].ph = "begin"
  /\ IF pending = None \/ Mutation = "begin_unsettled"
     THEN Go(p, [Idle EXCEPT !.ph = "read", !.began = epoch, !.got = [x \in Items |-> Unread]])
     ELSE Go(p, [Idle EXCEPT !.ph = "load", !.name = pending])
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>

Read(p, x) ==
  /\ proc[p].ph = "read" /\ proc[p].got[x] = Unread
  /\ Go(p, [proc[p] EXCEPT !.got[x] = stored[x]])
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>

\* A transaction that writes nothing, or whose operation fails on what it read, keeps its
\* conclusion only when the fence has not moved.
Conclude(p) ==
  /\ proc[p].ph = "read"
  /\ IF Mutation = "keep_conclusion" \/ epoch = proc[p].began
     THEN torn' = (torn \/ ~Current(proc[p].got)) /\ Go(p, Idle)
     ELSE Go(p, [Idle EXCEPT !.ph = "begin"]) /\ UNCHANGED torn
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late>>

\* The fence's condition (Fence::advanced): it has not moved, and no commit is pending.
Holds(began) == Mutation = "unconditional" \/ (epoch = began /\ pending = None)

\* A decision that lands.  writes: the records of a commit of one DynamoDB transaction;
\* n: the journal of a larger one, which writes them all.
Lands(got, writes, n) ==
  /\ epoch' = epoch + 1
  /\ torn' = (torn \/ ~Current(got))
  /\ ideal' = [x \in Items |-> IF x \in writes THEN epoch + 1 ELSE ideal[x]]
  /\ IF n = None
     THEN stored' = [x \in Items |-> IF x \in writes THEN epoch + 1 ELSE stored[x]] /\ UNCHANGED pending
     ELSE pending' = n /\ UNCHANGED stored

Small(p, writes) ==
  /\ proc[p].ph = "read" /\ epoch < MaxEpoch
  /\ LET P == proc[p] IN
     \/ /\ Holds(P.began)
        /\ Lands(P.got, writes, None) /\ Go(p, Idle) /\ UNCHANGED late
     \* Another commit was decided: the transaction runs again.
     \/ /\ ~Holds(P.began)
        /\ Go(p, [Idle EXCEPT !.ph = "begin"])
        /\ UNCHANGED <<epoch, pending, stored, ideal, late, torn>>
     \* No answer: the call fails, and the request may still land.
     \/ /\ Cardinality(late) < MaxLate
        /\ late' = late \cup {[began |-> P.began, got |-> P.got, writes |-> writes, name |-> None]}
        /\ Go(p, Idle)
        /\ UNCHANGED <<epoch, pending, stored, ideal, torn>>
  /\ UNCHANGED journal

-----------------------------------------------------------------------------
\* commit_large: record the journal, decide, apply.
Unused == {n \in Names : /\ pending # n /\ \A d \in late : d.name # n
                         /\ \A p \in Procs : proc[p].name # n}
Large(p) ==
  /\ proc[p].ph = "read" /\ epoch < MaxEpoch /\ Unused # {}
  /\ LET n == CHOOSE n \in Unused : TRUE IN
     /\ journal' = [journal EXCEPT ![n] = Nothing]
     /\ Go(p, [proc[p] EXCEPT !.ph = "record", !.name = n, !.todo = Items, !.mine = TRUE])
  /\ UNCHANGED <<epoch, pending, stored, ideal, late, torn>>

Record(p, x) ==
  /\ proc[p].ph = "record" /\ x \in proc[p].todo
  /\ IF epoch = proc[p].began
     THEN /\ journal' = [journal EXCEPT ![proc[p].name][x] = proc[p].began + 1]
          /\ Go(p, [proc[p] EXCEPT !.todo = @ \ {x}])
     ELSE Go(p, [proc[p] EXCEPT !.ph = "undo"]) /\ UNCHANGED journal
  /\ UNCHANGED <<epoch, pending, stored, ideal, late, torn>>

Recorded(p) == proc[p].todo = {} \/ (Mutation = "decide_early" /\ proc[p].todo # Items)
Decide(p) ==
  /\ proc[p].ph = "record" /\ Recorded(p) /\ epoch < MaxEpoch
  /\ LET P == proc[p] IN
     \/ /\ Holds(P.began)
        /\ Lands(P.got, Items, P.name)
        /\ Go(p, [P EXCEPT !.ph = "load", !.got = Nothing]) /\ UNCHANGED <<journal, late>>
     \/ /\ ~Holds(P.began)
        /\ Go(p, [P EXCEPT !.ph = "undo"])
        /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>
     \* No answer: the decision may have been made or may still be, so the journal stays.
     \/ /\ Cardinality(late) < MaxLate
        /\ late' = late \cup {[began |-> P.began, got |-> P.got, writes |-> Items, name |-> P.name]}
        /\ Go(p, Idle)
        /\ journal' = IF Mutation = "discard_unclear" THEN [journal EXCEPT ![P.name] = Nothing] ELSE journal
        /\ UNCHANGED <<epoch, pending, stored, ideal, torn>>

\* Discards the journal of a commit another writer overtook, and runs again.
Undo(p) ==
  /\ proc[p].ph = "undo"
  /\ journal' = [journal EXCEPT ![proc[p].name] = Nothing]
  /\ Go(p, [Idle EXCEPT !.ph = "begin"])
  /\ UNCHANGED <<epoch, pending, stored, ideal, late, torn>>

LateLands(d) ==
  /\ d \in late /\ late' = late \ {d}
  /\ IF Holds(d.began) /\ epoch < MaxEpoch THEN Lands(d.got, d.writes, d.name)
     ELSE UNCHANGED <<epoch, pending, stored, ideal, torn>>
  /\ UNCHANGED <<journal, proc>>

-----------------------------------------------------------------------------
\* apply: the writer's own decided commit, or one another process left pending.
After(p) == IF proc[p].mine THEN Idle ELSE [Idle EXCEPT !.ph = "begin"]

\* An incomplete journal of a commit no longer pending: another process finished it.  Of
\* one still pending it is a failure that JournalKept rules out.
Load(p) ==
  /\ proc[p].ph = "load"
  /\ LET n == proc[p].name IN
     IF \A x \in Items : journal[n][x] # 0
     THEN Go(p, [proc[p] EXCEPT !.ph = "apply", !.val = journal[n], !.todo = Items])
     ELSE Go(p, After(p))
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>

Apply(p, x) ==
  /\ proc[p].ph = "apply" /\ x \in proc[p].todo
  /\ IF pending = proc[p].name \/ Mutation = "apply_unconditional"
     THEN /\ stored' = [stored EXCEPT ![x] = proc[p].val[x]]
          /\ Go(p, [proc[p] EXCEPT !.todo = @ \ {x}])
     ELSE Go(p, After(p)) /\ UNCHANGED stored
  /\ UNCHANGED <<epoch, pending, ideal, journal, late, torn>>

Clear(p) ==
  /\ proc[p].ph = "apply" /\ proc[p].todo = {}
  /\ pending' = IF pending = proc[p].name THEN None ELSE pending
  /\ Go(p, [proc[p] EXCEPT !.ph = "discard"])
  /\ UNCHANGED <<epoch, stored, ideal, journal, late, torn>>

Discard(p) ==
  /\ proc[p].ph = "discard"
  /\ journal' = [journal EXCEPT ![proc[p].name] = Nothing]
  /\ Go(p, After(p))
  /\ UNCHANGED <<epoch, pending, stored, ideal, late, torn>>

\* A write of the application fails.  The writer's own commit is decided all the same, and
\* its caller is told so; another's transaction fails.
GivesUp(p) ==
  /\ proc[p].ph \in {"load", "apply", "discard"}
  /\ Go(p, Idle)
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>

Ends(p) ==
  /\ proc[p].ph \notin {"idle", "down"}
  /\ Go(p, [Idle EXCEPT !.ph = "down"])
  /\ UNCHANGED <<epoch, pending, stored, ideal, journal, late, torn>>

Next ==
  \/ \E p \in Procs :
       \/ Start(p) \/ ReadFence(p) \/ Conclude(p) \/ Large(p) \/ Decide(p) \/ Undo(p)
       \/ Load(p) \/ Clear(p) \/ Discard(p) \/ GivesUp(p) \/ Ends(p)
       \/ \E x \in Items : Read(p, x) \/ Record(p, x) \/ Apply(p, x)
       \/ \E writes \in SUBSET Items \ {{}} : Small(p, writes)
  \/ \E d \in late : LateLands(d)
Spec == Init /\ [][Next]_vars
Symmetry == Permutations(Procs) \cup Permutations(Names)

-----------------------------------------------------------------------------
\* Every commit, and every conclusion kept, rests on the records as all decided commits
\* before it left them: the transactions are serializable, in the order of the epoch.
Serializable == ~torn
\* With no commit pending, the table holds every decided commit whole and nothing else.
SettledIsWhole == pending = None => stored = ideal
\* A pending commit can always be finished, by any process.
JournalKept == pending # None => \A x \in Items : journal[pending][x] = epoch

\* Not a guarantee: a commit whose caller was told that it is made is in the table.  Reads
\* outside a transaction may miss it until the next transaction begins (README).
AnsweredIsStored ==
  [][\A p \in Procs : (proc[p].mine /\ proc[p].ph \in {"load", "apply", "discard"} /\ proc'[p].ph = "idle")
                        => \A x \in Items : stored'[x] = ideal'[x]]_vars
\* Reachability: a process applies the commit of another.
NeverHelped == \A p \in Procs : ~(proc[p].ph = "apply" /\ ~proc[p].mine /\ proc[p].todo # Items)
=============================================================================
