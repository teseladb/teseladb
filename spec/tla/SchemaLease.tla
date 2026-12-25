------------------------------- MODULE SchemaLease -------------------------------
(* The lease of a version of the schema (031 FR-003, contracts/schema-lease.md, D-257). A node     *)
(* runs its statements at a version of the schema under a lease that expires; the lease is a row   *)
(* the node writes in the same transaction that reads the committed version. A change of the       *)
(* schema writes version v + 1 as intents, asks the nodes to leave v - 1 and commits when every    *)
(* lease of an older version is released or has expired. An exclusive change, one that takes the   *)
(* strongest lock of a table, stops the leases of v too and waits for them.                        *)
(* The clock of a node can be behind by up to MaxSkew, so the change waits that long after the     *)
(* expiry it reads.                                                                                *)
(* Each of these constants turns a step off, and Safe fails without any of them (24-12-2026):      *)
(*   WaitForLeases  the change waits for the older leases;                                         *)
(*   CheckExpiry    a statement looks at its lease when it acts, not only when it starts;          *)
(*   GrantAtLatest  the lease is written by the transaction that read the version;                 *)
(*   AllowForSkew   the wait counts the clock of the node that is behind;                          *)
(*   StopGrants     an exclusive change gives no more leases of the version it replaces.           *)
(* A node renews the lease of the version each statement in course runs at, so a change waits for  *)
(* that statement however long it lasts, and only the lease of a node that is gone runs out. The   *)
(* statement can wait in turn for a lock of the transaction that changes the schema. One that      *)
(* waits for a table has read nothing of it: it leaves its version and takes the newest one when   *)
(* it has the lock. One that waits for a row goes on with its version, and the detector of         *)
(* deadlocks ends it or the change. Finishes fails without either (24-12-2026):                    *)
(*   LeaveToWait    a statement that waits for a table leaves its version;                         *)
(*   Detect         the wait of a change is one of those the detector looks at.                    *)
(* Safe: no statement acts at a version older than the one before the committed one, nor at one    *)
(* older than the committed one after an exclusive change.                                         *)
(* Finishes: every change commits or is undone.                                                    *)
EXTENDS Naturals, FiniteSets

CONSTANTS Nodes, MaxVersion, MaxTime, Ttl, MaxSkew,
          WaitForLeases, CheckExpiry, GrantAtLatest, AllowForSkew, StopGrants, LeaveToWait, Detect

VARIABLES
    now,        \* the time
    behind,     \* how far behind the clock of each node is
    committed,  \* the committed version
    floor,      \* the oldest version a statement may act at
    change,     \* the change in course: "none", "shared" or "exclusive"
    waited,     \* whether the change already waited for the leases, which it does before it commits
    lease,      \* lease[n][v]: when the lease of node n on version v expires (0: it has none)
    reading,    \* the version a node read to ask for a lease, in the variant with two steps (0: none)
    using,      \* the version the statement of each node runs at (0: none)
    blocked,    \* what the statement of each node waits for of the change in course: "no", "table" or "row"
    gone,       \* the nodes that are gone
    broken      \* whether a statement acted below the floor

vars == <<now, behind, committed, floor, change, waited, lease, reading, using, blocked, gone, broken>>

Versions == 1..MaxVersion

Init ==
    /\ now = 1
    /\ behind \in [Nodes -> 0..MaxSkew]
    /\ committed = 1
    /\ floor = 1
    /\ change = "none"
    /\ waited = FALSE
    /\ lease = [n \in Nodes |-> [v \in Versions |-> 0]]
    /\ reading = [n \in Nodes |-> 0]
    /\ using = [n \in Nodes |-> 0]
    /\ blocked = [n \in Nodes |-> "no"]
    /\ gone = {}
    /\ broken = FALSE

Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ UNCHANGED <<behind, committed, floor, change, waited, lease, reading, using, blocked, gone, broken>>

\* The clock of a node, which it judges its own leases by.
Clock(n) == IF now > behind[n] THEN now - behind[n] ELSE 0

Granting == ~(StopGrants /\ change = "exclusive")

\* A node asks for a lease of the committed version, or renews it.
Ask(n) ==
    /\ GrantAtLatest /\ Granting /\ n \notin gone
    /\ lease' = [lease EXCEPT ![n][committed] = Clock(n) + Ttl]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, reading, using, blocked, gone, broken>>

\* The same in two transactions: what it read can be old when it writes.
AskRead(n) ==
    /\ ~GrantAtLatest /\ Granting /\ reading[n] = 0 /\ n \notin gone
    /\ reading' = [reading EXCEPT ![n] = committed]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, using, blocked, gone, broken>>

AskWrite(n) ==
    /\ reading[n] # 0
    /\ lease' = [lease EXCEPT ![n][reading[n]] = Clock(n) + Ttl]
    /\ reading' = [reading EXCEPT ![n] = 0]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, using, blocked, gone, broken>>

Valid(n, v) == lease[n][v] > Clock(n)

\* A node renews the lease of the version its statement runs at, before it ends and whatever the committed one is.
Renew(n) ==
    /\ n \notin gone /\ using[n] # 0 /\ Valid(n, using[n])
    /\ lease[n][using[n]] # Clock(n) + Ttl
    /\ lease' = [lease EXCEPT ![n][using[n]] = Clock(n) + Ttl]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, reading, using, blocked, gone, broken>>

\* A statement starts at the newest version its node has a lease of.
Start(n) ==
    /\ using[n] = 0 /\ blocked[n] = "no" /\ n \notin gone
    /\ \E v \in Versions :
        /\ Valid(n, v)
        /\ \A w \in Versions : w > v => ~Valid(n, w)
        /\ using' = [using EXCEPT ![n] = v]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, blocked, gone, broken>>

\* It reads or writes rows as its version says. Without its lease it ends with an error.
Act(n) ==
    /\ using[n] # 0 /\ blocked[n] = "no" /\ n \notin gone
    /\ ~CheckExpiry \/ Valid(n, using[n])
    /\ broken' = (broken \/ using[n] < floor)
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, using, blocked, gone>>

End(n) ==
    /\ using[n] # 0 /\ blocked[n] = "no" /\ n \notin gone
    /\ using' = [using EXCEPT ![n] = 0]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, blocked, gone, broken>>

\* It waits for a table that the change has locked.
WaitForTable(n) ==
    /\ change # "none" /\ using[n] # 0 /\ blocked[n] = "no" /\ n \notin gone
    /\ using' = IF LeaveToWait THEN [using EXCEPT ![n] = 0] ELSE using
    /\ blocked' = [blocked EXCEPT ![n] = "table"]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, gone, broken>>

\* It waits for a row that the transaction of the change wrote.
WaitForRow(n) ==
    /\ change # "none" /\ using[n] # 0 /\ blocked[n] = "no" /\ n \notin gone
    /\ blocked' = [blocked EXCEPT ![n] = "row"]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, using, gone, broken>>

\* A node is gone: its statement does nothing more and its leases run out.
Crash(n) ==
    /\ n \notin gone
    /\ gone' = gone \cup {n}
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, using, blocked, broken>>

\* A node gives back a lease no statement of it uses.
Release(n, v) ==
    /\ lease[n][v] # 0 /\ using[n] # v /\ n \notin gone
    /\ lease' = [lease EXCEPT ![n][v] = 0]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, reading, using, blocked, gone, broken>>

Begin(kind) ==
    /\ change = "none" /\ committed < MaxVersion
    /\ change' = kind
    /\ waited' = FALSE
    /\ UNCHANGED <<now, behind, committed, floor, lease, reading, using, blocked, gone, broken>>

\* Nobody waits any more for the locks of the change, which ends.
Free == [n \in Nodes |-> "no"]

Abort ==
    /\ change # "none"
    /\ change' = "none"
    /\ waited' = FALSE
    /\ blocked' = Free
    /\ UNCHANGED <<now, behind, committed, floor, lease, reading, using, gone, broken>>

Gone(expiry) == expiry = 0 \/ expiry + (IF AllowForSkew THEN MaxSkew ELSE 0) <= now

\* The oldest version that stays in use after the change.
Kept == IF change = "exclusive" THEN committed + 1 ELSE committed

Wait ==
    /\ change # "none" /\ ~waited
    /\ WaitForLeases => \A n \in Nodes, v \in Versions : v < Kept => Gone(lease[n][v])
    /\ waited' = TRUE
    /\ UNCHANGED <<now, behind, committed, floor, change, lease, reading, using, blocked, gone, broken>>

\* It commits some time after the wait: nothing may take an older lease meanwhile.
Commit ==
    /\ change # "none" /\ waited
    /\ committed' = committed + 1
    /\ floor' = Kept
    /\ change' = "none"
    /\ waited' = FALSE
    /\ blocked' = Free
    /\ UNCHANGED <<now, behind, lease, reading, using, gone, broken>>

\* The change waits for the lease of a statement that waits for the change.
Circle(n) ==
    /\ change # "none" /\ ~waited /\ n \notin gone
    /\ blocked[n] # "no" /\ using[n] # 0 /\ using[n] < Kept

\* The detector ends the statement. It could end the change too, which is `Abort`.
Kill(n) ==
    /\ Detect /\ blocked[n] = "row" /\ Circle(n)
    /\ using' = [using EXCEPT ![n] = 0]
    /\ blocked' = [blocked EXCEPT ![n] = "no"]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, gone, broken>>

Next ==
    \/ Tick \/ Abort \/ Wait \/ Commit
    \/ \E kind \in {"shared", "exclusive"} : Begin(kind)
    \/ \E n \in Nodes : Ask(n) \/ AskRead(n) \/ AskWrite(n) \/ Start(n) \/ Act(n) \/ End(n)
    \/ \E n \in Nodes : Renew(n) \/ WaitForTable(n) \/ WaitForRow(n) \/ Kill(n) \/ Crash(n)
    \/ \E n \in Nodes, v \in Versions : Release(n, v)

Spec == Init /\ [][Next]_vars

\* What does not stop: the statements that wait for nobody end, a node gives back what it does not use, the detector
\* looks, and a change that may go on does. Nobody has to undo it, and time need not pass.
Live ==
    /\ Spec
    /\ WF_vars(Wait) /\ WF_vars(Commit)
    /\ \A n \in Nodes : WF_vars(End(n)) /\ WF_vars(Kill(n))
    /\ \A n \in Nodes, v \in Versions : SF_vars(Release(n, v))

Safe == ~broken

\* Without nodes that are gone, whose leases run out with a time that ends in the model.
Finishes == (change # "none") ~> (change = "none" \/ gone # {})

\* At most two versions are under a lease that is worth something.
TwoVersions ==
    \A n \in Nodes, v \in Versions : Valid(n, v) => v >= floor /\ v + 1 >= committed
================================================================================
