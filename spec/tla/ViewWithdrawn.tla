--------------------------- MODULE ViewWithdrawn ---------------------------
(* The view of a range once another leader of its keys starts on the same node (005 FR-028,       *)
(* FR-005). A core publishes a view of each range it leads; a thread outside the core takes it,   *)
(* takes a mark from the node's clock and reads the published version of the LSM at that mark.    *)
(* The keys of the view pass to a successor on the same node: the half a split cuts from the      *)
(* range, the same replica in a later term, or the replica that another core imports. With one    *)
(* voter the successor leads at once, while the view is still within the span it was published    *)
(* for, and it takes the marks of its writes from the same clock.                                 *)
(* The core withdraws the view before the successor starts, and the thread looks at that after    *)
(* it takes its mark (Order = "mark-check"): a view it finds standing was standing when the mark  *)
(* was taken, so every write of the successor takes a later mark. A thread that does not look     *)
(* (Order = "none"), or that looks before it takes its mark (Order = "check-mark"), reads above a *)
(* write of the successor that is not applied yet, and ReadsAreStable fails.                      *)
(* A merge gives the keys to a successor that may lead on another node (007 FR-009), which hears   *)
(* the clock of this one. It hears it once the view is withdrawn (Hears = "after"): every mark    *)
(* taken through the view is at or below it. Heard before that (Hears = "before"), a thread takes *)
(* a mark above it and still finds the view standing, and ReadsAreStable fails.                   *)
(* The writes of the leader that published the view are in HlcLatches.tla and HlcKeyLatches.tla;  *)
(* here it has none in flight for these keys.                                                     *)
EXTENDS Naturals, FiniteSets

CONSTANTS MaxWrites, Order,
    Hears       \* the clock of the successor: "own" on the same node; else what it heard of this one's

VARIABLES
    clock,      \* the node's clock: each mark is the next one
    theirs,     \* the clock of the successor's node when it leads on another one: 0 until it hears this one's
    withdrawn,  \* the core withdrew the view
    successor,  \* the successor leads the keys
    inflight,   \* marks of the successor's writes not applied yet
    applied,    \* marks of its writes applied
    pc,         \* the thread: "idle", "loaded", "marked", "checked", "ready", "core", "done"
    mark,       \* the mark the thread read at
    saw         \* the writes it saw

vars == <<clock, theirs, withdrawn, successor, inflight, applied, pc, mark, saw>>

Init ==
    /\ clock = 1
    /\ theirs = 0
    /\ withdrawn = FALSE
    /\ successor = FALSE
    /\ inflight = {}
    /\ applied = {}
    /\ pc = "idle"
    /\ mark = 0
    /\ saw = {}

\* The thread takes the view while it is published.
Load ==
    /\ pc = "idle" /\ ~withdrawn
    /\ pc' = "loaded"
    /\ UNCHANGED <<clock, theirs, withdrawn, successor, inflight, applied, mark, saw>>

\* It takes its mark: first, or after it looked at the view when it looks first.
Mark ==
    /\ \/ pc = "loaded" /\ Order /= "check-mark"
       \/ pc = "checked"
    /\ clock' = clock + 1
    /\ mark' = clock + 1
    /\ pc' = IF Order = "mark-check" THEN "marked" ELSE "ready"
    /\ UNCHANGED <<theirs, withdrawn, successor, inflight, applied, saw>>

\* It looks at whether the view was withdrawn: the read of a withdrawn view goes to the core.
Check ==
    /\ \/ pc = "marked" /\ Order = "mark-check"
       \/ pc = "loaded" /\ Order = "check-mark"
    /\ pc' = IF withdrawn THEN "core"
             ELSE IF Order = "mark-check" THEN "ready" ELSE "checked"
    /\ UNCHANGED <<clock, theirs, withdrawn, successor, inflight, applied, mark, saw>>

\* It reads what is applied at or below its mark.
Read ==
    /\ pc = "ready"
    /\ saw' = {w \in applied : w <= mark}
    /\ pc' = "done"
    /\ UNCHANGED <<clock, theirs, withdrawn, successor, inflight, applied, mark>>

\* The node of the successor hears the clock of this one, before or after the view is withdrawn.
Hear ==
    /\ Hears = (IF withdrawn THEN "after" ELSE "before")
    /\ theirs = 0 /\ theirs' = clock
    /\ UNCHANGED <<clock, withdrawn, successor, inflight, applied, pc, mark, saw>>

\* The core withdraws the view, and only then does the successor start.
Withdraw ==
    /\ ~withdrawn
    /\ withdrawn' = TRUE
    /\ UNCHANGED <<clock, theirs, successor, inflight, applied, pc, mark, saw>>

Start ==
    /\ withdrawn /\ ~successor
    /\ Hears /= "own" => theirs > 0
    /\ successor' = TRUE
    /\ UNCHANGED <<clock, theirs, withdrawn, inflight, applied, pc, mark, saw>>

\* A write of the successor takes its mark from the clock of its node and is applied later.
Write ==
    LET at == (IF Hears = "own" THEN clock ELSE theirs) + 1 IN
    /\ successor
    /\ Cardinality(inflight \cup applied) < MaxWrites
    /\ IF Hears = "own" THEN clock' = at /\ UNCHANGED theirs ELSE theirs' = at /\ UNCHANGED clock
    /\ inflight' = inflight \cup {at}
    /\ UNCHANGED <<withdrawn, successor, applied, pc, mark, saw>>

Apply ==
    /\ \E w \in inflight :
        /\ inflight' = inflight \ {w}
        /\ applied' = applied \cup {w}
    /\ UNCHANGED <<clock, theirs, withdrawn, successor, pc, mark, saw>>

Next == Load \/ Mark \/ Check \/ Read \/ Hear \/ Withdraw \/ Start \/ Write \/ Apply

Spec == Init /\ [][Next]_vars

Marks == 0..(MaxWrites + 2)

TypeOK ==
    /\ clock \in Marks /\ theirs \in Marks
    /\ withdrawn \in BOOLEAN /\ successor \in BOOLEAN
    /\ inflight \subseteq Marks /\ applied \subseteq Marks
    /\ pc \in {"idle", "loaded", "marked", "checked", "ready", "core", "done"}
    /\ mark \in Marks
    /\ saw \subseteq applied

\* A read served holds every write at or below its mark, applied before or after it.
ReadsAreStable ==
    pc = "done" => \A w \in inflight \cup applied : w <= mark => w \in saw
=============================================================================
