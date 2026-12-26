--------------------------- MODULE PreparedReads ---------------------------
(* SERIALIZABLE and PREPARE TRANSACTION (033 FR-003, FR-011). It goes on from Serializable.tla. A         *)
(* prepared transaction may not fail when it is committed, and the readers that meet its intents push it *)
(* above the mark its reads were validated to. So its reads have to stay as they are until its end,      *)
(* whatever its mark is then:                                                                            *)
(* - it first says that it is being prepared (an intent in the key of its name), and then validates: a   *)
(*   version above its mark, at any height, or an intent of another transaction in what it read fails it; *)
(* - every SERIALIZABLE transaction that wrote looks, once its intents are there and before it commits,   *)
(*   at those that are prepared or being prepared: it fails if it wrote what one of them read, or if it   *)
(*   is not known yet what it read. It commits above those prepared that already committed.               *)
(* One of the two finds the other: either the writer looks after the name is there, or its intents were   *)
(* there before the validation.                                                                          *)
(* The record of who is being prepared may be in the log of its leader alone, and go with it. Whoever     *)
(* meets an intent of it may create the record again: until then a name without a record is of one of     *)
(* which it is not known what it read, as any other that is being prepared.                              *)
(* Mutant: "none"; "no_guard" (who writes does not look); "guard_first" (it looks before its last write); *)
(* "validates_first" (the name goes after the validation); "ignores_writers" (the validation of who       *)
(* prepares pushes the intents it meets, as that of a commit); "not_raised" (who writes may commit at     *)
(* the mark of one prepared that already committed); "missing_is_gone" (a name without a record stops     *)
(* nobody): with each of them SerialOrder fails.                                                          *)
EXTENDS Naturals, FiniteSets

CONSTANTS Txns, Keys, MaxTs, Mutant

NoTxn == 0
Idle == "idle"
Run == "run"
Validate == "validate"
Prepared == "prepared"
Committed == "committed"
Aborted == "aborted"

VARIABLES now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen,
          prep,   \* whether its name is there: it is prepared or being prepared
          looked, \* whether who commits looked at those prepared
          lost    \* whether its record went with a leader

vars == <<now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen, prep, looked, lost>>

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
    /\ prep = [t \in Txns |-> FALSE]
    /\ looked = [t \in Txns |-> FALSE]
    /\ lost = [t \in Txns |-> FALSE]

Tick ==
    /\ now < MaxTs /\ now' = now + 1
    /\ UNCHANGED <<phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen, prep, looked>>

Begin(t) ==
    /\ phase[t] = Idle
    /\ phase' = [phase EXCEPT ![t] = Run]
    /\ mark' = [mark EXCEPT ![t] = now]
    /\ UNCHANGED <<now, readSet, intent, ver, minC, maxRead, cand, left, cts, seen, prep, looked>>

Other(t, k) == intent[k].t \notin {NoTxn, t}

Read(t, k) ==
    /\ phase[t] = Run /\ k \notin readSet[t]
    /\ readSet' = [readSet EXCEPT ![t] = @ \cup {k}]
    /\ IF intent[k].t = t THEN UNCHANGED <<minC, maxRead, seen, prep, looked>> ELSE
       /\ minC' = IF Other(t, k) /\ intent[k].ts <= mark[t]
                     THEN [minC EXCEPT ![intent[k].t] = Max(@, mark[t] + 1)] ELSE minC
       /\ maxRead' = [maxRead EXCEPT ![k] = Max(@, mark[t])]
       /\ seen' = seen \cup {[k |-> k, at |-> mark[t],
                              ts |-> Newest({v \in ver[k] : v.ts <= mark[t]}).ts]}
    /\ UNCHANGED <<now, phase, mark, intent, ver, cand, left, cts, prep, looked>>

End(t, how) ==
    /\ phase' = [phase EXCEPT ![t] = how]
    /\ intent' = [k \in Keys |-> IF intent[k].t = t THEN NoIntent ELSE intent[k]]

\* A change waits for the intent of another; a version above the mark fails it, as in REPEATABLE READ.
Write(t, k) ==
    /\ phase[t] = Run /\ intent[k].t = NoTxn
    /\ ~prep[t] /\ (looked[t] => Mutant = "guard_first")
    /\ IF Newest(ver[k]).ts > mark[t] THEN End(t, Aborted) ELSE
       /\ intent' = [intent EXCEPT ![k] = [t |-> t, ts |-> Max(now, maxRead[k] + 1)]]
       /\ UNCHANGED phase
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, cand, left, cts, seen, prep, looked>>

\* The mark the commit of t would take now.
Would(t) ==
    LET own == Top({intent[k].ts : k \in Written(t)}) IN
    Max(Max(now, own), minC[t])

StartCommit(t) ==
    /\ phase[t] = Run /\ ~prep[t]
    /\ Written(t) # {} => looked[t] \/ Mutant = "no_guard"
    /\ IF Written(t) = {}
          THEN /\ End(t, Committed)
               /\ cts' = [cts EXCEPT ![t] = mark[t]]
               /\ UNCHANGED <<cand, left>>
          ELSE /\ phase' = [phase EXCEPT ![t] = Validate]
               /\ cand' = [cand EXCEPT ![t] = Would(t)]
               /\ left' = [left EXCEPT ![t] = readSet[t]]
               /\ UNCHANGED <<intent, cts>>
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, seen, prep, looked>>

\* What a transaction that wrote finds of those prepared. One that does not know yet what they read fails too.
Guard(t) ==
    /\ phase[t] = Run /\ ~looked[t] /\ (Written(t) # {} \/ Mutant = "guard_first")
    /\ looked' = [looked EXCEPT ![t] = TRUE]
    /\ IF \E p \in Txns \ {t} :
             \/ /\ prep[p] /\ phase[p] \in {Run, "validate_prepare"}
                /\ ~(lost[p] /\ Mutant = "missing_is_gone")
             \/ phase[p] = Prepared /\ Written(t) \cap readSet[p] # {}
          THEN End(t, Aborted)
          ELSE UNCHANGED <<phase, intent>>
    /\ minC' = LET ended == {cts[p] : p \in {q \in Txns : prep[q] /\ phase[q] = Committed}} IN
               IF ended = {} \/ Mutant = "not_raised" THEN minC
               ELSE [minC EXCEPT ![t] = Max(@, Top(ended) + 1)]
    /\ UNCHANGED <<now, mark, readSet, ver, maxRead, cand, left, cts, seen, prep>>

\* PREPARE TRANSACTION of one that wrote: its name, the look at the others, the validation and the record.
Name(t) ==
    /\ phase[t] = Run /\ ~prep[t] /\ Written(t) # {} /\ Mutant # "validates_first"
    /\ ~looked[t]
    /\ prep' = [prep EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen, looked>>

StartPrepare(t) ==
    /\ phase[t] = Run /\ Written(t) # {} /\ (looked[t] \/ Mutant = "no_guard")
    /\ prep[t] \/ Mutant = "validates_first"
    /\ phase' = [phase EXCEPT ![t] = "validate_prepare"]
    /\ cand' = [cand EXCEPT ![t] = Would(t)]
    /\ left' = [left EXCEPT ![t] = readSet[t]]
    /\ UNCHANGED <<now, mark, readSet, intent, ver, minC, maxRead, cts, seen, prep, looked>>

RefreshPrepare(t, k) ==
    /\ phase[t] = "validate_prepare" /\ k \in left[t]
    /\ LET lax == Mutant = "ignores_writers" IN
       IF \/ \E v \in ver[k] : v.t # t /\ v.ts > mark[t]
          \/ Other(t, k) /\ ~lax
          THEN End(t, Aborted) /\ UNCHANGED <<left, minC, maxRead>>
          ELSE /\ left' = [left EXCEPT ![t] = @ \ {k}]
               /\ minC' = IF Other(t, k) /\ intent[k].ts <= cand[t]
                             THEN [minC EXCEPT ![intent[k].t] = Max(@, cand[t] + 1)] ELSE minC
               /\ maxRead' = [maxRead EXCEPT ![k] = Max(@, cand[t])]
               /\ UNCHANGED <<phase, intent>>
    /\ UNCHANGED <<now, mark, readSet, ver, cand, cts, seen, prep, looked>>

\* Without its record it is not prepared.
Prepare(t) ==
    /\ phase[t] = "validate_prepare" /\ left[t] = {}
    /\ IF lost[t] THEN End(t, Aborted) /\ UNCHANGED prep ELSE
       /\ phase' = [phase EXCEPT ![t] = Prepared]
       /\ prep' = [prep EXCEPT ![t] = TRUE]
       /\ UNCHANGED intent
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, cand, left, cts, seen, looked>>

LoseRecord(t) ==
    /\ prep[t] /\ phase[t] \in {Run, "validate_prepare"} /\ ~lost[t]
    /\ lost' = [lost EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen, prep, looked>>

\* A push of whoever meets one of its intents.
CreateRecord(t) ==
    /\ lost[t] /\ Written(t) # {}
    /\ lost' = [lost EXCEPT ![t] = FALSE]
    /\ UNCHANGED <<now, phase, mark, readSet, intent, ver, minC, maxRead, cand, left, cts, seen, prep, looked>>

\* COMMIT PREPARED never fails, wherever its mark is by then. The log keeps it in `ver` before its answer.
CommitPrepared(t) ==
    /\ phase[t] = Prepared
    /\ LET at == Max(Would(t), cand[t]) IN
       /\ ver' = [k \in Keys |-> IF intent[k].t = t THEN ver[k] \cup {[ts |-> at, t |-> t]} ELSE ver[k]]
       /\ cts' = [cts EXCEPT ![t] = at]
       /\ now' = Max(now, at)
    /\ End(t, Committed)
    /\ UNCHANGED <<mark, readSet, minC, maxRead, cand, left, seen, prep, looked>>

Refresh(t, k) ==
    /\ phase[t] = Validate /\ k \in left[t]
    /\ IF \E v \in ver[k] : v.t # t /\ v.ts > mark[t] /\ v.ts <= cand[t]
          THEN /\ End(t, Aborted)
               /\ UNCHANGED <<minC, maxRead, left>>
          ELSE /\ left' = [left EXCEPT ![t] = @ \ {k}]
               /\ minC' = IF Other(t, k) /\ intent[k].ts <= cand[t]
                             THEN [minC EXCEPT ![intent[k].t] = Max(@, cand[t] + 1)] ELSE minC
               /\ maxRead' = [maxRead EXCEPT ![k] = Max(@, cand[t])]
               /\ UNCHANGED <<phase, intent>>
    /\ UNCHANGED <<now, mark, readSet, ver, cand, cts, seen, prep, looked>>

EndTxn(t) ==
    /\ phase[t] = Validate /\ left[t] = {}
    \* The record takes the coordinator's candidate unless it was pushed.
    /\ LET at == Max(cand[t], minC[t]) IN
       IF at > cand[t]
          THEN /\ cand' = [cand EXCEPT ![t] = at]
               /\ left' = [left EXCEPT ![t] = readSet[t]]
               /\ UNCHANGED <<phase, intent, ver, cts, now>>
          ELSE /\ ver' = [k \in Keys |-> IF intent[k].t = t THEN ver[k] \cup {[ts |-> at, t |-> t]} ELSE ver[k]]
               /\ cts' = [cts EXCEPT ![t] = at]
               /\ End(t, Committed)
               /\ now' = Max(now, at)
               /\ UNCHANGED <<cand, left>>
    /\ UNCHANGED <<mark, readSet, minC, maxRead, seen, prep, looked>>

Abort(t) ==
    /\ phase[t] \in {Run, Validate, "validate_prepare", Prepared}
    /\ End(t, Aborted)
    /\ UNCHANGED <<now, mark, readSet, ver, minC, maxRead, cand, left, cts, seen, prep, looked>>

Goes ==
    \/ Tick
    \/ \E t \in Txns : Begin(t) \/ StartCommit(t) \/ EndTxn(t) \/ Abort(t)
    \/ \E t \in Txns : Guard(t) \/ Name(t) \/ StartPrepare(t) \/ Prepare(t) \/ CommitPrepared(t)
    \/ \E t \in Txns, k \in Keys : Read(t, k) \/ Write(t, k) \/ Refresh(t, k) \/ RefreshPrepare(t, k)

Next ==
    \/ Goes /\ UNCHANGED lost
    \/ \E t \in Txns : LoseRecord(t) \/ CreateRecord(t)

Spec == Init /\ [][Next]_vars

\* The pushes of two that validate against each other go up without end: the search stops there.
Bounded == \A t \in Txns : cand[t] <= MaxTs + 2 /\ minC[t] <= MaxTs + 2

TypeOK ==
    /\ phase \in [Txns -> {Idle, Run, Validate, "validate_prepare", Prepared, Committed, Aborted}]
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
