---- MODULE TypedLookupWitness ----
EXTENDS FiniteSets

CONSTANT Fault

Inputs == {"privateAddition", "publicAddition", "directAbi", "secondGlob"}
Requests == {"explicit", "crateSurface", "globCall"}
Original == [i \in Inputs |-> FALSE]

Read(r) == CASE r = "explicit" -> {"directAbi"}
             [] r = "crateSurface" -> {"directAbi", "publicAddition"}
             [] OTHER -> {"secondGlob"}

Observed(r) == Read(r) \ {Fault}

Abi(i) == IF i["directAbi"] THEN "newAbi" ELSE "oldAbi"

Fresh(r, i) == CASE r = "explicit" -> Abi(i)
                 [] r = "crateSurface" ->
                     {Abi(i)} \cup (IF i["publicAddition"] THEN {"extraExport"} ELSE {})
                 [] OTHER -> IF i["secondGlob"] THEN "ambiguous" ELSE "oneProvider"

VARIABLES input, request, done, madeDb, answer
vars == <<input, request, done, madeDb, answer>>

Init ==
    /\ input \in [Inputs -> BOOLEAN]
    /\ request \in Requests
    /\ done = FALSE
    /\ madeDb = FALSE
    /\ answer = Fresh(request, Original)

Check ==
    LET needDb == (\E i \in Observed(request) : input[i] # Original[i])
                  \/ (Fault = "eager" /\ input # Original)
    IN /\ ~done
       /\ done' = TRUE
       /\ madeDb' = needDb
       /\ answer' = IF needDb THEN Fresh(request, input) ELSE answer
       /\ UNCHANGED <<input, request>>

Spec == Init /\ [][Check]_vars

Sound == done => answer = Fresh(request, input)
NoUnusedDatabase ==
    done /\ madeDb => \E i \in Read(request) : input[i] # Original[i]

====
