------------------------------- MODULE OwnReads --------------------------------
(* What a transaction reads of its own writes while another node may undo it (033 FR-002).        *)
(* The transaction has intents in the ranges and a record that hears of it with each heartbeat.    *)
(* Whoever finds that the record has heard nothing for Abandon undoes the transaction, and then    *)
(* its intents go. A read that comes to the range after that finds neither the intent nor an       *)
(* error. The client gives its answer only when its record heard of it less than Trust ago, by     *)
(* its own clock and counted from when the heartbeat was sent; otherwise it asks the record first. *)
(* The clocks of the nodes differ in Skew at most.                                                 *)
(* Invariant: no answer that is given misses a write of the transaction.                           *)
(* Mutant: "none"; "gives_all" gives every answer; "sent_is_heard" counts a heartbeat from when it *)
(* is sent, whether the record has it or not.                                                      *)
EXTENDS Naturals

CONSTANTS MaxNow, Abandon, Trust, Skew, Mutant

VARIABLES
    now,      \* the clock of the client
    undone,   \* the record says that the transaction was undone
    heard,    \* when the last heartbeat that the record has was sent
    intents,  \* its writes are still in the ranges
    beat,     \* the heartbeat in course: [st, at], st one of "no", "sent", "taken", "refused"
    known,    \* when the last heartbeat that the client counts was sent
    read,     \* the read in course: "no", "asked", "found", "missed"
    failed,   \* the client knows that it was undone
    broken    \* ghost: an answer without its write was given

vars == <<now, undone, heard, intents, beat, known, read, failed, broken>>

NoBeat == [st |-> "no", at |-> 0]

TypeOK ==
    /\ now \in 0..MaxNow /\ heard \in 0..MaxNow /\ known \in 0..MaxNow
    /\ undone \in BOOLEAN /\ intents \in BOOLEAN /\ failed \in BOOLEAN /\ broken \in BOOLEAN
    /\ beat \in [st : {"no", "sent", "taken", "refused"}, at : 0..MaxNow]
    /\ read \in {"no", "asked", "found", "missed"}

Init ==
    /\ now = 0 /\ heard = 0 /\ known = 0
    /\ undone = FALSE /\ intents = TRUE /\ failed = FALSE /\ broken = FALSE
    /\ beat = NoBeat /\ read = "no"

Tick ==
    /\ now < MaxNow
    /\ now' = now + 1
    /\ UNCHANGED <<undone, heard, intents, beat, known, read, failed, broken>>

SendBeat ==
    /\ beat.st = "no" /\ ~failed
    /\ beat' = [st |-> "sent", at |-> now]
    /\ known' = IF Mutant = "sent_is_heard" THEN now ELSE known
    /\ UNCHANGED <<now, undone, heard, intents, read, failed, broken>>

\* The record takes it, unless the transaction was undone.
TakeBeat ==
    /\ beat.st = "sent"
    /\ beat' = [beat EXCEPT !.st = IF undone THEN "refused" ELSE "taken"]
    /\ heard' = IF undone THEN heard ELSE beat.at
    /\ UNCHANGED <<now, undone, intents, known, read, failed, broken>>

EndBeat ==
    /\ beat.st \in {"taken", "refused"}
    /\ known' = IF beat.st = "taken" THEN beat.at ELSE known
    /\ failed' = (beat.st = "refused")
    /\ beat' = NoBeat
    /\ UNCHANGED <<now, undone, heard, intents, read, broken>>

\* It is lost on its way, before the record or after it.
LoseBeat ==
    /\ beat.st # "no"
    /\ beat' = NoBeat
    /\ UNCHANGED <<now, undone, heard, intents, known, read, failed, broken>>

\* Another node, whose clock may be ahead.
Undo ==
    /\ ~undone /\ heard + Abandon < now + Skew
    /\ undone' = TRUE
    /\ UNCHANGED <<now, heard, intents, beat, known, read, failed, broken>>

Clean ==
    /\ undone /\ intents
    /\ intents' = FALSE
    /\ UNCHANGED <<now, undone, heard, beat, known, read, failed, broken>>

Ask ==
    /\ read = "no" /\ ~failed
    /\ read' = "asked"
    /\ UNCHANGED <<now, undone, heard, intents, beat, known, failed, broken>>

Look ==
    /\ read = "asked"
    /\ read' = IF intents THEN "found" ELSE "missed"
    /\ UNCHANGED <<now, undone, heard, intents, beat, known, failed, broken>>

Give ==
    /\ read \in {"found", "missed"} /\ ~failed
    /\ Mutant # "gives_all" => now < known + Trust
    /\ broken' = (broken \/ read = "missed")
    /\ read' = "no"
    /\ UNCHANGED <<now, undone, heard, intents, beat, known, failed>>

Next ==
    \/ Tick \/ SendBeat \/ TakeBeat \/ EndBeat \/ LoseBeat
    \/ Undo \/ Clean \/ Ask \/ Look \/ Give

Spec == Init /\ [][Next]_vars

NoAnswerMissesAWrite == ~broken
=============================================================================
