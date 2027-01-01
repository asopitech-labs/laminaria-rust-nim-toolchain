-------------------------- MODULE TypedNativeBindings --------------------------
EXTENDS FiniteSets

CONSTANT Fault

Terminals == {"left", "right", "other"}
Bodies == {"A", "B", "C"}
Objects == {"shared", "independent"}
Imports == [object \in Objects |->
    IF object = "shared" THEN {"left", "right"} ELSE {"other"}]
Views == {{"shared"}, {"independent"}, Objects}

VARIABLES before, after, view, phase
vars == <<before, after, view, phase>>

Init ==
    /\ before \in [Terminals -> Bodies]
    /\ after = before
    /\ view \in Views
    /\ phase = "before"

Edit ==
    /\ phase = "before"
    /\ \E name \in Terminals:
       \E body \in Bodies \ {before[name]}:
         after' = [before EXCEPT ![name] = body]
    /\ phase' = "after"
    /\ UNCHANGED <<before, view>>

Spec == Init /\ [][Edit]_vars

Clean(object, binding) == [name \in Imports[object] |-> binding[name]]

ProjectionKey(object, binding) ==
    IF Fault = "omit-import" THEN <<object>>
    ELSE IF Fault = "whole-closure" THEN <<object, binding>>
    ELSE <<object, Clean(object, binding)>>

Project(object, binding) ==
    IF Fault = "coalesce-slots" /\ object = "shared"
    THEN [name \in Imports[object] |-> binding["left"]]
    ELSE Clean(object, binding)

Replay(object) ==
    IF ProjectionKey(object, before) = ProjectionKey(object, after)
    THEN Project(object, before)
    ELSE Project(object, after)

MatchesClean == \A object \in view: Replay(object) = Clean(object, after)

ExactProjectionWork == \A object \in view:
    (ProjectionKey(object, before) # ProjectionKey(object, after)) <=>
        (Clean(object, before) # Clean(object, after))

=============================================================================
