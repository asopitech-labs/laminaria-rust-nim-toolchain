---- MODULE TypedNativeProducers ----
EXTENDS FiniteSets

CONSTANT Fault

Leaves == {"a", "b"}
Bodies == [Leaves -> [effect : {"x", "y"}, value : {0, 1}, abi : {"i32", "i64"}]]

VARIABLES before, after, oldTarget, target, observed, exported, stage, work, linked
vars == <<before, after, oldTarget, target, observed, exported, stage, work, linked>>

Live(callee, reads) ==
    (exported /\ callee = "b") \/ (observed /\ callee = reads)

Project(bodies, reads, callee) ==
    LET body == bodies[callee]
        live == Live(callee, reads)
    IN [effect |-> body.effect,
        value |-> IF live THEN body.value ELSE 0,
        abi |-> IF live THEN body.abi ELSE "unit"]

Selected(bodies, reads, callee) ==
    IF (Fault = "omitImport" /\ callee = reads /\ ~exported)
        \/ (Fault = "omitExport" /\ callee = "b" /\ callee # reads)
    THEN [effect |-> bodies[callee].effect, value |-> 0, abi |-> "unit"]
    ELSE Project(bodies, reads, callee)

Key(body) ==
    [effect |-> IF Fault = "omitEffect" THEN "x" ELSE body.effect,
     value |-> body.value,
     abi |-> IF Fault = "omitABI" THEN "unit" ELSE body.abi]

Cold == {Project(after, target, callee) : callee \in Leaves}
Cached == {Project(before, oldTarget, callee) : callee \in Leaves}
Required == Cold \ Cached

Init ==
    /\ before \in Bodies
    /\ after \in Bodies
    /\ oldTarget \in Leaves
    /\ target \in Leaves
    /\ observed \in BOOLEAN
    /\ exported \in BOOLEAN
    /\ stage = "old"
    /\ work = {}
    /\ linked = [callee \in Leaves |-> Project(before, oldTarget, callee)]

Publish ==
    /\ stage = "old"
    /\ stage' = "published"
    /\ LET selected == [callee \in Leaves |-> Selected(after, target, callee)]
           desired == {selected[callee] : callee \in Leaves}
       IN /\ work' = IF Fault = "eager" THEN desired
                     ELSE {body \in desired : \A cached \in Cached : Key(body) # Key(cached)}
          /\ linked' = [callee \in Leaves |->
                    LET matches == {body \in Cached : Key(body) = Key(selected[callee])}
                    IN IF matches = {} THEN selected[callee]
                       ELSE CHOOSE body \in matches : TRUE]
    /\ UNCHANGED <<before, after, oldTarget, target, observed, exported>>

Spec == Init /\ [][Publish]_vars

MatchesCold == stage = "published" =>
    \A callee \in Leaves : linked[callee] = Project(after, target, callee)
ExactWork == stage = "published" => work = Required
====
