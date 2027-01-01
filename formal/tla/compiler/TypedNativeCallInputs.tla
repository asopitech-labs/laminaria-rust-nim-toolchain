---- MODULE TypedNativeCallInputs ----
EXTENDS FiniteSets

CONSTANT Fault

Readers == {"first", "second"}
Arguments == [value : {0, 1}, literal : BOOLEAN]
Calls == [Readers -> Arguments]

VARIABLES before, after, beforeABI, afterABI, read, exported, stage, work, selected
vars == <<before, after, beforeABI, afterABI, read, exported, stage, work, selected>>

NoArgumentWork(calls) == \A site \in Readers : calls[site].literal

Projection(calls) ==
    IF exported \/ ~NoArgumentWork(calls) THEN "keep"
    ELSE IF ~read THEN "discard"
    ELSE IF calls["first"].value = calls["second"].value THEN "constant"
    ELSE "keep"

Chosen(calls) ==
    IF Fault = "firstReader" /\ read /\ ~exported /\ NoArgumentWork(calls)
    THEN "constant"
    ELSE IF Fault = "ignoreEffect" /\ ~read /\ ~exported THEN "discard"
    ELSE IF Fault = "omitExport" /\ exported /\ NoArgumentWork(calls) THEN "discard"
    ELSE Projection(calls)

Input(calls, abi, mode, site) ==
    [abi |-> IF mode = "keep" THEN abi ELSE "none",
     argument |-> IF mode = "keep" THEN calls[site] ELSE "none"]

Observe(calls, mode, site) ==
    [effect |-> IF mode = "keep" THEN ~calls[site].literal ELSE FALSE,
     result |-> IF ~read THEN "none"
                ELSE IF mode = "constant" THEN calls["first"].value
                ELSE IF mode = "keep" THEN calls[site].value ELSE "none"]

ChangedReaders ==
    {site \in Readers : Input(before, beforeABI, Projection(before), site)
                    # Input(after, afterABI, Projection(after), site)}

Init ==
    /\ before \in Calls /\ after \in Calls
    /\ beforeABI \in {"i32", "i64"} /\ afterABI \in {"i32", "i64"}
    /\ read \in BOOLEAN /\ exported \in BOOLEAN
    /\ stage = "old" /\ work = {} /\ selected = Projection(before)

Publish ==
    /\ stage = "old" /\ stage' = "new"
    /\ selected' = Chosen(after)
    /\ work' = {site \in Readers :
          Input(before, beforeABI, Chosen(before), site) # Input(after, afterABI, selected', site)
          \/ (Fault = "typedABI" /\ beforeABI # afterABI)}
    /\ UNCHANGED <<before, after, beforeABI, afterABI, read, exported>>

Spec == Init /\ [][Publish]_vars

Preserved == stage = "new" =>
    /\ exported => selected = "keep"
    /\ \A site \in Readers : Observe(after, selected, site) = Observe(after, "keep", site)

ExactWork == stage = "new" => work = ChangedReaders
====
