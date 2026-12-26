-------------------------------- MODULE RowLocks --------------------------------
(* The row locks a transaction keeps, replicated with the range (033 FR-004, FR-007, D-255).            *)
(* Four strengths: 1 KEY SHARE, 2 SHARE, 3 NO KEY UPDATE, 4 UPDATE. The leader of a key keeps in memory  *)
(* the queue of who waits; it proposes LockRows for a waiter that conflicts with no holder, with no      *)
(* proposal on its way and with nobody ahead that can go now, and answers once the entry is applied.     *)
(* A waiter always waits for holders, never only for another waiter: a request that no holder stops      *)
(* goes at once. A change of leader loses the queue and may lose the entries on their way; the clients   *)
(* ask again. A running transaction may release a lock (ROLLBACK TO a savepoint) or end.                 *)
(* A waiter that has waited deadlock_timeout looks for a cycle among nodes that answer one at a time:    *)
(* the first pass follows a path of waits back to itself, noting the number of each wait; then it puts   *)
(* its mark on its own wait and the second pass reads the same waits again. If every wait is the same    *)
(* and still for the next one, there was a moment at which all of them were waiting: a real cycle. It    *)
(* fails (40P01) if it met no other mark; if it met one it does not: the one with the lowest number goes *)
(* over the second pass again and the others take their mark away.                                       *)
(* Mutant: "none"; "answer_before_apply" and "locks_in_memory" (ToldAreHeld fails), "ignores_proposed"   *)
(* (Exclusive fails), "no_mark" (two fail in one cycle) and "one_pass" (fails without a cycle): for both *)
(* of these VictimsAreInACycle fails.                                                                    *)
(* Here a lock is held once its entry is applied. A lock that is told before, or that stays in the       *)
(* memory of the leader until the commit, which proves it, is in FlyingWrites and KeptWrites.            *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Txns, Keys, Modes, MaxWaits, MaxChanges, Mutant

None == [k |-> 0, m |-> 0]
Running == "running"
Ended == "ended"
Idle == "idle"
Path == "path"      \* first pass
Check == "check"    \* second pass

VARIABLES
    phase,   \* of each transaction
    ask,     \* the lock it waits for
    waits,   \* how many times it waited: the number of its wait
    held,    \* replicated locks of each key: {<<t, m>>}
    prop,    \* entries on their way: {<<k, t, m>>}
    queue,   \* the leader's queue of each key
    told,    \* ghost: locks each client was told it has: {<<k, m>>}
    det,     \* the detector of each transaction: [st, path, i, met]
    marked,  \* transactions with a mark on their wait
    changes, \* changes of leader so far
    phantom  \* ghost: a transaction failed that was in no cycle

vars == <<phase, ask, waits, held, prop, queue, told, det, marked, changes, phantom>>

NoDet == [st |-> Idle, path |-> <<>>, i |-> 0, met |-> {}]
Conflict(a, b) == a + b > 4
\* 1 stops 4; 2 stops 3 and 4; 3 stops 2, 3 and 4; 4 stops all: a + b > 4 says so.

Holders(k) == held[k] \cup {<<p[2], p[3]>> : p \in {q \in prop : q[1] = k}}
Blockers(t) == IF ask[t] = None THEN {} ELSE
    {h[1] : h \in {x \in Holders(ask[t].k) : x[1] # t /\ Conflict(x[2], ask[t].m)}}

RECURSIVE Reach(_, _)
Reach(S, n) == IF n = 0 THEN S ELSE Reach(S \cup UNION {Blockers(t) : t \in S}, n - 1)
InCycle(t) == t \in Reach(Blockers(t), Cardinality(Txns))

Init ==
    /\ phase = [t \in Txns |-> Running]
    /\ ask = [t \in Txns |-> None]
    /\ waits = [t \in Txns |-> 0]
    /\ held = [k \in Keys |-> {}]
    /\ prop = {}
    /\ queue = [k \in Keys |-> <<>>]
    /\ told = [t \in Txns |-> {}]
    /\ det = [t \in Txns |-> NoDet]
    /\ marked = {}
    /\ changes = 0
    /\ phantom = FALSE

Ask(t, k, m) ==
    /\ phase[t] = Running /\ ask[t] = None /\ waits[t] < MaxWaits
    /\ \A x \in told[t] : ~(x[1] = k /\ x[2] >= m)
    /\ ask' = [ask EXCEPT ![t] = [k |-> k, m |-> m]]
    /\ waits' = [waits EXCEPT ![t] = @ + 1]
    /\ UNCHANGED <<phase, held, prop, queue, told, det, marked, changes, phantom>>

Queued(t, k) == \E i \in 1..Len(queue[k]) : queue[k][i] = t
Without(q, t) == SelectSeq(q, LAMBDA x : x # t)

\* The request reaches the leader, the first time or again after a change of leader.
Enqueue(t) ==
    /\ ask[t] # None /\ ~Queued(t, ask[t].k)
    /\ queue' = [queue EXCEPT ![ask[t].k] = Append(@, t)]
    /\ UNCHANGED <<phase, ask, waits, held, prop, told, det, marked, changes, phantom>>

CanGo(t) ==
    LET k == ask[t].k
        there == IF Mutant = "ignores_proposed" THEN held[k] ELSE Holders(k)
    IN \A h \in there : h[1] = t \/ ~Conflict(h[2], ask[t].m)

Grant(k) ==
    /\ \E i \in 1..Len(queue[k]) :
         LET t == queue[k][i] IN
         /\ CanGo(t) /\ \A p \in prop : p[2] # t
         /\ \A j \in 1..(i - 1) : ~CanGo(queue[k][j]) \/ ~Conflict(ask[queue[k][j]].m, ask[t].m)
         /\ prop' = prop \cup {<<k, t, ask[t].m>>}
         /\ IF Mutant = "answer_before_apply"
               THEN /\ told' = [told EXCEPT ![t] = @ \cup {<<k, ask[t].m>>}]
                    /\ ask' = [ask EXCEPT ![t] = None]
                    /\ queue' = [queue EXCEPT ![k] = Without(@, t)]
                    /\ det' = [det EXCEPT ![t] = NoDet]
                    /\ marked' = marked \ {t}
               ELSE UNCHANGED <<told, ask, queue, det, marked>>
    /\ UNCHANGED <<phase, waits, held, changes, phantom>>

\* The entry is applied and the client is told, if it still waits for it. An entry applied after its
\* transaction ended leaves a lock the resolution of the transaction takes away: here, nothing.
Apply(p) ==
    /\ p \in prop
    /\ prop' = prop \ {p}
    /\ LET k == p[1] t == p[2] m == p[3] IN
       IF phase[t] = Ended THEN UNCHANGED <<held, told, ask, queue, det, marked>> ELSE
       /\ held' = [held EXCEPT ![k] = @ \cup {<<t, m>>}]
       /\ IF ask[t] = [k |-> k, m |-> m]
             THEN /\ told' = [told EXCEPT ![t] = @ \cup {<<k, m>>}]
                  /\ ask' = [ask EXCEPT ![t] = None]
                  /\ queue' = [queue EXCEPT ![k] = Without(@, t)]
                  /\ det' = [det EXCEPT ![t] = NoDet]
                  /\ marked' = marked \ {t}
             ELSE UNCHANGED <<told, ask, queue, det, marked>>
    /\ UNCHANGED <<phase, waits, changes, phantom>>

\* Another replica leads k: the queue goes, and any of the entries on their way.
ChangeLeader(k) ==
    /\ changes < MaxChanges
    /\ changes' = changes + 1
    /\ \E lost \in SUBSET {p \in prop : p[1] = k} : prop' = prop \ lost
    /\ queue' = [queue EXCEPT ![k] = <<>>]
    /\ held' = IF Mutant = "locks_in_memory" THEN [held EXCEPT ![k] = {}] ELSE held
    /\ UNCHANGED <<phase, ask, waits, told, det, marked, phantom>>

Gone(t) ==
    /\ phase' = [phase EXCEPT ![t] = Ended]
    /\ ask' = [ask EXCEPT ![t] = None]
    /\ held' = [k \in Keys |-> {h \in held[k] : h[1] # t}]
    /\ queue' = [k \in Keys |-> Without(queue[k], t)]
    /\ told' = [told EXCEPT ![t] = {}]
    /\ det' = [det EXCEPT ![t] = NoDet]
    /\ marked' = marked \ {t}

End(t) ==
    /\ phase[t] = Running /\ ask[t] = None
    /\ Gone(t)
    /\ UNCHANGED <<waits, prop, changes, phantom>>

\* ROLLBACK TO lets go of what was taken on k after the savepoint.
Release(t, k) ==
    /\ phase[t] = Running /\ ask[t] = None /\ \E x \in told[t] : x[1] = k
    /\ told' = [told EXCEPT ![t] = {x \in @ : x[1] # k}]
    /\ held' = [held EXCEPT ![k] = {h \in @ : h[1] # t}]
    /\ UNCHANGED <<phase, ask, waits, prop, queue, det, marked, changes, phantom>>

\* The first pass: the next wait of the path. Back at the first one, the second pass begins.
Follow(t) ==
    /\ ask[t] # None /\ det[t].st \in {Idle, Path}
    /\ LET path == IF det[t].st = Idle THEN <<<<t, waits[t]>>>> ELSE det[t].path
           u == path[Len(path)][1]
       IN \E b \in Blockers(u) :
            CASE b = t ->
                   /\ det' = [det EXCEPT ![t] = [st |-> Check, path |-> path, i |-> 1, met |-> {}]]
                   /\ marked' = marked \cup {t}
              [] b # t /\ ask[b] # None /\ \A j \in 1..Len(path) : path[j][1] # b ->
                   /\ det' = [det EXCEPT ![t] =
                                [st |-> Path, path |-> Append(path, <<b, waits[b]>>), i |-> 0, met |-> {}]]
                   /\ UNCHANGED marked
              [] OTHER -> det' = [det EXCEPT ![t] = NoDet] /\ UNCHANGED marked
    /\ UNCHANGED <<phase, ask, waits, held, prop, queue, told, changes, phantom>>

\* The first pass gives up: a wait of the path is over.
GiveUp(t) ==
    /\ det[t].st = Path /\ Blockers(det[t].path[Len(det[t].path)][1]) = {}
    /\ det' = [det EXCEPT ![t] = NoDet]
    /\ UNCHANGED <<phase, ask, waits, held, prop, queue, told, marked, changes, phantom>>

\* The second pass reads the wait number i of the path again.
Again(t) ==
    /\ det[t].st = Check /\ det[t].i <= Len(det[t].path)
    /\ LET d == det[t]
           u == d.path[d.i][1]
           nextOne == IF d.i = Len(d.path) THEN t ELSE d.path[d.i + 1][1]
           same == ask[u] # None /\ waits[u] = d.path[d.i][2] /\ nextOne \in Blockers(u)
       IN IF same \/ Mutant = "one_pass"
             THEN /\ det' = [det EXCEPT ![t].i = @ + 1,
                                        ![t].met = @ \cup (IF u # t /\ u \in marked THEN {u} ELSE {})]
                  /\ UNCHANGED marked
             ELSE /\ det' = [det EXCEPT ![t] = NoDet]
                  /\ marked' = marked \ {t}
    /\ UNCHANGED <<phase, ask, waits, held, prop, queue, told, changes, phantom>>

Decide(t) ==
    /\ det[t].st = Check /\ det[t].i > Len(det[t].path)
    /\ CASE det[t].met = {} \/ Mutant = "no_mark" ->
              /\ phantom' = (phantom \/ ~InCycle(t))
              /\ Gone(t)
         [] OTHER ->
              /\ IF \E u \in det[t].met : u < t
                    THEN det' = [det EXCEPT ![t] = NoDet] /\ marked' = marked \ {t}
                    ELSE det' = [det EXCEPT ![t].i = 1, ![t].met = {}] /\ UNCHANGED marked
              /\ UNCHANGED <<phase, ask, held, queue, told, phantom>>
    /\ UNCHANGED <<waits, prop, changes>>

Next ==
    \/ \E t \in Txns, k \in Keys, m \in Modes : Ask(t, k, m)
    \/ \E t \in Txns : Enqueue(t) \/ End(t) \/ Follow(t) \/ GiveUp(t) \/ Again(t) \/ Decide(t)
    \/ \E t \in Txns, k \in Keys : Release(t, k)
    \/ \E k \in Keys : Grant(k) \/ ChangeLeader(k)
    \/ \E p \in prop : Apply(p)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in [Txns -> {Running, Ended}]
    /\ waits \in [Txns -> 0..MaxWaits]
    /\ marked \subseteq Txns

\* Two transactions are never told they have locks that exclude each other.
Exclusive ==
    \A t, u \in Txns : t # u =>
        \A x \in told[t], y \in told[u] : x[1] = y[1] => ~Conflict(x[2], y[2])

\* What a client was told is in the range, whoever leads it.
ToldAreHeld == \A t \in Txns : \A x \in told[t] : <<t, x[2]>> \in held[x[1]]

\* Whoever fails for a deadlock is in one at that moment: one failure undoes a cycle.
VictimsAreInACycle == ~phantom
=============================================================================
