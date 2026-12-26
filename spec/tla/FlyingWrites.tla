------------------------------ MODULE FlyingWrites ------------------------------
(* The writes of a transaction of SQL that travel while its session goes on, and the commit that travels with them   *)
(* (033 FR-004, FR-015). A write is answered once it is in the log of the leader of its key: it flies until a        *)
(* majority has it, and a change of leader may lose it meanwhile. Nobody else gets past it: its latch holds whoever  *)
(* asks for the key until it is applied.                                                                             *)
(* The commit stages the record of the transaction with the keys that fly, and at the same time asks each one whether *)
(* it is there. The transaction is committed once the record is staged and every one of them is applied: then its    *)
(* client is told, and only afterwards the record says committed and the values are released. Without Parallel the   *)
(* record commits at once, after every write was proved.                                                             *)
(* Whoever meets a value of a staged transaction finds out what became of it: it asks for the same keys, and commits *)
(* or aborts the record. A key that waits for its entry has no answer yet; one that is not there will never be, since *)
(* a write is staged only after its leader had it in its log.                                                        *)
(* Mutant: "none"; "commit_without_proof" (nobody asks for the writes), "told_when_staged" (the client is told before *)
(* they are proved), "release_before_commit" (the values go while the record is only staged), "latch_ignored" (who   *)
(* recovers takes a write that flies for one that is not there), "staged_as_running" (a reader takes a staged one    *)
(* for one that goes on), "abort_over_commit" (who recovers does not look at the record again).                      *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS Txns, Keys, MaxLost, Parallel, Mutant

Nobody == 0

VARIABLES
    phase,   \* of the client of each transaction: running, waiting, told, failed or dead
    rec,     \* its record, which a majority has: none, staged, committed or aborted
    wrote,   \* the keys it was told it wrote
    over,    \* the last committed writer it wrote each key over
    proved,  \* the keys its client was told are there
    found,   \* the same for whoever recovers it
    missing, \* whether whoever recovers it found a key without its write
    value,   \* of each key: who has a provisional value there, and whether it is applied
    history, \* of each key: who committed it, in order
    lost,    \* how many writes a change of leader lost
    stale    \* ghost: a read did not see a transaction whose client had been told

vars == <<phase, rec, wrote, over, proved, found, missing, value, history, lost, stale>>

Free == [t |-> Nobody, there |-> TRUE]
LastOf(k) == IF history[k] = <<>> THEN Nobody ELSE history[k][Len(history[k])]
Has(t, k) == value[k].t = t /\ value[k].there
Settled(k) == value[k].there

Init ==
    /\ phase = [t \in Txns |-> "running"]
    /\ rec = [t \in Txns |-> "none"]
    /\ wrote = [t \in Txns |-> {}]
    /\ over = [t \in Txns |-> [k \in Keys |-> Nobody]]
    /\ proved = [t \in Txns |-> {}]
    /\ found = [t \in Txns |-> {}]
    /\ missing = [t \in Txns |-> FALSE]
    /\ value = [k \in Keys |-> Free]
    /\ history = [k \in Keys |-> <<>>]
    /\ lost = 0
    /\ stale = FALSE

\* The leader evaluates it over what is applied and has it in its log.
Write(t, k) ==
    /\ phase[t] = "running" /\ k \notin wrote[t] /\ value[k] = Free
    /\ value' = [value EXCEPT ![k] = [t |-> t, there |-> FALSE]]
    /\ wrote' = [wrote EXCEPT ![t] = @ \cup {k}]
    /\ over' = [over EXCEPT ![t][k] = LastOf(k)]
    /\ UNCHANGED <<phase, rec, proved, found, missing, history, lost, stale>>

Apply(k) ==
    /\ ~value[k].there
    /\ value' = [value EXCEPT ![k].there = TRUE]
    /\ UNCHANGED <<phase, rec, wrote, over, proved, found, missing, history, lost, stale>>

\* Another replica leads the key without the entry: it will never be there.
Lose(k) ==
    /\ ~value[k].there /\ lost < MaxLost
    /\ value' = [value EXCEPT ![k] = Free]
    /\ lost' = lost + 1
    /\ UNCHANGED <<phase, rec, wrote, over, proved, found, missing, history, stale>>

\* The client asks for its keys: before the commit, or while its record is staged.
Prove(t, k) ==
    /\ phase[t] \in {"running", "waiting"} /\ k \in wrote[t] \ proved[t] /\ Settled(k)
    /\ IF Has(t, k)
          THEN proved' = [proved EXCEPT ![t] = @ \cup {k}] /\ UNCHANGED phase
          ELSE phase' = [phase EXCEPT ![t] = "failed"] /\ UNCHANGED proved
    /\ UNCHANGED <<rec, wrote, over, found, missing, value, history, lost, stale>>

\* The record takes the commit. One that was aborted meanwhile refuses it.
Commit(t) ==
    /\ phase[t] = "running" /\ wrote[t] # {}
    /\ Parallel \/ proved[t] = wrote[t] \/ Mutant = "commit_without_proof"
    /\ IF rec[t] = "aborted"
          THEN phase' = [phase EXCEPT ![t] = "failed"] /\ UNCHANGED rec
          ELSE /\ phase' = [phase EXCEPT ![t] = "waiting"]
               /\ rec' = [rec EXCEPT ![t] =
                            IF proved[t] = wrote[t] \/ Mutant = "commit_without_proof" THEN "committed" ELSE "staged"]
    /\ UNCHANGED <<wrote, over, proved, found, missing, value, history, lost, stale>>

Told(t) ==
    /\ phase[t] = "waiting"
    /\ proved[t] = wrote[t] \/ Mutant \in {"told_when_staged", "commit_without_proof"}
    /\ phase' = [phase EXCEPT ![t] = "told"]
    /\ UNCHANGED <<rec, wrote, over, proved, found, missing, value, history, lost, stale>>

\* Its session is cancelled while it waits, whatever became of the keys: the record says how it ended.
GiveUp(t) ==
    /\ phase[t] = "waiting"
    /\ phase' = [phase EXCEPT ![t] = "failed"]
    /\ UNCHANGED <<rec, wrote, over, proved, found, missing, value, history, lost, stale>>

\* Nobody waits for this one.
Finish(t) ==
    /\ phase[t] = "told" /\ rec[t] = "staged"
    /\ rec' = [rec EXCEPT ![t] = "committed"]
    /\ UNCHANGED <<phase, wrote, over, proved, found, missing, value, history, lost, stale>>

\* Its client undoes it.
Undo(t) ==
    /\ phase[t] = "failed" /\ rec[t] \in {"none", "staged"}
    /\ rec' = [rec EXCEPT ![t] = "aborted"]
    /\ UNCHANGED <<phase, wrote, over, proved, found, missing, value, history, lost, stale>>

Die(t) ==
    /\ phase[t] \in {"running", "waiting", "told"}
    /\ phase' = [phase EXCEPT ![t] = IF @ = "told" THEN "told and dead" ELSE "dead"]
    /\ UNCHANGED <<rec, wrote, over, proved, found, missing, value, history, lost, stale>>

\* It said nothing for too long, or so it seems to who finds one of its values.
Abandon(t) ==
    /\ rec[t] = "none"
    /\ rec' = [rec EXCEPT ![t] = "aborted"]
    /\ UNCHANGED <<phase, wrote, over, proved, found, missing, value, history, lost, stale>>

\* Somebody else asks for the keys of one that was staged when it read the record: it may have ended since.
Look(t, k) ==
    /\ rec[t] \in {"staged", "committed"} /\ k \in wrote[t] \ found[t] /\ ~missing[t]
    /\ Settled(k) \/ Mutant = "latch_ignored"
    /\ IF Has(t, k)
          THEN found' = [found EXCEPT ![t] = @ \cup {k}] /\ UNCHANGED missing
          ELSE missing' = [missing EXCEPT ![t] = TRUE] /\ UNCHANGED found
    /\ UNCHANGED <<phase, rec, wrote, over, proved, value, history, lost, stale>>

Recover(t) ==
    /\ \/ rec[t] = "staged"
       \/ Mutant = "abort_over_commit" /\ missing[t] /\ rec[t] = "committed"
    /\ \/ missing[t] /\ rec' = [rec EXCEPT ![t] = "aborted"]
       \/ found[t] = wrote[t] /\ rec' = [rec EXCEPT ![t] = "committed"]
    /\ UNCHANGED <<phase, wrote, over, proved, found, missing, value, history, lost, stale>>

Release(t, k) ==
    /\ Has(t, k)
    /\ rec[t] \in {"committed", "aborted"} \/ (Mutant = "release_before_commit" /\ phase[t] = "told")
    /\ value' = [value EXCEPT ![k] = Free]
    /\ history' = IF rec[t] = "aborted" THEN history ELSE [history EXCEPT ![k] = Append(@, t)]
    /\ UNCHANGED <<phase, rec, wrote, over, proved, found, missing, lost, stale>>

\* A read of a key with no latch. With the value of a staged one it has to know first what became of it.
Read(k) ==
    /\ Settled(k) /\ ~stale
    /\ value[k].t # Nobody
    /\ LET t == value[k].t
           told == phase[t] \in {"told", "told and dead"}
       IN /\ rec[t] = "staged" => Mutant = "staged_as_running"
          /\ stale' = (told /\ rec[t] # "committed")
    /\ UNCHANGED <<phase, rec, wrote, over, proved, found, missing, value, history, lost>>

Next ==
    \/ \E t \in Txns, k \in Keys : Write(t, k) \/ Prove(t, k) \/ Look(t, k) \/ Release(t, k)
    \/ \E t \in Txns : Commit(t) \/ Told(t) \/ GiveUp(t) \/ Finish(t) \/ Undo(t) \/ Die(t) \/ Abandon(t) \/ Recover(t)
    \/ \E k \in Keys : Apply(k) \/ Lose(k) \/ Read(k)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in [Txns -> {"running", "waiting", "told", "failed", "dead", "told and dead"}]
    /\ rec \in [Txns -> {"none", "staged", "committed", "aborted"}]
    /\ wrote \in [Txns -> SUBSET Keys]
    /\ lost \in 0..MaxLost

In(t, k) == \E i \in 1..Len(history[k]) : history[k][i] = t
Kept(t) == \A k \in wrote[t] : Has(t, k) \/ In(t, k)

\* What a client was told is committed is there, whole, whoever died since: its record was not aborted, and what is
\* only staged can still be proved by whoever comes.
ToldStands ==
    \A t \in Txns : phase[t] \in {"told", "told and dead"} =>
        /\ rec[t] \in {"staged", "committed"} /\ Kept(t)
        /\ rec[t] = "staged" => ~missing[t] /\ \A k \in wrote[t] : Has(t, k)

\* A committed one is there with all it wrote.
AllOrNothing == \A t \in Txns : rec[t] = "committed" => Kept(t)

OnlyCommitted ==
    \A t \in Txns, k \in Keys : In(t, k) => rec[t] = "committed"

\* Each one that committed wrote over the version it saw: nobody got in between.
NoLostUpdate ==
    \A k \in Keys : \A i \in 1..Len(history[k]) :
        over[history[k][i]][k] = IF i = 1 THEN Nobody ELSE history[k][i - 1]

ReadsSeeTold == ~stale
=============================================================================
