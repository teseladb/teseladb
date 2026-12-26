------------------------------- MODULE SharedRows -------------------------------
(* The locks and the values of the transactions of SQL that have not ended, in a table that every core of the node    *)
(* reads and changes (033 FR-021). The leader of the range goes on as in KeptWrites: a request takes the latches of   *)
(* its keys, looks at the table and at the log, and changes the table or proposes an entry. A session that runs in    *)
(* the node of the leader may lock and write a key by itself, without a request: it notes how many latches of the key *)
(* were let go, reads the last version of the key, and then, alone with the key for an instant, looks at whether it   *)
(* may have it and takes it. In that instant it needs the table open, the latch of the key free, no latch of the key  *)
(* let go since it noted the count and nobody else in the key. If something is missing it asks the leader. The count  *)
(* is only ever compared with the one noted, so what is kept here of it is whether a latch was let go since.          *)
(* The latch gives the leader the key: from the moment it is counted, no session changes it by itself. A commit goes   *)
(* out of the table when it is proposed and shows in the store when it is applied, with its latch held all that time. *)
(* Before the range changes hands the leader closes the table and then looks at every key: a session is either seen   *)
(* or finds the table closed. What it finds goes to the log. When only some of its keys go, as in a split, the table  *)
(* opens again for the rest with another number: a session that still has the view of all of them finds it changed.   *)
(* Locks are exclusive here: the modes that let others through are of RowLocks. Each session writes what it locks, and *)
(* may write it again.                                                                                                *)
(* Mutant: "none"; "ignores_latch" (a session does not look at the latch), "ignores_releases" (nor at the latches let *)
(* go), "counts_late" (it notes the count after it reads), "ignores_closed" (nor at whether the table is closed),     *)
(* "looks_first" (the leader looks at the table before its latch counts), "goes_on_blind" (a session that writes a key *)
(* again does not look at whether it still has it), "opens_same" (a table that opens again has the number it had).    *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS Txns, Keys, MaxCrashes, MaxMoves, Mutant

Nobody == 0
Free == [stage |-> "free", t |-> Nobody, what |-> "none"]

VARIABLES
    phase,   \* of each transaction: running, asked (it sent its commit), slow (it ends by its record), told or refused
    wrote,   \* the keys it was told it wrote
    over,    \* the last committed writer of each key when it took it
    tab,     \* the table of each leader: who has each key
    open,    \* whether the table of each leader takes anything
    turn,    \* how many times it opened again
    own,     \* the leader of each key
    latch,   \* of each key: the request that holds its latch, with its stage and what it does
    seen,    \* in one mutant, what the request with the latch of a key found in the table before its latch counted
    logged,  \* who has a provisional value in the log in each key
    history, \* of each key: who committed it, in order
    sess,    \* what a session does by itself: its step, the key, its leader with the number of its table, whether no latch
             \* of the key was let go since it noted the count, what it read and whether nothing provisional was over it
    looked,  \* the keys a leader found empty since it closed its table
    crashes, moves

vars == <<phase, wrote, over, tab, open, turn, own, latch, seen, logged, history, sess, looked, crashes, moves>>

Epochs == 0..(MaxCrashes + MaxMoves)
Idle == [step |-> "idle", key |-> Nobody, at |-> 0, turn |-> 0, same |-> TRUE, read |-> Nobody, clean |-> TRUE]
LastOf(k) == IF history[k] = <<>> THEN Nobody ELSE history[k][Len(history[k])]
\* Who has a key in the table of its leader, that table without some keys of a transaction, and the next leader.
Holder(k) == tab[own[k]][k]
Without(t, K) ==
    [e \in Epochs |-> [k \in Keys |-> IF k \in K /\ own[k] = e /\ tab[e][k] = t THEN Nobody ELSE tab[e][k]]]
NewLeader == crashes + moves + 1
KeysOf(t) == {k \in Keys : Holder(k) = t}
\* A session does one thing at a time.
Idles(t) == phase[t] = "running" /\ sess[t].step = "idle" /\ \A k \in Keys : latch[k].t # t \/ latch[k].what # "write"
Has(t, k) == Holder(k) = t \/ logged[k] = t
Whole(t) == \A k \in wrote[t] : Has(t, k)

Init ==
    /\ phase = [t \in Txns |-> "running"]
    /\ wrote = [t \in Txns |-> {}]
    /\ over = [t \in Txns |-> [k \in Keys |-> Nobody]]
    /\ tab = [e \in Epochs |-> [k \in Keys |-> Nobody]]
    /\ open = [e \in Epochs |-> TRUE]
    /\ turn = [e \in Epochs |-> 0]
    /\ own = [k \in Keys |-> 0]
    /\ latch = [k \in Keys |-> Free]
    /\ seen = [k \in Keys |-> Nobody]
    /\ logged = [k \in Keys |-> Nobody]
    /\ history = [k \in Keys |-> <<>>]
    /\ sess = [t \in Txns |-> Idle]
    /\ looked = {}
    /\ crashes = 0 /\ moves = 0

----------------------------------------------------------------------------------
\* A session by itself.

\* It notes the count of the latches of the key let go, with the leader whose view it has.
Notes(t, k) ==
    /\ Idles(t)
    /\ sess' = [sess EXCEPT ![t] = [Idle EXCEPT !.step = "noted", !.key = k, !.at = own[k], !.turn = turn[own[k]]]]
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, latch, seen, logged, history, looked, crashes, moves>>

\* It reads the last version, and whether there is something provisional over it.
Reads(t) ==
    /\ sess[t].step = "noted"
    /\ LET k == sess[t].key
       IN sess' = [sess EXCEPT ![t].step = IF Mutant = "counts_late" THEN "uncounted" ELSE "read",
                               ![t].read = LastOf(k), ![t].clean = (logged[k] = Nobody)]
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, latch, seen, logged, history, looked, crashes, moves>>

\* In the mutant, the count it goes by is the one it notes after it reads.
CountsLate(t) ==
    /\ sess[t].step = "uncounted"
    /\ sess' = [sess EXCEPT ![t].step = "read", ![t].same = TRUE]
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, latch, seen, logged, history, looked, crashes, moves>>

\* Alone with the key: it takes it, or goes to the leader. Of a leader that went it has the table and the latches as that
\* one left them, and the worst they can say is that nobody has the key.
Takes(t) ==
    /\ sess[t].step = "read"
    /\ LET k == sess[t].key
           e == sess[t].at
           may == /\ open[e] \/ Mutant = "ignores_closed"
                  /\ sess[t].turn = turn[e] \/ Mutant = "opens_same"
                  /\ e # own[k] \/ latch[k].stage \in {"free", "looking"} \/ Mutant = "ignores_latch"
                  /\ sess[t].same \/ Mutant = "ignores_releases"
                  /\ sess[t].clean
                  \* One that had it says so, and it is still there.
                  /\ tab[e][k] = IF k \in wrote[t] /\ Mutant # "goes_on_blind" THEN t ELSE Nobody
       IN IF may
             THEN /\ tab' = [tab EXCEPT ![e][k] = t]
                  /\ wrote' = [wrote EXCEPT ![t] = @ \cup {k}]
                  /\ over' = IF k \in wrote[t] THEN over ELSE [over EXCEPT ![t][k] = sess[t].read]
             ELSE UNCHANGED <<tab, wrote, over>>
    /\ sess' = [sess EXCEPT ![t] = Idle]
    /\ UNCHANGED <<phase, open, turn, own, latch, seen, logged, history, looked, crashes, moves>>

----------------------------------------------------------------------------------
\* The leader. A request holds the latch of its keys from before it looks until what it proposed is applied.

Latches(t, K, what) ==
    /\ K # {} /\ \A k \in K : latch[k].stage = "free"
    /\ latch' = [k \in Keys |-> IF k \in K THEN [stage |-> IF Mutant = "looks_first" THEN "looking" ELSE "held",
                                                t |-> t, what |-> what] ELSE latch[k]]
    /\ seen' = [k \in Keys |-> IF k \in K /\ Mutant = "looks_first" THEN Holder(k) ELSE seen[k]]

\* In the mutant, the latch of a request that has looked counts only from here.
Counts(k) ==
    /\ latch[k].stage = "looking"
    /\ latch' = [latch EXCEPT ![k].stage = "held"]
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, seen, logged, history, sess, looked, crashes, moves>>

\* What the sessions noted of keys whose latch is let go is no longer the count.
Noted(K) ==
    LET is(s) == s.key \in K /\ s.at = own[s.key]
    IN [t \in Txns |-> IF is(sess[t]) THEN [sess[t] EXCEPT !.same = FALSE] ELSE sess[t]]

Lets(K) ==
    /\ latch' = [k \in Keys |-> IF k \in K THEN Free ELSE latch[k]]
    /\ sess' = Noted(K)

\* What a request finds in the table, once its latch counts or, in the mutant, before.
Found(k) == IF Mutant = "looks_first" THEN seen[k] ELSE Holder(k)

\* A session asks the leader for a key.
Asks(t, k) ==
    /\ Idles(t)
    /\ Latches(t, {k}, "write")
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, logged, history, sess, looked, crashes, moves>>

\* The leader looks and answers: it is refused when what it had left in the key is not there, and asks again when others
\* have it.
Answers(k) ==
    /\ latch[k].stage = "held" /\ latch[k].what = "write"
    /\ LET t == latch[k].t
           had == k \in wrote[t] /\ Mutant # "goes_on_blind"
       IN IF had /\ ~Has(t, k)
             THEN phase' = [phase EXCEPT ![t] = "refused"] /\ UNCHANGED <<tab, wrote, over>>
          ELSE IF ~had /\ Found(k) = Nobody /\ logged[k] = Nobody /\ open[own[k]]
             THEN /\ tab' = [tab EXCEPT ![own[k]][k] = t]
                  /\ wrote' = [wrote EXCEPT ![t] = @ \cup {k}]
                  /\ over' = IF k \in wrote[t] THEN over ELSE [over EXCEPT ![t][k] = LastOf(k)]
                  /\ UNCHANGED phase
          ELSE UNCHANGED <<phase, tab, wrote, over>>
    /\ Lets({k})
    /\ UNCHANGED <<open, turn, own, seen, logged, history, looked, crashes, moves>>

\* A transaction sends its commit, and the leader takes its latches.
AsksToCommit(t) ==
    /\ Idles(t)
    /\ Latches(t, wrote[t], "commit")
    /\ phase' = [phase EXCEPT ![t] = "asked"]
    /\ UNCHANGED <<wrote, over, tab, open, turn, own, logged, history, sess, looked, crashes, moves>>

\* All it left is in one table: the entry is proposed and the keys go out of the table. When some of it is in the log or
\* in another range it ends by its record, and when some is nowhere it is refused.
Commits(t) ==
    LET K == wrote[t]
    IN /\ phase[t] = "asked" /\ K # {}
       /\ \A k \in K : latch[k] = [stage |-> "held", t |-> t, what |-> "commit"]
       /\ IF (\A k \in K : Found(k) = t) /\ Cardinality({own[k] : k \in K}) = 1
             THEN /\ latch' = [k \in Keys |-> IF k \in K THEN [latch[k] EXCEPT !.stage = "proposed"] ELSE latch[k]]
                  /\ tab' = [e \in Epochs |-> [k \in Keys |-> IF k \in K /\ own[k] = e THEN Nobody ELSE tab[e][k]]]
                  /\ UNCHANGED <<phase, sess>>
          ELSE IF Whole(t)
             THEN phase' = [phase EXCEPT ![t] = "slow"] /\ Lets(K) /\ UNCHANGED tab
          ELSE /\ phase' = [phase EXCEPT ![t] = "refused"] /\ Lets(K)
               /\ tab' = Without(t, Keys)
       /\ UNCHANGED <<wrote, over, open, turn, own, seen, logged, history, looked, crashes, moves>>

\* What a request proposed is applied: a commit shows its values, and what went to the log shows as provisional.
Applies(t, what) ==
    LET K == {k \in Keys : latch[k] = [stage |-> "proposed", t |-> t, what |-> what]}
    IN /\ K # {}
       /\ latch' = [k \in Keys |-> IF k \in K THEN [latch[k] EXCEPT !.stage = "applied"] ELSE latch[k]]
       /\ IF what = "commit"
             THEN history' = [k \in Keys |-> IF k \in K THEN Append(history[k], t) ELSE history[k]] /\ UNCHANGED logged
             ELSE logged' = [k \in Keys |-> IF k \in K THEN t ELSE logged[k]] /\ UNCHANGED history
       /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, seen, sess, looked, crashes, moves>>

\* Then the latches are let go, and a commit is told.
LetsGo(t, what) ==
    LET K == {k \in Keys : latch[k] = [stage |-> "applied", t |-> t, what |-> what]}
    IN /\ K # {}
       /\ Lets(K)
       /\ phase' = IF what = "commit" THEN [phase EXCEPT ![t] = "told"] ELSE phase
       /\ UNCHANGED <<wrote, over, tab, open, turn, own, seen, logged, history, looked, crashes, moves>>

\* The leader puts in the log what a transaction has in the table, as any request.
AsksToFlush(t) ==
    /\ phase[t] \in {"running", "slow"}
    /\ Latches(t, KeysOf(t), "flush")
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, logged, history, sess, looked, crashes, moves>>

Flushes(t) ==
    LET K == {k \in Keys : latch[k] = [stage |-> "held", t |-> t, what |-> "flush"]}
    IN /\ K # {}
       /\ IF \A k \in K : Holder(k) = t
             THEN /\ latch' = [k \in Keys |-> IF k \in K THEN [latch[k] EXCEPT !.stage = "proposed"] ELSE latch[k]]
                  /\ tab' = Without(t, K)
                  /\ UNCHANGED sess
             ELSE Lets(K) /\ UNCHANGED tab
       /\ UNCHANGED <<phase, wrote, over, open, turn, own, seen, logged, history, looked, crashes, moves>>

\* One whose keys are all in the log commits by its record and its values are released, or it was lost with a leader and
\* is refused: here at once, with the latches free.
EndsSlow(t) ==
    /\ phase[t] = "slow" /\ \A k \in wrote[t] : latch[k].stage = "free"
    /\ LET all == \A k \in wrote[t] : logged[k] = t
       IN /\ all \/ ~Whole(t)
          /\ phase' = [phase EXCEPT ![t] = IF all THEN "told" ELSE "refused"]
          /\ history' = [k \in Keys |-> IF all /\ k \in wrote[t] THEN Append(history[k], t) ELSE history[k]]
    /\ logged' = [k \in Keys |-> IF logged[k] = t THEN Nobody ELSE logged[k]]
    /\ sess' = Noted({k \in Keys : logged[k] = t})
    /\ tab' = Without(t, Keys)
    /\ UNCHANGED <<wrote, over, open, turn, own, latch, seen, looked, crashes, moves>>

----------------------------------------------------------------------------------
\* All the keys of a range or some of them go to another leader of the same node: the one that has them closes its
\* table, looks at every key and goes on once all are empty. For the keys that stay the table opens again.
Closed == {e \in {own[k] : k \in Keys} : ~open[e]}
Closes(e) ==
    /\ moves < MaxMoves /\ Closed = {} /\ e \in {own[k] : k \in Keys}
    /\ open' = [open EXCEPT ![e] = FALSE]
    /\ looked' = {}
    /\ UNCHANGED <<phase, wrote, over, tab, turn, own, latch, seen, logged, history, sess, crashes, moves>>

Looks(k) ==
    /\ ~open[own[k]] /\ k \notin looked /\ Holder(k) = Nobody
    /\ looked' = looked \cup {k}
    /\ UNCHANGED <<phase, wrote, over, tab, open, turn, own, latch, seen, logged, history, sess, crashes, moves>>

Moves(e, K) ==
    LET all == {k \in Keys : own[k] = e}
    IN /\ moves < MaxMoves /\ e \in Closed /\ K \subseteq all /\ K # {}
       /\ all \subseteq looked
       /\ \A k \in all : latch[k].stage = "free"
       /\ moves' = moves + 1
       /\ own' = [k \in Keys |-> IF k \in K THEN NewLeader ELSE own[k]]
       /\ open' = [open EXCEPT ![e] = (K # all)]
       /\ turn' = [turn EXCEPT ![e] = @ + 1]
       /\ looked' = {}
       /\ UNCHANGED <<phase, wrote, over, tab, latch, seen, logged, history, sess, crashes>>

\* The node goes without a word: what its leaders had in their tables goes with it, and of what it proposed any part
\* stays. Whoever waited for a commit asks how it ended (KeptWrites).
Crash ==
    /\ crashes < MaxCrashes
    /\ crashes' = crashes + 1
    /\ own' = [k \in Keys |-> NewLeader]
    /\ looked' = {}
    /\ \E Stay \in SUBSET {<<latch[k].t, latch[k].what>> : k \in {h \in Keys : latch[h].stage = "proposed"}} :
         LET of(k, what) == latch[k].stage = "proposed" /\ latch[k].what = what /\ <<latch[k].t, what>> \in Stay
         IN /\ history' = [k \in Keys |-> IF of(k, "commit") THEN Append(history[k], latch[k].t) ELSE history[k]]
            /\ logged' = [k \in Keys |-> IF of(k, "flush") THEN latch[k].t ELSE logged[k]]
    /\ phase' = [t \in Txns |->
                    IF phase[t] # "asked" THEN phase[t]
                    ELSE IF \E k \in Keys : \E i \in 1..Len(history'[k]) : history'[k][i] = t THEN "told"
                    ELSE "refused"]
    /\ latch' = [k \in Keys |-> Free]
    /\ UNCHANGED <<wrote, over, tab, open, turn, seen, sess, moves>>

----------------------------------------------------------------------------------
Next ==
    \/ \E t \in Txns, k \in Keys : Notes(t, k) \/ Asks(t, k)
    \/ \E t \in Txns : \/ Reads(t) \/ CountsLate(t) \/ Takes(t) \/ AsksToCommit(t) \/ Commits(t) \/ AsksToFlush(t)
                       \/ Flushes(t) \/ EndsSlow(t)
                       \/ \E what \in {"commit", "flush"} : Applies(t, what) \/ LetsGo(t, what)
    \/ \E k \in Keys : Answers(k) \/ Counts(k) \/ Looks(k)
    \/ \E e \in Epochs : Closes(e) \/ \E K \in SUBSET Keys : Moves(e, K)
    \/ Crash

Spec == Init /\ [][Next]_vars

In(t, k) == \E i \in 1..Len(history[k]) : history[k][i] = t

TypeOK ==
    /\ phase \in [Txns -> {"running", "asked", "slow", "told", "refused"}]
    /\ \A k \in Keys : latch[k].stage \in {"free", "looking", "held", "proposed", "applied"}
    /\ own \in [Keys -> Epochs] /\ crashes \in 0..MaxCrashes /\ moves \in 0..MaxMoves

\* What a client was told is committed is there, whole, and what it was told is not, is not.
ToldStands == \A t \in Txns : phase[t] = "told" => \A k \in wrote[t] : In(t, k)
RefusedStands == \A t \in Txns : phase[t] = "refused" => \A k \in Keys : ~In(t, k)

\* Each one that committed wrote over the version it saw when it took the key, and once.
NoLostUpdate ==
    \A k \in Keys : \A i \in 1..Len(history[k]) :
        over[history[k][i]][k] = IF i = 1 THEN Nobody ELSE history[k][i - 1]

\* Only a leader that goes without a word makes one fail.
RefusedForAReason == \A t \in Txns : phase[t] = "refused" => crashes > 0
=============================================================================
