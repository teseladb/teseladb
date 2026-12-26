------------------------------ MODULE KeptWrites -------------------------------
(* A transaction of SQL whose locks and writes stay in the memory of the leader of their range until it commits       *)
(* (033 FR-004): its commit writes the values, already committed, and that it was done, in one entry of the log.     *)
(* The leader may put what it keeps in the log at any time, as provisional values: then the transaction ends by its  *)
(* record, as one of several ranges does. It has to before it hands its range over, and with what has been there for *)
(* long, since whoever waits for a silent transaction aborts its record. A leader that dies loses what it kept.      *)
(* A request to commit may be lost, repeated or arrive late. Who gives up waiting for it takes away what the leader  *)
(* keeps and then asks whether it was done, before saying how the transaction ended.                                  *)
(* Mutant: "none"; "move_with_kept" (the range is handed over with writes in memory), "commit_what_is_left" (a       *)
(* commit does not look at whether all it wrote is there), "undo_without_asking" (who gives up says it was undone),  *)
(* "write_without_lock" (a write does not look at whether its lock is still there), "kept_for_long" (the leader      *)
(* commits what was kept for so long that others may have aborted it), "done_not_noted" (the entry does not say that *)
(* the transaction was done, so asking again finds nothing), "latch_ignored" (a request does not wait for the entries*)
(* of its keys).                                                                                                     *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS Txns, Keys, MaxCrashes, MaxMoves, Mutant

Nobody == 0

VARIABLES
    phase,   \* of the client: running, asked, slow, told, unknown, undone or refused
    asked,   \* whether a request to commit was ever sent: it may be served again at any time
    locked,  \* the keys it was told it locked
    wrote,   \* the keys it was told it wrote
    over,    \* the last committed writer of each key when it locked it
    kept,    \* what the leader has in memory of each transaction: "lock" or "value" for each key, or "no"
    old,     \* whether what is kept of it has been there for long
    logged,  \* of each key: the transaction with something there in the applied log, and what
    log,     \* the entries of the leader that are not applied yet, in order
    done,    \* those whose commit in one entry is applied
    rec,     \* the record of each one: none, aborted or committed
    history, \* of each key: who committed it, in order
    crashes, moves,
    broken   \* ghost: one was committed by its entry after its record was aborted

vars == <<phase, asked, locked, wrote, over, kept, old, logged, log, done, rec, history, crashes, moves, broken>>

None == [t |-> Nobody, what |-> "no"]
LastOf(k) == IF history[k] = <<>> THEN Nobody ELSE history[k][Len(history[k])]
KeysOf(t) == {k \in Keys : kept[t][k] # "no"}
Latched(k) == \E i \in 1..Len(log) : k \in log[i].keys
Free(K) == Mutant = "latch_ignored" \/ \A k \in K : ~Latched(k)
HeldByOther(t, k) == logged[k].t \notin {t, Nobody} \/ \E u \in Txns \ {t} : kept[u][k] # "no"
There(t, k, what) == kept[t][k] = what \/ (logged[k].t = t /\ logged[k].what = what)
Clean(t) == [kept EXCEPT ![t] = [k \in Keys |-> "no"]]

Init ==
    /\ phase = [t \in Txns |-> "running"]
    /\ asked = [t \in Txns |-> FALSE]
    /\ locked = [t \in Txns |-> {}]
    /\ wrote = [t \in Txns |-> {}]
    /\ over = [t \in Txns |-> [k \in Keys |-> Nobody]]
    /\ kept = [t \in Txns |-> [k \in Keys |-> "no"]]
    /\ old = [t \in Txns |-> FALSE]
    /\ logged = [k \in Keys |-> None]
    /\ log = <<>>
    /\ done = {}
    /\ rec = [t \in Txns |-> "none"]
    /\ history = [k \in Keys |-> <<>>]
    /\ crashes = 0 /\ moves = 0
    /\ broken = FALSE

Lock(t, k) ==
    /\ phase[t] = "running" /\ k \notin locked[t]
    /\ ~HeldByOther(t, k) /\ Free({k})
    /\ kept' = [kept EXCEPT ![t][k] = "lock"]
    /\ locked' = [locked EXCEPT ![t] = @ \cup {k}]
    /\ over' = [over EXCEPT ![t][k] = LastOf(k)]
    /\ UNCHANGED <<phase, asked, wrote, old, logged, log, done, rec, history, crashes, moves, broken>>

\* It says what it had left in the key, and is refused if that went with a leader. What is in the log stays there.
Write(t, k) ==
    /\ phase[t] = "running" /\ k \in locked[t] \ wrote[t] /\ Free({k}) /\ ~HeldByOther(t, k)
    /\ IF There(t, k, "lock") \/ Mutant = "write_without_lock"
          THEN /\ wrote' = [wrote EXCEPT ![t] = @ \cup {k}]
               /\ IF logged[k].t = t
                     THEN logged' = [logged EXCEPT ![k].what = "value"] /\ UNCHANGED kept
                     ELSE kept' = [kept EXCEPT ![t][k] = "value"] /\ UNCHANGED logged
               /\ UNCHANGED phase
          ELSE phase' = [phase EXCEPT ![t] = "refused"] /\ UNCHANGED <<wrote, kept, logged>>
    /\ UNCHANGED <<asked, locked, over, old, log, done, rec, history, crashes, moves, broken>>

Ask(t) ==
    /\ phase[t] = "running" /\ wrote[t] # {}
    /\ phase' = [phase EXCEPT ![t] = "asked"]
    /\ asked' = [asked EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<locked, wrote, over, kept, old, logged, log, done, rec, history, crashes, moves, broken>>

Hears(t, what) == phase' = IF phase[t] = "asked" THEN [phase EXCEPT ![t] = what] ELSE phase

\* The leader serves a request to commit, the first or one that comes late.
Serve(t) ==
    /\ asked[t] /\ Free(locked[t])
    /\ LET all == IF Mutant = "commit_what_is_left"
                     THEN \E k \in wrote[t] : kept[t][k] = "value"
                     ELSE (\A k \in locked[t] : kept[t][k] = IF k \in wrote[t] THEN "value" ELSE "lock")
           young == ~old[t] \/ Mutant = "kept_for_long"
       IN IF t \in done
             THEN Hears(t, "told") /\ UNCHANGED <<kept, log, broken>>
          ELSE IF all /\ young
             THEN /\ log' = Append(log, [kind |-> "commit", t |-> t, keys |-> locked[t],
                                         left |-> {k \in wrote[t] : kept[t][k] = "value"}])
                  /\ kept' = Clean(t)
                  /\ broken' = (broken \/ rec[t] = "aborted")
                  /\ UNCHANGED phase
          ELSE IF \A k \in locked[t] : There(t, k, IF k \in wrote[t] THEN "value" ELSE "lock")
             THEN Hears(t, "slow") /\ UNCHANGED <<kept, log, broken>>
          ELSE Hears(t, "refused") /\ UNCHANGED <<kept, log, broken>>
    /\ UNCHANGED <<asked, locked, wrote, over, old, logged, done, rec, history, crashes, moves>>

\* The leader puts in the log what it keeps of one, whatever its reason.
Flush(t) ==
    /\ KeysOf(t) # {} /\ Free(KeysOf(t))
    /\ log' = Append(log, [kind |-> "flush", t |-> t, keys |-> KeysOf(t), left |-> {k \in Keys : kept[t][k] = "value"}])
    /\ kept' = Clean(t)
    /\ UNCHANGED <<phase, asked, locked, wrote, over, old, logged, done, rec, history, crashes, moves, broken>>

Apply ==
    /\ log # <<>>
    /\ LET e == Head(log)
       IN /\ log' = Tail(log)
          /\ IF e.kind = "commit"
                THEN /\ done' = IF Mutant = "done_not_noted" THEN done ELSE done \cup {e.t}
                     /\ history' = [k \in Keys |-> IF k \in e.left THEN Append(history[k], e.t) ELSE history[k]]
                     /\ UNCHANGED logged
                ELSE /\ logged' = [k \in Keys |-> IF k \in e.keys
                                      THEN [t |-> e.t, what |-> IF k \in e.left THEN "value" ELSE "lock"]
                                      ELSE logged[k]]
                     /\ UNCHANGED <<done, history>>
    /\ UNCHANGED <<phase, asked, locked, wrote, over, kept, old, rec, crashes, moves, broken>>

\* By its record, once all it left is in the applied log.
CommitSlow(t) ==
    /\ phase[t] = "slow" /\ Free(locked[t])
    /\ IF rec[t] = "none" /\ \A k \in locked[t] : There(t, k, IF k \in wrote[t] THEN "value" ELSE "lock")
          THEN /\ \A k \in locked[t] : logged[k].t = t
               /\ rec' = [rec EXCEPT ![t] = "committed"] /\ phase' = [phase EXCEPT ![t] = "told"]
          ELSE phase' = [phase EXCEPT ![t] = "refused"] /\ UNCHANGED rec
    /\ UNCHANGED <<asked, locked, wrote, over, kept, old, logged, log, done, history, crashes, moves, broken>>

\* Its session is cancelled, or it was refused: it takes away what it has and says how it ended.
End(t) ==
    /\ phase[t] \in {"running", "asked", "slow"}
    /\ IF Mutant = "undo_without_asking" THEN UNCHANGED kept
       ELSE Free(locked[t]) /\ kept' = Clean(t)
    /\ phase' = [phase EXCEPT ![t] =
                    IF t \in done /\ Mutant # "undo_without_asking" THEN "unknown" ELSE "undone"]
    /\ rec' = IF rec[t] = "none" /\ t \notin done THEN [rec EXCEPT ![t] = "aborted"] ELSE rec
    /\ UNCHANGED <<asked, locked, wrote, over, old, logged, log, done, history, crashes, moves, broken>>

Release(k) ==
    /\ logged[k].t # Nobody /\ rec[logged[k].t] # "none" /\ ~Latched(k)
    /\ logged' = [logged EXCEPT ![k] = None]
    /\ history' = IF rec[logged[k].t] = "committed" /\ logged[k].what = "value"
                     THEN [history EXCEPT ![k] = Append(@, logged[k].t)] ELSE history
    /\ UNCHANGED <<phase, asked, locked, wrote, over, kept, old, log, done, rec, crashes, moves, broken>>

Ages(t) ==
    /\ KeysOf(t) # {} /\ ~old[t]
    /\ old' = [old EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<phase, asked, locked, wrote, over, kept, logged, log, done, rec, history, crashes, moves, broken>>

\* Somebody waits for it, and it said nothing for too long.
Abandon(t) ==
    /\ old[t] /\ rec[t] = "none" /\ t \notin done
    /\ rec' = [rec EXCEPT ![t] = "aborted"]
    /\ kept' = Clean(t)
    /\ UNCHANGED <<phase, asked, locked, wrote, over, old, logged, log, done, history, crashes, moves, broken>>

\* The same, when what it kept is not taken away yet.
AbandonOnly(t) ==
    /\ old[t] /\ rec[t] = "none" /\ t \notin done
    /\ rec' = [rec EXCEPT ![t] = "aborted"]
    /\ UNCHANGED <<phase, asked, locked, wrote, over, kept, old, logged, log, done, history, crashes, moves, broken>>

\* The leader dies: what it kept goes with it, and of its log the new one has a part.
Crash ==
    /\ crashes < MaxCrashes /\ crashes' = crashes + 1
    /\ \E n \in 0..Len(log) : log' = SubSeq(log, 1, n)
    /\ kept' = [t \in Txns |-> [k \in Keys |-> "no"]]
    /\ UNCHANGED <<phase, asked, locked, wrote, over, old, logged, done, rec, history, moves, broken>>

\* The range goes to another leader, whole.
Move ==
    /\ moves < MaxMoves /\ moves' = moves + 1
    /\ Mutant = "move_with_kept" \/ \A t \in Txns : KeysOf(t) = {}
    /\ kept' = [t \in Txns |-> [k \in Keys |-> "no"]]
    /\ UNCHANGED <<phase, asked, locked, wrote, over, old, logged, log, done, rec, history, crashes, broken>>

Next ==
    \/ \E t \in Txns, k \in Keys : Lock(t, k) \/ Write(t, k)
    \/ \E t \in Txns : Ask(t) \/ Serve(t) \/ Flush(t) \/ CommitSlow(t) \/ End(t) \/ Ages(t) \/ Abandon(t) \/ AbandonOnly(t)
    \/ \E k \in Keys : Release(k)
    \/ Apply \/ Crash \/ Move

Spec == Init /\ [][Next]_vars

In(t, k) == \E i \in 1..Len(history[k]) : history[k][i] = t
Committed(t) == t \in done \/ rec[t] = "committed" \/ \E k \in Keys : In(t, k)
Coming(t, k) == logged[k] = [t |-> t, what |-> "value"]

TypeOK ==
    /\ phase \in [Txns -> {"running", "asked", "slow", "told", "unknown", "undone", "refused"}]
    /\ kept \in [Txns -> [Keys -> {"no", "lock", "value"}]]
    /\ rec \in [Txns -> {"none", "aborted", "committed"}]
    /\ crashes \in 0..MaxCrashes /\ moves \in 0..MaxMoves

\* What a client was told is committed is there, whole.
ToldStands ==
    \A t \in Txns : phase[t] = "told" => Committed(t) /\ \A k \in wrote[t] : In(t, k) \/ Coming(t, k)

\* One that was told it was undone, or that it had to be, did not commit and will not.
UndoneStands ==
    \A t \in Txns : phase[t] \in {"undone", "refused"} =>
        ~Committed(t) /\ \A i \in 1..Len(log) : ~(log[i].kind = "commit" /\ log[i].t = t)

AllOrNothing ==
    \A t \in Txns : Committed(t) => \A k \in wrote[t] : In(t, k) \/ (rec[t] = "committed" /\ Coming(t, k))

\* Each one that committed wrote over the version it saw under its lock, and once.
NoLostUpdate ==
    \A k \in Keys : \A i \in 1..Len(history[k]) :
        over[history[k][i]][k] = IF i = 1 THEN Nobody ELSE history[k][i - 1]

\* Only a leader that dies, or a silence that lasts, makes one fail.
RefusedForAReason ==
    \A t \in Txns : phase[t] = "refused" => crashes > 0 \/ old[t]

NeverBoth == ~broken
=============================================================================
