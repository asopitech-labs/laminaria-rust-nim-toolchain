---- MODULE TypedFrontendBoundary ----
EXTENDS Naturals, FiniteSets

CONSTANT Fault

Consumers == {"sql", "cli"}
Only(s) == CHOOSE f \in s : TRUE
SnapshotMode == Fault \in {"snapshot", "omit-snapshot-check"}

VARIABLES inputs, body, epoch, pending, published, cached, instances
state == <<inputs, body, epoch, pending, published, cached, instances>>
SameSnapshot(p) == ~SnapshotMode \/ p.body = body

\* The empty inherent-method scope is also a dependency of a trait dispatch.
Choice(i) == IF i.inherent THEN "inherent::read"
             ELSE IF i.generated THEN "generated-impl::read" ELSE "trait-impl::read"
Arguments(i) == IF i.feature THEN <<"u64", 8>> ELSE <<"u32", 4>>
OwnedKey(i) == <<Choice(i), Arguments(i), i.feature>>
ReadSet(i) == <<i.inherent, i.generated, i.feature>>
ActionKey(i) == IF Fault = "omit-negative-read"
               THEN <<i.generated, i.feature>> ELSE ReadSet(i)

Init ==
    /\ inputs = [inherent |-> FALSE, generated |-> FALSE, feature |-> FALSE]
    /\ body = FALSE
    /\ epoch = 0
    /\ pending = [c \in Consumers |-> {}]
    /\ published = {}
    /\ cached = {}
    /\ instances = {}

Capture(c) ==
    /\ pending[c] = {}
    /\ pending' = [pending EXCEPT ![c] = {
           [reads |-> ActionKey(inputs), raw |-> <<epoch, Choice(inputs)>>,
            args |-> Arguments(inputs), feature |-> inputs.feature, body |-> body]}]
    /\ UNCHANGED <<inputs, body, epoch, published, cached, instances>>

Publish(c) ==
    LET p == Only(pending[c])
        declaration == IF Fault = "publish-ra-id"
                       THEN IF p.raw[1] = 0 THEN "ra0" ELSE "ra1"
                       ELSE p.raw[2]
        fact == [reads |-> p.reads, key |-> <<declaration, p.args, p.feature>>,
                 body |-> p.body]
    IN
    /\ pending[c] # {}
    /\ p.reads = ActionKey(inputs) \/ Fault = "publish-stale"
    /\ SameSnapshot(p) \/ Fault = "omit-snapshot-check"
    /\ pending' = [pending EXCEPT ![c] = {}]
    /\ published' = {fact}
    /\ cached' = {fact}
    /\ UNCHANGED <<inputs, body, epoch, instances>>

Drop(c) ==
    /\ pending[c] # {}
    /\ pending' = [pending EXCEPT ![c] = {}]
    /\ UNCHANGED <<inputs, body, epoch, published, cached, instances>>

Replay ==
    /\ published = {}
    /\ cached # {}
    /\ Only(cached).reads = ActionKey(inputs)
    /\ SameSnapshot(Only(cached))
    /\ published' = cached
    /\ UNCHANGED <<inputs, body, epoch, pending, cached, instances>>

BeginBuild ==
    /\ published # {}
    /\ published' = {}
    /\ instances' = {}
    /\ UNCHANGED <<inputs, body, epoch, pending, cached>>

Edit(field) ==
    /\ ~inputs[field]
    /\ inputs' = [inputs EXCEPT ![field] = TRUE]
    /\ IF ActionKey(inputs') = ActionKey(inputs)
       THEN UNCHANGED <<published, instances>>
       ELSE /\ published' = {} /\ instances' = {}
    /\ UNCHANGED <<body, epoch, pending, cached>>

PrivateEdit ==
    /\ ~body
    /\ body' = TRUE
    /\ IF SnapshotMode
       THEN /\ published' = {} /\ instances' = {}
       ELSE UNCHANGED <<published, instances>>
    /\ UNCHANGED <<inputs, epoch, pending, cached>>

Recreate ==
    /\ epoch = 0
    /\ epoch' = 1
    /\ UNCHANGED <<inputs, body, pending, published, cached, instances>>

Admit(c) ==
    /\ published # {}
    /\ instances' = instances \cup {
           [key |-> Only(published).key,
            owner |-> IF Fault = "owner-per-caller" THEN c ELSE "A7"]}
    /\ UNCHANGED <<inputs, body, epoch, pending, published, cached>>

Next ==
    \/ \E c \in Consumers : Capture(c) \/ Publish(c) \/ Drop(c) \/ Admit(c)
    \/ \E field \in {"inherent", "generated", "feature"} : Edit(field)
    \/ PrivateEdit \/ BeginBuild \/ Replay \/ Recreate

Spec == Init /\ [][Next]_state

CurrentOwnedFact ==
    \A f \in published :
        /\ f.reads = ActionKey(inputs)
        /\ f.key = OwnedKey(inputs)
        /\ SameSnapshot(f)

CanonicalCache ==
    \A f \in cached : f.key[1] \in
        {"inherent::read", "generated-impl::read", "trait-impl::read"}

OneA7Producer ==
    /\ Cardinality(instances) <= 1
    /\ \A i \in instances : i.key = OwnedKey(inputs)

====
