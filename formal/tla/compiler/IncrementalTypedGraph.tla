---- MODULE IncrementalTypedGraph ----
EXTENDS Naturals, FiniteSets

CONSTANT Fault

Inputs == {"body", "spelling", "signature", "name", "glob", "impl",
           "override", "defaultBody", "overrideBody", "raw", "header"}
Nodes == {"leaf", "caller", "independent", "lookup", "globLookup", "dispatch"}
Selection(i) == IF i["override"]
                THEN <<"override", "impl-crate", "concrete-impl">>
                ELSE <<"default", "trait-crate", "concrete-impl">>
MethodBody(i) == IF i["override"] THEN i["overrideBody"] ELSE i["defaultBody"]
Symbol(i) == IF Fault = "dispatch-symbol" THEN "method" ELSE Selection(i)
Read(n, i) == CASE n = "leaf" -> {"body", "spelling", "signature", "header"}
             [] n = "lookup" -> {"name"}
             [] n = "globLookup" -> {"name", "glob"}
             [] n = "dispatch" -> {"impl", "override"}
                \cup (IF i["override"] THEN {"overrideBody"} ELSE {"defaultBody"})
             [] OTHER -> {}
Recorded(n, i) == (Read(n, i) \ {Fault})
                  \ (IF Fault = "raw-header" /\ i["raw"] THEN {"header"} ELSE {})
Own(n, i) == CASE n = "leaf" -> <<i["body"], i["signature"], i["header"]>>
               [] n = "caller" -> i["signature"]
               [] n = "lookup" -> i["name"]
               [] n = "globLookup" -> i["name"] /\ i["glob"]
               [] n = "dispatch" -> <<i["impl"], Selection(i), MethodBody(i)>>
               [] OTHER -> FALSE
Surface(n, i) == IF n = "leaf" THEN i["signature"] ELSE Own(n, i)
Users(n) == IF n = "leaf" THEN {"caller"} ELSE {}
Original(i) == [k \in Inputs |-> k = "raw" /\ i["raw"]]
Changed(i, read) == \E k \in read : i[k] # Original(i)[k]
Replayed(n, i) ==
    IF n = "dispatch" /\ Selection(i) # Selection(Original(i))
       /\ Symbol(i) = Symbol(Original(i))
    THEN <<i["impl"], Selection(i), MethodBody(Original(i))>>
    ELSE Own(n, i)

VARIABLES input, cached, pending, ran
vars == <<input, cached, pending, ran>>

Init ==
    /\ input \in [Inputs -> BOOLEAN]
    /\ cached = [n \in Nodes |-> Own(n, Original(input))]
    /\ pending = {n \in Nodes : Changed(input, Recorded(n, Original(input)))}
                  \cup (IF Fault = "eager" THEN Nodes ELSE {})
    /\ ran = {}

Recheck(n) ==
    /\ n \in pending
    /\ cached' = [cached EXCEPT ![n] = Replayed(n, input)]
    /\ pending' = (pending \ {n}) \cup
          (IF Surface(n, Original(input)) # Surface(n, input) \/ Fault = "no-cutoff"
           THEN Users(n) ELSE {})
    /\ ran' = ran \cup {n}
    /\ UNCHANGED input

Next == \E n \in Nodes : Recheck(n)
Spec == Init /\ [][Next]_vars

Sound == pending = {} => cached = [n \in Nodes |-> Own(n, input)]
Minimal ==
    \A n \in ran :
        Changed(input, Read(n, Original(input)))
        \/ (n = "caller" /\ Surface("leaf", Original(input)) # Surface("leaf", input))
NegativeReads ==
    \A n \in {"lookup", "globLookup", "dispatch"} :
        Changed(input, Read(n, Original(input))) => n \in pending \cup ran

====
