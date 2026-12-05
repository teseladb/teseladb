------------------------------ MODULE EmbedDerived ------------------------------
(* The derived writes of a search index of levels 2 and 3 (026 FR-042, FR-065, FR-067 to FR-070,    *)
(* T167, `contracts/derived-writes.md`). The documents of Keys get versions with a text; text "y"   *)
(* has passages for two commands (more than 1 MiB), text "x" for one, and the provider rejects text *)
(* "bad". The leader of each range requests the vector of every committed version that lacks its    *)
(* command, also of one another version already replaced, and proposes it as a derived write: one  *)
(* command per part, the last one flagged. A version whose previous one has the same text gets a    *)
(* copy command, a rejected text a command "no vector" with reason 1, and a replaced version whose  *)
(* successor is already under the GC threshold a command "no vector" with reason 4 without request. *)
(* Leaders change (what was in flight is dropped, and late answers of an old term are discarded),   *)
(* the GC threshold advances, each replica retires the vectors of a replaced version at its own     *)
(* pace, a range splits and merges, and searches read at a mark T on one replica.                   *)
(* The embedding mark of a range on a replica is the greatest T such that every committed version up *)
(* to T of a key of the range has its command applied there (`done`).                               *)
(* GcWaitsForMark, LastChunkOnly, SearchWaits and MarkCountsReplaced turn each rule off: without    *)
(* the first CopiesAgree fails, without the second BelowMarkHasVectors, without the third           *)
(* SearchesWait, without the fourth BelowMarkHasVectors.                                            *)
(* Invariants: the vectors stored under a version are those of its text; no committed version under *)
(* the mark lacks its vectors or its reason, also one another version replaced; every replica       *)
(* applies or discards each command alike (no copy applied with its origin on one replica and       *)
(* without it on another); no search at T ends before the mark reaches T, and it sees every vector. *)
(* Liveness: with the provider available, the mark ends up past every committed version.           *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Keys, Replicas, MaxTs, MaxTerms, MaxMoves, Searches,
          GcWaitsForMark, LastChunkOnly, SearchWaits, MarkCountsReplaced

Texts == {"x", "y", "bad"}
Ranges == {"r1", "r2"}
Parts(x) == IF x = "y" THEN 2 ELSE 1

VARIABLES
    now,       \* the last commit mark
    ver,       \* committed versions [k, t, x]
    owner,     \* the range of each key
    gcT,       \* the GC threshold of the ranges: no read below it
    log,       \* the derived-write commands, in log order
    applied,   \* how many commands each replica applied
    outcome,   \* per command, what the first replica to apply it did ("applied" or "discarded"),
               \* or "differ" once another replica did otherwise
    vecs,      \* per replica, the stored parts [k, t, part, x]
    reasons,   \* per replica, the versions left without vector [k, t, why]
    done,      \* per replica, the versions whose command is applied <<k, t>>
    leader,    \* the leader replica of each range
    term,      \* the term of each range's leader
    inflight,  \* per range, the versions its leader requested <<k, t>>
    net,       \* requests to the provider not answered yet [r, k, t, x, e]
    moves,     \* splits and merges so far
    searchesOk \* every search that ended did so with the mark at its T and read every vector

vars == <<now, ver, owner, gcT, log, applied, outcome, vecs, reasons, done, leader, term,
          inflight, net, moves, searchesOk>>

Min(S) == CHOOSE m \in S : \A n \in S : m <= n

Succs(v) == {w \in ver : w.k = v.k /\ w.t > v.t}
Succ(v) == CHOOSE w \in Succs(v) : \A u \in Succs(v) : w.t <= u.t
Preds(v) == {w \in ver : w.k = v.k /\ w.t < v.t}
Pred(v) == CHOOSE w \in Preds(v) : \A u \in Preds(v) : w.t >= u.t
Latest(v) == Succs(v) = {}
\* The successor of v is under the GC threshold: no read reaches a mark between the two.
Buried(v) == Succs(v) # {} /\ Succ(v).t <= gcT

HasPart(n, k, t, p, x) == [k |-> k, t |-> t, part |-> p, x |-> x] \in vecs[n]
HasAll(n, v) == \A p \in 1..Parts(v.x) : HasPart(n, v.k, v.t, p, v.x)
HasReason(n, v) == \E w \in 0..4 : [k |-> v.k, t |-> v.t, why |-> w] \in reasons[n]

Lacking(n, r) ==
    {v \in ver : owner[v.k] = r /\ <<v.k, v.t>> \notin done[n] /\ (MarkCountsReplaced \/ Latest(v))}
Mark(n, r) == IF Lacking(n, r) = {} THEN now ELSE Min({v.t : v \in Lacking(n, r)}) - 1

CaughtUp(r) == applied[leader[r]] = Len(log)

Init ==
    /\ now = 0 /\ ver = {} /\ owner = [k \in Keys |-> "r1"] /\ gcT = 0
    /\ log = <<>> /\ applied = [n \in Replicas |-> 0] /\ outcome = <<>>
    /\ vecs = [n \in Replicas |-> {}] /\ reasons = [n \in Replicas |-> {}]
    /\ done = [n \in Replicas |-> {}]
    /\ leader = [r \in Ranges |-> CHOOSE n \in Replicas : TRUE] /\ term = [r \in Ranges |-> 0]
    /\ inflight = [r \in Ranges |-> {}] /\ net = {} /\ moves = 0
    /\ searchesOk = TRUE

\* A document gets a new committed version (an insert, an update or a transaction's commit).
Write(k, x) ==
    /\ now < MaxTs
    /\ now' = now + 1
    /\ ver' = ver \cup {[k |-> k, t |-> now + 1, x |-> x]}
    /\ UNCHANGED <<owner, gcT, log, applied, outcome, vecs, reasons, done, leader, term, inflight, net,
                   moves, searchesOk>>

Cmd(kind, v, p, last, from, why) ==
    [kind |-> kind, k |-> v.k, t |-> v.t, x |-> v.x, part |-> p, last |-> last, from |-> from,
     why |-> why]

Propose(c) == log' = Append(log, c)

Verdict(ok) == IF ok THEN "applied" ELSE "discarded"

\* The leader, caught up with the log, handles a version that lacks its command.
Request(r, v) ==
    LET n == leader[r] IN
    /\ CaughtUp(r)
    /\ v \in ver /\ owner[v.k] = r /\ <<v.k, v.t>> \notin done[n]
    /\ \/ /\ Buried(v)
          /\ Propose(Cmd("none", v, 1, TRUE, 0, 4))
          /\ UNCHANGED <<inflight, net>>
       \/ /\ ~Buried(v) /\ Preds(v) # {} /\ Pred(v).x = v.x /\ HasAll(n, Pred(v))
          /\ Propose(Cmd("copy", v, 1, TRUE, Pred(v).t, 0))
          /\ UNCHANGED <<inflight, net>>
       \/ /\ ~Buried(v) /\ ~(Preds(v) # {} /\ Pred(v).x = v.x /\ HasAll(n, Pred(v)))
          /\ <<v.k, v.t>> \notin inflight[r]
          /\ inflight' = [inflight EXCEPT ![r] = @ \cup {<<v.k, v.t>>}]
          /\ net' = net \cup {[r |-> r, k |-> v.k, t |-> v.t, x |-> v.x, e |-> term[r]]}
          /\ UNCHANGED log
    /\ UNCHANGED <<now, ver, owner, gcT, applied, outcome, vecs, reasons, done, leader, term, moves,
                   searchesOk>>

\* The provider answers a request. An answer of an older term, or for a key that left the range,
\* is discarded. Otherwise the leader proposes the first part its replica lacks; the request stays
\* until the last part is proposed.
Deliver(m) ==
    LET r == m.r
        n == leader[r]
        v == [k |-> m.k, t |-> m.t, x |-> m.x]
        missing == {p \in 1..Parts(m.x) : ~HasPart(n, m.k, m.t, p, m.x)}
        p == Min(missing)
        finish == /\ net' = net \ {m}
                  /\ inflight' = [inflight EXCEPT ![r] = @ \ {<<m.k, m.t>>}]
    IN
    /\ m \in net
    /\ \/ /\ (m.e # term[r] \/ owner[m.k] # r)
          /\ net' = net \ {m}
          /\ UNCHANGED <<log, inflight>>
       \/ /\ m.e = term[r] /\ owner[m.k] = r /\ CaughtUp(r)
          /\ \/ /\ <<m.k, m.t>> \in done[n]
                /\ finish /\ UNCHANGED log
             \/ /\ <<m.k, m.t>> \notin done[n] /\ m.x = "bad"
                /\ Propose(Cmd("none", v, 1, TRUE, 0, 1))
                /\ finish
             \/ /\ <<m.k, m.t>> \notin done[n] /\ m.x # "bad" /\ missing # {}
                /\ Propose(Cmd("vec", v, p, p = Parts(m.x), 0, 0))
                /\ IF p = Parts(m.x) THEN finish ELSE UNCHANGED <<net, inflight>>
    /\ UNCHANGED <<now, ver, owner, gcT, applied, outcome, vecs, reasons, done, leader, term, moves,
                   searchesOk>>

\* A replica applies the next command of the log. Every rule depends only on the replica's state,
\* which the log built alike on every replica.
Apply(n) ==
    LET c == log[applied[n] + 1]
        key == <<c.k, c.t>>
        dup == key \in done[n]
        origin == [k |-> c.k, t |-> c.from, x |-> c.x]
        ok == CASE c.kind = "vec" -> ~dup /\ ~HasPart(n, c.k, c.t, c.part, c.x)
                [] c.kind = "copy" -> ~dup /\ HasAll(n, origin)
                [] OTHER -> ~dup
        copied == {[k |-> c.k, t |-> c.t, part |-> p, x |-> c.x] : p \in 1..Parts(c.x)}
    IN
    /\ applied[n] < Len(log)
    /\ applied' = [applied EXCEPT ![n] = @ + 1]
    /\ outcome' = IF applied[n] + 1 > Len(outcome) THEN Append(outcome, Verdict(ok))
                  ELSE IF outcome[applied[n] + 1] = Verdict(ok) THEN outcome
                  ELSE [outcome EXCEPT ![applied[n] + 1] = "differ"]
    /\ vecs' = [vecs EXCEPT ![n] =
                  IF ~ok THEN @
                  ELSE CASE c.kind = "vec" -> @ \cup {[k |-> c.k, t |-> c.t, part |-> c.part, x |-> c.x]}
                         [] c.kind = "copy" -> @ \cup copied
                         [] OTHER -> @]
    /\ reasons' = [reasons EXCEPT ![n] =
                     IF ok /\ c.kind = "none" THEN @ \cup {[k |-> c.k, t |-> c.t, why |-> c.why]} ELSE @]
    /\ done' = [done EXCEPT ![n] =
                  IF ok /\ (c.last \/ ~LastChunkOnly) THEN @ \cup {key} ELSE @]
    /\ UNCHANGED <<now, ver, owner, gcT, log, leader, term, inflight, net, moves, searchesOk>>

\* The GC threshold advances.
AdvanceGc ==
    /\ gcT < now
    /\ gcT' = gcT + 1
    /\ UNCHANGED <<now, ver, owner, log, applied, outcome, vecs, reasons, done, leader, term, inflight,
                   net, moves, searchesOk>>

\* A replica's compaction retires the vectors of a replaced version once its successor is under the
\* GC threshold and the replica's embedding mark passed that successor.
Retire(n, v) ==
    /\ v \in ver /\ Buried(v)
    /\ \E e \in vecs[n] : e.k = v.k /\ e.t = v.t
    /\ GcWaitsForMark => Mark(n, owner[v.k]) >= Succ(v).t
    /\ vecs' = [vecs EXCEPT ![n] = {e \in @ : ~(e.k = v.k /\ e.t = v.t)}]
    /\ UNCHANGED <<now, ver, owner, gcT, log, applied, outcome, reasons, done, leader, term, inflight,
                   net, moves, searchesOk>>

\* The leader of a range changes; the new one drops what the old one had in flight.
NewLeader(r, n) ==
    /\ term[r] < MaxTerms /\ n # leader[r]
    /\ leader' = [leader EXCEPT ![r] = n]
    /\ term' = [term EXCEPT ![r] = @ + 1]
    /\ inflight' = [inflight EXCEPT ![r] = {}]
    /\ UNCHANGED <<now, ver, owner, gcT, log, applied, outcome, vecs, reasons, done, net, moves,
                   searchesOk>>

\* r1 splits and key k goes to r2, with its pending versions and the mark of r1.
Split(k) ==
    /\ moves < MaxMoves
    /\ \A j \in Keys : owner[j] = "r1"
    /\ owner' = [owner EXCEPT ![k] = "r2"]
    /\ inflight' = [inflight EXCEPT !["r1"] = {q \in @ : q[1] # k}]
    /\ moves' = moves + 1
    /\ UNCHANGED <<now, ver, gcT, log, applied, outcome, vecs, reasons, done, leader, term, net,
                   searchesOk>>

\* r2 merges into r1, which goes on from the smaller of the two marks.
Merge ==
    /\ moves < MaxMoves
    /\ \E k \in Keys : owner[k] = "r2"
    /\ owner' = [k \in Keys |-> "r1"]
    /\ inflight' = [inflight EXCEPT !["r2"] = {}]
    /\ moves' = moves + 1
    /\ UNCHANGED <<now, ver, gcT, log, applied, outcome, vecs, reasons, done, leader, term, net,
                   searchesOk>>

\* What a search at T over r reads on n: for every key, the vectors or the reason of the version
\* visible at T.
Full(n, r, T) ==
    \A k \in Keys : owner[k] = r =>
        \A v \in ver : (v.k = k /\ v.t <= T /\ \A w \in ver : (w.k = k /\ w.t <= T) => w.t <= v.t) =>
            HasAll(n, v) \/ HasReason(n, v)

\* A search at mark T over range r on replica n, at or above the GC threshold, which holds the
\* threshold while it reads. It ends once the replica's embedding mark of the range reaches T; a
\* search that waits has nothing else to change, so the model takes its read in one step.
Search(n, r, T) ==
    /\ Searches
    /\ T > gcT /\ T <= now
    /\ \E k \in Keys : owner[k] = r
    /\ SearchWaits => Mark(n, r) >= T
    /\ searchesOk' = (searchesOk /\ Mark(n, r) >= T /\ Full(n, r, T))
    /\ UNCHANGED <<now, ver, owner, gcT, log, applied, outcome, vecs, reasons, done, leader, term,
                   inflight, net, moves>>

Next ==
    \/ \E k \in Keys, x \in Texts : Write(k, x)
    \/ \E r \in Ranges, v \in ver : Request(r, v)
    \/ \E m \in net : Deliver(m)
    \/ \E n \in Replicas : Apply(n)
    \/ AdvanceGc
    \/ \E n \in Replicas, v \in ver : Retire(n, v)
    \/ \E r \in Ranges, n \in Replicas : NewLeader(r, n)
    \/ \E k \in Keys : Split(k)
    \/ Merge
    \/ \E n \in Replicas, r \in Ranges, T \in 1..MaxTs : Search(n, r, T)

Spec ==
    /\ Init /\ [][Next]_vars
    /\ \A n \in Replicas : WF_vars(Apply(n))
    /\ \A r \in Ranges : WF_vars(\E v \in ver : Request(r, v))
    /\ WF_vars(\E m \in net : Deliver(m))

TypeOK ==
    /\ now \in 0..MaxTs /\ gcT \in 0..MaxTs
    /\ ver \subseteq [k : Keys, t : 1..MaxTs, x : Texts]
    /\ owner \in [Keys -> Ranges]
    /\ applied \in [Replicas -> 0..Len(log)]
    /\ leader \in [Ranges -> Replicas] /\ term \in [Ranges -> 0..MaxTerms]
    /\ moves \in 0..MaxMoves

\* The vectors stored under a version are those of that version's text.
VectorsOfTheirVersion ==
    \A n \in Replicas : \A e \in vecs[n] : \E v \in ver : v.k = e.k /\ v.t = e.t /\ v.x = e.x

\* No committed version under the mark lacks its vectors or its reason, also one another replaced;
\* only the vectors of a version whose successor is under the GC threshold may be gone.
BelowMarkHasVectors ==
    \A n \in Replicas : \A v \in ver :
        v.t <= Mark(n, owner[v.k]) => HasAll(n, v) \/ HasReason(n, v) \/ Buried(v)

\* Every replica applies or discards each command alike.
CopiesAgree == \A i \in 1..Len(outcome) : outcome[i] # "differ"

\* No search at T ends before the mark reaches T, and it reads every vector visible at T.
SearchesWait == searchesOk

\* With the provider available, the mark ends up past every committed version on every replica.
Embedded == \A n \in Replicas, r \in Ranges : Mark(n, r) = now
EventuallyEmbedded == <>[]Embedded
================================================================================
