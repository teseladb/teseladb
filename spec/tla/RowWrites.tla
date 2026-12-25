-------------------------------- MODULE RowWrites --------------------------------
(* What becomes of the value of a row between the commit of its writer and its release (033 FR-002, FR-004). The     *)
(* commit is one step on the record of the transaction; its value stays provisional in the range until another step *)
(* releases it, and only then is it the committed version of the key. Meanwhile the range does not know how the     *)
(* transaction ended, and the clients do: they read its record.                                                    *)
(* A transaction reads the row, locks it if it is still the one it read, writes it over that version and commits.  *)
(* If it is not, it sends a weak write (KEY SHARE) that expects the version it read, to be refused with the last    *)
(* one. A weak lock does not conflict with the NO KEY UPDATE of a writer: what stops it is the value of the other.  *)
(* RowLocks has the locks and who waits; there a transaction ends and releases in one step, and has no values.      *)
(* Mutant: "none"; "weak_write_over_another" (the weak write takes the place of the value of one that committed:    *)
(* LastCommitStands and NoLostUpdate fail).                                                                        *)
EXTENDS Naturals, FiniteSets

CONSTANTS Txns, Mutant

Nobody == 0
Weak == 1
Strong == {3, 4}

VARIABLES
    phase,    \* of each transaction, by its record
    saw,      \* the version it read, by who wrote it
    locks,    \* {<<t, m>>}
    base,     \* the committed version of the key in the range, by who wrote it
    pending,  \* who has a provisional value in the range
    last      \* ghost: the last one that committed

vars == <<phase, saw, locks, base, pending, last>>

Unread == 1000
Conflict(a, b) == a + b > 4
Stops(t, m) == \E l \in locks : l[1] # t /\ Conflict(l[2], m)

\* What a client finds: it knows by its record whether the writer committed.
Latest == IF pending # Nobody /\ phase[pending] = "committed" THEN pending ELSE base

Init ==
    /\ phase = [t \in Txns |-> "running"]
    /\ saw = [t \in Txns |-> Unread]
    /\ locks = {}
    /\ base = Nobody
    /\ pending = Nobody
    /\ last = Nobody

Read(t) ==
    /\ phase[t] = "running" /\ saw[t] = Unread
    /\ saw' = [saw EXCEPT ![t] = Latest]
    /\ UNCHANGED <<phase, locks, base, pending, last>>

Lock(t, m) ==
    /\ phase[t] = "running" /\ saw[t] = Latest
    /\ \A l \in locks : l[1] # t
    /\ ~Stops(t, m)
    /\ locks' = locks \cup {<<t, m>>}
    /\ UNCHANGED <<phase, saw, base, pending, last>>

\* The range compares with the committed version: the value of another is not one yet.
Write(t) ==
    /\ phase[t] = "running" /\ pending # t
    /\ \E m \in Strong : <<t, m>> \in locks /\ ~Stops(t, m)
    /\ base = saw[t]
    /\ pending = Nobody
    /\ pending' = t
    /\ UNCHANGED <<phase, saw, locks, base, last>>

\* The weak write of one whose version is not the last one. Without the value of another it is refused, which ends the
\* transaction; with it, it waits until that is released.
Ask(t) ==
    /\ phase[t] = "running" /\ saw[t] # Unread /\ saw[t] # Latest /\ pending # t
    /\ ~Stops(t, Weak)
    /\ \/ /\ base # saw[t]
          /\ phase' = [phase EXCEPT ![t] = "undone"]
          /\ UNCHANGED <<locks, pending>>
       \/ /\ Mutant = "weak_write_over_another"
          /\ base = saw[t]
          /\ pending' = t
          /\ locks' = locks \cup {<<t, Weak>>}
          /\ phase' = [phase EXCEPT ![t] = "undone"]
    /\ UNCHANGED <<saw, base, last>>

Commit(t) ==
    /\ phase[t] = "running" /\ pending = t
    /\ phase' = [phase EXCEPT ![t] = "committed"]
    /\ last' = t
    /\ UNCHANGED <<saw, locks, base, pending>>

Abort(t) ==
    /\ phase[t] = "running"
    /\ phase' = [phase EXCEPT ![t] = "undone"]
    /\ UNCHANGED <<saw, locks, base, pending, last>>

\* By itself, or by whoever finds what it left.
Release(t) ==
    /\ phase[t] # "running"
    /\ pending = t \/ \E l \in locks : l[1] = t
    /\ locks' = {l \in locks : l[1] # t}
    /\ pending' = IF pending = t THEN Nobody ELSE pending
    /\ base' = IF pending = t /\ phase[t] = "committed" THEN t ELSE base
    /\ UNCHANGED <<phase, saw, last>>

Next == \E t \in Txns :
    \/ Read(t) \/ Write(t) \/ Ask(t) \/ Commit(t) \/ Abort(t) \/ Release(t)
    \/ \E m \in Strong : Lock(t, m)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in [Txns -> {"running", "committed", "undone"}]
    /\ base \in Txns \cup {Nobody}
    /\ pending \in Txns \cup {Nobody}

\* Whoever reads now finds the last commit, released or not.
LastCommitStands == Latest = last

\* No two that committed wrote over the same version.
NoLostUpdate == \A t, u \in Txns :
    (t # u /\ phase[t] = "committed" /\ phase[u] = "committed") => saw[t] # saw[u]
=============================================================================
