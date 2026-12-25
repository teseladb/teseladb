------------------------------- MODULE SchemaLease -------------------------------
(* The lease of a version of the schema (031 FR-003, contracts/schema-lease.md, D-257). A node     *)
(* runs its statements at a version of the schema under a lease that expires; the lease is a row   *)
(* the node writes in the same transaction that reads the committed version. A change of the       *)
(* schema writes version v + 1 as intents, asks the nodes to leave v - 1 and commits when every    *)
(* lease of an older version is released or has expired, so a statement may go on at v while v + 1 *)
(* commits. What keeps it from a table that changes is the lock of the table (033): a change of the*)
(* table ("strong") waits for the transactions that have it and stops others until it ends.        *)
(* The clock of a node can be behind by up to MaxSkew, so the change waits that long after the     *)
(* expiry it reads.                                                                                *)
(* Each of these constants turns a step off, and Safe fails without any of them but the last one   *)
(* (24-12-2026):                                                                                   *)
(*   WaitForLeases  the change waits for the older leases;                                         *)
(*   CheckExpiry    a statement looks at its lease when it acts, not only when it starts;          *)
(*   GrantAtLatest  the lease is written by the transaction that read the version;                 *)
(*   AllowForSkew   the wait counts the clock of the node that is behind;                          *)
(*   LockTable      a statement has the lock of a table when it uses it, also with a kept plan;    *)
(*   WaitForUsers   a change of a table waits for those that have it locked;                       *)
(*   LookAgain      a statement that gets a lock leaves its version if its node knows of another;  *)
(*   NeverBack      a node works at no version older than the newest one it had a lease of, though *)
(*                  it gave that one back and a longer statement keeps the older one. Safe holds   *)
(*                  without it when no node misses a notice, as they compare with the version they *)
(*                  were told of, and fails in SchemaLease.returns.cfg (25-12-2026);                *)
(* A node renews the lease of the version each statement in course runs at, so a change waits for  *)
(* that statement however long it lasts, and only the lease of a node that is gone runs out. The   *)
(* statement can wait in turn for a lock of the session that changes the schema, taken before or   *)
(* in that transaction: of a table, of a row or an advisory one. It leaves its version to wait and *)
(* takes the newest one when it reads the schema again; the tables it already uses are locked, so  *)
(* that no change of them commits meanwhile. Finishes fails without the first one and Safe without *)
(* the second one (25-12-2026):                                                                    *)
(*   LeaveToWait    a statement that waits for a lock leaves its version;                          *)
(*   Relearn        when it goes on, it does not use what it knew of the schema by that version.   *)
(* The notice of a change says which version it makes, and comes before it commits. The node takes *)
(* its lease for that of the last version once it is of that one, and until then it reads the      *)
(* committed version for each statement. A change that is undone never makes its version: the node *)
(* forgets its notice, which in the code is after a time longer than any commit. Safe fails without*)
(* any of these (25-12-2026):                                                                      *)
(*   TellFirst      a change commits when every node was told of it;                               *)
(*   CompareTold    a lease that is asked for after the notice can still be of the version of      *)
(*                  before, so having asked for one again is not enough;                           *)
(*   ForgetUndone   the notice that is forgotten is that of a change that is over.                 *)
(* A change tells the nodes that are there, and one that starts or whose link was cut may miss its *)
(* notice. That one takes no version for the last one until it hears of every change again. Safe   *)
(* fails without any of these (25-12-2026):                                                        *)
(*   AskOthers      it asks the others which changes were told of;                                 *)
(*   AppearFirst    it asks once it is there, so that who tells of a change later finds it;        *)
(*   ReadAgain      a version it read before may be an old one: the others can know nothing of a   *)
(*                  change that is over, so it reads the committed version after.                  *)
(*   WaitForLost    who makes a change can be gone while its commit is on its way. If nobody that  *)
(*                  answers heard of it, the node waits until it is over: in the code, for longer  *)
(*                  than a commit lasts since the others were there for the last time.             *)
(* A node that is alone, or whose others are gone for long, does not wait: no change is in course.  *)
(* MayLeave has nodes that miss notices.                                                           *)
(* Safe: no statement acts at a version older than the one before the committed one, nor uses the  *)
(* table at one older than its last change.                                                        *)
(* Finishes: every change commits or is undone.                                                    *)
EXTENDS Naturals, FiniteSets

CONSTANTS Nodes, Statements, MaxVersion, MaxTime, Ttl, MaxSkew,
          WaitForLeases, CheckExpiry, GrantAtLatest, AllowForSkew, LockTable, WaitForUsers,
          LookAgain, NeverBack, LeaveToWait, Relearn, TellFirst, CompareTold, ForgetUndone,
          MayLeave, AskOthers, AppearFirst, ReadAgain, WaitForLost

VARIABLES
    now,        \* the time
    behind,     \* how far behind the clock of each node is
    committed,  \* the committed version
    tableAt,    \* the version of the last change of the table
    change,     \* the change in course: "none", "loose" or "strong", which has the table locked
    waited,     \* whether the change already waited for the leases, which it does before it commits
    lease,      \* lease[n][v]: when the lease of node n on version v expires (0: it has none)
    reading,    \* the version a node read to ask for a lease, in the variant with two steps (0: none)
    newest,     \* the newest version each node ever had a lease of
    told,       \* the version that the last notice each node got says that is made (0: it waits for none)
    heard,      \* the nodes that were told of the change in course
    presence,   \* whether each node is "there", is "away" or is "back" and does not know what it missed
    checked,    \* whether a node read the committed version since it hears of every change
    listed,     \* the nodes that the change in course tells, those that were there when it began to
    announced,  \* whether it began to
    lost,       \* whether who makes it is gone and only its commit can come
    using,      \* the version each statement of each node runs at (0: none)
    holds,      \* whether the transaction of each statement has the lock of the table
    blocked,    \* whether the statement of each node waits for a lock of the session that changes the schema
    known,      \* the version a statement knew before it waited, in the variant that goes on with it (0: none)
    gone,       \* the nodes that are gone
    broken      \* whether a statement read something at a version too old for it

hearing == <<presence, checked, listed, announced, lost>>
leases == <<lease, reading, newest, told, heard, hearing>>
statements == <<using, holds, blocked, known>>
vars == <<now, behind, committed, tableAt, change, waited, leases, statements, gone, broken>>

Versions == 1..MaxVersion

Init ==
    /\ now = 1
    /\ behind \in [Nodes -> 0..MaxSkew]
    /\ committed = 1
    /\ tableAt = 1
    /\ change = "none"
    /\ waited = FALSE
    /\ lease = [n \in Nodes |-> [v \in Versions |-> 0]]
    /\ reading = [n \in Nodes |-> 0]
    /\ newest = [n \in Nodes |-> 0]
    /\ told = [n \in Nodes |-> 0]
    /\ heard = {}
    /\ presence = [n \in Nodes |-> "there"]
    /\ checked = [n \in Nodes |-> TRUE]
    /\ listed = {}
    /\ announced = FALSE
    /\ lost = FALSE
    /\ using = [n \in Nodes |-> [i \in Statements |-> 0]]
    /\ holds = [n \in Nodes |-> [i \in Statements |-> FALSE]]
    /\ blocked = [n \in Nodes |-> [i \in Statements |-> FALSE]]
    /\ known = [n \in Nodes |-> [i \in Statements |-> 0]]
    /\ gone = {}
    /\ broken = FALSE

Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ UNCHANGED <<behind, committed, tableAt, change, waited, leases, statements, gone, broken>>

\* The clock of a node, which it judges its own leases by.
Clock(n) == IF now > behind[n] THEN now - behind[n] ELSE 0

Max(a, b) == IF a > b THEN a ELSE b

\* A node asks for a lease of the committed version, or renews it.
Ask(n) ==
    /\ GrantAtLatest /\ n \notin gone
    /\ lease' = [lease EXCEPT ![n][committed] = Clock(n) + Ttl]
    /\ newest' = [newest EXCEPT ![n] = committed]
    /\ told' = IF CompareTold THEN told ELSE [told EXCEPT ![n] = 0]
    /\ checked' = [checked EXCEPT ![n] = @ \/ presence[n] = "there"]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, reading, heard, presence, listed, announced, lost,
                   statements, gone, broken>>

\* The same in two transactions: what it read can be old when it writes.
AskRead(n) ==
    /\ ~GrantAtLatest /\ reading[n] = 0 /\ n \notin gone
    /\ reading' = [reading EXCEPT ![n] = committed]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, newest, told, heard, hearing, statements, gone, broken>>

AskWrite(n) ==
    /\ reading[n] # 0
    /\ lease' = [lease EXCEPT ![n][reading[n]] = Clock(n) + Ttl]
    /\ newest' = [newest EXCEPT ![n] = Max(@, reading[n])]
    /\ reading' = [reading EXCEPT ![n] = 0]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, told, heard, hearing, statements, gone, broken>>

Valid(n, v) == lease[n][v] > Clock(n)

\* The version a node takes for the last one: that of the newest lease it has.
Last(n) ==
    LET has == {v \in Versions : lease[n][v] # 0} IN
    IF has = {} THEN 0 ELSE CHOOSE v \in has : \A w \in has : w <= v

Best(n) == IF NeverBack /\ Last(n) # newest[n] THEN 0 ELSE Last(n)

\* A node renews the lease of the version a statement runs at, before it ends and whatever the committed one is.
Renew(n) ==
    /\ n \notin gone
    /\ \E i \in Statements :
        /\ using[n][i] # 0 /\ Valid(n, using[n][i])
        /\ lease[n][using[n][i]] # Clock(n) + Ttl
        /\ lease' = [lease EXCEPT ![n][using[n][i]] = Clock(n) + Ttl]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, reading, newest, told, heard, hearing, statements, gone, broken>>

Runs(n, i) == using[n][i] # 0 /\ ~blocked[n][i] /\ n \notin gone

\* Whether a node takes its newest lease for that of the last version: it was told of no later one.
Sure(n) == Best(n) # 0 /\ Best(n) >= told[n] /\ presence[n] = "there" /\ checked[n]

\* A statement starts at the version its node takes for the last one, or at the committed one if it reads it. It can be
\* another one of the same transaction.
Start(n, i) ==
    /\ using[n][i] = 0 /\ ~blocked[n][i] /\ n \notin gone
    /\ Sure(n) \/ Best(n) = committed
    /\ Valid(n, Best(n))
    /\ using' = [using EXCEPT ![n][i] = Best(n)]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, holds, blocked, known, gone, broken>>

\* It reads or writes rows as its version says. Without its lease it ends with an error.
Act(n, i) ==
    /\ Runs(n, i)
    /\ ~CheckExpiry \/ Valid(n, using[n][i])
    /\ broken' = (broken \/ using[n][i] + 1 < committed)
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, statements, gone>>

\* The statement runs at the version that its node takes for the last one.
Knows(n, i) == Sure(n) /\ using[n][i] = Best(n)

\* It gets the lock of the table, which no change has.
TakeTable(n, i) ==
    /\ Runs(n, i) /\ ~holds[n][i] /\ change # "strong" /\ presence[n] = "there"
    /\ holds' = [holds EXCEPT ![n][i] = TRUE]
    /\ IF LookAgain /\ ~Knows(n, i)
        THEN Valid(n, committed) /\ using' = [using EXCEPT ![n][i] = committed]
        ELSE UNCHANGED using
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, blocked, known, gone, broken>>

\* It reads or writes the rows of the table.
UseTable(n, i) ==
    /\ Runs(n, i)
    /\ LockTable => holds[n][i]
    /\ ~CheckExpiry \/ Valid(n, using[n][i])
    /\ broken' = (broken \/ using[n][i] < tableAt)
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, statements, gone>>

\* A statement ends, and its transaction with it or not.
End(n, i) ==
    /\ Runs(n, i)
    /\ using' = [using EXCEPT ![n][i] = 0]
    /\ holds' \in {holds, [holds EXCEPT ![n][i] = FALSE]}
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, blocked, known, gone, broken>>

\* It waits for a lock of the session that changes the schema, whether that session is doing it now or not.
WaitForLock(n, i) ==
    /\ Runs(n, i)
    /\ using' = IF LeaveToWait THEN [using EXCEPT ![n][i] = 0] ELSE using
    /\ blocked' = [blocked EXCEPT ![n][i] = TRUE]
    /\ known' = IF LeaveToWait /\ ~Relearn THEN [known EXCEPT ![n][i] = using[n][i]] ELSE known
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, holds, gone, broken>>

\* It goes on by what it knew before.
GoOn(n, i) ==
    /\ known[n][i] # 0 /\ ~blocked[n][i] /\ n \notin gone
    /\ broken' = (broken \/ known[n][i] + 1 < committed)
    /\ known' = [known EXCEPT ![n][i] = 0]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, using, holds, blocked, gone>>

\* A node is gone: its statements do nothing more and its leases run out.
Crash(n) ==
    /\ n \notin gone
    /\ gone' = gone \cup {n}
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, statements, broken>>

\* A node gives back a lease no statement of it uses.
Release(n, v) ==
    /\ lease[n][v] # 0 /\ n \notin gone
    /\ \A i \in Statements : using[n][i] # v
    /\ lease' = [lease EXCEPT ![n][v] = 0]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, reading, newest, told, heard, hearing, statements, gone, broken>>

\* A change of the table starts when it has its lock, which a node that is gone does not keep.
Begin(kind) ==
    /\ change = "none" /\ committed < MaxVersion
    /\ (kind = "strong" /\ WaitForUsers) => \A n \in Nodes \ gone, i \in Statements : ~holds[n][i]
    /\ change' = kind
    /\ waited' = FALSE
    /\ UNCHANGED <<now, behind, committed, tableAt, leases, statements, gone, broken>>

\* Nobody waits any more for the locks of that session.
Free == [n \in Nodes |-> [i \in Statements |-> FALSE]]

\* It lets go of them between two changes.
Unlock ==
    /\ change = "none"
    /\ blocked' = Free
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, leases, using, holds, known, gone, broken>>

Abort ==
    /\ change # "none"
    /\ change' = "none"
    /\ waited' = FALSE
    /\ heard' = {} /\ listed' = {} /\ announced' = FALSE /\ lost' = FALSE
    /\ blocked' \in {Free, blocked}
    /\ UNCHANGED <<now, behind, committed, tableAt, lease, reading, newest, told, presence, checked, using, holds, known,
                   gone, broken>>

Gone(expiry) == expiry = 0 \/ expiry + (IF AllowForSkew THEN MaxSkew ELSE 0) <= now

Wait ==
    /\ change # "none" /\ ~waited
    /\ WaitForLeases => \A n \in Nodes, v \in Versions : v < committed => Gone(lease[n][v])
    /\ waited' = TRUE
    /\ UNCHANGED <<now, behind, committed, tableAt, change, leases, statements, gone, broken>>

\* The nodes that a change tells: a node that comes back later asks.
Found == {n \in Nodes \ gone : presence[n] = "there" \/ (AppearFirst /\ presence[n] = "back")}

Announce ==
    /\ change # "none" /\ waited /\ ~announced
    /\ announced' = TRUE
    /\ listed' = Found
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, told, heard, presence, checked, lost,
                   statements, gone, broken>>

\* A node is told of the version that the change makes.
Tell(n) ==
    /\ announced /\ n \in listed \ (gone \cup heard) /\ presence[n] # "away"
    /\ told' = [told EXCEPT ![n] = committed + 1]
    /\ heard' = heard \cup {n}
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, hearing, statements, gone, broken>>

\* A node waits no more for a change that it was told of and that did not commit.
Forget(n) ==
    /\ n \notin gone /\ told[n] > committed
    /\ ForgetUndone => change = "none"
    /\ told' = [told EXCEPT ![n] = 0]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, heard, hearing, statements, gone, broken>>

\* The time of a node that says that it is there is over: a change no longer waits for it.
Leave(n) ==
    /\ MayLeave /\ n \notin gone /\ presence[n] # "away"
    /\ presence' = [presence EXCEPT ![n] = "away"]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, told, heard, checked, listed,
                   announced, lost, statements, gone, broken>>

\* Who makes the change told every node that was there, and is gone while its commit is on its way.
Lose ==
    /\ MayLeave /\ announced /\ ~lost
    /\ {n \in listed \ gone : presence[n] # "away"} \subseteq heard
    /\ lost' = TRUE
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, told, heard, presence, checked,
                   listed, announced, statements, gone, broken>>

\* Whether a node that answers another knows of the change in course. Who makes it is the first that is told, before it
\* looks for the others.
Known(n) == announced /\ (~lost \/ \E m \in heard \ (gone \cup {n}) : presence[m] = "there")

\* The others answer which changes they were told of.
Asked(n, asks) == IF asks /\ AskOthers /\ Known(n) THEN [told EXCEPT ![n] = committed + 1] ELSE told

\* It says so again. In the variant that asks first, it asked just before.
Return(n) ==
    /\ n \notin gone /\ presence[n] = "away"
    /\ presence' = [presence EXCEPT ![n] = "back"]
    /\ told' = Asked(n, ~AppearFirst)
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, heard, checked, listed,
                   announced, lost, statements, gone, broken>>

\* It asks the others, and hears of every change from here on.
Learn(n) ==
    /\ n \notin gone /\ presence[n] = "back"
    /\ (WaitForLost /\ lost) => Known(n)
    /\ presence' = [presence EXCEPT ![n] = "there"]
    /\ told' = Asked(n, AppearFirst)
    /\ checked' = [checked EXCEPT ![n] = ~ReadAgain]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, heard, listed, announced, lost,
                   statements, gone, broken>>

\* It reads that its version is the committed one.
Check(n) ==
    /\ n \notin gone /\ presence[n] = "there" /\ ~checked[n] /\ Best(n) = committed
    /\ checked' = [checked EXCEPT ![n] = TRUE]
    /\ UNCHANGED <<now, behind, committed, tableAt, change, waited, lease, reading, newest, told, heard, presence, listed,
                   announced, lost, statements, gone, broken>>

\* It commits some time after the wait: nothing may take an older lease meanwhile.
Commit ==
    /\ change # "none" /\ waited
    /\ TellFirst => announced /\ {n \in listed \ gone : presence[n] # "away"} \subseteq heard
    /\ committed' = committed + 1
    /\ tableAt' = IF change = "strong" THEN committed + 1 ELSE tableAt
    /\ change' = "none"
    /\ waited' = FALSE
    /\ heard' = {} /\ listed' = {} /\ announced' = FALSE /\ lost' = FALSE
    /\ blocked' \in {Free, blocked}
    /\ UNCHANGED <<now, behind, lease, reading, newest, told, presence, checked, using, holds, known, gone, broken>>

Next ==
    \/ Tick \/ Abort \/ Wait \/ Announce \/ Lose \/ Commit \/ Unlock
    \/ \E kind \in {"loose", "strong"} : Begin(kind)
    \/ \E n \in Nodes : Ask(n) \/ AskRead(n) \/ AskWrite(n) \/ Renew(n) \/ Crash(n) \/ Tell(n) \/ Forget(n)
    \/ \E n \in Nodes : Leave(n) \/ Return(n) \/ Learn(n) \/ Check(n)
    \/ \E n \in Nodes, i \in Statements :
        \/ Start(n, i) \/ Act(n, i) \/ TakeTable(n, i) \/ UseTable(n, i) \/ End(n, i)
        \/ WaitForLock(n, i) \/ GoOn(n, i)
    \/ \E n \in Nodes, v \in Versions : Release(n, v)

Spec == Init /\ [][Next]_vars

\* What does not stop: the statements that wait for nobody end, a node gives back what it does not use, and a change
\* that may go on does. Nobody has to undo it, and time need not pass.
Live ==
    /\ Spec
    /\ WF_vars(Wait) /\ WF_vars(Announce) /\ WF_vars(Commit)
    /\ \A n \in Nodes : WF_vars(Tell(n))
    /\ \A n \in Nodes, i \in Statements : WF_vars(End(n, i))
    /\ \A n \in Nodes, v \in Versions : SF_vars(Release(n, v))

Safe == ~broken

\* Without nodes that are gone, whose leases run out with a time that ends in the model.
Finishes == (change # "none") ~> (change = "none" \/ gone # {})

\* At most two versions are under a lease that is worth something.
TwoVersions ==
    \A n \in Nodes, v \in Versions : Valid(n, v) => v + 1 >= committed
================================================================================
