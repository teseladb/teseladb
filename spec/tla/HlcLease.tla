------------------------------ MODULE HlcLease ------------------------------
(* HLC marks, the read cache and the lease of a range (005 FR-003 to FR-006, FR-025; D-003, D-004). *)
(* Time is global and discrete: one tick is the 125 ms the clock rule allows, so a node's physical  *)
(* clock is now + off[n], with off[n] in -1..1 while NTP keeps it in time (two nodes differ by at   *)
(* most 2 ticks, 250 ms). A clock can jump 3 ticks (400 ms) either way, one node at a time (the     *)
(* fault three voters tolerate), until NTP steps it back. The local rule (FR-006) lets a node take  *)
(* the lease, write and read only while its offset from the median clock of the voters, its own     *)
(* included, is at most one tick, and not within Window ticks (1 s) of a jump of its wall clock     *)
(* against its monotonic one, which it sees at once.                                                *)
(* A mark is <<t, n>>: its physical part and the node that assigned it, compared in that order; the *)
(* sequence within a millisecond is folded into t (succ moves to the next mark the node can give). *)
(* The node that takes the lease starts its read cache at the lowest mark of the tick after the one *)
(* a lease above the clock it heard, and at least 2 ticks above its wall clock, as the code does    *)
(* (read_cache_minimum, raise_to_read_cache and TsCache::for_lease: the millisecond after the       *)
(* lease), and raises its clock to it before its lease rounds go out. While it holds the lease its  *)
(* clock stays at least at its wall clock (keep_lease_clock), and each round its voters acknowledge *)
(* (Renew, sent also while it stands aside) carries that clock to them and extends the lease: they  *)
(* hand it to the next holder (005 FR-003, FR-005, research R12). They learn it without loss: a     *)
(* node sends nothing while its bound on disk is below a mark it received (research R13). A write   *)
(* takes a mark above its node's clock, the group's last entry and the read cache, and may be lost  *)
(* before it commits (its mark stays in the holder's clock only); a read with the lease is served   *)
(* at the holder's clock, at the highest mark of its tick, and raises the cache. With Back > 0 the  *)
(* clocks of a majority can also go back or forward Back ticks together (more than the margin):     *)
(* they stay within the margin of each other, so the median follows them. Each node keeps its peak, *)
(* the highest wall clock it read while in margin, and stays aside while its clock is below it      *)
(* (FR-006). When a majority falls, the peak rule and the raise of the clock cover each other       *)
(* (D-083): with the clock the voters carry, either one keeps the next holder's read cache above    *)
(* every read served. When a majority moves ahead and comes back, only the raise covers it: the     *)
(* holder read at its wall clock ahead, and a node that never read so far ahead takes the next      *)
(* lease below those reads unless the rounds carried that clock (seed 730 of range-docs).           *)
(* A clock no more than a tick below its node's peak stands still for the node: it goes by the peak *)
(* until its clock passes it (Wall, FR-006), and neither stays aside nor hands anything over. That  *)
(* hour is between the one its clock had and the one it has. With Slips > 0 the clocks of any nodes *)
(* are set a tick back or ahead together, within what NTP allows and with no jump that a node could *)
(* see. Checked in HlcLease.slip.cfg, and in HlcLease.back.cfg after the jump of a majority.        *)
(* SingleJumps turns the jumps of one node on or off: the two kinds of fault are checked with       *)
(* separate configurations, so that each finishes in minutes, and MaxJumps bounds the jumps of      *)
(* either kind in a behaviour.                                                                      *)
(* A read at a mark another gave, above the holder's wall clock, is served without waiting for it  *)
(* only at a mark the holder's clock reached, after a round that carries that clock (ReadAt, 005     *)
(* FR-032): checked in HlcLease.given.cfg.                                                          *)
(* A holder that hands the lease over in order (HandOver, 005 FR-005 and FR-042) serves and writes  *)
(* nothing more from then on, and tells who is to take it how far its clock went. Take is its       *)
(* election in the very next term: its read cache starts at the tick after the higher of that mark  *)
(* and its own clock, with no margin over its wall clock and without waiting for the lease to end.  *)
(* Whoever was told and does not win that term has nothing: any other election is Acquire. MaxHands *)
(* bounds the hand-overs of a behaviour, because each one raises the clock a tick with no time      *)
(* passing. Checked in HlcLease.handed.cfg.                                                         *)
(* Invariants: no two versions share a mark, and a read served at t keeps seeing the same version: *)
(* no version appears later at or below t.                                                         *)
EXTENDS Integers, FiniteSets, Sequences

CONSTANTS N, MaxTime, LeaseTicks, MaxWrites, MaxReads, Window, Back, SingleJumps, MaxJumps, MaxHands, Slips,
          OwnLease, \* who takes the lease at the tick after its own clock: "previous", the node
                    \* that held it last (FR-005); "nobody"; or "anyone", which is unsafe
          Given,    \* the reads at a mark another gave, above the holder's wall clock, that are
                    \* served without waiting for it (FR-032): "none"; "reached", those at a mark
                    \* the holder's clock reached; or "ahead", also above it, which is unsafe
          Hand      \* the hand-overs in order (FR-005, FR-042): "none"; "marked", with the mark
                    \* of a holder that serves nothing more; "reads_on", whose holder goes on
                    \* reading, unsafe; or "late", whose mark counts after others led, unsafe

Node == 1..N

VARIABLES
    now,        \* global time
    off,        \* each node's clock offset in ticks (-1..1, or 3 ticks away after a jump)
    aside,      \* global time until which each node stays aside after a jump of its clock
    peak,       \* highest wall clock each node read while in margin
    hlc,        \* each node's last mark
    holder,     \* node with the lease (0: none)
    leaseEnd,   \* global time the lease ends
    floor,      \* read cache of the holder: no write at or below it
    carried,    \* clock the voters of the holder's lease heard from it, which the next holder learns
    last,       \* mark of the group's last entry
    versions,   \* marks of the written versions
    reads,      \* served reads: <<read mark, mark of the version seen (<<0, 0>> for none)>>
    writes,     \* writes made (two with one mark would leave fewer versions)
    lost,       \* whether a write was lost (at most one)
    handed,     \* who was told to take the lease, the tick the clock of who told it was in, and who that was
                \* (Nobody: nobody was told)
    hands,      \* hand-overs so far, at most MaxHands
    jumps,      \* clock jumps so far (of one node or of a majority), at most MaxJumps
    slips       \* times that some clocks were set a tick back or ahead so far, at most Slips

vars == <<now, off, aside, peak, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes, lost, handed, hands, jumps, slips>>

Zero == <<0, 0>>
Nobody == <<0, 0, 0>>
Less(a, b) == a[1] < b[1] \/ (a[1] = b[1] /\ a[2] < b[2])
Max2(a, b) == IF Less(a, b) THEN b ELSE a
\* The smallest mark above m that node n can assign (FR-025).
Succ(m, n) == IF m[2] < n THEN <<m[1], n>> ELSE <<m[1] + 1, n>>
\* The hour node n goes by at global time t (FR-006): its wall clock, or its peak while that clock is a tick below it.
Wall(n, t) == IF t + off[n] = peak[n] - 1 THEN peak[n] ELSE t + off[n]
Phys(n) == Wall(n, now)
\* The median of the hours the voters go by at global time t (N is odd).
MedianAt(t) == CHOOSE w \in {Wall(n, t) : n \in Node} :
                   /\ Cardinality({n \in Node : Wall(n, t) < w}) <= N \div 2
                   /\ Cardinality({n \in Node : Wall(n, t) > w}) <= N \div 2
\* The local clock rule (FR-006) at global time t: within one tick of the median, past the window
\* of a jump, and not below the peak.
InMarginAt(n, t) == Wall(n, t) - MedianAt(t) \in -1..1 /\ aside[n] < t /\ Wall(n, t) >= peak[n]
InMargin(n) == InMarginAt(n, now)
Jumped(n) == off[n] \notin -1..1
\* The holder still serves and writes: it has told nobody to take its place.
Leads == handed[3] /= holder
\* The newest version at or below mark t.
Seen(t) == LET below == {v \in versions : ~Less(t, v)}
           IN IF below = {} THEN Zero ELSE CHOOSE v \in below : \A w \in below : ~Less(v, w)

Init ==
    /\ now = 4
    /\ off \in [Node -> -1..1]
    /\ aside = [n \in Node |-> 0]
    /\ peak = [n \in Node |-> now + off[n]]
    /\ hlc = [n \in Node |-> Zero]
    /\ holder = 0
    /\ leaseEnd = 0
    /\ floor = Zero
    /\ carried = Zero
    /\ last = Zero
    /\ versions = {}
    /\ reads = {}
    /\ writes = 0
    /\ lost = FALSE
    /\ handed = Nobody
    /\ hands = 0
    /\ jumps = 0
    /\ slips = 0

\* Each node in margin at the new time keeps its wall clock as its peak.
Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ peak' = [n \in Node |-> IF InMarginAt(n, now + 1) /\ now + 1 + off[n] > peak[n]
                               THEN now + 1 + off[n] ELSE peak[n]]
    /\ UNCHANGED <<off, aside, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes, lost,
                   handed, hands, jumps, slips>>

\* A node takes the lease once the previous one ended. Its read cache starts at the lowest mark of the
\* tick after the one a lease above the clock it heard from other nodes (what its voters carried from
\* the previous holder, and the group's last entry when another node wrote it), at the tick after its
\* own clock (every read and write it served is at or below it), and at least 2 ticks above its wall
\* clock (FR-005; a lease above its own clock stacked one per election when many groups of a node won
\* together, H-013 of the native tests;
\* research R12; <<t, 0>> is below every mark a node gives in tick t). The previous holder read until
\* its lease ended, a lease after the last round its voters acknowledged (Renew), at its clock then:
\* in the tick a lease above the clock that round carried at the latest, at any mark of that tick (in
\* the code, the millisecond a lease above it: both clocks are read in whole milliseconds). Its clock
\* goes to the cache's minimum, and the rounds of its lease carry that clock to its voters. Raft
\* gives it the group's last entry.
\* The node that held the lease last takes it at the tick after its own clock, without the margin
\* over its wall clock nor a lease over what its own rounds carried (FR-005): since it took the
\* lease before, every read was its own, at or below its clock, and what earlier holders read is
\* below the cache it started then. No other node took the lease in between: `holder` is still it.
Acquire(n) ==
    /\ InMargin(n)
    /\ holder = 0 \/ leaseEnd < now
    /\ LET heard == Max2(IF last[2] = n THEN <<0, 0>> ELSE last, carried)
           own == (OwnLease = "previous" /\ holder = n) \/ OwnLease = "anyone"
           f == IF own
                THEN <<hlc[n][1] + 1, 0>>
                ELSE Max2(Max2(<<heard[1] + LeaseTicks + 1, 0>>, <<hlc[n][1] + 1, 0>>),
                          <<Phys(n) + 2, 0>>)
       IN /\ hlc' = [hlc EXCEPT ![n] = f]
          /\ floor' = f
          /\ carried' = f
    /\ holder' = n
    /\ leaseEnd' = now + LeaseTicks
    /\ handed' = IF Hand = "late" THEN handed ELSE Nobody
    /\ UNCHANGED <<now, off, aside, peak, last, versions, reads, writes, lost, hands, jumps, slips>>

\* The holder tells node n to take the lease at once (Raft's TimeoutNow, once n has its whole log), with the
\* tick its clock is in: every mark it served a read or assigned a write at is of that tick at the latest.
\* From here on it serves nothing, proposes nothing, and if n does not win the next term it steps down. A
\* holder whose clock is out of margin hands over too, and one whose lease ended.
HandOver(n) ==
    /\ Hand /= "none"
    /\ hands < MaxHands
    /\ hands' = hands + 1
    /\ holder /= 0 /\ holder /= n /\ Leads
    /\ handed' = <<n, hlc[holder][1], holder>>
    /\ UNCHANGED <<now, off, aside, peak, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes,
                   lost, jumps, slips>>

\* The node that was told wins the term after the holder's: nobody led in between, so every read of the range
\* is at or below the mark it was told, and its cache starts at the tick after it, or after its own clock.
Take(n) ==
    /\ handed[1] = n
    /\ InMargin(n)
    /\ LET top == IF handed[2] > hlc[n][1] THEN handed[2] ELSE hlc[n][1]
           f == <<top + 1, 0>>
       IN /\ hlc' = [hlc EXCEPT ![n] = f]
          /\ floor' = f
          /\ carried' = f
    /\ holder' = n
    /\ leaseEnd' = now + LeaseTicks
    /\ handed' = Nobody
    /\ UNCHANGED <<now, off, aside, peak, last, versions, reads, writes, lost, hands, jumps, slips>>

\* A round of the holder's lease that a majority acknowledges: the lease lasts LeaseTicks from it.
\* While it leads, the holder keeps its clock at least at its wall clock (keep_lease_clock), and the
\* round carries that clock to the voters, which hand it to the next holder (005 FR-005, research R12).
\* Raft sends the rounds whether or not the holder is in margin: a holder whose clock jumped keeps its
\* lease while it stays aside, and its rounds carry the clock it jumped to.
Renew ==
    /\ holder /= 0 /\ now <= leaseEnd
    /\ leaseEnd < now + LeaseTicks
    /\ LET c == Max2(hlc[holder], <<Phys(holder), 0>>)
       IN /\ hlc' = [hlc EXCEPT ![holder] = c]
          /\ carried' = Max2(carried, c)
    /\ leaseEnd' = now + LeaseTicks
    /\ UNCHANGED <<now, off, aside, peak, holder, floor, last, versions, reads, writes, lost, handed, hands, jumps,
                   slips>>

\* A write by the holder: above its clock, the last entry and the read cache (FR-004). It commits,
\* or it is lost with its holder before any voter hears of it: its mark stays in the holder's clock.
Write ==
    /\ holder /= 0 /\ now <= leaseEnd /\ InMargin(holder) /\ Leads
    /\ writes < MaxWrites
    /\ writes' = writes + 1
    /\ LET n == holder
           m == Max2(Succ(Max2(Max2(hlc[n], last), floor), n), <<Phys(n), n>>)
       IN /\ hlc' = [hlc EXCEPT ![n] = m]
          /\ \/ /\ versions' = versions \cup {m}
                /\ last' = m
                /\ UNCHANGED lost
             \/ /\ ~lost
                /\ lost' = TRUE
                /\ UNCHANGED <<versions, last>>
    /\ UNCHANGED <<now, off, aside, peak, holder, leaseEnd, floor, carried, reads, handed, hands, jumps, slips>>

\* A read with the lease, served at the holder's clock (its HLC, or its wall clock if ahead), at
\* the highest mark of that tick; the cache and the holder's clock rise to it (the code takes the
\* read's mark from the clock).
Read ==
    /\ holder /= 0 /\ now <= leaseEnd /\ InMargin(holder)
    /\ Leads \/ Hand = "reads_on"
    /\ Cardinality(reads) < MaxReads
    /\ LET t == Max2(<<hlc[holder][1], N>>, <<Phys(holder), N>>)
       IN /\ reads' = reads \cup {<<t, Seen(t)>>}
          /\ floor' = Max2(floor, t)
          /\ hlc' = [hlc EXCEPT ![holder] = t]
    /\ UNCHANGED <<now, off, aside, peak, holder, leaseEnd, carried, last, versions, writes, lost, handed, hands, jumps,
                   slips>>

\* A read at a mark another gave (the one mark of a command, a transaction's, a client's), above the
\* holder's wall clock, served without waiting for that clock to reach it (005 FR-032). With Given =
\* "reached", at a mark the holder's clock reached: it is at or below the mark of a read served now,
\* and its leadership is confirmed with a round of its own, sent once the clock is there, which
\* carries that clock to the voters as a round of the lease does (Renew; a read at a mark is
\* linearizable in the code, `RangeHost::clock_at` and `MultiRaftCore::clock_reached`). The cache
\* rises to the mark. With Given = "ahead" the mark may also be up to 4 ticks (500 ms, what a node
\* waits for a mark) above the holder's clock, which takes it under the lease alone: no round
\* carried it, and the next holder's cache starts below it (seed 1069 of special-collections).
ReadAt ==
    /\ Given /= "none"
    /\ holder /= 0 /\ now <= leaseEnd /\ InMargin(holder)
    /\ Leads \/ Hand = "reads_on"
    /\ Cardinality(reads) < MaxReads
    /\ LET n == holder
           top == IF Given = "ahead" THEN hlc[n][1] + 4 ELSE hlc[n][1]
       IN \E k \in (Phys(n) + 1)..top, m \in 0..N :
            LET t == <<k, m>>
                reached == ~Less(hlc[n], t)
            IN /\ Given = "ahead" \/ reached
               /\ reads' = reads \cup {<<t, Seen(t)>>}
               /\ floor' = Max2(floor, t)
               /\ hlc' = [hlc EXCEPT ![n] = Max2(hlc[n], t)]
               /\ carried' = IF reached THEN Max2(carried, hlc[n]) ELSE carried
    /\ UNCHANGED <<now, off, aside, peak, holder, leaseEnd, last, versions, writes, lost, handed, hands, jumps,
                   slips>>

\* A node's wall clock jumps 3 ticks (400 ms) while every other clock is in time.
Jump(n) ==
    /\ SingleJumps
    /\ jumps < MaxJumps
    /\ jumps' = jumps + 1
    /\ \A m \in Node : ~Jumped(m)
    /\ \E d \in {-3, 3} : off' = [off EXCEPT ![n] = off[n] + d]
    /\ aside' = [aside EXCEPT ![n] = now + Window]
    /\ UNCHANGED <<now, peak, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes, lost, handed, hands,
                   slips>>

\* The wall clocks of a majority go back or forward Back ticks at once (a bad NTP source, say): they
\* jumped, and stay within the margin of each other, so the median follows them.
MajorityBack ==
    /\ Back > 0
    /\ jumps < MaxJumps
    /\ jumps' = jumps + 1
    /\ \A m \in Node : ~Jumped(m)
    /\ \E S \in SUBSET Node, d \in {-Back, Back} :
        /\ Cardinality(S) = N \div 2 + 1
        /\ off' = [n \in Node |-> IF n \in S THEN off[n] + d ELSE off[n]]
        /\ aside' = [n \in Node |-> IF n \in S THEN now + Window ELSE aside[n]]
    /\ UNCHANGED <<now, peak, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes, lost, handed, hands,
                   slips>>

\* NTP steps the jumped clock back into time.
Resync(n) ==
    /\ Jumped(n)
    /\ \E o \in -1..1 : off' = [off EXCEPT ![n] = o]
    /\ aside' = [aside EXCEPT ![n] = now + Window]
    /\ UNCHANGED <<now, peak, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes, lost, handed,
                   hands, jumps, slips>>

\* The wall clocks of any nodes are set a tick back or ahead together, and stay in time: no node sees a jump.
Slip ==
    /\ slips < Slips
    /\ slips' = slips + 1
    /\ \E S \in SUBSET Node \ {{}}, d \in {-1, 1} :
        /\ \A n \in S : off[n] \in -1..1 /\ off[n] + d \in -1..1
        /\ off' = [n \in Node |-> IF n \in S THEN off[n] + d ELSE off[n]]
    /\ UNCHANGED <<now, aside, peak, hlc, holder, leaseEnd, floor, carried, last, versions, reads, writes, lost, handed,
                   hands, jumps>>

Next == Tick \/ Write \/ Read \/ ReadAt \/ Renew \/ MajorityBack \/ Slip
        \/ \E n \in Node : Acquire(n) \/ HandOver(n) \/ Take(n) \/ Jump(n) \/ Resync(n)

Spec == Init /\ [][Next]_vars

\* What TLC tells states apart by: a node's aside time and the lease end only matter while they are
\* ahead (every earlier value behaves the same from now on), and once the lease ended no action
\* reads its read cache until the next one takes the lease. Who held it last still matters to the
\* node that takes it again.
View == LET over == leaseEnd < now
        IN <<now, off, [n \in Node |-> IF aside[n] < now THEN 0 ELSE aside[n]], peak, hlc,
             holder, IF over THEN 0 ELSE leaseEnd, IF over THEN Zero ELSE floor,
             carried, last, versions, reads, writes, lost, handed, hands, jumps, slips>>

\* Every write that commits leaves its own version: no two writes share a mark (FR-025, D-003).
UniqueMarks == Cardinality(versions) + (IF lost THEN 1 ELSE 0) = writes

ReadsAreStable == \A r \in reads : Seen(r[1]) = r[2]

TypeOK ==
    /\ now \in 4..MaxTime
    /\ off \in [Node -> -(Back + 4)..(Back + 4)]
    /\ holder \in 0..N
    /\ writes \in 0..MaxWrites
    /\ handed[1] \in 0..N
=============================================================================
