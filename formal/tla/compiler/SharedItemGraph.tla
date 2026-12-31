---- MODULE SharedItemGraph ----
EXTENDS Naturals, Sequences

Callers == {"left", "right"}
ItemOrder == <<"instance", "left", "right", "static">>
Items == {ItemOrder[i] : i \in 1..Len(ItemOrder)}
Inputs == {"interface", "body", "expansion", "static-value"}
NoInputsChanged == [name \in Inputs |-> 0]

VARIABLES facts, requests, pending, objects, registered, arrival, linked

vars == <<facts, requests, pending, objects, registered, arrival, linked>>

\* Clean-build oracle. Callers use the instance ABI. The instance also
\* reads its own body and derive expansion. The static owns its initializer.
\* The callers may also take the static address at a fixed type.
CleanBytes(item, snapshot) ==
    CASE item = "instance" ->
             <<item, snapshot["interface"], snapshot["body"], snapshot["expansion"]>>
      [] item \in Callers -> <<item, snapshot["interface"]>>
      [] OTHER -> <<item, snapshot["static-value"]>>

Reads(item) ==
    CASE item = "instance" -> <<"interface", "body", "expansion">>
      [] item \in Callers -> <<"interface">>
      [] OTHER -> <<"static-value">>

\* Tuples stand for the canonical action-key encodings in this finite model.
Address(item, snapshot) ==
    LET reads == Reads(item)
    IN <<item, [i \in 1..Len(reads) |-> snapshot[reads[i]]]>>

Work(item, requester) ==
    [item |-> item,
     address |-> Address(item, facts),
     owner |-> item,
     bytes |-> CleanBytes(item, facts)]

Init ==
    /\ facts = NoInputsChanged
    /\ requests = {}
    /\ pending = {}
    /\ objects = {}
    /\ registered = [item \in Items |-> <<>>]
    /\ arrival = <<>>
    /\ linked = <<>>

Request(caller) ==
    /\ caller \in Callers \ requests
    /\ requests' = requests \cup {caller}
    /\ UNCHANGED <<facts, pending, objects, registered, arrival, linked>>

Start(item, requester) ==
    LET work == Work(item, requester)
    IN /\ \A other \in pending \cup objects :
              other.address # work.address \/ other.owner # work.owner
       /\ pending' = pending \cup {work}
       /\ UNCHANGED <<facts, requests, objects, registered, arrival, linked>>

Finish(work) ==
    /\ pending' = pending \ {work}
    /\ objects' = objects \cup {work}
    /\ UNCHANGED <<facts, requests, registered, arrival, linked>>

Register(object) ==
    /\ object.address = Address(object.item, facts)
    /\ registered[object.item] = <<>>
    /\ registered' = [registered EXCEPT ![object.item] = object.bytes]
    /\ arrival' = Append(arrival, object.item)
    /\ UNCHANGED <<facts, requests, pending, objects, linked>>

Link ==
    /\ requests = Callers
    /\ \A item \in Items : registered[item] # <<>>
    /\ linked = <<>>
    /\ linked' = [i \in 1..Len(ItemOrder) |-> registered[ItemOrder[i]]]
    /\ UNCHANGED <<facts, requests, pending, objects, registered, arrival>>

\* One edit may race with any of the old jobs. Old results may complete
\* into CAS. Registration must still select the current address.
Edit(input) ==
    /\ facts = NoInputsChanged
    /\ facts' = [facts EXCEPT ![input] = 1]
    /\ registered' = [item \in Items |-> <<>>]
    /\ arrival' = <<>>
    /\ linked' = <<>>
    /\ UNCHANGED <<requests, pending, objects>>

Done ==
    /\ facts # NoInputsChanged
    /\ linked # <<>>
    /\ pending = {}
    /\ UNCHANGED vars

Next ==
    \/ \E caller \in Callers : Request(caller)
    \/ \E item \in Items \ {"instance"} : Start(item, item)
    \/ \E caller \in requests : Start("instance", caller)
    \/ \E work \in pending : Finish(work)
    \/ \E object \in objects : Register(object)
    \/ Link
    \/ \E input \in Inputs : Edit(input)
    \/ Done

Spec == Init /\ [][Next]_vars

UniqueWork ==
    \A a, b \in pending \cup objects : a.address = b.address => a = b

CurrentRegistration ==
    \A item \in Items :
        registered[item] # <<>> => registered[item] = CleanBytes(item, facts)

ReuseUnchangedItems ==
    \A item \in Items :
        CleanBytes(item, facts) = CleanBytes(item, NoInputsChanged) =>
            Address(item, facts) = Address(item, NoInputsChanged)

DeterministicLink ==
    linked # <<>> =>
        linked = [i \in 1..Len(ItemOrder) |-> CleanBytes(ItemOrder[i], facts)]

====
