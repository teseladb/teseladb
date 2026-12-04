------------------------------- MODULE EmbedPins -------------------------------
(* The catalog of embedding models in Group 0 with nodes of two versions (026 FR-012, FR-014,       *)
(* FR-017, T081). The new version carries a built-in model and the executor of graphs; the old one  *)
(* carries neither. A built-in model enters READY when every node of the cluster announces it; a    *)
(* loaded model needs the executor of graphs, enters REGISTERING when every node announces that     *)
(* executor and goes READY when every node announces it and has the whole copy. A search index pins *)
(* a READY model; a model no index pins retires, and leaves when no node has its copy. A node joins *)
(* only if it has every built-in model and every executor the catalog uses (the join gaps of        *)
(* `crates/teseladb-meta/src/embedding_models.rs`), takes the copies of the loaded models and then  *)
(* serves (receives replicas, coordinates queries with text). Old nodes upgrade one at a time, and   *)
(* any node may be removed.                                                                         *)
(* JoinChecksGaps, ServeWaitsForCopies and RetireChecksPins turn each check off: without the first  *)
(* MembersRunTheCatalog fails, without the second NoIndexOnMissingModel, without the third          *)
(* PinnedStays.                                                                                     *)
(* Invariants: no node of the cluster lacks a built-in model or an executor of the catalog; no      *)
(* serving node lacks a model an index names; no model goes READY unless every node announces its   *)
(* executor and its copy; no pinned model leaves the catalog.                                       *)
EXTENDS Naturals, FiniteSets

CONSTANTS Nodes, OldNodes, StartMembers, Indexes, JoinChecksGaps, ServeWaitsForCopies, RetireChecksPins

Builtin == "builtin"   \* the built-in model of the new version (executor `static`)
Loaded == "loaded"     \* a loaded model of the closed list (executor `graph`)
Models == {Builtin, Loaded}
None == "none"

Exec == [m \in Models |-> IF m = Builtin THEN "static" ELSE "graph"]
BuiltinOf == [v \in {"old", "new"} |-> IF v = "new" THEN {Builtin} ELSE {}]
ExecOf == [v \in {"old", "new"} |-> IF v = "new" THEN {"static", "graph"} ELSE {"static"}]

VARIABLES
    version,  \* the binary each node runs
    member,   \* "out", "joining" (in Group 0, without replicas) or "in" (serving)
    copy,     \* the loaded models of which each node has the whole copy
    state,    \* each model's entry: "absent", "REGISTERING", "READY" or "RETIRING"
    pin       \* the model each index pins (None: no index)

vars == <<version, member, copy, state, pin>>

Members == {n \in Nodes : member[n] # "out"}
Runs(n, m) == Exec[m] \in ExecOf[version[n]]
Has(n, m) == IF m = Builtin THEN Builtin \in BuiltinOf[version[n]] ELSE m \in copy[n]
Listed == {m \in Models : state[m] \in {"REGISTERING", "READY"}}

Init ==
    /\ version = [n \in Nodes |-> IF n \in OldNodes THEN "old" ELSE "new"]
    /\ member = [n \in Nodes |-> IF n \in StartMembers THEN "in" ELSE "out"]
    /\ copy = [n \in Nodes |-> {}]
    /\ state = [m \in Models |-> "absent"]
    /\ pin = [i \in Indexes |-> None]

\* A member of the old version restarts with the new binary (a rolling upgrade).
Upgrade(n) ==
    /\ n \in Members /\ version[n] = "old"
    /\ version' = [version EXCEPT ![n] = "new"]
    /\ UNCHANGED <<member, copy, state, pin>>

\* A node joins Group 0 if it lacks nothing the catalog uses: every built-in model listed and the
\* executor of every model listed.
Join(n) ==
    /\ member[n] = "out"
    /\ JoinChecksGaps =>
         \A m \in Listed : Runs(n, m) /\ (m = Builtin => Builtin \in BuiltinOf[version[n]])
    /\ member' = [member EXCEPT ![n] = "joining"]
    /\ copy' = [copy EXCEPT ![n] = {}]
    /\ UNCHANGED <<version, state, pin>>

\* A joining node serves once it has the copy of every READY loaded model.
Serve(n) ==
    /\ member[n] = "joining"
    /\ ServeWaitsForCopies => \A m \in Models : state[m] = "READY" => Has(n, m)
    /\ member' = [member EXCEPT ![n] = "in"]
    /\ UNCHANGED <<version, copy, state, pin>>

Remove(n) ==
    /\ n \in Members /\ Cardinality(Members) > 1
    /\ member' = [member EXCEPT ![n] = "out"]
    /\ copy' = [copy EXCEPT ![n] = {}]
    /\ UNCHANGED <<version, state, pin>>

\* RegisterEmbeddingModel of the built-in model: every node announces it, and it is READY at once.
RegisterBuiltin ==
    /\ state[Builtin] = "absent"
    /\ \A n \in Members : Has(n, Builtin) /\ Runs(n, Builtin)
    /\ state' = [state EXCEPT ![Builtin] = "READY"]
    /\ UNCHANGED <<version, member, copy, pin>>

\* RegisterEmbeddingModel of the loaded model, once its file passed its checks: every node runs it.
RegisterLoaded ==
    /\ state[Loaded] = "absent"
    /\ \A n \in Members : Runs(n, Loaded)
    /\ state' = [state EXCEPT ![Loaded] = "REGISTERING"]
    /\ UNCHANGED <<version, member, copy, pin>>

\* A node takes the copy of a listed loaded model from the system collection and prepares it.
FetchCopy(n) ==
    /\ n \in Members /\ state[Loaded] \in {"REGISTERING", "READY"} /\ Runs(n, Loaded)
    /\ Loaded \notin copy[n]
    /\ copy' = [copy EXCEPT ![n] = @ \cup {Loaded}]
    /\ UNCHANGED <<version, member, state, pin>>

\* SetEmbeddingModelState to READY: every node announces the executor and the copy.
Ready ==
    /\ state[Loaded] = "REGISTERING"
    /\ \A n \in Members : Runs(n, Loaded) /\ Loaded \in copy[n]
    /\ state' = [state EXCEPT ![Loaded] = "READY"]
    /\ UNCHANGED <<version, member, copy, pin>>

\* An index is created with a READY model, or dropped.
Pin(i, m) ==
    /\ pin[i] = None /\ state[m] = "READY"
    /\ pin' = [pin EXCEPT ![i] = m]
    /\ UNCHANGED <<version, member, copy, state>>

Unpin(i) ==
    /\ pin[i] # None
    /\ pin' = [pin EXCEPT ![i] = None]
    /\ UNCHANGED <<version, member, copy, state>>

\* dropEmbeddingModel: a loaded model no index pins retires; a built-in one never does.
Retire ==
    /\ state[Loaded] \in {"REGISTERING", "READY"}
    /\ RetireChecksPins => \A i \in Indexes : pin[i] # Loaded
    /\ state' = [state EXCEPT ![Loaded] = "RETIRING"]
    /\ UNCHANGED <<version, member, copy, pin>>

\* A node lets the copy of a retiring model go, and the model leaves when no node has it.
DropCopy(n) ==
    /\ state[Loaded] = "RETIRING" /\ Loaded \in copy[n]
    /\ copy' = [copy EXCEPT ![n] = @ \ {Loaded}]
    /\ UNCHANGED <<version, member, state, pin>>

Gone ==
    /\ state[Loaded] = "RETIRING"
    /\ \A n \in Members : Loaded \notin copy[n]
    /\ state' = [state EXCEPT ![Loaded] = "absent"]
    /\ UNCHANGED <<version, member, copy, pin>>

Next ==
    \/ RegisterBuiltin \/ RegisterLoaded \/ Ready \/ Retire \/ Gone
    \/ \E n \in Nodes : Upgrade(n) \/ Join(n) \/ Serve(n) \/ Remove(n) \/ FetchCopy(n) \/ DropCopy(n)
    \/ \E i \in Indexes : Unpin(i) \/ \E m \in Models : Pin(i, m)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ version \in [Nodes -> {"old", "new"}]
    /\ member \in [Nodes -> {"out", "joining", "in"}]
    /\ copy \in [Nodes -> SUBSET {Loaded}]
    /\ state \in [Models -> {"absent", "REGISTERING", "READY", "RETIRING"}]
    /\ pin \in [Indexes -> Models \cup {None}]

\* No node of the cluster lacks the executor of a model of the catalog, or a built-in model of it.
MembersRunTheCatalog ==
    \A n \in Members : \A m \in Listed : Runs(n, m) /\ (m = Builtin => Has(n, m))

\* No serving node lacks the model an index names, or the executor that runs it.
NoIndexOnMissingModel ==
    \A i \in Indexes : pin[i] # None =>
        \A n \in Nodes : member[n] = "in" => Has(n, pin[i]) /\ Runs(n, pin[i])

\* A pinned model is READY: it neither retires nor leaves.
PinnedStays == \A i \in Indexes : pin[i] # None => state[pin[i]] = "READY"

\* No model goes READY unless every node announces its executor and its copy.
ReadyOnlyWithEveryNode ==
    [][\A m \in Models :
         (state[m] # "READY" /\ state'[m] = "READY") =>
             \A n \in Members : Runs(n, m) /\ Has(n, m)]_vars

\* No pinned model leaves the catalog.
PinnedNeverLeaves ==
    [][\A i \in Indexes : pin[i] # None => state'[pin[i]] # "absent"]_vars
================================================================================
