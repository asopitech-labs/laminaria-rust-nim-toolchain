---- MODULE SalsaFrontendBoundary ----
EXTENDS Integers, FiniteSets, CompilerClosure

CONSTANT MaxEdits, Fault

Consumers == {c \in Crates : "core" \in Deps(c)}
DefinitionCrate == Owner("k_shared")

VARIABLES db, generation, interfaceRevision, bodyRevision, edits,
          a6, ready, protected, requests, instances, objects

state == <<db, generation, interfaceRevision, bodyRevision, edits,
           a6, ready, protected, requests, instances, objects>>

SalsaDb(epoch) == [c \in Crates |-> <<"salsa", c, epoch>>]
StableName(c) == <<"stable", c, 0>>

Normalize(database, id) ==
    StableName(CHOOSE c \in Crates : database[c] = id)

PublicInterface(database, c, revision) ==
    [name |-> Normalize(database, database[c]), revision |-> revision]

InstantiationKey(database) ==
    LET id == database[DefinitionCrate]
        name == IF Fault = "renumber-canonical-key" /\ id[3] = 1
                THEN StableName("renumbered") ELSE Normalize(database, id)
    IN
    [declaration |-> name,
     types |-> <<"i32">>, consts |-> <<>>, abi |-> "linux", features |-> {}]

Object(key) == [key |-> key, interfaceRevision |-> interfaceRevision]

Start ==
    /\ db = SalsaDb(0)
    /\ generation = 0
    /\ interfaceRevision = 0
    /\ bodyRevision = 0
    /\ edits = 0
    /\ a6 = [c \in Crates |-> PublicInterface(db, c, 0)]
    /\ ready = Crates
    /\ protected = {}
    /\ requests = {}
    /\ instances = {}
    /\ objects = {}

PublishCoreEdit(publicChange) ==
    LET revision == IF publicChange THEN interfaceRevision + 1 ELSE interfaceRevision
        interface == PublicInterface(db, DefinitionCrate, revision)
        same == interface = a6[DefinitionCrate]
    IN
    /\ ready = Crates
    /\ edits < MaxEdits
    /\ edits' = edits + 1
    /\ interfaceRevision' = revision
    /\ bodyRevision' = IF publicChange THEN bodyRevision ELSE bodyRevision + 1
    /\ a6' = [a6 EXCEPT ![DefinitionCrate] = interface]
    /\ protected' = IF same THEN ready \cap Consumers ELSE {}
    /\ ready' = IF same /\ Fault # "invalidate-body-edit" THEN ready
                 ELSE ready \ Consumers
    /\ UNCHANGED <<db, generation, requests, instances, objects>>

RefreshA6(c) ==
    /\ c \in Crates \ ready
    /\ Deps(c) \subseteq ready
    /\ ready' = ready \cup {c}
    /\ UNCHANGED <<db, generation, interfaceRevision, bodyRevision, edits,
                   a6, protected, requests, instances, objects>>

RequestA7(c) ==
    LET canonical == InstantiationKey(db)
        key == IF Fault = "persist-salsa-id"
               THEN [canonical EXCEPT !.declaration = db[DefinitionCrate]] ELSE canonical
        producer == IF Fault = "per-crate-instance" THEN c ELSE DefinitionCrate
    IN
    /\ c \in Consumers \ requests
    /\ c \in ready
    /\ requests' = requests \cup {c}
    /\ instances' = instances \cup {[key |-> key, owner |-> producer]}
    /\ UNCHANGED <<db, generation, interfaceRevision, bodyRevision, edits,
                   a6, ready, protected, objects>>

EmitObject(instance) ==
    /\ ready = Crates
    /\ Object(instance.key) \notin objects
    /\ objects' = objects \cup {Object(instance.key)}
    /\ UNCHANGED <<db, generation, interfaceRevision, bodyRevision, edits,
                   a6, ready, protected, requests, instances>>

RebuildDb ==
    /\ generation = 0
    /\ requests # {}
    /\ generation' = 1
    /\ db' = SalsaDb(generation')
    /\ UNCHANGED <<interfaceRevision, bodyRevision, edits, a6, ready,
                   protected, requests, instances, objects>>

Finished ==
    /\ generation = 1
    /\ edits = MaxEdits
    /\ ready = Crates
    /\ requests = Consumers
    /\ \A i \in instances : Object(i.key) \in objects
    /\ UNCHANGED state

Step ==
    \/ \E publicChange \in BOOLEAN : PublishCoreEdit(publicChange)
    \/ \E c \in Consumers : RefreshA6(c)
    \/ \E c \in Consumers : RequestA7(c)
    \/ \E i \in instances : EmitObject(i)
    \/ RebuildDb
    \/ Finished

FrontendSpec == Start /\ [][Step]_state

InvOneA7Instance ==
    /\ Cardinality(instances) <= 1
    /\ (requests # {}) => Cardinality(instances) = 1
    /\ (requests = Consumers) => \A i \in instances : i.owner = DefinitionCrate

InvSameInterfaceKeepsDownstream == protected \subseteq ready

InvSalsaIdsStayEphemeral ==
    /\ \A c \in Crates : a6[c].name[1] = "stable"
    /\ \A i \in instances : i.key.declaration[1] = "stable"
    /\ \A o \in objects : o.key.declaration[1] = "stable"

InvCanonicalKeysSurviveRebuild ==
    /\ \A c \in Crates : a6[c] = PublicInterface(db, c, a6[c].revision)
    /\ \A i \in instances : i.key = InstantiationKey(db)
    /\ \A o \in objects : o.key = InstantiationKey(db)

====
