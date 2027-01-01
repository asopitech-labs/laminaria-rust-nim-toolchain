---- MODULE IncrementalTypedGraph ----
EXTENDS Naturals, FiniteSets

CONSTANT Fault

Inputs == {"body", "spelling", "signature", "name", "glob", "impl"}
Nodes == {"leaf", "caller", "independent", "lookup", "globLookup", "dispatch"}
Read(n) == CASE n = "leaf" -> {"body", "spelling", "signature"}
             [] n = "lookup" -> {"name"}
             [] n = "globLookup" -> {"name", "glob"}
             [] n = "dispatch" -> {"impl"}
             [] OTHER -> {}
Recorded(n) == Read(n) \ {Fault}
Own(n, i) == CASE n = "leaf" -> <<i["body"], i["signature"]>>
               [] n = "caller" -> i["signature"]
               [] n = "lookup" -> i["name"]
               [] n = "globLookup" -> i["name"] /\ i["glob"]
               [] n = "dispatch" -> i["impl"]
               [] OTHER -> FALSE
Surface(n, i) == IF n = "leaf" THEN i["signature"] ELSE Own(n, i)
Users(n) == IF n = "leaf" THEN {"caller"} ELSE {}
Original == [k \in Inputs |-> FALSE]

VARIABLES input, cached, pending, ran
vars == <<input, cached, pending, ran>>

Init ==
    /\ input \in [Inputs -> BOOLEAN]
    /\ cached = [n \in Nodes |-> Own(n, Original)]
    /\ pending = {n \in Nodes : \E k \in Recorded(n) : input[k] # Original[k]}
                  \cup (IF Fault = "eager" THEN Nodes ELSE {})
    /\ ran = {}

Recheck(n) ==
    /\ n \in pending
    /\ cached' = [cached EXCEPT ![n] = Own(n, input)]
    /\ pending' = (pending \ {n}) \cup
          (IF Surface(n, Original) # Surface(n, input) \/ Fault = "no-cutoff"
           THEN Users(n) ELSE {})
    /\ ran' = ran \cup {n}
    /\ UNCHANGED input

Next == \E n \in Nodes : Recheck(n)
Spec == Init /\ [][Next]_vars

Sound == pending = {} => cached = [n \in Nodes |-> Own(n, input)]
Minimal ==
    \A n \in ran :
        (\E k \in Read(n) : input[k] # Original[k])
        \/ (n = "caller" /\ Surface("leaf", Original) # Surface("leaf", input))
NegativeReads ==
    \A n \in {"lookup", "globLookup", "dispatch"} :
        (\E k \in Read(n) : input[k] # Original[k]) => n \in pending \cup ran

====
