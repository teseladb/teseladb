----------------------------- MODULE ArchiveRelease -----------------------------
(* Releasing archived documents from a range's local storage (025 FR-064, FR-065, D-196).       *)
(* A collection with `archive.release` frees its old documents in three replicated steps. The   *)
(* range applies Freeze with a cut: from its mark a write that creates, changes or deletes a    *)
(* document whose date is below the cut, before or after the change, is refused. The archive    *)
(* job of the range's leader then reads, at a later mark, a window of dates below the cut that no*)
(* release covers yet for a span of its keys, writes the file, and the catalog applies its       *)
(* manifest entry (ArchiveManifestAdd). A leader change may leave a file without entry, or two  *)
(* files of the same window. Release, once the entry is applied, notes the entry's span (the    *)
(* part of it the range still owns) and window as released, at its mark: from that mark a read  *)
(* hides the local documents of the window in that span and reads the file's rows instead. The  *)
(* compaction drops the hidden documents once the GC threshold passes the mark of Release. A    *)
(* split gives each range its part of the released spans and the cut; a merge takes the higher  *)
(* cut and both lists without mixing them. The unique index of `_id` covers the local documents *)
(* alone: a document with the key of a released one may be inserted.                            *)
(* Invariant: at every mark a read may ask (from the GC threshold to now), each document is seen *)
(* exactly once, as it was at that mark, by the union of the local documents and the released    *)
(* files, and nothing deleted is seen.                                                           *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Key, Gen, MaxDate, MaxMark, MaxFiles

\* A document: its key (`_id`) and a generation, so that a key may name a second document once
\* the first is released.
Doc == Key \X Gen
KeyOf(d) == d[1]
Range == {"r1", "r2"}
Date == 1..MaxDate
None == 0

VARIABLES
    now,        \* the highest mark applied
    ledger,     \* ghost: each document's versions <<mark, date or None>>, never trimmed
    local,      \* each document's local versions, trimmed by the compaction
    owner,      \* the range that owns each key
    frozen,     \* each range's cut: dates below it are frozen (1: none)
    released,   \* each range's released spans: [keys, low, high, entry, mark]
    files,      \* the files written: [keys, low, high, rows], in order of writing
    manifest,   \* the files whose entry the catalog applied
    gcMark      \* the GC threshold: no read asks below it

vars == <<now, ledger, local, owner, frozen, released, files, manifest, gcMark>>

Max(S) == CHOOSE x \in S : \A y \in S : y <= x
Keys(r) == {k \in Key : owner[k] = r}

\* The date of the version of `seq` at mark `m`.
At(seq, m) ==
    LET idx == {i \in 1..Len(seq) : seq[i][1] <= m} IN
    IF idx = {} THEN None ELSE seq[Max(idx)][2]

\* The release records that cover document `d` with date `v` at mark `m`.
Covers(d, v, m) ==
    {rec \in released[owner[KeyOf(d)]] :
        rec.mark <= m /\ KeyOf(d) \in rec.keys /\ rec.low <= v /\ v < rec.high}

\* What a read at `m` sees of `d` in local storage: its date, or None.
LocalAt(d, m) ==
    LET v == At(local[d], m) IN
    IF v = None \/ Covers(d, v, m) /= {} THEN None ELSE v

\* The dates of `d` in the released files a read at `m` reads.
ArchivedAt(d, m) ==
    UNION {{row[2] : row \in {x \in files[rec.entry].rows : x[1] = d}} :
           rec \in {r \in released[owner[KeyOf(d)]] : r.mark <= m /\ KeyOf(d) \in r.keys}}

\* The highest date released for key `k`, from which its next window starts.
Covered(k) == Max({rec.high : rec \in {r \in released[owner[k]] : k \in r.keys}} \cup {1})

Init ==
    /\ now = 0
    /\ ledger = [d \in Doc |-> <<>>]
    /\ local = [d \in Doc |-> <<>>]
    /\ owner = [k \in Key |-> "r1"]
    /\ frozen = [r \in Range |-> 1]
    /\ released = [r \in Range |-> {}]
    /\ files = <<>>
    /\ manifest = {}
    /\ gcMark = 0

Tick == now < MaxMark /\ now' = now + 1

Version(d, v) ==
    /\ ledger' = [ledger EXCEPT ![d] = Append(@, <<now + 1, v>>)]
    /\ local' = [local EXCEPT ![d] = Append(@, <<now + 1, v>>)]

\* An insert: a new document whose date is not frozen, and no local document with its key.
Insert(d, v) ==
    LET r == owner[KeyOf(d)] IN
    /\ Len(ledger[d]) = 0
    /\ v >= frozen[r]
    /\ \A e \in Doc : (KeyOf(e) = KeyOf(d) /\ e /= d) => LocalAt(e, now) = None
    /\ Tick /\ Version(d, v)
    /\ UNCHANGED <<owner, frozen, released, files, manifest, gcMark>>

\* An update to date `v`, or a delete with `v = None`, of a document seen locally: refused when
\* its date before or after the change is frozen.
Change(d, v) ==
    LET r == owner[KeyOf(d)] cur == LocalAt(d, now) IN
    /\ cur /= None
    /\ cur >= frozen[r]
    /\ v = None \/ v >= frozen[r]
    /\ Tick /\ Version(d, v)
    /\ UNCHANGED <<owner, frozen, released, files, manifest, gcMark>>

\* Freeze: the cut only rises.
Freeze(r, c) ==
    /\ Keys(r) /= {}
    /\ c > frozen[r]
    /\ Tick
    /\ frozen' = [frozen EXCEPT ![r] = c]
    /\ UNCHANGED <<ledger, local, owner, released, files, manifest, gcMark>>

\* The archive job reads, at the current mark, the window [low, high) of the keys `ks`, which no
\* release covers yet, below the range's cut.
Archive(r, ks, low, high) ==
    /\ Len(files) < MaxFiles
    /\ ks /= {} /\ ks \subseteq Keys(r)
    /\ low < high /\ high <= frozen[r]
    /\ \A k \in ks : Covered(k) = low
    /\ files' = Append(files, [keys |-> ks, low |-> low, high |-> high,
                               rows |-> {<<d, LocalAt(d, now)>> :
                                         d \in {e \in Doc : KeyOf(e) \in ks
                                                /\ LocalAt(e, now) \in low..(high - 1)}}])
    /\ UNCHANGED <<now, ledger, local, owner, frozen, released, manifest, gcMark>>

\* The catalog applies the file's manifest entry. A file never registered is garbage.
Register(i) ==
    /\ i \in 1..Len(files) /\ i \notin manifest
    /\ manifest' = manifest \cup {i}
    /\ Tick
    /\ UNCHANGED <<ledger, local, owner, frozen, released, files, gcMark>>

\* Release: the part of the file's span the range owns, whose released window ends where the
\* file's starts, under the range's cut.
Release(r, i) ==
    LET f == files[i] ks == files[i].keys \cap Keys(r) IN
    /\ i \in manifest
    /\ ks /= {}
    /\ \A k \in ks : Covered(k) = f.low
    /\ f.high <= frozen[r]
    /\ Tick
    /\ released' = [released EXCEPT ![r] =
                       @ \cup {[keys |-> ks, low |-> f.low, high |-> f.high, entry |-> i,
                                mark |-> now + 1]}]
    /\ UNCHANGED <<ledger, local, owner, frozen, files, manifest, gcMark>>

\* The GC threshold rises; the compaction drops the local versions of the documents hidden at it.
Gc ==
    /\ gcMark < now
    /\ gcMark' = gcMark + 1
    /\ local' = [d \in Doc |->
                    LET v == At(local[d], gcMark + 1) IN
                    IF v /= None /\ Covers(d, v, gcMark + 1) /= {} THEN <<>> ELSE local[d]]
    /\ UNCHANGED <<now, ledger, owner, frozen, released, files, manifest>>

\* A split moves the keys `ks` of r1 to the empty r2, with the cut and each released span's part.
Split(ks) ==
    /\ Keys("r2") = {}
    /\ ks /= {} /\ ks \subseteq Keys("r1") /\ ks /= Keys("r1")
    /\ Tick
    /\ owner' = [k \in Key |-> IF k \in ks THEN "r2" ELSE owner[k]]
    /\ frozen' = [frozen EXCEPT !["r2"] = frozen["r1"]]
    /\ released' = [r \in Range |->
                       IF r = "r2"
                       THEN {[rec EXCEPT !.keys = rec.keys \cap ks] :
                             rec \in {x \in released["r1"] : x.keys \cap ks /= {}}}
                       ELSE {[rec EXCEPT !.keys = rec.keys \ ks] :
                             rec \in {x \in released["r1"] : x.keys \ ks /= {}}}]
    /\ UNCHANGED <<ledger, local, files, manifest, gcMark>>

\* A merge of r2 into r1: the higher cut, both lists of released spans as they are.
Merge ==
    /\ Keys("r1") /= {} /\ Keys("r2") /= {}
    /\ Tick
    /\ owner' = [k \in Key |-> "r1"]
    /\ frozen' = [r \in Range |-> IF r = "r1" THEN Max({frozen["r1"], frozen["r2"]}) ELSE 1]
    /\ released' = [r \in Range |-> IF r = "r1" THEN released["r1"] \cup released["r2"] ELSE {}]
    /\ UNCHANGED <<ledger, local, files, manifest, gcMark>>

Next ==
    \/ \E d \in Doc, v \in Date : Insert(d, v)
    \/ \E d \in Doc, v \in Date \cup {None} : Change(d, v)
    \/ \E r \in Range, c \in 2..(MaxDate + 1) : Freeze(r, c)
    \/ \E r \in Range, ks \in SUBSET Key, low \in Date, high \in 2..(MaxDate + 1) :
          Archive(r, ks, low, high)
    \/ \E i \in 1..Len(files) : Register(i)
    \/ \E r \in Range, i \in 1..Len(files) : Release(r, i)
    \/ Gc
    \/ \E ks \in SUBSET Key : Split(ks)
    \/ Merge

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ now \in 0..MaxMark /\ gcMark \in 0..now
    /\ owner \in [Key -> Range]
    /\ frozen \in [Range -> 1..(MaxDate + 1)]
    /\ manifest \subseteq 1..Len(files)

\* Every document, at every mark a read may ask, is seen exactly once, as it was then.
ExactlyOnce ==
    \A m \in gcMark..now, d \in Doc :
        LET t == At(ledger[d], m) l == LocalAt(d, m) a == ArchivedAt(d, m) IN
        IF t = None
        THEN l = None /\ a = {}
        ELSE \/ (l = t /\ a = {})
             \/ (l = None /\ a = {t})

\* A released span belongs to the range that owns its keys, and the windows of one key never
\* overlap.
SpansOwned == \A r \in Range : \A rec \in released[r] : rec.keys \subseteq Keys(r)
WindowsApart ==
    \A r \in Range : \A x, y \in released[r] :
        (x /= y /\ x.keys \cap y.keys /= {}) => (x.high <= y.low \/ y.high <= x.low)

\* Only files whose entry the catalog applied are released.
ReleasedRegistered == \A r \in Range : \A rec \in released[r] : rec.entry \in manifest
=============================================================================
