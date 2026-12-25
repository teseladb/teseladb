-------------------------- MODULE PreparedSchema --------------------------
(* COMMIT PREPARED of a transaction that changed the schema (033 FR-011, 031 contracts/schema-lease.md). *)
(* The version of the schema is a key that every change of it writes, so a prepared transaction does not *)
(* keep it: whoever ends the transaction writes it then, in the name of the transaction, whose record    *)
(* decides at once whether its catalogs and the version are visible. Each try to end it is an attempt:   *)
(* - Resume, in the record, gives it the next number and undoes the attempts before it;                   *)
(* - what it writes has its number, and what it reads does not count what an undone attempt wrote;        *)
(* - the commit says which attempt it is of, and the record refuses it if it was undone;                  *)
(* - whoever finds the key of an attempt that says nothing asks the record to undo it, and then takes     *)
(*   away what that attempt wrote and nothing else.                                                       *)
(* A session can stop at any step, for ever or for a while, and a request can arrive at any time later.   *)
(* Nobody looks at a clock here: an attempt can be taken for dead while it lives.                         *)
(* Mutant: "none"; "any_attempt" (the commit does not say its attempt): Together fails; "clean_all"       *)
(* (whoever takes away what an attempt wrote takes away what the transaction has in the key): Together    *)
(* fails; "undone_outside" (an attempt is undone without telling the record): Together fails; "blind"     *)
(* (a write does not look at what it replaces): Together fails; "own_record" (the version is written by   *)
(* another transaction, which commits first): Together fails; "advance_first" (PREPARE TRANSACTION        *)
(* writes the key, as it did): Unblocked fails; "never_undone" (nobody undoes an attempt that stopped):    *)
(* Unblocked fails.                                                                                       *)
EXTENDS Naturals, FiniteSets

CONSTANTS Sessions, MaxOthers, Mutant

VARIABLES
    status,   \* of the record of the prepared transaction: "prepared", "committed" or "aborted"
    attempt,  \* the number of its last attempt, 0 before the first one
    undone,   \* the attempts the record undid
    key,      \* what the transaction has in the key of the version: [n |-> attempt, v |-> value] or None
    version,  \* the version that is committed in the key
    others,   \* how many other changes of the schema committed
    pc,       \* what each session that ends the transaction does
    mine,     \* the attempt of each one
    from,     \* the version it read
    orders    \* the attempts whose value someone was told to take away, which arrives later

vars == <<status, attempt, undone, key, version, others, pc, mine, from, orders>>

None == [n |-> 0, v |-> 0]
Kept == 100   \* the number of what PREPARE TRANSACTION itself writes, in its mutant
Live(n) == n # 0 /\ n \notin undone
Final == status # "prepared"

Init ==
    /\ status = "prepared"
    /\ attempt = 0
    /\ undone = {}
    /\ key = IF Mutant = "advance_first" THEN [n |-> Kept, v |-> 1] ELSE None
    /\ version = 0
    /\ others = 0
    /\ pc = [s \in Sessions |-> "idle"]
    /\ mine = [s \in Sessions |-> 0]
    /\ from = [s \in Sessions |-> 0]
    /\ orders = {}

\* The record gives the next attempt and undoes the one there was.
Resume(s) ==
    /\ pc[s] = "idle" /\ status = "prepared"
    /\ attempt' = attempt + 1
    /\ undone' = undone \cup (1..attempt)
    /\ mine' = [mine EXCEPT ![s] = attempt + 1]
    /\ pc' = [pc EXCEPT ![s] = "read"]
    /\ UNCHANGED <<status, key, version, others, from, orders>>

Read(s) ==
    /\ pc[s] = "read"
    /\ from' = [from EXCEPT ![s] = version]
    /\ pc' = [pc EXCEPT ![s] = "write"]
    /\ UNCHANGED <<status, attempt, undone, key, version, others, mine, orders>>

\* The range has one value of the transaction in the key. A write that finds that of a later attempt, or another
\* version than the one it read, is refused, and the session reads again.
Write(s) ==
    /\ pc[s] = "write"
    /\ IF Mutant = "blind" \/ (version = from[s] /\ key.n <= mine[s])
          THEN /\ IF Mutant = "own_record"
                     THEN version' = from[s] + 1 /\ UNCHANGED key
                     ELSE key' = [n |-> mine[s], v |-> from[s] + 1] /\ UNCHANGED version
               /\ pc' = [pc EXCEPT ![s] = "commit"]
          ELSE /\ pc' = [pc EXCEPT ![s] = "read"]
               /\ UNCHANGED <<key, version>>
    /\ UNCHANGED <<status, attempt, undone, others, mine, from, orders>>

\* The record refuses the commit of an attempt it undid.
Commit(s) ==
    /\ pc[s] = "commit"
    /\ pc' = [pc EXCEPT ![s] = "done"]
    /\ status' = IF status = "prepared" /\ (Mutant = "any_attempt" \/ mine[s] \notin undone)
                    THEN "committed" ELSE status
    /\ UNCHANGED <<attempt, undone, key, version, others, mine, from, orders>>

Rollback ==
    /\ status = "prepared"
    /\ status' = "aborted"
    /\ UNCHANGED <<attempt, undone, key, version, others, pc, mine, from, orders>>

\* Whoever waits for the key of an attempt that seems dead. The commit and this are of the same record: the first wins.
Undo ==
    /\ status = "prepared" /\ Live(key.n) /\ key.n # Kept /\ Mutant # "never_undone"
    /\ undone' = IF Mutant = "undone_outside" THEN undone ELSE undone \cup {key.n}
    /\ orders' = orders \cup {key.n}
    /\ UNCHANGED <<status, attempt, key, version, others, pc, mine, from>>

\* Who finds the value of an attempt that is undone already asks for the same.
Order ==
    /\ key.n # 0 /\ key.n \in undone
    /\ orders' = orders \cup {key.n}
    /\ UNCHANGED <<status, attempt, undone, key, version, others, pc, mine, from>>

\* The order arrives, once or more times, early or late.
TakeAway(n) ==
    /\ n \in orders /\ key.n # 0
    /\ key.n = n \/ Mutant = "clean_all"
    /\ key' = None
    /\ UNCHANGED <<status, attempt, undone, version, others, pc, mine, from, orders>>

\* What is left of a transaction that ended is resolved by its record.
Resolve ==
    /\ Final /\ key.n # 0
    /\ version' = IF status = "committed" /\ Live(key.n) THEN key.v ELSE version
    /\ key' = None
    /\ UNCHANGED <<status, attempt, undone, others, pc, mine, from, orders>>

\* Another change of the schema, which waits while someone has the key.
Other ==
    /\ others < MaxOthers /\ key.n = 0
    /\ version' = version + 1
    /\ others' = others + 1
    /\ UNCHANGED <<status, attempt, undone, key, pc, mine, from, orders>>

Next ==
    \/ \E s \in Sessions : Resume(s) \/ Read(s) \/ Write(s) \/ Commit(s)
    \/ \E n \in 1..Cardinality(Sessions) : TakeAway(n)
    \/ Rollback \/ Undo \/ Order \/ Resolve \/ Other

\* Nothing is owed by the sessions that end the transaction, which can stop at any step: only by who waits.
Fairness ==
    /\ WF_vars(Undo) /\ WF_vars(Order) /\ WF_vars(Resolve)
    /\ \A n \in 1..Cardinality(Sessions) : WF_vars(TakeAway(n))

Spec == Init /\ [][Next]_vars /\ Fairness

\* The version whoever reads now sees.
Seen == IF status = "committed" /\ Live(key.n) THEN key.v ELSE version

TypeOK ==
    /\ status \in {"prepared", "committed", "aborted"}
    /\ undone \subseteq 1..attempt
    /\ pc \in [Sessions -> {"idle", "read", "write", "commit", "done"}]

\* The catalogs and the version are seen at once: there is one version for each change that is seen, the prepared one among
\* them only once it commits. One that is undone moves nothing.
Together == Seen = others + (IF status = "committed" THEN 1 ELSE 0)

\* The key is free again whatever stops, so another change can go on.
Unblocked == [](key.n # 0 => <>(key.n = 0))
=============================================================================
\* Three sessions and two other changes: 129,204 distinct states, depth 22 (25-12-2026). Every mutant of the
\* header is caught.
