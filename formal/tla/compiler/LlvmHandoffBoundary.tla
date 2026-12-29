---- MODULE LlvmHandoffBoundary ----
EXTENDS Integers, FiniteSets

(*
 * Formal TLA+ model of LAMINARIA's #71/#74/#83 LLVM Handoff Boundary.
 *
 * Models:
 *  - Parallel launch of A0 (BuildStrategyContext), A1 (Rust), N1 (Nim), F1 (foreign-native)
 *  - A0 gating ONLY A9 (not A1 or N1, per #83)
 *  - A6 SemanticFact split into interface version (ifaceVer) vs non-inlined body version (bodyVer)
 *  - A7 global InstantiationKey single ownership across crates (no per-crate Cgu duplication)
 *  - A9 1:1 LoweredModule preparation
 *  - A10 LLVM codegen writing content-addressed NativeObjects into a single CAS
 *  - A11 idempotent LinkSymbol registration across Rust + Nim + foreign-native
 *  - A12 sole convergence point (LinkedArtifact)
 *  - Incremental edits: BodyOnly (non-inlined body) vs Interface (public sig / #[inline] / generic)
 *  - Pull-driven CAS eviction of non-live (superseded) artifacts
 *)

Crates == {"core", "sql", "cli"}

Deps(c) ==
    CASE c = "core" -> {}
      [] c = "sql"  -> {"core"}
      [] c = "cli"  -> {"core", "sql"}

Keys == {"k_core_body", "k_shared", "k_sql", "k_cli"}

Owner(k) ==
    CASE k = "k_core_body" -> "core"
      [] k = "k_shared"    -> "core"
      [] k = "k_sql"       -> "sql"
      [] k = "k_cli"       -> "cli"

ExtChains == {"nim", "foreign"}

CONSTANT MaxEdits

VARIABLES
    a0Done,
    a1Done,
    n1Done,
    f1Done,
    ifaceVer,
    bodyVer,
    a6IfaceSeen,
    a6OwnIface,
    a6OwnBody,
    a6Ready,
    a7Owner,
    a9Prepared,
    cas,
    a10ExecCount,
    a11RustSyms,
    a11ExtReady,
    a12Linked,
    editCount,
    lastEdit,
    downstreamA6DuringBodyEdit,
    downstreamA10DuringBodyEdit

vars == <<
    a0Done, a1Done, n1Done, f1Done,
    ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
    a7Owner, a9Prepared, cas, a10ExecCount,
    a11RustSyms, a11ExtReady, a12Linked,
    editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit
>>

EffectiveIfaceVer(k) ==
    CASE k = "k_core_body" -> ifaceVer["core"]
      [] k = "k_shared"    -> ifaceVer["core"]
      [] k = "k_sql"       -> IF ifaceVer["sql"] >= ifaceVer["core"] THEN ifaceVer["sql"] ELSE ifaceVer["core"]
      [] k = "k_cli"       -> IF ifaceVer["cli"] >= ifaceVer["core"] THEN ifaceVer["cli"] ELSE ifaceVer["core"]

EffectiveBodyVer(k) ==
    CASE k = "k_core_body" -> bodyVer["core"]
      [] k = "k_shared"    -> ifaceVer["core"]
      [] k = "k_sql"       -> bodyVer["sql"]
      [] k = "k_cli"       -> bodyVer["cli"]

LiveCasEntries ==
    { <<k, EffectiveIfaceVer(k), EffectiveBodyVer(k)>> : k \in Keys }

Init ==
    /\ a0Done = FALSE
    /\ a1Done = FALSE
    /\ n1Done = FALSE
    /\ f1Done = FALSE
    /\ ifaceVer = [c \in Crates |-> 0]
    /\ bodyVer  = [c \in Crates |-> 0]
    /\ a6IfaceSeen = [c \in Crates |-> [d \in Crates |-> 0]]
    /\ a6OwnIface  = [c \in Crates |-> 0]
    /\ a6OwnBody   = [c \in Crates |-> 0]
    /\ a6Ready     = [c \in Crates |-> FALSE]
    /\ a7Owner     = [k \in Keys |-> "none"]
    /\ a9Prepared  = [k \in Keys |-> FALSE]
    /\ cas         = {}
    /\ a10ExecCount = [t \in Keys \X (0..MaxEdits) \X (0..MaxEdits) |-> 0]
    /\ a11RustSyms  = [k \in Keys |-> <<-1, -1>>]
    /\ a11ExtReady  = [e \in ExtChains |-> FALSE]
    /\ a12Linked    = FALSE
    /\ editCount    = 0
    /\ lastEdit     = "none"
    /\ downstreamA6DuringBodyEdit  = FALSE
    /\ downstreamA10DuringBodyEdit = FALSE

RunA0 ==
    /\ ~a0Done
    /\ a0Done' = TRUE
    /\ UNCHANGED <<a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunA1 ==
    /\ ~a1Done
    /\ a1Done' = TRUE
    /\ UNCHANGED <<a0Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunN1 ==
    /\ ~n1Done
    /\ n1Done' = TRUE
    /\ UNCHANGED <<a0Done, a1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunF1 ==
    /\ ~f1Done
    /\ f1Done' = TRUE
    /\ UNCHANGED <<a0Done, a1Done, n1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunExtToA11(e) ==
    /\ IF e = "nim" THEN n1Done ELSE f1Done
    /\ ~a11ExtReady[e]
    /\ a11ExtReady' = [a11ExtReady EXCEPT ![e] = TRUE]
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunA6(c) ==
    /\ a1Done
    /\ ~a6Ready[c]
    /\ \A d \in Deps(c) : a6Ready[d]
    /\ a6Ready'     = [a6Ready EXCEPT ![c] = TRUE]
    /\ a6OwnIface'  = [a6OwnIface EXCEPT ![c] = ifaceVer[c]]
    /\ a6OwnBody'   = [a6OwnBody EXCEPT ![c] = bodyVer[c]]
    /\ a6IfaceSeen' = [a6IfaceSeen EXCEPT ![c] = [d \in Crates |-> IF d \in Deps(c) THEN ifaceVer[d] ELSE 0]]
    /\ downstreamA6DuringBodyEdit' =
         IF lastEdit = "body_only_core" /\ c \in {"sql", "cli"} THEN TRUE ELSE downstreamA6DuringBodyEdit
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA10DuringBodyEdit>>

RunA7(k) ==
    /\ a6Ready[Owner(k)]
    /\ a7Owner[k] = "none"
    /\ a7Owner' = [a7Owner EXCEPT ![k] = Owner(k)]
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunA9(k) ==
    /\ a0Done
    /\ a7Owner[k] # "none"
    /\ a6Ready[Owner(k)]
    /\ ~a9Prepared[k]
    /\ a9Prepared' = [a9Prepared EXCEPT ![k] = TRUE]
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, cas, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunA10(k) ==
    LET entry == <<k, EffectiveIfaceVer(k), EffectiveBodyVer(k)>> IN
    /\ a9Prepared[k]
    /\ entry \notin cas
    /\ cas' = cas \cup {entry}
    /\ a10ExecCount' = [a10ExecCount EXCEPT ![entry] = @ + 1]
    /\ downstreamA10DuringBodyEdit' =
         IF lastEdit = "body_only_core" /\ Owner(k) \in {"sql", "cli"} THEN TRUE ELSE downstreamA10DuringBodyEdit
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit>>

RunA11(k) ==
    LET ver == <<EffectiveIfaceVer(k), EffectiveBodyVer(k)>>
        entry == <<k, EffectiveIfaceVer(k), EffectiveBodyVer(k)>> IN
    /\ entry \in cas
    /\ a11RustSyms[k] # ver
    /\ a11RustSyms' = [a11RustSyms EXCEPT ![k] = ver]
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

RunA12 ==
    /\ ~a12Linked
    /\ \A e \in ExtChains : a11ExtReady[e]
    /\ \A k \in Keys : a11RustSyms[k] = <<EffectiveIfaceVer(k), EffectiveBodyVer(k)>>
    /\ \A k \in Keys : <<k, EffectiveIfaceVer(k), EffectiveBodyVer(k)>> \in cas
    /\ a12Linked' = TRUE
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, cas, a10ExecCount, a11RustSyms, a11ExtReady,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

EvictStaleCas(entry) ==
    /\ entry \in cas
    /\ entry \notin LiveCasEntries
    /\ cas' = cas \ {entry}
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody, a6Ready,
                   a7Owner, a9Prepared, a10ExecCount, a11RustSyms, a11ExtReady, a12Linked,
                   editCount, lastEdit, downstreamA6DuringBodyEdit, downstreamA10DuringBodyEdit>>

EditBodyOnlyCore ==
    /\ a12Linked
    /\ editCount < MaxEdits
    /\ editCount' = editCount + 1
    /\ bodyVer'   = [bodyVer EXCEPT !["core"] = @ + 1]
    /\ a6Ready'   = [a6Ready EXCEPT !["core"] = FALSE]
    /\ a9Prepared' = [a9Prepared EXCEPT !["k_core_body"] = FALSE]
    /\ a11RustSyms' = [a11RustSyms EXCEPT !["k_core_body"] = <<-1, -1>>]
    /\ a12Linked' = FALSE
    /\ lastEdit'  = "body_only_core"
    /\ downstreamA6DuringBodyEdit'  = FALSE
    /\ downstreamA10DuringBodyEdit' = FALSE
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, ifaceVer, a6IfaceSeen, a6OwnIface, a6OwnBody,
                   a7Owner, cas, a10ExecCount, a11ExtReady>>

EditInterfaceCore ==
    /\ a12Linked
    /\ editCount < MaxEdits
    /\ editCount' = editCount + 1
    /\ ifaceVer'  = [ifaceVer EXCEPT !["core"] = @ + 1]
    /\ a6Ready'   = [c \in Crates |-> FALSE]
    /\ a9Prepared' = [k \in Keys |-> FALSE]
    /\ a11RustSyms' = [k \in Keys |-> <<-1, -1>>]
    /\ a12Linked' = FALSE
    /\ lastEdit'  = "iface_core"
    /\ downstreamA6DuringBodyEdit'  = FALSE
    /\ downstreamA10DuringBodyEdit' = FALSE
    /\ UNCHANGED <<a0Done, a1Done, n1Done, f1Done, bodyVer, a6IfaceSeen, a6OwnIface, a6OwnBody,
                   a7Owner, cas, a10ExecCount, a11ExtReady>>

Done ==
    /\ a12Linked
    /\ editCount = MaxEdits
    /\ cas = LiveCasEntries
    /\ UNCHANGED vars

Next ==
    \/ RunA0
    \/ RunA1
    \/ RunN1
    \/ RunF1
    \/ \E e \in ExtChains : RunExtToA11(e)
    \/ \E c \in Crates : RunA6(c)
    \/ \E k \in Keys : RunA7(k)
    \/ \E k \in Keys : RunA9(k)
    \/ \E k \in Keys : RunA10(k)
    \/ \E k \in Keys : RunA11(k)
    \/ RunA12
    \/ \E entry \in cas : EvictStaleCas(entry)
    \/ EditBodyOnlyCore
    \/ EditInterfaceCore
    \/ Done

Spec == Init /\ [][Next]_vars

(* ==================== INVARIANTS ==================== *)

InvSingleOwnerAndAtMostOnceLlvm ==
    /\ \A k \in Keys : a7Owner[k] \in {"none", Owner(k)}
    /\ \A t \in DOMAIN a10ExecCount : a10ExecCount[t] <= 1

InvA0GatesA9 ==
    (\E k \in Keys : a9Prepared[k]) => a0Done

InvBodyOnlySkipsDownstream ==
    ~downstreamA6DuringBodyEdit /\ ~downstreamA10DuringBodyEdit

InvIncrementalSoundness ==
    a12Linked =>
        /\ \A c \in Crates :
             /\ a6Ready[c]
             /\ a6OwnIface[c] = ifaceVer[c]
             /\ a6OwnBody[c]  = bodyVer[c]
             /\ \A d \in Deps(c) : a6IfaceSeen[c][d] = ifaceVer[d]
        /\ \A k \in Keys : a11RustSyms[k] = <<EffectiveIfaceVer(k), EffectiveBodyVer(k)>>

InvSingleConvergenceAtA12 ==
    a12Linked =>
        /\ \A e \in ExtChains : a11ExtReady[e]
        /\ \A k \in Keys : a11RustSyms[k] # <<-1, -1>>

InvCasEvictionSafety ==
    /\ a12Linked => LiveCasEntries \subseteq cas
    /\ \A entry \in LiveCasEntries :
         a10ExecCount[entry] >= 1 => entry \in cas
    /\ \A k \in Keys :
         a11RustSyms[k] = <<EffectiveIfaceVer(k), EffectiveBodyVer(k)>> =>
           <<k, EffectiveIfaceVer(k), EffectiveBodyVer(k)>> \in cas

====
