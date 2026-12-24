--------------------------- MODULE OnlineSchemaChange ---------------------------
(* Making and dropping an index of a table while transactions change its rows (032 FR-009, D-257).    *)
(* The schema goes through states and no node uses a version older than the one before the last: a    *)
(* state is left only when every node has it (Barrier), with no transaction of an older one running.  *)
(*                                                                                                    *)
(* - "absent": nobody knows the index.                                                                *)
(* - "deleteOnly": who changes a row removes its old entry and adds none.                             *)
(* - "writeOnly": it also adds the new one. The backfill goes on in this state.                       *)
(* - "public": it is read too.                                                                        *)
(* - "leaving": as "writeOnly", on the way out, so that who still reads it finds it right.            *)
(* - "gone": nobody touches it.                                                                       *)
(* - "freed": its entries are removed.                                                                *)
(*                                                                                                    *)
(* The backfill goes row by row: it locks the row, reads it as it is, and writes its entry with the   *)
(* note of how far it went, all in one transaction. It can stop in the middle: the transaction is     *)
(* undone and another one goes on from the note.                                                      *)
(*                                                                                                    *)
(* Faulty variants, which TLC refuses: with Barrier = FALSE a node that lags leaves a row without its *)
(* entry or an entry without its row; with Locks = FALSE a row that changes between the read and the  *)
(* write of the backfill keeps an entry of the value it had.                                          *)
EXTENDS Naturals, FiniteSets

CONSTANTS Node, Row, Val, MaxWrites, Barrier, Locks

None == 0
States == <<"absent", "deleteOnly", "writeOnly", "public", "leaving", "gone", "freed">>
Rank(s) == CHOOSE i \in 1..7 : States[i] = s

VARIABLES
    state,      \* the state of the index in the last version of the schema
    view,       \* the one each node uses
    rows,       \* the value of each row (None: there is no row)
    idx,        \* the entries: <<row, value>>
    done,       \* the rows the note of the backfill says are done
    held,       \* the row a transaction of the backfill is at, with the value it read
    writes      \* how many changes there have been

vars == <<state, view, rows, idx, done, held, writes>>

Init ==
    /\ state = "absent"
    /\ view = [n \in Node |-> "absent"]
    /\ rows \in [Row -> Val \cup {None}]
    /\ idx = {}
    /\ done = {}
    /\ held = {}
    /\ writes = 0

Settled == ~Barrier \/ \A n \in Node : view[n] = state

\* The next version of the schema. The index is public only once every row is done.
Advance ==
    /\ state \notin {"gone", "freed"}
    /\ Settled
    /\ state = "writeOnly" => (done = Row /\ held = {})
    /\ state' = States[Rank(state) + 1]
    /\ UNCHANGED <<view, rows, idx, done, held, writes>>

\* A node takes the next version, when none of its transactions is of the one it had.
Learn(n) ==
    /\ Rank(view[n]) < Rank(state)
    /\ view' = [view EXCEPT ![n] = States[Rank(view[n]) + 1]]
    /\ UNCHANGED <<state, rows, idx, done, held, writes>>

Entry(r, v) == IF v = None THEN {} ELSE {<<r, v>>}

\* A transaction of a node gives a row another value. It waits for who holds the row.
Write(n, r, v) ==
    /\ writes < MaxWrites
    /\ v /= rows[r]
    /\ ~Locks \/ \A h \in held : h[1] /= r
    /\ rows' = [rows EXCEPT ![r] = v]
    /\ idx' = CASE view[n] \in {"absent", "gone", "freed"} -> idx
                [] view[n] = "deleteOnly" -> idx \ Entry(r, rows[r])
                [] OTHER -> (idx \ Entry(r, rows[r])) \cup Entry(r, v)
    /\ writes' = writes + 1
    /\ UNCHANGED <<state, view, done, held>>

Backfilling == state = "writeOnly" /\ Settled

BackfillRead(r) ==
    /\ Backfilling
    /\ held = {}
    /\ r \notin done
    /\ held' = {<<r, rows[r]>>}
    /\ UNCHANGED <<state, view, rows, idx, done, writes>>

BackfillWrite ==
    \E h \in held :
        /\ idx' = idx \cup Entry(h[1], h[2])
        /\ done' = done \cup {h[1]}
        /\ held' = {}
        /\ UNCHANGED <<state, view, rows, writes>>

\* The transaction of the backfill is undone.
BackfillStops ==
    /\ held /= {}
    /\ held' = {}
    /\ UNCHANGED <<state, view, rows, idx, done, writes>>

Free ==
    /\ state = "gone"
    /\ Settled
    /\ state' = "freed"
    /\ idx' = {}
    /\ UNCHANGED <<view, rows, done, held, writes>>

Next ==
    \/ Advance \/ Free \/ BackfillWrite \/ BackfillStops
    \/ \E n \in Node : Learn(n)
    \/ \E n \in Node, r \in Row, v \in Val \cup {None} : Write(n, r, v)
    \/ \E r \in Row : BackfillRead(r)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ state \in {States[i] : i \in 1..7}
    /\ view \in [Node -> {States[i] : i \in 1..7}]
    /\ rows \in [Row -> Val \cup {None}]
    /\ idx \subseteq Row \X Val
    /\ done \subseteq Row
    /\ held \subseteq Row \X (Val \cup {None})
    /\ Cardinality(held) <= 1

\* Whoever reads the index finds the entries of the rows there are and no other.
ReadIsExact ==
    (\E n \in Node : view[n] = "public") =>
        idx = UNION {Entry(r, rows[r]) : r \in Row}

\* Nothing is left of an index that was freed.
FreedIsEmpty == state = "freed" => idx = {}

\* There are two versions of the schema in use at most.
TwoVersions == \A n \in Node : Rank(state) - Rank(view[n]) \in {0, 1}
=============================================================================
