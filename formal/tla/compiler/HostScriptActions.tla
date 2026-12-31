---- MODULE HostScriptActions ----
EXTENDS Naturals, FiniteSets

CONSTANTS Fault, NoRoot
Scripts == {"consumer", "other"}
Bits == 0..1
None == "none"
VARIABLES inputs, pending, actions, trees, roots, published, warmed
vars == <<inputs, pending, actions, trees, roots, published, warmed>>

Input == [source : Bits, watched : Bits, reply : Bits, metadata : Bits]
GetKey(script, input) ==
    <<script, input.source, input.watched, IF Fault = "omit-reply" THEN 0 ELSE input.reply,
      IF script # "consumer" \/ Fault = "omit-metadata" THEN 0 ELSE input.metadata>>
Effect(script, input) ==
    IF script = "consumer" THEN <<input.watched, input.reply, input.metadata>> ELSE <<input.watched, 0, 0>>
Work(script) ==
    [script |-> script, input |-> inputs,
     key |-> GetKey(script, inputs), effect |-> Effect(script, inputs)]
Live == {roots[s] : s \in Scripts} \ {NoRoot}

Init ==
    /\ inputs = [source |-> 0, watched |-> 0, reply |-> 0, metadata |-> 0]
    /\ pending = {}
    /\ actions = {}
    /\ trees = {}
    /\ roots = [s \in Scripts |-> NoRoot]
    /\ published = roots
    /\ warmed = None

Change(next) ==
    /\ inputs = [source |-> 0, watched |-> 0, reply |-> 0, metadata |-> 0]
    /\ next.source + next.watched + next.reply + next.metadata = 1
    /\ inputs' = next
    /\ warmed' = None
    /\ UNCHANGED <<pending, actions, trees, roots, published>>

Start(script) ==
    LET work == Work(script) IN
    /\ pending = {}
    /\ ~\E a \in actions : a.key = work.key
    /\ pending' = {work}
    /\ UNCHANGED <<inputs, actions, trees, roots, published, warmed>>

Fail(job) ==
    /\ pending' = pending \ {job}
    /\ UNCHANGED <<inputs, actions, trees, roots, published, warmed>>

Publish(job) ==
    /\ job.input = inputs
    /\ pending' = pending \ {job}
    /\ actions' = actions \cup {job}
    /\ trees' = trees \cup {job.effect}
    /\ roots' = [roots EXCEPT ![job.script] = job]
    /\ published' = [published EXCEPT ![job.script] = job.effect]
    /\ warmed' = None
    /\ UNCHANGED inputs

Reuse(action) ==
    /\ pending = {}
    /\ action.key = GetKey(action.script, inputs)
    /\ action.effect \in trees
    /\ roots' = [roots EXCEPT ![action.script] = action]
    /\ published' = [published EXCEPT ![action.script] = action.effect]
    /\ warmed' = action.script
    /\ UNCHANGED <<inputs, pending, actions, trees>>

Collect ==
    /\ pending = {}
    /\ actions' = Live
    /\ trees' = IF Fault = "collect-live" THEN {} ELSE {a.effect : a \in Live}
    /\ UNCHANGED <<inputs, pending, roots, published, warmed>>

Next ==
    \/ \E next \in Input : Change(next)
    \/ \E script \in Scripts : Start(script)
    \/ \E job \in pending : Fail(job) \/ Publish(job)
    \/ \E action \in actions : Reuse(action)
    \/ Collect

Spec == Init /\ [][Next]_vars

RootsReachable == Live \subseteq actions /\ {a.effect : a \in Live} \subseteq trees
PublishedEffects == \A script \in Scripts :
    roots[script] # NoRoot => published[script] = Effect(script, roots[script].input)
CurrentCacheHit == warmed # None => published[warmed] = Effect(warmed, inputs)

====
