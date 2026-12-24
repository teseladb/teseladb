------------------------------ MODULE Serializable ------------------------------
(* SERIALIZABLE by validating the reads at the commit (033 FR-003, D-254).                              *)
(* A transaction reads at its mark and writes intents, as in 008. To commit, its coordinator takes a     *)
(* candidate mark above its intents and above the pushes of its record, and asks the ranges it read      *)
(* (RefreshSpans): a version of another transaction above its mark and not above the candidate fails it  *)
(* (40001); an intent of a live transaction at or below the candidate is pushed above it, as a reader    *)
(* does; and the read cache of what it read goes up to the candidate, so that nobody writes there at or  *)
(* below it afterwards. EndTxn carries the mark the reads were validated up to: if a push took the       *)
(* commit above it in the meantime, the record refuses it and the coordinator validates again up to the  *)
(* new mark. A transaction that wrote nothing commits at its mark without validating.                    *)
(* The order of the commits is then a serial order: at its mark each one reads what it would read alone, *)
(* and a reader that wrote nothing goes right after its mark. Two that have the same mark did not touch  *)
(* what the other read.                                                                                  *)
(* Mutant: "none"; "no_validation"; "not_cached" (the read cache stays); "ignores_intents" (no push);    *)
(* "commits_above_validated" (EndTxn takes the pushed mark without validating again): with each of them  *)
(* SerialOrder fails. "commit_below_push" (ReadsAreStable fails).                                        *)
EXTENDS Naturals, FiniteSets

CONSTANTS Txns, Keys, MaxTs, Mutant

NoTxn == 0
Idle == "idle"
Run == "run"
Validate == "validate"
Committed == "committed"
Aborted == "aborted"

VARIABLES now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen

vars == <<now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen>>

Max(a, b) == IF a > b THEN a ELSE b
NoIntent == [t |-> NoTxn, ts |-> 0]
Newest(S) == CHOOSE v \in S : \A w \in S : w.ts <= v.ts
Written(t) == {k \in Keys : intent[k].t = t}
Top(S) == IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

Init ==
    /\ now = 1
    /\ phase = [t \in Txns |-> Idle]
    /\ mark = [t \in Txns |-> 0]
    /\ readSet = [t \in Txns |-> {}]
    /\ intent = [k \in Keys |-> NoIntent]
    /\ ver = [k \in Keys |-> {[ts |-> 0, t |-> NoTxn]}]
    /\ minC = [t \in Txns |-> 0]
    /\ maxRead = [k \in Keys |-> 0]
    /\ cand = [t \in Txns |-> 0]
    /\ left = [t \in Txns |-> {}]
    /\ cts = [t \in Txns |-> 0]
    /\ seen = {}

Tick ==
    /\ now < MaxTs /\ now' = now + 1
    /\ UNCHANGED <<phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen>>

Begin(t) ==
    /\ phase[t] = Idle
    /\ phase' = [phase EXCEPT ![t] = Run]
    /\ mark' = [mark EXCEPT ![t] = now]
    /\ UNCHANGED <<now, readSet, intent, ver, minC, maxRead, cand, left, cts, seen>>

Other(t, k) == intent[k].t \notin {NoTxn, t}

Read(t, k) ==
    /\ phase[t] = Run /\ k \notin readSet[t]
    /\ readSet' = [readSet EXCEPT ![t] = @ \cup {k}]
    /\ IF intent[k].t = t THEN UNCHANGED <<minC, maxRead, seen>> ELSE
       /\ minC' = IF Other(t, k) /\ intent[k].ts <= mark[t]
                     THEN [minC EXCEPT ![intent[k].t] = Max(@, mark[t] + 1)] ELSE minC
       /\ maxRead' = [maxRead EXCEPT ![k] = Max(@, mark[t])]
       /\ seen' = seen \cup {[k |-> k, at |-> mark[t],
                              ts |-> Newest({v \in ver[k] : v.ts <= mark[t]}).ts]}
    /\ UNCHANGED <<now, phase, mark, intent, ver, cand, left, cts>>

End(t, how) ==
    /\ phase' = [phase EXCEPT ![t] = how]
    /\ intent' = [k \in Keys |-> IF intent[k].t = t THEN NoIntent ELSE intent[k]]

\* A change waits for the intent of another; a version above the mark fails it, as in REPEATABLE READ.
Write(t, k) ==
    /\ phase[t] = Run /\ intent[k].t = NoTxn
    /\ IF Newest(ver[k]).ts > mark[t] THEN End(t, Aborted) ELSE
       /\ intent' = [intent EXCEPT ![k] = [t |-> t, ts |-> Max(now, maxRead[k] + 1)]]
       /\ UNCHANGED phase
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, cand, left, cts, seen>>

\* The mark the commit of t would take now.
Would(t) ==
    LET own == Top({intent[k].ts : k \in Written(t)}) IN
    IF Mutant = "commit_below_push" THEN Max(now, own) ELSE Max(Max(now, own), minC[t])

StartCommit(t) ==
    /\ phase[t] = Run
    /\ IF Written(t) = {}
          THEN /\ End(t, Committed)
               /\ cts' = [cts EXCEPT ![t] = mark[t]]
               /\ UNCHANGED <<cand, left>>
          ELSE /\ phase' = [phase EXCEPT ![t] = Validate]
               /\ cand' = [cand EXCEPT ![t] = Would(t)]
               /\ left' = [left EXCEPT ![t] = IF Mutant = "no_validation" THEN {} ELSE readSet[t]]
               /\ UNCHANGED <<intent, cts>>
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, seen>>

Refresh(t, k) ==
    /\ phase[t] = Validate /\ k \in left[t]
    /\ IF \E v \in ver[k] : v.t # t /\ v.ts > mark[t] /\ v.ts <= cand[t]
          THEN /\ End(t, Aborted)
               /\ UNCHANGED <<minC, maxRead, left>>
          ELSE /\ left' = [left EXCEPT ![t] = @ \ {k}]
               /\ minC' = IF Other(t, k) /\ intent[k].ts <= cand[t] /\ Mutant # "ignores_intents"
                             THEN [minC EXCEPT ![intent[k].t] = Max(@, cand[t] + 1)] ELSE minC
               /\ maxRead' = IF Mutant = "not_cached" THEN maxRead
                             ELSE [maxRead EXCEPT ![k] = Max(@, cand[t])]
               /\ UNCHANGED <<phase, intent>>
    /\ UNCHANGED <<now, mark, readSet, ver, cand, cts, seen>>

EndTxn(t) ==
    /\ phase[t] = Validate /\ left[t] = {}
    \* The record takes the coordinator's candidate unless it was pushed.
    /\ LET at == IF Mutant = "commit_below_push" THEN cand[t] ELSE Max(cand[t], minC[t]) IN
       IF at > cand[t] /\ Mutant \notin {"commits_above_validated", "no_validation"}
          THEN /\ cand' = [cand EXCEPT ![t] = at]
               /\ left' = [left EXCEPT ![t] = readSet[t]]
               /\ UNCHANGED <<phase, intent, ver, cts, now>>
          ELSE /\ ver' = [k \in Keys |-> IF intent[k].t = t THEN ver[k] \cup {[ts |-> at, t |-> t]} ELSE ver[k]]
               /\ cts' = [cts EXCEPT ![t] = at]
               /\ End(t, Committed)
               /\ now' = Max(now, at)
               /\ UNCHANGED <<cand, left>>
    /\ UNCHANGED <<mark, readSet, minC, maxRead, seen>>

Abort(t) ==
    /\ phase[t] \in {Run, Validate}
    /\ End(t, Aborted)
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, cand, left, cts, seen>>

Next ==
    \/ Tick
    \/ \E t \in Txns : Begin(t) \/ StartCommit(t) \/ EndTxn(t) \/ Abort(t)
    \/ \E t \in Txns, k \in Keys : Read(t, k) \/ Write(t, k) \/ Refresh(t, k)

Spec == Init /\ [][Next]_vars

\* The pushes of two that validate against each other go up without end: the search stops there.
Bounded == \A t \in Txns : cand[t] <= MaxTs + 2 /\ minC[t] <= MaxTs + 2

TypeOK ==
    /\ phase \in [Txns -> {Idle, Run, Validate, Committed, Aborted}]
    /\ \A k \in Keys : intent[k].t \in Txns \cup {NoTxn}

\* Nothing a committed transaction read changed between its mark and its commit.
SerialOrder ==
    \A t \in Txns : phase[t] = Committed =>
        \A k \in readSet[t] : \A v \in ver[k] : v.t = t \/ v.ts <= mark[t] \/ v.ts > cts[t]

ReadsAreStable == \A r \in seen : \A v \in ver[r.k] : ~(v.ts > r.ts /\ v.ts <= r.at)

\* First committer wins: a version replaces only what its transaction saw.
NoLostUpdate ==
    \A k \in Keys : \A v \in ver[k] : v.t # NoTxn =>
        \A w \in ver[k] : w.ts < v.ts => w.ts <= mark[v.t]
=============================================================================
