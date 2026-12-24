----------------------------- MODULE ReadCommitted -----------------------------
(* The levels READ COMMITTED and REPEATABLE READ of SQL (033 FR-001, FR-002) over the marks of 008. *)
(* Every transaction runs a few statements `UPDATE t SET n = n + 1 WHERE n < Limit` on one row, and *)
(* reads. A statement in READ COMMITTED takes a new mark; one in REPEATABLE READ keeps the mark of   *)
(* the first. A change that finds the intent of a live transaction waits for it to end. Then, if the *)
(* newest version of the row is above the mark of the statement, READ COMMITTED evaluates the        *)
(* condition again on that version and computes the new row from it, and REPEATABLE READ fails       *)
(* (40001). The leader checks that the version the row was computed from is still the newest one     *)
(* when it writes the intent, so the evaluation and the write are two steps here.                    *)
(* A commit goes above every read served on its keys (005 FR-025) and moves the clock to its mark.   *)
(* TxnCommit covers the records and the resolution, so here a commit leaves its versions at once.    *)
(* Mutant: "none"; "stale_value" (after the wait the new row is computed from the version of the     *)
(* statement's mark: NoLostUpdate fails); "stale_condition" (the condition is not evaluated again:   *)
(* ConditionHeld fails); "no_check_at_write" (the leader does not check the version the row was      *)
(* computed from: NoLostUpdate fails); "rr_goes_on" (REPEATABLE READ goes on as READ COMMITTED does: *)
(* RepeatableWrites fails); "old_mark" (a statement of READ COMMITTED keeps the mark of the one      *)
(* before: StatementsAreFresh fails); "commit_below_reads" (ReadsAreStable fails).                   *)
EXTENDS Naturals, FiniteSets

CONSTANTS Txns, Keys, RR, MaxTs, MaxStmts, Limit, Mutant

NoTxn == 0
Idle == "idle"
Ready == "ready"      \* between statements
Update == "update"    \* it has a row to change, computed from the version `from`
Done == "done"
NoRow == [k |-> 0, from |-> 0, n |-> 0]

VARIABLES
    now,     \* the clock
    phase,   \* of each transaction
    stmts,   \* statements begun
    mark,    \* the mark of the statement
    first,   \* the mark of the first statement
    row,     \* the row a change is about to write: key, mark of the version it comes from, new value
    ver,     \* committed versions of each key: [ts, n, t, from]
    intent,  \* [t, n, from] on each key
    maxRead, \* the highest mark a read was served at, for each key
    acked,   \* ghost: the highest commit answered when the statement began
    last,    \* ghost: the highest commit answered
    reads,   \* ghost: [k, at, ts]: a read at `at` that saw the version at `ts`
    fresh    \* ghost: every statement saw what was answered before it

vars == <<now, phase, stmts, mark, first, row, ver, intent, maxRead, acked, last, reads, fresh>>

Max(a, b) == IF a > b THEN a ELSE b
NoIntent == [t |-> NoTxn, n |-> 0, from |-> 0]
Newest(S) == CHOOSE v \in S : \A w \in S : w.ts <= v.ts
Visible(k, at) == Newest({v \in ver[k] : v.ts <= at})
Repeatable(t) == t \in RR

Init ==
    /\ now = 1
    /\ phase = [t \in Txns |-> Idle]
    /\ stmts = [t \in Txns |-> 0]
    /\ mark = [t \in Txns |-> 0]
    /\ first = [t \in Txns |-> 0]
    /\ row = [t \in Txns |-> NoRow]
    /\ ver = [k \in Keys |-> {[ts |-> 0, n |-> 0, t |-> NoTxn, from |-> 0]}]
    /\ intent = [k \in Keys |-> NoIntent]
    /\ maxRead = [k \in Keys |-> 0]
    /\ acked = [t \in Txns |-> 0]
    /\ last = 0
    /\ reads = {}
    /\ fresh = TRUE

Tick ==
    /\ now < MaxTs
    /\ now' = now + 1
    /\ UNCHANGED <<phase, stmts, mark, first, row, ver, intent, maxRead, acked, last, reads, fresh>>

\* The mark a new statement of t takes.
NewMark(t) ==
    IF stmts[t] > 0 /\ (Repeatable(t) \/ Mutant = "old_mark") THEN mark[t] ELSE now

\* What a statement of t finds on k: its own intent, or the version of its mark.
Found(t, k, at) ==
    IF intent[k].t = t THEN [ts |-> intent[k].from, n |-> intent[k].n] ELSE
        LET v == Visible(k, at) IN [ts |-> v.ts, n |-> v.n]

\* A statement begins: it reads k at its mark and, for a change whose condition holds, computes the row.
Statement(t, k, change) ==
    /\ phase[t] \in {Idle, Ready} /\ stmts[t] < MaxStmts
    /\ LET at == NewMark(t)
           v == Found(t, k, at)
       IN /\ mark' = [mark EXCEPT ![t] = at]
          /\ first' = [first EXCEPT ![t] = IF stmts[t] = 0 THEN at ELSE @]
          /\ maxRead' = [maxRead EXCEPT ![k] = Max(@, at)]
          /\ reads' = IF intent[k].t = t THEN reads ELSE reads \cup {[k |-> k, at |-> at, ts |-> v.ts]}
          /\ fresh' = (fresh /\ (Repeatable(t) \/ at >= last))
          /\ IF change /\ v.n < Limit
                THEN /\ phase' = [phase EXCEPT ![t] = Update]
                     /\ row' = [row EXCEPT ![t] = [k |-> k, from |-> v.ts, n |-> v.n + 1]]
                ELSE /\ phase' = [phase EXCEPT ![t] = Ready]
                     /\ UNCHANGED row
    /\ stmts' = [stmts EXCEPT ![t] = @ + 1]
    /\ acked' = [acked EXCEPT ![t] = last]
    /\ UNCHANGED <<now, ver, intent, last>>

\* The leader takes the change: nobody else holds the key (the change waits meanwhile). The version it
\* was computed from is the newest one, and it writes the intent; or it is not, and the level says.
Write(t) ==
    /\ phase[t] = Update
    /\ LET k == row[t].k
           top == Newest(ver[k])
           moved == intent[k].t # t /\ top.ts # row[t].from /\ Mutant # "no_check_at_write"
       IN /\ intent[k].t \in {NoTxn, t}
          /\ CASE ~moved ->
                    /\ intent' = [intent EXCEPT ![k] = [t |-> t, n |-> row[t].n, from |-> row[t].from]]
                    /\ phase' = [phase EXCEPT ![t] = Ready]
                    /\ row' = [row EXCEPT ![t] = NoRow]
               [] moved /\ Repeatable(t) /\ Mutant # "rr_goes_on" ->
                    /\ phase' = [phase EXCEPT ![t] = Done]
                    /\ row' = [row EXCEPT ![t] = NoRow]
                    /\ intent' = [j \in Keys |-> IF intent[j].t = t THEN NoIntent ELSE intent[j]]
               [] OTHER ->
                    \* The row again, from the newest version: the next step writes it, if nobody was faster.
                    /\ IF top.n < Limit \/ Mutant = "stale_condition"
                          THEN /\ row' = [row EXCEPT ![t] =
                                    [k |-> k, from |-> top.ts,
                                     n |-> IF Mutant = "stale_value" THEN row[t].n ELSE top.n + 1]]
                               /\ UNCHANGED phase
                          ELSE /\ row' = [row EXCEPT ![t] = NoRow]
                               /\ phase' = [phase EXCEPT ![t] = Ready]
                    /\ UNCHANGED intent
    /\ UNCHANGED <<now, stmts, mark, first, ver, maxRead, acked, last, reads, fresh>>

Written(t) == {k \in Keys : intent[k].t = t}

Commit(t) ==
    /\ phase[t] = Ready
    /\ LET floor == {maxRead[k] : k \in Written(t)} \cup {Newest(ver[k]).ts : k \in Written(t)}
           top == IF floor = {} THEN 0 ELSE CHOOSE m \in floor : \A x \in floor : x <= m
           cts == IF Mutant = "commit_below_reads" THEN now ELSE Max(now, top + 1)
       IN /\ cts <= MaxTs + 1
          /\ ver' = [k \in Keys |-> IF intent[k].t = t
                       THEN ver[k] \cup {[ts |-> cts, n |-> intent[k].n, t |-> t, from |-> intent[k].from]}
                       ELSE ver[k]]
          /\ now' = Max(now, cts)
          /\ last' = IF Written(t) = {} THEN last ELSE Max(last, cts)
    /\ intent' = [k \in Keys |-> IF intent[k].t = t THEN NoIntent ELSE intent[k]]
    /\ phase' = [phase EXCEPT ![t] = Done]
    /\ UNCHANGED <<stmts, mark, first, row, maxRead, acked, reads, fresh>>

Abort(t) ==
    /\ phase[t] \in {Ready, Update}
    /\ intent' = [k \in Keys |-> IF intent[k].t = t THEN NoIntent ELSE intent[k]]
    /\ phase' = [phase EXCEPT ![t] = Done]
    /\ row' = [row EXCEPT ![t] = NoRow]
    /\ UNCHANGED <<now, stmts, mark, first, ver, maxRead, acked, last, reads, fresh>>

Next ==
    \/ Tick
    \/ \E t \in Txns : Write(t) \/ Commit(t) \/ Abort(t)
    \/ \E t \in Txns, k \in Keys, change \in BOOLEAN : Statement(t, k, change)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ now \in 1..MaxTs + 1
    /\ phase \in [Txns -> {Idle, Ready, Update, Done}]
    /\ \A k \in Keys : intent[k].t \in Txns \cup {NoTxn}

\* Every version comes from the one just before it: no change of a row is lost.
NoLostUpdate ==
    \A k \in Keys : \A v \in ver[k] :
        v.t # NoTxn =>
            LET before == Newest({w \in ver[k] : w.ts < v.ts})
            IN v.from = before.ts /\ v.n > before.n

\* The condition held on the version each change was applied to.
ConditionHeld == \A k \in Keys : \A v \in ver[k] : v.n <= Limit

\* A transaction in REPEATABLE READ only changes the versions its mark sees.
RepeatableWrites ==
    \A k \in Keys : \A v \in ver[k] : v.t \in RR => v.from <= first[v.t]

\* A statement of READ COMMITTED sees every commit that was answered before it began.
StatementsAreFresh == fresh

\* No version appears at or below a read that did not see it.
ReadsAreStable ==
    \A r \in reads : \A v \in ver[r.k] : ~(v.ts > r.ts /\ v.ts <= r.at)
=============================================================================
