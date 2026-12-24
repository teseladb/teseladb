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
(* Safe: no statement acts at a version older than the one before the committed one, nor at one    *)
(* older than the committed one after an exclusive change.                                         *)
EXTENDS Naturals, FiniteSets

CONSTANTS Nodes, MaxVersion, MaxTime, Ttl, MaxSkew,
          WaitForLeases, CheckExpiry, GrantAtLatest, AllowForSkew, StopGrants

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
    broken      \* whether a statement acted below the floor

vars == <<now, behind, committed, floor, change, waited, lease, reading, using, broken>>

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
    /\ broken = FALSE

Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ UNCHANGED <<behind, committed, floor, change, waited, lease, reading, using, broken>>

\* The clock of a node, which it judges its own leases by.
Clock(n) == IF now > behind[n] THEN now - behind[n] ELSE 0

Granting == ~(StopGrants /\ change = "exclusive")

\* A node asks for a lease of the committed version, or renews it.
Ask(n) ==
    /\ GrantAtLatest /\ Granting
    /\ lease' = [lease EXCEPT ![n][committed] = Clock(n) + Ttl]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, reading, using, broken>>

\* The same in two transactions: what it read can be old when it writes.
AskRead(n) ==
    /\ ~GrantAtLatest /\ Granting /\ reading[n] = 0
    /\ reading' = [reading EXCEPT ![n] = committed]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, using, broken>>

AskWrite(n) ==
    /\ reading[n] # 0
    /\ lease' = [lease EXCEPT ![n][reading[n]] = Clock(n) + Ttl]
    /\ reading' = [reading EXCEPT ![n] = 0]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, using, broken>>

Valid(n, v) == lease[n][v] > Clock(n)

\* A statement starts at the newest version its node has a lease of.
Start(n) ==
    /\ using[n] = 0
    /\ \E v \in Versions :
        /\ Valid(n, v)
        /\ \A w \in Versions : w > v => ~Valid(n, w)
        /\ using' = [using EXCEPT ![n] = v]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, broken>>

\* It reads or writes rows as its version says. Without its lease it ends with an error.
Act(n) ==
    /\ using[n] # 0
    /\ ~CheckExpiry \/ Valid(n, using[n])
    /\ broken' = (broken \/ using[n] < floor)
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, using>>

End(n) ==
    /\ using[n] # 0
    /\ using' = [using EXCEPT ![n] = 0]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, lease, reading, broken>>

\* A node gives back a lease no statement of it uses.
Release(n, v) ==
    /\ lease[n][v] # 0 /\ using[n] # v
    /\ lease' = [lease EXCEPT ![n][v] = 0]
    /\ UNCHANGED <<now, behind, committed, floor, change, waited, reading, using, broken>>

Begin(kind) ==
    /\ change = "none" /\ committed < MaxVersion
    /\ change' = kind
    /\ waited' = FALSE
    /\ UNCHANGED <<now, behind, committed, floor, lease, reading, using, broken>>

Abort ==
    /\ change # "none"
    /\ change' = "none"
    /\ waited' = FALSE
    /\ UNCHANGED <<now, behind, committed, floor, lease, reading, using, broken>>

Gone(expiry) == expiry = 0 \/ expiry + (IF AllowForSkew THEN MaxSkew ELSE 0) <= now

\* The oldest version that stays in use after the change.
Kept == IF change = "exclusive" THEN committed + 1 ELSE committed

Wait ==
    /\ change # "none" /\ ~waited
    /\ WaitForLeases => \A n \in Nodes, v \in Versions : v < Kept => Gone(lease[n][v])
    /\ waited' = TRUE
    /\ UNCHANGED <<now, behind, committed, floor, change, lease, reading, using, broken>>

\* It commits some time after the wait: nothing may take an older lease meanwhile.
Commit ==
    /\ change # "none" /\ waited
    /\ committed' = committed + 1
    /\ floor' = Kept
    /\ change' = "none"
    /\ waited' = FALSE
    /\ UNCHANGED <<now, behind, lease, reading, using, broken>>

Next ==
    \/ Tick \/ Abort \/ Wait \/ Commit
    \/ \E kind \in {"shared", "exclusive"} : Begin(kind)
    \/ \E n \in Nodes : Ask(n) \/ AskRead(n) \/ AskWrite(n) \/ Start(n) \/ Act(n) \/ End(n)
    \/ \E n \in Nodes, v \in Versions : Release(n, v)

Spec == Init /\ [][Next]_vars

Safe == ~broken

\* At most two versions are under a lease that is worth something.
TwoVersions ==
    \A n \in Nodes, v \in Versions : Valid(n, v) => v >= floor /\ v + 1 >= committed
================================================================================
