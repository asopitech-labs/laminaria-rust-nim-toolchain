---- MODULE TypedNameReplay ----
EXTENDS FiniteSets

CONSTANT Fault
Edits == {"none", "literal", "signature", "impl", "other"}
Phases == {"root", "names", "body"}
Needed(e) == CASE e = "literal" \/ e = "none" -> {}
                  [] e = "signature" -> {"body"}
                  [] e = "impl" -> {"names", "body"}
                  [] OTHER -> Phases
Fresh(e) == << IF e = "other" THEN 2 ELSE 1,
                IF e = "literal" THEN 18 ELSE 17,
                IF e = "signature" THEN "newAbi" ELSE "oldAbi",
                IF e = "impl" THEN "newCandidate" ELSE "oldCandidate" >>

VARIABLES edit, done, db, requested, result
vars == <<edit, done, db, requested, result>>
Init ==
    /\ edit \in Edits /\ done = FALSE /\ db = FALSE /\ requested = {}
    /\ result = Fresh("none")
Step ==
    LET replay == IF Fault = "staleImpl" /\ edit = "impl" THEN {}
                  ELSE IF Fault = "eagerRoot" /\ edit = "signature"
                       THEN Needed(edit) \cup {"root"}
                  ELSE Needed(edit)
    IN /\ ~done /\ done' = TRUE
       /\ db' = (replay # {})
       /\ requested' = replay
       /\ result' = IF (Fault = "staleLiteral" /\ edit = "literal")
                       \/ (Fault = "staleImpl" /\ edit = "impl")
                    THEN result ELSE Fresh(edit)
       /\ UNCHANGED edit
Spec == Init /\ [][Step]_vars
Sound == done => result = Fresh(edit)
NoExtraQueries == done => requested \subseteq Needed(edit)
DatabaseOnDemand == done => db = (Needed(edit) # {})
====
