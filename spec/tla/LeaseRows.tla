------------------------------- MODULE LeaseRows -------------------------------
(* The rows of the leases of the schema (031 contracts/schema-lease.md, 12). In SchemaLease a lease is there as soon as *)
(* it is asked for, and it is gone as soon as it is given back. Here each one is a row that a range writes and takes    *)
(* out some time after it was asked to, and nobody may hear whether it did. A core that is gone comes back in its place *)
(* and knows nothing of the rows it left. What it asked for may still be on its way then: no range did it yet, or it is *)
(* in the log of one that has no majority, and it takes effect later or never.                                          *)
(* Which version a statement may start at is of SchemaLease: here it takes the newest one of the core.                  *)
(* Mutant leaves out one rule: "same_row" (a lease of a version is always in the same row), "forgets_first" (the core   *)
(* forgets the row that it asks to take out before it knows that it is not there), "forgets_failed" (it forgets the row *)
(* of a lease that it asked for and nobody answered), "owes_early" (it takes out the rows that nobody uses, and that of *)
(* a lease it is asking for is one of them), "owes_renewed" (it takes out a row while it writes it again: what it hears *)
(* of the first can be of before the second), "renews_blind" (it does not look at whether a lease that it wrote again   *)
(* was given back meanwhile), "cleans_all" (as it comes back, it takes for left by another every row that it finds and  *)
(* has no lease of), "never_cleans" (it does not look for them), "cleans_early" (it looks for them while a range can    *)
(* still do what it asked for before it was gone), "cleans_the_rows" (it takes out the rows that are there and not those *)
(* that are being written).                                                                                             *)
EXTENDS Naturals, FiniteSets

CONSTANTS MaxVersion, MaxRows, MaxFaults, Mutant

VARIABLES
    committed,  \* the committed version of the schema
    row,        \* the version each row is of (0: it is not there)
    held,       \* the leases that the core knows it has
    owed,       \* the rows that can be there and that nobody uses
    asking,     \* the lease that it asks for
    renewing,   \* the lease that it writes again
    taking,     \* the row that it asks to take out
    using,      \* the version the statement runs at (0: there is none)
    number,     \* the number of the next row
    first,      \* the first number of this run of the core
    clean,      \* whether it already looked for the rows that another run left
    adrift,     \* what was asked for and nobody waits for any more
    faults,
    broken      \* whether a statement did something at a version too old for it

core == <<held, owed, asking, renewing, taking, using, number, first, clean>>
vars == <<committed, row, core, adrift, faults, broken>>

Rows == 1..MaxRows
Versions == 1..MaxVersion
None == [n |-> 0, v |-> 0, at |-> "none"]
Asks == [n : Rows, v : 0..MaxVersion, at : {"sent", "there"}] \cup {None}
Drifts == [n : Rows, v : 0..MaxVersion, at : {"sent", "logged"}]

Init ==
    /\ committed = 1 /\ row = [r \in Rows |-> 0]
    /\ held = {} /\ owed = {} /\ asking = None /\ renewing = None /\ taking = None
    /\ using = 0 /\ number = 1 /\ first = 1 /\ clean = TRUE /\ adrift = {}
    /\ faults = 0 /\ broken = FALSE

RowsOf(leases) == {l.n : l \in leases}
\* A write that nobody answered in time is in the log of its range or will never be done.
Adrift(ask) == IF ask.at = "sent" THEN {adrift, adrift \cup {[ask EXCEPT !.at = "logged"]}} ELSE {adrift}
\* What is in the log of the range comes before what it is asked to do on the same row.
IsFree(r) == \A a \in adrift : a.n # r \/ a.at = "sent"

\* What the core has to take out once nobody uses some rows. One that is being written again waits until that ends.
Owe(rows) == owed \cup (IF Mutant = "owes_renewed" THEN rows ELSE rows \ {renewing.n})

Ask ==
    /\ asking = None /\ number \in Rows
    /\ asking' = [n |-> IF Mutant = "same_row" THEN committed ELSE number, v |-> committed, at |-> "sent"]
    /\ number' = number + 1
    /\ owed' = IF Mutant = "owes_early" THEN owed \cup {number} ELSE owed
    /\ UNCHANGED <<committed, row, held, renewing, taking, using, first, clean, adrift, faults, broken>>

\* The range writes it.
Write ==
    /\ asking.at = "sent" /\ IsFree(asking.n)
    /\ row' = [row EXCEPT ![asking.n] = asking.v]
    /\ asking' = [asking EXCEPT !.at = "there"]
    /\ UNCHANGED <<committed, held, owed, renewing, taking, using, number, first, clean, adrift, faults, broken>>

\* The core reads the version again once its row is there: only then is the lease of use. It has one of each version.
Get ==
    /\ asking.at = "there"
    /\ asking' = None
    /\ LET same == {l \in held : l.v = asking.v}
           is_last == asking.v = committed
       IN /\ held' = IF is_last THEN (held \ same) \cup {[n |-> asking.n, v |-> asking.v]} ELSE held
          /\ owed' = Owe(IF is_last THEN RowsOf(same) \ {asking.n} ELSE {asking.n})
    /\ UNCHANGED <<committed, row, renewing, taking, using, number, first, clean, adrift, faults, broken>>

\* Nobody answers, and the row can be there, or be there later.
AskFails ==
    /\ asking # None /\ faults < MaxFaults
    /\ adrift' \in Adrift(asking)
    /\ asking' = None
    /\ owed' = IF Mutant = "forgets_failed" THEN owed ELSE owed \cup {asking.n}
    /\ faults' = faults + 1
    /\ UNCHANGED <<committed, row, held, renewing, taking, using, number, first, clean, broken>>

\* No statement runs at the version of a lease.
GiveBack(l) ==
    /\ l.v # using
    /\ held' = held \ {l}
    /\ IF Mutant = "forgets_first"
        THEN taking = None /\ taking' = [n |-> l.n, v |-> 0, at |-> "sent"] /\ UNCHANGED owed
        ELSE owed' = Owe({l.n}) /\ UNCHANGED taking
    /\ UNCHANGED <<committed, row, asking, renewing, using, number, first, clean, adrift, faults, broken>>

TakeOut(r) ==
    /\ taking = None
    /\ taking' = [n |-> r, v |-> 0, at |-> "sent"]
    /\ UNCHANGED <<committed, row, held, owed, asking, renewing, using, number, first, clean, adrift, faults, broken>>

Out ==
    /\ taking.at = "sent" /\ IsFree(taking.n)
    /\ row' = [row EXCEPT ![taking.n] = 0]
    /\ taking' = [taking EXCEPT !.at = "there"]
    /\ UNCHANGED <<committed, held, owed, asking, renewing, using, number, first, clean, adrift, faults, broken>>

TakenOut ==
    /\ taking.at = "there"
    /\ taking' = None
    /\ owed' = owed \ {taking.n}
    /\ UNCHANGED <<committed, row, held, asking, renewing, using, number, first, clean, adrift, faults, broken>>

TakeFails ==
    /\ taking # None /\ faults < MaxFaults
    /\ adrift' \in Adrift(taking)
    /\ taking' = None
    /\ faults' = faults + 1
    /\ UNCHANGED <<committed, row, held, owed, asking, renewing, using, number, first, clean, broken>>

Renew(l) ==
    /\ renewing = None
    /\ renewing' = [n |-> l.n, v |-> l.v, at |-> "sent"]
    /\ UNCHANGED <<committed, row, held, owed, asking, taking, using, number, first, clean, adrift, faults, broken>>

WriteAgain ==
    /\ renewing.at = "sent" /\ IsFree(renewing.n)
    /\ row' = [row EXCEPT ![renewing.n] = renewing.v]
    /\ renewing' = [renewing EXCEPT !.at = "there"]
    /\ UNCHANGED <<committed, held, owed, asking, taking, using, number, first, clean, adrift, faults, broken>>

\* It was given back meanwhile, and can be there again.
Left == IF renewing.n \in RowsOf(held) \/ Mutant = "renews_blind" THEN owed ELSE owed \cup {renewing.n}

Renewed ==
    /\ renewing.at = "there"
    /\ renewing' = None /\ owed' = Left
    /\ UNCHANGED <<committed, row, held, asking, taking, using, number, first, clean, adrift, faults, broken>>

RenewFails ==
    /\ renewing # None /\ faults < MaxFaults
    /\ adrift' \in Adrift(renewing)
    /\ renewing' = None /\ owed' = Left
    /\ faults' = faults + 1
    /\ UNCHANGED <<committed, row, held, asking, taking, using, number, first, clean, broken>>

\* The core is gone with its statement and all it knew, and another run takes its place. What it asked for goes on.
Restart ==
    /\ faults < MaxFaults
    /\ adrift' = adrift \cup {ask \in {asking, renewing, taking} : ask.at = "sent"}
    /\ held' = {} /\ owed' = {} /\ asking' = None /\ renewing' = None /\ taking' = None
    /\ using' = 0 /\ first' = number /\ clean' = (Mutant = "never_cleans")
    /\ faults' = faults + 1
    /\ UNCHANGED <<committed, row, number, broken>>

\* A range does what nobody waits for any more, as long as it is not too late for it.
Logs(a) ==
    /\ a.at = "sent" /\ IsFree(a.n)
    /\ adrift' = (adrift \ {a}) \cup {[a EXCEPT !.at = "logged"]}
    /\ UNCHANGED <<committed, row, core, faults, broken>>

Lands(a) ==
    /\ a.at = "logged"
    /\ row' = [row EXCEPT ![a.n] = a.v]
    /\ adrift' = adrift \ {a}
    /\ UNCHANGED <<committed, core, faults, broken>>

Sinks(a) ==
    /\ adrift' = adrift \ {a}
    /\ UNCHANGED <<committed, row, core, faults, broken>>

\* The rows that are not of the numbers of this run are of nobody, those that are being written too. It looks for them once
\* no range can do any more what was asked for before it began.
Clean ==
    /\ ~clean
    /\ Mutant = "cleans_early" \/ \A a \in adrift : a.at # "sent"
    /\ clean' = TRUE
    /\ LET written == IF Mutant = "cleans_the_rows" THEN {} ELSE {a.n : a \in {b \in adrift : b.at = "logged"}}
           there == {r \in Rows : row[r] # 0} \cup written
           others == IF Mutant = "cleans_all" THEN there \ RowsOf(held) ELSE there \ (first..(number - 1))
       IN owed' = owed \cup others
    /\ UNCHANGED <<committed, row, held, asking, renewing, taking, using, number, first, adrift, faults, broken>>

Start(l) ==
    /\ using = 0 /\ \A other \in held : other.v <= l.v
    /\ using' = l.v
    /\ UNCHANGED <<committed, row, held, owed, asking, renewing, taking, number, first, clean, adrift, faults, broken>>

Act ==
    /\ using # 0
    /\ broken' = (broken \/ using + 1 < committed)
    /\ UNCHANGED <<committed, row, core, adrift, faults>>

End ==
    /\ using # 0 /\ using' = 0
    /\ UNCHANGED <<committed, row, held, owed, asking, renewing, taking, number, first, clean, adrift, faults, broken>>

\* A change waits until no row is of a version before the committed one.
Change ==
    /\ committed < MaxVersion
    /\ \A r \in Rows : row[r] = 0 \/ row[r] >= committed
    /\ committed' = committed + 1
    /\ UNCHANGED <<row, core, adrift, faults, broken>>

Next ==
    \/ Ask \/ Write \/ Get \/ AskFails \/ Out \/ TakenOut \/ TakeFails
    \/ WriteAgain \/ Renewed \/ RenewFails \/ Restart \/ Clean \/ Act \/ End \/ Change
    \/ \E l \in held : GiveBack(l) \/ Renew(l) \/ Start(l)
    \/ \E r \in owed : TakeOut(r)
    \/ \E a \in adrift : Logs(a) \/ Lands(a) \/ Sinks(a)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ committed \in Versions /\ row \in [Rows -> 0..MaxVersion]
    /\ held \subseteq [n : Rows, v : Versions] /\ owed \subseteq Rows
    /\ asking \in Asks /\ renewing \in Asks /\ taking \in Asks
    /\ using \in 0..MaxVersion /\ number \in 1..(MaxRows + 1) /\ first \in 1..(MaxRows + 1)
    /\ adrift \subseteq Drifts /\ faults \in 0..MaxFaults

\* The change after the next one finds every lease that the core takes for its own.
Covered == \A l \in held : row[l.n] = l.v

\* Someone takes out every row that no statement uses: no change waits until it runs out.
Accounted ==
    \A r \in Rows : row[r] # 0 =>
        r \in RowsOf(held) \cup owed \cup {asking.n, renewing.n} \cup (IF clean THEN {} ELSE 1..(first - 1))

Safe == ~broken
================================================================================
