---------------------------- MODULE CommandMark ----------------------------
(* The one mark of a command that reads several ranges (005 FR-044). Every transaction writes in  *)
(* every range: its intents go into each range's log, each with the next mark of the node's       *)
(* clock, and it commits once they are all in the logs, applied or not, at the highest of their   *)
(* marks or above a reader that met one of them pending. A range applies its log in order, and    *)
(* its core publishes a view now and then: how much of the log it applied, the mark of the first  *)
(* transactional entry it had not applied (0 when none) and how many transactional entries its    *)
(* leader had set out to propose. The leader counts an entry before the entry takes its mark,     *)
(* and the core that publishes is the one that proposes, so no view is published in between.      *)
(* A command takes the clock's last mark and reads each range later, at that mark: from the view  *)
(* published then when the view serves the mark, else on the range's core, which waits for the    *)
(* entries at or below the mark. A view serves the mark up to the mark of the last entry it       *)
(* applied; above it, with an entry pending when it was published, below that entry's mark        *)
(* (ChecksFloor), and with none pending while the count stands where the view saw it              *)
(* (ChecksCount). A read sees a transaction when the range's intent is in what it reads and the   *)
(* transaction committed at or below the mark; one it meets pending commits above the mark.       *)
(* Invariants: a command sees a transaction in every range or in none, and sees every             *)
(* transaction that had committed when it took its mark. ChecksFloor = FALSE or ChecksCount =     *)
(* FALSE serves a view that lacks an intent at or below the mark, whose transaction another       *)
(* range shows committed: the sums of 4,987 or 5,046 where 5,000 was right (F004 of the 026       *)
(* tester).                                                                                       *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS Ranges, Txns, MaxClock, ChecksFloor, ChecksCount

VARIABLES
    clock,      \* the last mark the node's clock gave
    log,        \* by range: the intents in its log, each <<transaction, mark>>
    applied,    \* by range: how many of them the range applied
    count,      \* by range: the transactional entries its leader set out to propose
    counted,    \* by range: the transaction whose entry is counted and has no mark yet, or None
    view,       \* by range: the view published
    commit,     \* by transaction: 0 while it is pending, else the mark it committed at
    pushed,     \* by transaction: the highest mark a reader that met it pending read at
    cmd         \* the command

vars == <<clock, log, applied, count, counted, view, commit, pushed, cmd>>

None == "none"
Max(s) == CHOOSE m \in s : \A n \in s : n <= m
In(r, n) == {log[r][i][1] : i \in 1..n}
MarkOf(r, t) == Max({log[r][i][2] : i \in {j \in 1..Len(log[r]) : log[r][j][1] = t}})
Idle == [pc |-> "idle", at |-> 0, must |-> {}, read |-> {}, saw |-> [r \in Ranges |-> {}]]

Init ==
    /\ clock = 0
    /\ log = [r \in Ranges |-> <<>>]
    /\ applied = [r \in Ranges |-> 0]
    /\ count = [r \in Ranges |-> 0]
    /\ counted = [r \in Ranges |-> None]
    /\ view = [r \in Ranges |-> [applied |-> 0, closed |-> 0, floor |-> 0, seen |-> 0]]
    /\ commit = [t \in Txns |-> 0]
    /\ pushed = [t \in Txns |-> 0]
    /\ cmd = Idle

\* The leader of r counts the intents of t, which are not in its log.
Count(r, t) ==
    /\ counted[r] = None
    /\ commit[t] = 0
    /\ t \notin In(r, Len(log[r]))
    /\ counted' = [counted EXCEPT ![r] = t]
    /\ count' = [count EXCEPT ![r] = @ + 1]
    /\ UNCHANGED <<clock, log, applied, view, commit, pushed, cmd>>

\* The counted entry takes the next mark of the clock and goes into the log.
Propose(r) ==
    /\ counted[r] /= None
    /\ clock < MaxClock
    /\ clock' = clock + 1
    /\ log' = [log EXCEPT ![r] = Append(@, <<counted[r], clock + 1>>)]
    /\ counted' = [counted EXCEPT ![r] = None]
    /\ UNCHANGED <<applied, count, view, commit, pushed, cmd>>

Apply(r) ==
    /\ applied[r] < Len(log[r])
    /\ applied' = [applied EXCEPT ![r] = @ + 1]
    /\ UNCHANGED <<clock, log, count, counted, view, commit, pushed, cmd>>

\* The core of r publishes its view: never between the count of an entry and its mark.
Publish(r) ==
    /\ counted[r] = None
    /\ view' = [view EXCEPT ![r] = [
           applied |-> applied[r],
           closed |-> IF applied[r] = 0 THEN 0 ELSE log[r][applied[r]][2],
           floor |-> IF applied[r] < Len(log[r]) THEN log[r][applied[r] + 1][2] ELSE 0,
           seen |-> count[r]]]
    /\ UNCHANGED <<clock, log, applied, count, counted, commit, pushed, cmd>>

\* t commits with its intents in every log: at the highest of their marks, or above the reader
\* that met it pending.
Commit(t) ==
    /\ commit[t] = 0
    /\ \A r \in Ranges : t \in In(r, Len(log[r]))
    /\ LET at == Max({MarkOf(r, t) : r \in Ranges} \cup {pushed[t] + 1})
       IN /\ at <= MaxClock
          /\ commit' = [commit EXCEPT ![t] = at]
          /\ clock' = Max({clock, at})
    /\ UNCHANGED <<log, applied, count, counted, view, pushed, cmd>>

\* The command takes its mark.
Fix ==
    /\ cmd.pc = "idle"
    /\ cmd' = [Idle EXCEPT !.pc = "reading", !.at = clock, !.must = {t \in Txns : commit[t] /= 0}]
    /\ UNCHANGED <<clock, log, applied, count, counted, view, commit, pushed>>

\* Whether the view of r published now serves the command's mark.
Serves(r) ==
    LET v == view[r]
    IN \/ cmd.at <= v.closed
       \/ /\ v.floor /= 0
          /\ ~ChecksFloor \/ cmd.at < v.floor
       \/ /\ v.floor = 0
          /\ ~ChecksCount \/ count[r] = v.seen

\* What a read of the first n entries of r sees at the command's mark, and whom it pushes.
Read(r, n) ==
    /\ cmd' = [cmd EXCEPT !.read = @ \cup {r},
                          !.saw[r] = {t \in In(r, n) : commit[t] /= 0 /\ commit[t] <= cmd.at}]
    /\ pushed' = [t \in Txns |->
           IF t \in In(r, n) /\ commit[t] = 0 THEN Max({pushed[t], cmd.at}) ELSE pushed[t]]

\* The command reads r from its view.
ReadView(r) ==
    /\ cmd.pc = "reading"
    /\ r \notin cmd.read
    /\ Serves(r)
    /\ Read(r, view[r].applied)
    /\ UNCHANGED <<clock, log, applied, count, counted, view, commit>>

\* The command reads r on its core, once the range applied every entry at or below its mark.
ReadCore(r) ==
    /\ cmd.pc = "reading"
    /\ r \notin cmd.read
    /\ ~Serves(r)
    /\ \A i \in 1..Len(log[r]) : log[r][i][2] <= cmd.at => i <= applied[r]
    /\ Read(r, applied[r])
    /\ UNCHANGED <<clock, log, applied, count, counted, view, commit>>

Next ==
    \/ \E r \in Ranges, t \in Txns : Count(r, t)
    \/ \E r \in Ranges : Propose(r) \/ Apply(r) \/ Publish(r) \/ ReadView(r) \/ ReadCore(r)
    \/ \E t \in Txns : Commit(t)
    \/ Fix

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ clock \in 0..MaxClock
    /\ \A r \in Ranges : applied[r] \in 0..Len(log[r])
    /\ \A r \in Ranges : counted[r] \in Txns \cup {None}
    /\ \A t \in Txns : commit[t] \in 0..MaxClock
    /\ cmd.pc \in {"idle", "reading"}

Done == cmd.pc = "reading" /\ cmd.read = Ranges

\* The command sees a transaction in every range or in none.
OneSideOfNone == Done => \A t \in Txns : \A a, b \in Ranges : t \in cmd.saw[a] <=> t \in cmd.saw[b]

\* The command sees every transaction that had committed when it took its mark.
CommittedAreSeen == Done => \A r \in Ranges : cmd.must \subseteq cmd.saw[r]
=============================================================================
