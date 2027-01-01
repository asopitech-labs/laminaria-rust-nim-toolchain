---- MODULE TypedAotDemand ----
EXTENDS FiniteSets

CONSTANT Fault

Items == {"app", "shared", "spare"}
Artifacts == {"bin", "test", "archive"}
Profiles == {"baseline", "optimized"}

Members(r) == CASE r = "bin" -> {"app", "shared"}
                   [] r = "test" -> {"shared"}
                   [] OTHER -> {"spare"}
Wanted(rs) == UNION {Members(r) : r \in rs}

Original == [i \in Items |-> "old"]
Fresh(impl, body) == [i \in Items |->
    IF i = "shared" /\ impl THEN "newImpl"
    ELSE IF i = "spare" /\ body THEN "newBody"
    ELSE "old"]

VARIABLES demand, prior, profile, cold, implAdded, bodyEdited,
          done, retained, linked, llvm
vars == <<demand, prior, profile, cold, implAdded, bodyEdited,
          done, retained, linked, llvm>>

Input == Fresh(implAdded, bodyEdited)
Changed == {i \in Items : Input[i] # Original[i]}
CleanOmitted == {r \in Artifacts \ demand : Members(r) \cap Changed = {}}
Hit(i) == ~cold /\ Input[i] = Original[i] /\
          (profile = prior \/ Fault = "aliasProfiles")

Init ==
    /\ demand \in SUBSET Artifacts \ {{}}
    /\ prior \in Profiles
    /\ profile \in Profiles
    /\ cold \in BOOLEAN
    /\ implAdded \in BOOLEAN
    /\ bodyEdited \in BOOLEAN
    /\ done = FALSE
    /\ retained = {}
    /\ linked = [i \in Wanted(demand) |-> <<prior, Original[i]>>]
    /\ llvm = [i \in Items |-> 0]

Build ==
    /\ ~done
    /\ done' = TRUE
    /\ retained' = IF cold \/ Fault = "dropClean" THEN {}
                    ELSE IF Fault = "carryDirty" THEN Artifacts \ demand
                    ELSE CleanOmitted
    /\ linked' = [i \in Wanted(demand) |->
           IF Hit(i) THEN <<prior, Original[i]>> ELSE <<profile, Input[i]>>]
    /\ llvm' = [i \in Items |->
           IF i \in Wanted(demand) /\ ~Hit(i) THEN
               IF Fault = "repeat" THEN Cardinality({r \in demand : i \in Members(r)})
               ELSE 1
           ELSE IF Fault = "eager" /\ i \notin Wanted(demand) THEN 1 ELSE 0]
    /\ UNCHANGED <<demand, prior, profile, cold, implAdded, bodyEdited>>

Spec == Init /\ [][Build]_vars

SoundLink ==
    done => \A i \in Wanted(demand): linked[i] = <<profile, Input[i]>>
SoundRetention ==
    done => retained \subseteq CleanOmitted
KeepClean ==
    done /\ ~cold => CleanOmitted \subseteq retained
MinimalCompilation ==
    done => \A i \in Items:
        llvm[i] = IF i \in Wanted(demand) /\
                     (cold \/ profile # prior \/ i \in Changed) THEN 1 ELSE 0
====
