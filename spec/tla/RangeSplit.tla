------------------------------- MODULE RangeSplit -------------------------------
(* Splitting range G by prefix P into G and G' (001 FR-015).                                    *)
(* Each range is a linearizable state machine (its Raft log). Group 0 first records the intent  *)
(* (SplitRange, Pending); G's leader then proposes SetRangeBounds { out: [P] }: from the index   *)
(* i where it is applied, G answers OutOfRange to keys under P, and every replica builds G''s    *)
(* complete state at i (the keys under P and the records of G's dedup table whose request wrote *)
(* a key under P: a retry goes to the range of its key, so no other record can be asked there) as*)
(* a pending snapshot. CompleteSplit in Group 0 creates G' from that snapshot. Routers follow   *)
(* their copy of Group 0, which may lag: a stale one sends a key under P to G and gets          *)
(* OutOfRange, then retries in G' once its copy shows it, with the same request id. Answers may *)
(* be lost (the transaction applied but the client retries; its dedup entry answers the retry).*)
(* A garbage collection (GcStart)                                                               *)
(* and a split exclude each other in Group 0. A replica set change (SetReplicaEpoch) may land   *)
(* in G before or after i: G' starts with G's epoch at i and catches up like any range.         *)
(* Invariants: no acknowledged key is lost or served by the wrong range, no request is applied  *)
(* twice, a split and a collection never overlap, and a write is only applied with its range's  *)
(* current replica epoch.                                                                        *)
(* The cold tier (025 FR-065): a range keeps a cut (Freeze, which only rises) and the keys it    *)
(* released to archived files. SetRangeBounds puts in G''s snapshot the cut and the released    *)
(* keys under P, which leave G at the same index; G' starts with them. Invariants: a released   *)
(* key stays released in exactly one range, and G' never starts with a lower cut than G had.    *)
EXTENDS Naturals, FiniteSets

CONSTANTS Key, Under, Req, Val, WholeTable

None == 0

VARIABLES
    pending,    \* Group 0: SplitRange recorded and not completed
    done,       \* Group 0: CompleteSplit applied (G' exists)
    gc,         \* Group 0: a collection holds the partition (GcStart .. GcFinish)
    out,        \* G applied SetRangeBounds { out: [P] }
    gKeys,      \* G's keys: Key -> value (None: absent)
    gDedup,     \* G's dedup table: <<request id, key it wrote>> applied
    snap,       \* G''s pending snapshot (built at i), or a record with ok = FALSE
    g2Keys,     \* G''s keys
    g2Dedup,    \* G''s dedup table, as G's
    fresh,      \* the router's copy of Group 0 shows G'
    reqs,       \* outstanding requests: id -> <<key, value>> (absent ids: not issued or answered)
    issued,     \* request ids used
    acked,      \* last acknowledged value per key
    applied,    \* times each request id was applied
    epoch0,     \* Group 0's replica epoch of the partition
    gEpoch,     \* G's replica epoch
    g2Epoch,    \* G''s replica epoch
    stale,      \* a write was applied with an epoch that is not its range's
    arch        \* the cold tier: each range's cut and released keys, those of the snapshot, and
                \* (ghost) every key ever released

oldvars == <<pending, done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs, issued,
             acked, applied, epoch0, gEpoch, g2Epoch, stale>>
vars == <<oldvars, arch>>

\* The highest cut the model takes.
MaxCut == 2

NoArch == [gCut |-> 0, gReleased |-> {}, snapCut |-> 0, snapReleased |-> {},
           g2Cut |-> 0, g2Released |-> {}, ever |-> {}]

NoSnap == [ok |-> FALSE, keys |-> [k \in Key |-> None], dedup |-> {}, epoch |-> 0]

Init ==
    /\ pending = FALSE /\ done = FALSE /\ gc = FALSE /\ out = FALSE
    /\ gKeys = [k \in Key |-> None] /\ gDedup = {}
    /\ snap = NoSnap
    /\ g2Keys = [k \in Key |-> None] /\ g2Dedup = {}
    /\ fresh = FALSE
    /\ reqs = [id \in {} |-> <<>>] /\ issued = {}
    /\ acked = [k \in Key |-> None]
    /\ applied = [id \in Req |-> 0]
    /\ epoch0 = 1 /\ gEpoch = 1 /\ g2Epoch = 1 /\ stale = FALSE
    /\ arch = NoArch

\* The client issues a write of `v` to `k` under a new id once its previous one was answered
\* (writes are sequential, so the last acknowledged value is the one every range must serve).
Issue(id, k, v) ==
    /\ DOMAIN reqs = {}
    /\ id \notin issued
    /\ issued' = issued \cup {id}
    /\ reqs' = [x \in DOMAIN reqs \cup {id} |-> IF x = id THEN <<k, v>> ELSE reqs[x]]
    /\ UNCHANGED <<pending, done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, acked,
                   applied, epoch0, gEpoch, g2Epoch, stale>>

Answer(id) == reqs' = [x \in DOMAIN reqs \ {id} |-> reqs[x]]

\* Whether a dedup table has a record of request `id`.
Known(table, id) == \E p \in table : p[1] = id

\* The records G' takes: those whose request wrote a key under P (007 FR-022). With
\* `WholeTable`, the whole table, as before H-065.
Copied(table) == IF WholeTable THEN table ELSE {p \in table : p[2] \in Under}

\* The request reaches G (the router does not know G' yet, or the key is not under P). A key
\* under P after SetRangeBounds gets OutOfRange: the request stays and is retried. With `lost`,
\* the answer does not reach the client, which retries with the same id.
ToG(id, lost) ==
    LET k == reqs[id][1] v == reqs[id][2] IN
    /\ id \in DOMAIN reqs
    /\ ~(k \in Under /\ fresh /\ done)
    /\ ~(k \in Under /\ out)
    /\ IF Known(gDedup, id)
       THEN /\ acked' = IF lost THEN acked ELSE [acked EXCEPT ![k] = v]
            /\ UNCHANGED <<gKeys, gDedup, applied, stale>>
       ELSE /\ gKeys' = [gKeys EXCEPT ![k] = v]
            /\ gDedup' = gDedup \cup {<<id, k>>}
            /\ applied' = [applied EXCEPT ![id] = @ + 1]
            /\ acked' = IF lost THEN acked ELSE [acked EXCEPT ![k] = v]
            /\ stale' = (stale \/ gEpoch /= epoch0)
    /\ IF lost THEN UNCHANGED reqs ELSE Answer(id)
    /\ UNCHANGED <<pending, done, gc, out, snap, g2Keys, g2Dedup, fresh, issued, epoch0, gEpoch,
                   g2Epoch>>

\* The request reaches G' (the router's copy shows it and the key is under P).
ToG2(id, lost) ==
    LET k == reqs[id][1] v == reqs[id][2] IN
    /\ id \in DOMAIN reqs
    /\ k \in Under /\ fresh /\ done
    /\ IF Known(g2Dedup, id)
       THEN /\ acked' = IF lost THEN acked ELSE [acked EXCEPT ![k] = v]
            /\ UNCHANGED <<g2Keys, g2Dedup, applied, stale>>
       ELSE /\ g2Keys' = [g2Keys EXCEPT ![k] = v]
            /\ g2Dedup' = g2Dedup \cup {<<id, k>>}
            /\ applied' = [applied EXCEPT ![id] = @ + 1]
            /\ acked' = IF lost THEN acked ELSE [acked EXCEPT ![k] = v]
            /\ stale' = (stale \/ g2Epoch /= epoch0)
    /\ IF lost THEN UNCHANGED reqs ELSE Answer(id)
    /\ UNCHANGED <<pending, done, gc, out, gKeys, gDedup, snap, fresh, issued, epoch0, gEpoch,
                   g2Epoch>>

SplitIntent ==
    /\ ~pending /\ ~done /\ ~gc
    /\ pending' = TRUE
    /\ UNCHANGED <<done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs, issued, acked,
                   applied, epoch0, gEpoch, g2Epoch, stale>>

GcStart ==
    /\ ~gc /\ ~pending
    /\ gc' = TRUE
    /\ UNCHANGED <<pending, done, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs, issued,
                   acked, applied, epoch0, gEpoch, g2Epoch, stale>>

GcFinish ==
    /\ gc
    /\ gc' = FALSE
    /\ UNCHANGED <<pending, done, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs, issued,
                   acked, applied, epoch0, gEpoch, g2Epoch, stale>>

\* G applies SetRangeBounds at index i: every replica builds G''s complete state at i.
SetBounds ==
    /\ pending /\ ~out
    /\ out' = TRUE
    /\ snap' = [ok |-> TRUE,
                keys |-> [k \in Key |-> IF k \in Under THEN gKeys[k] ELSE None],
                dedup |-> Copied(gDedup),
                epoch |-> gEpoch]
    /\ UNCHANGED <<pending, done, gc, gKeys, gDedup, g2Keys, g2Dedup, fresh, reqs, issued, acked,
                   applied, epoch0, gEpoch, g2Epoch, stale>>

Complete ==
    /\ pending /\ out /\ snap.ok
    /\ done' = TRUE /\ pending' = FALSE
    /\ g2Keys' = snap.keys /\ g2Dedup' = snap.dedup /\ g2Epoch' = snap.epoch
    /\ UNCHANGED <<gc, out, gKeys, gDedup, snap, fresh, reqs, issued, acked, applied, epoch0,
                   gEpoch, stale>>

Refresh ==
    /\ fresh' = done
    /\ fresh /= done
    /\ UNCHANGED <<pending, done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, reqs, issued,
                   acked, applied, epoch0, gEpoch, g2Epoch, stale>>

\* A replica set change: Group 0's epoch moves, then each range's leader brings its range to it.
ChangeReplicas ==
    /\ epoch0 = gEpoch /\ (~done \/ epoch0 = g2Epoch) /\ epoch0 < 2
    /\ epoch0' = epoch0 + 1
    /\ UNCHANGED <<pending, done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs,
                   issued, acked, applied, gEpoch, g2Epoch, stale>>

EpochG ==
    /\ gEpoch < epoch0
    /\ gEpoch' = epoch0
    /\ UNCHANGED <<pending, done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs,
                   issued, acked, applied, epoch0, g2Epoch, stale>>

EpochG2 ==
    /\ done /\ g2Epoch < epoch0
    /\ g2Epoch' = epoch0
    /\ UNCHANGED <<pending, done, gc, out, gKeys, gDedup, snap, g2Keys, g2Dedup, fresh, reqs,
                   issued, acked, applied, epoch0, gEpoch, stale>>

\* The cold tier's own steps: Freeze raises a range's cut, Release notes a key it owns as
\* released. G' has neither until it exists, and G owns no key under P once SetRangeBounds applied.
FreezeG ==
    /\ arch.gCut < MaxCut
    /\ arch' = [arch EXCEPT !.gCut = @ + 1]
FreezeG2 ==
    /\ done /\ arch.g2Cut < MaxCut
    /\ arch' = [arch EXCEPT !.g2Cut = @ + 1]
ReleaseG(k) ==
    /\ ~(k \in Under /\ out) /\ k \notin arch.gReleased
    /\ arch' = [arch EXCEPT !.gReleased = @ \cup {k}, !.ever = @ \cup {k}]
ReleaseG2(k) ==
    /\ done /\ k \in Under /\ k \notin arch.g2Released
    /\ arch' = [arch EXCEPT !.g2Released = @ \cup {k}, !.ever = @ \cup {k}]

\* SetRangeBounds moves the cut and the released keys under P to the snapshot at its index;
\* CompleteSplit starts G' with them.
ArchSplit ==
    arch' = [arch EXCEPT !.snapCut = arch.gCut, !.snapReleased = arch.gReleased \cap Under,
                         !.gReleased = arch.gReleased \ Under]
ArchComplete == arch' = [arch EXCEPT !.g2Cut = arch.snapCut, !.g2Released = arch.snapReleased]

\* A write whose range's epoch differs from Group 0's is refused (PartitionMoving) and retried:
\* only matching epochs apply, which the guards below encode.
Next ==
    \/ /\ \/ \E id \in Req, k \in Key, v \in Val : Issue(id, k, v)
          \/ \E id \in DOMAIN reqs, lost \in BOOLEAN :
                \/ (gEpoch = epoch0 /\ ToG(id, lost))
                \/ (g2Epoch = epoch0 /\ ToG2(id, lost))
          \/ SplitIntent \/ GcStart \/ GcFinish \/ Refresh
          \/ ChangeReplicas \/ EpochG \/ EpochG2
       /\ UNCHANGED arch
    \/ SetBounds /\ ArchSplit
    \/ Complete /\ ArchComplete
    \/ /\ \/ FreezeG \/ FreezeG2 \/ \E k \in Key : ReleaseG(k) \/ ReleaseG2(k)
       /\ UNCHANGED oldvars

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ pending \in BOOLEAN /\ done \in BOOLEAN /\ gc \in BOOLEAN /\ out \in BOOLEAN
    /\ issued \subseteq Req

\* The value each range serves for its keys is the last acknowledged one (an applied request
\* whose answer was lost may also be what it serves, until the client learns it).
Serves(k) == IF k \in Under /\ out THEN g2Keys[k] ELSE gKeys[k]
NoRefLost ==
    \A k \in Key :
        \/ Serves(k) = acked[k]
        \/ \E id \in DOMAIN reqs : reqs[id] = <<k, Serves(k)>> /\ Known(gDedup \cup g2Dedup, id)
        \/ (k \in Under /\ out /\ ~done)

AtMostOnce == \A id \in Req : applied[id] <= 1

SplitAndGcExclusive == ~(gc /\ pending)

NoStaleWrite == ~stale

\* Every key ever released is released in exactly one range (in the snapshot while it is in
\* flight), and only by the range that owns it.
ReleasedOnce ==
    /\ arch.ever = arch.gReleased \cup arch.g2Released
                   \cup (IF out /\ ~done THEN arch.snapReleased ELSE {})
    /\ arch.gReleased \cap arch.g2Released = {}
    /\ out => arch.gReleased \cap Under = {}
    /\ arch.g2Released \subseteq Under

\* G' starts with G's cut at the index of SetRangeBounds, and a cut never goes down.
CutKept == done => arch.g2Cut >= arch.snapCut
=============================================================================
