---- MODULE TypedNativeDemand ----
EXTENDS FiniteSets

CONSTANT Fault

Callers == {"bin", "test"}
Artifacts == Callers \cup {"archive"}
Behaviors == {"pure", "writes", "loops", "opaque"}

VARIABLES before, after, requests, readsValue, stage, proof, linked, generated
vars == <<before, after, requests, readsValue, stage, proof, linked, generated>>

Summary(behavior) ==
    [ known |-> behavior # "opaque",
      noEffects |-> behavior \in {"pure", "loops"},
      returns |-> behavior \in {"pure", "writes"} ]

CanDiscard(info) == info.known /\ info.noEffects /\ info.returns

References(info) ==
    (requests \cap readsValue)
    \cup {r \in requests \cap Callers : ~CanDiscard(info)}

Required ==
    {r \in requests \cap Callers : r \in readsValue \/ after # "pure"}
    \cup (requests \cap {"archive"})

Init ==
    /\ before \in Behaviors
    /\ after \in Behaviors
    /\ requests \in SUBSET Artifacts \ {{}}
    /\ readsValue \in SUBSET Callers
    /\ stage = "old"
    /\ proof = Summary(before)
    /\ linked = {}
    /\ generated = 0

Validate ==
    /\ stage = "old"
    /\ stage' = "checked"
    /\ proof' = IF Fault = "stale" THEN proof
                ELSE IF Fault = "ignoreDivergence" /\ after = "loops"
                     THEN [Summary(after) EXCEPT !.returns = TRUE]
                     ELSE Summary(after)
    /\ UNCHANGED <<before, after, requests, readsValue, linked, generated>>

Publish ==
    /\ stage = "checked"
    /\ stage' = "published"
    /\ linked' = IF Fault = "excessLink" THEN requests
                 ELSE References(proof) \cup
                      (IF Fault = "omitArchive" THEN {} ELSE requests \cap {"archive"})
    /\ generated' = IF linked' = {} THEN IF Fault = "eager" THEN 1 ELSE 0
                    ELSE IF Fault = "repeat" THEN Cardinality(linked') ELSE 1
    /\ UNCHANGED <<before, after, requests, readsValue, proof>>

Spec == Init /\ [][Validate \/ Publish]_vars

SoundLink == stage = "published" => Required \subseteq linked
MinimalLink == stage = "published" => linked \subseteq Required
SingleProducer ==
    stage = "published" => generated = IF Required = {} THEN 0 ELSE 1
====
