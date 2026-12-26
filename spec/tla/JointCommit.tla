------------------------------ MODULE JointCommit ------------------------------
(* A transaction of SQL that wrote in several ranges of a node that is their only replica commits with one entry in   *)
(* each and one round of disk (033 FR-022). The session hands its part to the leader of each range. A leader that can *)
(* do its part takes the latches of its keys and says that it is ready. When all are, the commit has a mark: whoever  *)
(* finds that it has none takes one from the clock of the node, and the first one written stands. From then on nobody *)
(* can refuse. A part that cannot be done refuses for all before that. Each leader proposes its part at that mark, in *)
(* the order of the marks of its range.                                                                               *)
(* A core that puts anything else in a range takes its mark first and looks then at the parts that are ready there:   *)
(* one whose commit is not complete gets a later mark, and one that is complete may have an earlier one and goes      *)
(* before.                                                                                                            *)
(* The entries go to the only log of the node: each core hands what its ranges have, in order and in batches, to its  *)
(* writer, which puts all it takes in one record that is whole or is not there (012 FR-035). The writer takes nothing *)
(* of a core from a part on until it can put all the parts of its transaction in the same record.                     *)
(* A core has a few batches on their way at most. One with a part does not count: the writer may be waiting for it to *)
(* let the others go.                                                                                                 *)
(* There are four ranges: core 1 leads 1 and 3, and core 2 leads 2 and 4. A reader looks at what the first            *)
(* transaction wrote in every range, at one mark; one is enough, as the transactions are alike. In the core it waits  *)
(* for the latches of who may commit at or below its mark. Out of it (Views), it reads what the range had applied     *)
(* when the core published it, if no entry of a transaction that this lacks can be at or below its mark (005 FR-044). *)
(* Mutant: "none"; "first_marks" (the first that is ready gives the mark), "last_stands" (a mark written later takes  *)
(* the place of the first), "refuses_late" (a part refuses once all are ready), "goes_before" (a leader puts          *)
(* something else in a range without a look at its parts), "skips_unmarked" (it proposes the part with the lowest     *)
(* mark that it knows and lets one that is complete and has none be), "unmarked" (the latch of a part that is ready   *)
(* stops nobody until it is proposed), "unseen" (a view does not say that a part is ready), "no_wait" (the writer     *)
(* takes all it has), "own_wait" (what a core handed waits for its own parts to be whole, not for those that the      *)
(* other core holds back), "counts_all" (a batch with a part counts as the rest), "free_at_once" (a leader lets its   *)
(* latches go when it proposes).                                                                                      *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Txns, MaxSingles, Window, MaxCrashes, Mutant,
    Views,  \* whether there are readers out of the cores
    Own(_)  \* the ranges of each transaction

VARIABLES
    clock,   \* the last mark that the clock of the node gave
    sess,    \* what each transaction knows: idle, asked, told that it committed, refused, or lost with the node
    part,    \* each part: none, asked, ready (with its latches), logged (proposed), done (applied) or gone
    ready,   \* the ranges that are ready to commit each transaction
    since,   \* the last mark of the clock when each part got ready, which its latches have
    refused, \* the transactions that somebody refused
    took,    \* the mark that each core took for a commit and did not write yet, 0 for none
    at,      \* the mark of each commit, 0 while it has none
    wants,   \* the entry that each core is about to put in a range (0 for none), with its mark
    log,     \* the entries of the ranges of each core, as it hands them: whose each is (Single for the rest), its range and mark
    sent,    \* how many of them the core handed to the writer
    flight,  \* the batches of each core on their way: the last entry of each
    durable, \* how many are on disk
    applied, \* how many are applied
    counted, \* the entries of transactions that the leader of each range set out to propose
    reader,  \* one that reads what transaction 1 wrote: its mark, what it saw in each range and the views it has
    singles, crashes

shared == <<clock, sess, part, ready, since, refused>>
marks == <<took, at, wants>>
disk == <<log, sent, flight, durable, applied>>
rest == <<counted, reader, singles, crashes>>
vars == <<shared, marks, disk, rest>>

Ranges == 1..4
Cores == {1, 2}
CoreOf(r) == IF r \in {1, 3} THEN 1 ELSE 2
\* For the configurations: both in the same ranges, or each in its own.
Same(t) == {1, 2}
Apart(t) == IF t = 1 THEN {1, 2} ELSE {3, 4}
Single == 0
Nothing == [r |-> 0, at |-> 0]
Unseen == "unseen"
NoView == [seen |-> 0, floor |-> 0, upto |-> 0, is |-> FALSE]
NoReader == [mark |-> 0, saw |-> [r \in Ranges |-> Unseen], view |-> [r \in Ranges |-> NoView]]
\* All its parts are ready: nobody can refuse any more.
Complete(t) == t \notin refused /\ (ready[t] = Own(t) \/ (Mutant = "first_marks" /\ ready[t] # {}))
\* A core does one thing at a time: between a mark that it takes and its use nothing else of its own happens.
Busy(c) == wants[c].r # 0 \/ \E t \in Txns : took[c][t] # 0
\* The parts among the first n entries of a core.
Upto(c, n) == {<<log[c][i].t, log[c][i].r>> : i \in 1..n}
Between(c, from, to) == {i \in 1..Len(log[c]) : from < i /\ i <= to}
In(t, r, c, n) == CoreOf(r) = c /\ <<t, r>> \in Upto(c, n)
\* The parts of a range that are ready and not in its log yet, and those of them that go before anything else.
Waiting(r) == {t \in Txns : part[t][r] = "ready"}
Owed(r) == {t \in Waiting(r) : Complete(t)}
Least(some) == CHOOSE m \in some : \A n \in some : m <= n

Init ==
    /\ clock = 1
    /\ sess = [t \in Txns |-> "idle"]
    /\ part = [t \in Txns |-> [r \in Ranges |-> "none"]]
    /\ ready = [t \in Txns |-> {}]
    /\ since = [t \in Txns |-> [r \in Ranges |-> 0]]
    /\ refused = {}
    /\ took = [c \in Cores |-> [t \in Txns |-> 0]]
    /\ at = [t \in Txns |-> 0]
    /\ wants = [c \in Cores |-> Nothing]
    /\ log = [c \in Cores |-> <<>>]
    /\ sent = [c \in Cores |-> 0]
    /\ flight = [c \in Cores |-> <<>>]
    /\ durable = [c \in Cores |-> 0]
    /\ applied = [c \in Cores |-> 0]
    /\ counted = [r \in Ranges |-> 0]
    /\ reader = NoReader
    /\ singles = 0
    /\ crashes = 0

Ask(t) ==
    /\ sess[t] = "idle"
    /\ sess' = [sess EXCEPT ![t] = "asked"]
    /\ part' = [part EXCEPT ![t] = [r \in Ranges |-> IF r \in Own(t) THEN "asked" ELSE "none"]]
    /\ UNCHANGED <<clock, ready, since, refused, marks, disk, rest>>

\* The leader counts the entry, looks at the clock for its latches, and says that it is ready.
Ready(t, r) ==
    /\ part[t][r] = "asked"
    /\ t \notin refused
    /\ ~Busy(CoreOf(r))
    /\ part' = [part EXCEPT ![t][r] = "ready"]
    /\ since' = [since EXCEPT ![t][r] = clock]
    /\ ready' = [ready EXCEPT ![t] = @ \cup {r}]
    /\ counted' = [counted EXCEPT ![r] = @ + 1]
    /\ UNCHANGED <<clock, sess, refused, marks, disk, reader, singles, crashes>>

\* A leader that cannot do its part, or a session that waits no more, before all are ready.
Refuse(t, r) ==
    /\ ~Busy(CoreOf(r))
    /\ \/ part[t][r] = "asked" /\ ~Complete(t)
       \/ Mutant = "refuses_late" /\ part[t][r] = "ready"
    /\ refused' = refused \cup {t}
    /\ part' = [part EXCEPT ![t][r] = "gone"]
    /\ UNCHANGED <<clock, sess, ready, since, marks, disk, rest>>

\* One that is ready sees that another one refused.
LetGo(t, r) ==
    /\ part[t][r] = "ready"
    /\ t \in refused
    /\ at[t] = 0
    /\ ~Busy(CoreOf(r))
    /\ part' = [part EXCEPT ![t][r] = "gone"]
    /\ UNCHANGED <<clock, sess, ready, since, refused, marks, disk, rest>>

\* A core with a part of a commit that is complete and has no mark takes one, and writes it if it still has none.
Take(t, c) ==
    /\ \E r \in Own(t) : CoreOf(r) = c /\ t \in Owed(r)
    /\ at[t] = 0
    /\ ~Busy(c)
    /\ clock' = clock + 1
    /\ took' = [took EXCEPT ![c][t] = clock + 1]
    /\ UNCHANGED <<sess, part, ready, since, refused, at, wants, disk, rest>>

Store(t, c) ==
    /\ took[c][t] # 0
    /\ at' = [at EXCEPT ![t] = IF @ = 0 \/ Mutant = "last_stands" THEN took[c][t] ELSE @]
    /\ took' = [took EXCEPT ![c][t] = 0]
    /\ UNCHANGED <<shared, wants, disk, rest>>

\* The part with the lowest mark, once every other one that is complete has a mark that is known.
Propose(t, r) ==
    /\ t \in Owed(r)
    /\ at[t] # 0
    /\ ~Busy(CoreOf(r))
    /\ \A u \in Owed(r) : at[t] <= at[u] \/ (at[u] = 0 /\ Mutant = "skips_unmarked")
    /\ log' = [log EXCEPT ![CoreOf(r)] = Append(@, [t |-> t, r |-> r, at |-> at[t]])]
    /\ part' = [part EXCEPT ![t][r] = "logged"]
    /\ UNCHANGED <<clock, sess, ready, since, refused, marks, sent, flight, durable, applied, rest>>

\* Any other entry of a range: its mark, and then, with nothing that may have an earlier one there, the entry.
Mark(r) ==
    /\ singles < MaxSingles
    /\ ~Busy(CoreOf(r))
    /\ Owed(r) = {} \/ Mutant = "goes_before"
    /\ clock' = clock + 1
    /\ wants' = [wants EXCEPT ![CoreOf(r)] = [r |-> r, at |-> clock + 1]]
    /\ UNCHANGED <<sess, part, ready, since, refused, took, at, disk, rest>>

Put(c) ==
    /\ wants[c].r # 0
    /\ wants' = [wants EXCEPT ![c] = Nothing]
    /\ IF Owed(wants[c].r) = {} \/ Mutant = "goes_before"
       THEN /\ log' = [log EXCEPT ![c] = Append(@, [t |-> Single, r |-> wants[c].r, at |-> wants[c].at])]
            /\ singles' = singles + 1
       ELSE UNCHANGED <<log, singles>>
    /\ UNCHANGED <<shared, took, at, sent, flight, durable, applied, counted, reader, crashes>>

\* A core hands the writer a batch with its next entries, up to n.
Send(c, n) ==
    /\ sent[c] < n
    /\ ~Busy(c)
    /\ \/ Len(flight[c]) < Window
       \/ Mutant # "counts_all" /\ \E i \in Between(c, sent[c], n) : log[c][i].t # Single
    /\ sent' = [sent EXCEPT ![c] = n]
    /\ flight' = [flight EXCEPT ![c] = Append(@, n)]
    /\ UNCHANGED <<shared, marks, log, durable, applied, rest>>

\* What the writer may put in a record: up to an entry of each core, with every part of whoever has one in it.
There(t, upto) == {r \in Own(t) : In(t, r, CoreOf(r), upto[CoreOf(r)])}
Whole(upto) == \A t \in Txns : There(t, upto) \in {{}, Own(t)}
May(upto) ==
    CASE Mutant = "no_wait" -> TRUE
      [] Mutant = "own_wait" -> \A t \in Txns : There(t, upto) # {} => There(t, sent) = Own(t)
      [] OTHER -> Whole(upto)

\* A record is written and synced. The code takes the most it may; here any part of that is a step.
Write ==
    \E upto \in [Cores -> 0..MaxSingles + 2 * Cardinality(Txns)] :
        /\ \A c \in Cores : durable[c] <= upto[c] /\ upto[c] <= sent[c]
        /\ upto # durable
        /\ May(upto)
        /\ durable' = upto
        /\ flight' = [c \in Cores |-> SelectSeq(flight[c], LAMBDA n : n > upto[c])]
        /\ UNCHANGED <<shared, marks, log, sent, applied, rest>>

Apply(c) ==
    /\ applied[c] < durable[c]
    /\ ~Busy(c)
    /\ applied' = [applied EXCEPT ![c] = @ + 1]
    /\ LET e == log[c][applied[c] + 1] IN
        part' = IF e.t = Single THEN part ELSE [part EXCEPT ![e.t][e.r] = "done"]
    /\ UNCHANGED <<clock, sess, ready, since, refused, marks, log, sent, flight, durable, rest>>

Tell(t) ==
    /\ sess[t] = "asked"
    /\ \/ (\A r \in Own(t) : part[t][r] = "done") /\ sess' = [sess EXCEPT ![t] = "told"]
       \/ (\A r \in Own(t) : part[t][r] = "gone") /\ sess' = [sess EXCEPT ![t] = "refused"]
    /\ UNCHANGED <<clock, part, ready, since, refused, marks, disk, rest>>

StartRead ==
    /\ reader.mark = 0
    /\ reader' = [reader EXCEPT !.mark = clock]
    /\ UNCHANGED <<shared, marks, disk, counted, singles, crashes>>

\* The latches of the part stop who reads at the mark that they have, or later.
Stops(r, mark) ==
    /\ \/ part[1][r] = "ready" /\ Mutant # "unmarked"
       \/ part[1][r] = "logged" /\ Mutant # "free_at_once"
    /\ since[1][r] <= mark
Sees(r, upto) == IF In(1, r, CoreOf(r), upto) /\ at[1] <= reader.mark THEN "there" ELSE "not there"

Read(r) ==
    /\ reader.mark # 0
    /\ reader.saw[r] = Unseen
    /\ ~Busy(CoreOf(r))
    /\ ~Stops(r, reader.mark)
    /\ reader' = [reader EXCEPT !.saw[r] = Sees(r, applied[CoreOf(r)])]
    /\ UNCHANGED <<shared, marks, disk, counted, singles, crashes>>

\* The first entry of a transaction that the range has not applied: no later one has a mark below its floor.
Pending(r) == {since[t][r] : t \in {u \in Txns : \/ part[u][r] = "ready" /\ Mutant # "unseen"
                                                 \/ part[u][r] = "logged"}}

\* A reader gets the view that the core of a range has published last, before it takes its mark or later.
Look(r) ==
    /\ Views
    /\ ~reader.view[r].is
    /\ reader.saw[r] = Unseen
    /\ ~Busy(CoreOf(r))
    /\ LET floor == IF Pending(r) = {} THEN 0 ELSE Least(Pending(r)) IN
        reader' = [reader EXCEPT !.view[r] =
            [seen |-> counted[r], floor |-> floor, upto |-> applied[CoreOf(r)], is |-> TRUE]]
    /\ UNCHANGED <<shared, marks, disk, counted, singles, crashes>>

ReadView(r) ==
    LET view == reader.view[r] IN
    /\ reader.mark # 0
    /\ view.is
    /\ IF view.floor = 0 THEN counted[r] = view.seen ELSE reader.mark < view.floor
    /\ reader.saw[r] = Unseen
    /\ reader' = [reader EXCEPT !.saw[r] = Sees(r, view.upto), !.view[r] = NoView]
    /\ UNCHANGED <<shared, marks, disk, counted, singles, crashes>>

\* The node goes, with all that is not on disk, and comes back.
Crash ==
    /\ crashes < MaxCrashes
    /\ crashes' = crashes + 1
    /\ log' = [c \in Cores |-> SubSeq(log[c], 1, durable[c])]
    /\ sent' = durable
    /\ flight' = [c \in Cores |-> <<>>]
    /\ sess' = [t \in Txns |-> IF sess[t] = "asked" THEN "lost" ELSE sess[t]]
    /\ part' = [t \in Txns |-> [r \in Ranges |->
                    IF In(t, r, CoreOf(r), applied[CoreOf(r)]) THEN "done"
                    ELSE IF In(t, r, CoreOf(r), durable[CoreOf(r)]) THEN "logged"
                    ELSE IF part[t][r] = "none" THEN "none" ELSE "gone"]]
    /\ took' = [c \in Cores |-> [t \in Txns |-> 0]]
    /\ wants' = [c \in Cores |-> Nothing]
    /\ counted' = [r \in Ranges |-> 0]
    /\ reader' = NoReader
    /\ UNCHANGED <<clock, ready, since, refused, at, durable, applied, singles>>

\* Everybody ended and nothing is on its way.
Ended ==
    /\ \A t \in Txns : sess[t] \in {"told", "refused", "lost"}
    /\ \A c \in Cores : applied[c] = Len(log[c]) /\ ~Busy(c)
    /\ UNCHANGED vars

Next ==
    \/ \E t \in Txns : Ask(t) \/ Tell(t)
    \/ \E t \in Txns : \E c \in Cores : Take(t, c) \/ Store(t, c)
    \/ \E t \in Txns : \E r \in Own(t) :
        Ready(t, r) \/ Refuse(t, r) \/ LetGo(t, r) \/ Propose(t, r) \/ Mark(r)
    \/ StartRead
    \/ \E r \in Own(1) : Read(r) \/ Look(r) \/ ReadView(r)
    \/ \E c \in Cores : Put(c) \/ Apply(c) \/ \E n \in 1..Len(log[c]) : Send(c, n)
    \/ Write
    \/ Crash
    \/ Ended

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ sess \in [Txns -> {"idle", "asked", "told", "refused", "lost"}]
    /\ part \in [Txns -> [Ranges -> {"none", "asked", "ready", "logged", "done", "gone"}]]
    /\ \A c \in Cores : applied[c] <= durable[c] /\ durable[c] <= sent[c] /\ sent[c] <= Len(log[c])

\* What a crash leaves of a transaction is all or nothing.
AllOrNothing == Whole(durable)
\* The marks of a range go up with its entries: what closes a mark, or publishes a view, counts on it.
MarksGoUp == \A c \in Cores : \A i, j \in 1..Len(log[c]) :
    i < j /\ log[c][i].r = log[c][j].r => log[c][i].at < log[c][j].at
\* The parts of a transaction have its mark, and only that one.
OneMark == \A c \in Cores : \A i \in 1..Len(log[c]) : log[c][i].t # Single => log[c][i].at = at[log[c][i].t]
\* Whoever reads at a mark sees a transaction in every range or in none.
SeenWhole == \A r, s \in Own(1) :
    reader.saw[r] # Unseen /\ reader.saw[s] # Unseen => reader.saw[r] = reader.saw[s]
ToldStands == \A t \in Txns : sess[t] = "told" => There(t, durable) = Own(t)
RefusedStands == \A t \in Txns : sess[t] = "refused" => There(t, [c \in Cores |-> Len(log[c])]) = {}
================================================================================
