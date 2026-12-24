------------------------------- MODULE Savepoints -------------------------------
(* The savepoints of a transaction by the order of its writes (033 FR-009, FR-010, D-256). Every       *)
(* command of the transaction takes the next order. An intent keeps, for its key, every value the      *)
(* transaction wrote with its order. ROLLBACK TO adds the span of orders [sp, next) to the undone       *)
(* spans of the coordinator and writes nothing in the ranges; the orders are never given again. What    *)
(* the transaction sees on a key is the newest value whose order is below the reader's and in no undone *)
(* span, or what was committed. EndTxn carries the spans, and the resolution commits that same value,   *)
(* or drops the intent when every order is undone.                                                      *)
(* A write is a message that may arrive after the ROLLBACK TO that undid it: the statement was          *)
(* cancelled. The commit waits for every message (008 FR-021).                                          *)
(* A key all of whose orders are undone is free for another transaction, which learns the spans from    *)
(* the record: ROLLBACK TO writes them there before it frees anything (publish). `other` is that        *)
(* transaction: it takes a key only when the spans in the record undo every order on it.                *)
(* Mutant: "none"; "reuse_orders" (ROLLBACK TO goes back to the order of the savepoint: SeesItsWrites   *)
(* fails); "commit_ignores_spans" (CommitsWhatItSaw fails); "one_value" (an intent keeps only the last  *)
(* value: SeesItsWrites fails); "sees_own_command" (a reader sees its own order: SeesItsWrites fails);  *)
(* "frees_by_newest" (the other transaction looks only at the newest order of the key: SeesItsWrites    *)
(* fails).                                                                                              *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Keys, MaxOrder, MaxDepth, Mutant

VARIABLES
    next,     \* the next order
    stack,    \* the open savepoints: [at, saved], with the ghost of what the transaction saw there
    undone,   \* the undone spans, as the coordinator knows them
    recorded, \* the spans in the record
    hist,     \* for each key, the set of [o, v] its intent keeps
    inflight, \* writes not arrived yet: [k, o, v]
    want,     \* ghost: what the transaction has to see on each key, 0 when it wrote nothing
    taken,    \* keys the other transaction took
    cursor,   \* an open cursor: its order and the ghost of what it has to see
    result,   \* ghost: what the commit left on each key
    done

vars == <<next, stack, undone, recorded, hist, inflight, want, taken, cursor, result, done>>

NoCursor == [at |-> 0, saw |-> [k \in Keys |-> 0]]

Init ==
    /\ next = 1
    /\ stack = <<>>
    /\ undone = {}
    /\ recorded = {}
    /\ hist = [k \in Keys |-> {}]
    /\ inflight = {}
    /\ want = [k \in Keys |-> 0]
    /\ taken = {}
    /\ cursor = NoCursor
    /\ result = [k \in Keys |-> 0]
    /\ done = FALSE

In(o, spans) == \E s \in spans : o >= s[1] /\ o < s[2]

\* The value of k for a reader at order `at` with these undone spans; 0 when there is none.
Value(k, at, spans) ==
    LET live == {h \in hist[k] : ~In(h.o, spans) /\
                                 (h.o < at \/ (Mutant = "sees_own_command" /\ h.o = at))}
    IN IF live = {} THEN 0 ELSE (CHOOSE h \in live : \A g \in live : g.o <= h.o).v

\* A command writes k; its value is its order, which no other write has (the reuse mutant aside).
Send(k) ==
    /\ ~done /\ next <= MaxOrder /\ k \notin taken /\ inflight = {}
    /\ inflight' = {[k |-> k, o |-> next, v |-> next + 10 * Len(stack)]}
    /\ next' = next + 1
    /\ want' = [want EXCEPT ![k] = next + 10 * Len(stack)]
    /\ UNCHANGED <<stack, undone, recorded, hist, taken, cursor, result, done>>

Arrive ==
    /\ \E w \in inflight :
         /\ w.k \notin taken
         /\ hist' = [hist EXCEPT ![w.k] =
                (IF Mutant = "one_value" THEN {} ELSE {h \in @ : h.o # w.o}) \cup {[o |-> w.o, v |-> w.v]}]
         /\ inflight' = inflight \ {w}
    /\ UNCHANGED <<next, stack, undone, recorded, want, taken, cursor, result, done>>

\* A write whose key was taken meanwhile is refused: its statement fails, as if it had not run.
Refused ==
    /\ \E w \in inflight :
         /\ w.k \in taken
         /\ inflight' = inflight \ {w}
         /\ want' = [want EXCEPT ![w.k] = 0]
    /\ UNCHANGED <<next, stack, undone, recorded, hist, taken, cursor, result, done>>

Savepoint ==
    /\ ~done /\ Len(stack) < MaxDepth /\ inflight = {}
    /\ stack' = Append(stack, [at |-> next, saved |-> want])
    /\ UNCHANGED <<next, undone, recorded, hist, inflight, want, taken, cursor, result, done>>

Release ==
    /\ ~done /\ stack # <<>> /\ inflight = {}
    /\ stack' = SubSeq(stack, 1, Len(stack) - 1)
    /\ UNCHANGED <<next, undone, recorded, hist, inflight, want, taken, cursor, result, done>>

\* ROLLBACK TO a savepoint, also with a write of a cancelled statement on its way.
RollbackTo(i) ==
    /\ ~done /\ i \in 1..Len(stack) /\ next > stack[i].at
    /\ undone' = undone \cup {<<stack[i].at, next>>}
    /\ want' = stack[i].saved
    /\ stack' = SubSeq(stack, 1, i)
    /\ next' = IF Mutant = "reuse_orders" THEN stack[i].at ELSE next
    /\ cursor' = IF cursor.at > stack[i].at THEN NoCursor ELSE cursor
    /\ UNCHANGED <<recorded, hist, inflight, taken, result, done>>

Publish ==
    /\ recorded # undone
    /\ recorded' = undone
    /\ UNCHANGED <<next, stack, undone, hist, inflight, want, taken, cursor, result, done>>

OpenCursor ==
    /\ ~done /\ cursor.at = 0 /\ inflight = {}
    /\ cursor' = [at |-> next, saw |-> want]
    /\ UNCHANGED <<next, stack, undone, recorded, hist, inflight, want, taken, result, done>>

\* The other transaction takes a key the first one wrote and undid.
Take(k) ==
    /\ ~done /\ k \notin taken /\ hist[k] # {}
    /\ IF Mutant = "frees_by_newest"
          THEN In((CHOOSE h \in hist[k] : \A g \in hist[k] : g.o <= h.o).o, recorded)
          ELSE \A h \in hist[k] : In(h.o, recorded)
    /\ taken' = taken \cup {k}
    /\ hist' = [hist EXCEPT ![k] = {}]
    /\ UNCHANGED <<next, stack, undone, recorded, inflight, want, cursor, result, done>>

Commit ==
    /\ ~done /\ inflight = {}
    /\ done' = TRUE
    /\ result' = [k \in Keys |-> Value(k, MaxOrder + 1, IF Mutant = "commit_ignores_spans" THEN {} ELSE undone)]
    /\ UNCHANGED <<next, stack, undone, recorded, hist, inflight, want, taken, cursor>>

Next ==
    \/ \E k \in Keys : Send(k) \/ Take(k)
    \/ \E i \in 1..MaxDepth : RollbackTo(i)
    \/ Arrive \/ Refused \/ Savepoint \/ Release \/ Publish \/ OpenCursor \/ Commit

Spec == Init /\ [][Next]_vars

TypeOK == next \in 1..MaxOrder + 1 /\ Len(stack) <= MaxDepth

\* Between commands the transaction sees what it wrote and did not undo, and a cursor what there was when it
\* was opened.
SeesItsWrites ==
    (inflight = {} /\ ~done) =>
        \A k \in Keys :
            /\ Value(k, next, undone) = want[k]
            /\ cursor.at > 0 => Value(k, cursor.at, undone) = cursor.saw[k]

CommitsWhatItSaw == done => result = want

\* The other transaction takes no key that holds a write that was answered and is still good.
NothingTaken == \A k \in taken : want[k] = 0 \/ \E w \in inflight : w.k = k
=============================================================================
