---- MODULE TypedSelectionKeys ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANT Fault
Scopes == {"app", "another"}
Outputs == {"first", "second"}
Requests == Scopes \X Outputs

\* The first and second entries share a generic body when their concrete
\* arguments agree. The second entry selects a different impl after an edit.
Selected(req, edited) ==
    IF req[1] = "another" THEN "other-owner"
    ELSE IF req[2] = "second" /\ edited THEN "partial"
    ELSE "primary"

Declaration(which) ==
    CASE which = "other-owner" -> <<"another::impl", "default", "P", <<"$0", "i32", "$1">>, "get">>
      [] which = "partial"     -> <<"app::impl", "default", "P", <<"$1", "bool", "$0">>, "get">>
      [] OTHER                 -> <<"app::impl", "default", "P", <<"$0", "i32", "$1">>, "get">>

Projection(which, alternate) ==
    <<Declaration(which), IF alternate THEN <<"bool", "i32">> ELSE <<"i32", "i32">>,
      "target", "features">>

ItemKey(item) ==
    LET decl == item[1]
        header == IF Fault = "type-head" THEN <<>>
                  ELSE IF Fault = "slot" THEN
                      [i \in 1..Len(decl[4]) |-> IF decl[4][i] \in {"$0", "$1"} THEN "$" ELSE decl[4][i]]
                  ELSE decl[4]
    IN <<IF Fault = "owner" THEN "impl" ELSE decl[1],
         decl[2], decl[3], header, decl[5],
         IF Fault = "substitution" THEN <<>> ELSE item[2], item[3], item[4]>>

\* Isolate the slot component with headers that differ only in binder position.
SlotPair == {Projection("primary", FALSE),
             [Projection("primary", FALSE) EXCEPT ![1][4] = <<"$1", "i32", "$0">>]}
AllItems == {Projection(w, a) :
               w \in {"primary", "partial", "other-owner"}, a \in BOOLEAN} \cup SlotPair

RequestKey(req, alternate) ==
    <<req[1], IF Fault = "entry" THEN "main" ELSE req[2], alternate>>
ReceiptKey(req) == <<IF Fault = "scope" THEN "global" ELSE req[1], req[2]>>
Expected(req, edited, alternate) ==
    Projection(Selected(req, edited), alternate)

VARIABLES edited, bindings, items, receipts, published, last
vars == <<edited, bindings, items, receipts, published, last>>

Empty == [key \in {} |-> key]
Put(table, key, value) == [k \in DOMAIN table \cup {key} |->
                              IF k = key THEN value ELSE table[k]]

Init ==
    /\ edited = FALSE
    /\ bindings = Empty /\ items = Empty /\ receipts = Empty /\ published = Empty
    /\ last = <<>>

Edit ==
    /\ ~edited /\ edited' = TRUE
    /\ bindings' = Empty
    /\ last' = <<>>
    /\ UNCHANGED <<items, receipts, published>>

Build(req, alternate) ==
    LET demand == RequestKey(req, alternate)
        expected == Expected(req, edited, alternate)
        item == IF demand \in DOMAIN bindings THEN bindings[demand] ELSE expected
        key == ItemKey(item)
        value == IF key \in DOMAIN items THEN items[key] ELSE item
    IN /\ bindings' = Put(bindings, demand, item)
       /\ items' = Put(items, key, value)
       /\ receipts' = Put(receipts, ReceiptKey(req), <<req, value>>)
       /\ published' = Put(published, req, value)
       /\ last' = <<expected, value>>
       /\ UNCHANGED edited

Next == Edit \/ \E req \in Requests, alternate \in BOOLEAN : Build(req, alternate)
Spec == Init /\ [][Next]_vars

UniqueItemKey == \A x, y \in AllItems : ItemKey(x) = ItemKey(y) => x = y
MatchesClean == last = <<>> \/ last[1] = last[2]
RetainsOutputs == \A req \in DOMAIN published :
                      receipts[ReceiptKey(req)] = <<req, published[req]>>
====
