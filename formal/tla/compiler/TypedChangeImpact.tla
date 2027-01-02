---- MODULE TypedChangeImpact ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANT Fault
Keys == {"branch", "left", "right"}
Input == [branch : BOOLEAN, left : 0..1, right : 0..1]
Chosen(v) == IF v.branch THEN "right" ELSE "left"
Reads(v) == <<"branch", Chosen(v)>>
Value(v) == v[Chosen(v)]
Outputs == {"leaf", "caller", "bin", "test"}

VARIABLES before, after, checked, rebuilt, reused, receipt, valueStamp, prediction,
          predicted, revision, ticket, published
vars == <<before, after, checked, rebuilt, reused, receipt, valueStamp, prediction,
          predicted, revision, ticket, published>>

Init ==
  /\ before \in Input /\ after \in Input
  /\ checked = <<>> /\ rebuilt = FALSE /\ reused = FALSE
  /\ receipt = Reads(before) /\ valueStamp = 1
  /\ predicted = FALSE /\ prediction = {}
  /\ revision \in 1..2 /\ ticket \in 1..2 /\ published = FALSE

Validate ==
  /\ ~rebuilt /\ ~reused /\ Len(checked) < Len(Reads(before))
  /\ \A i \in 1..Len(checked) : before[checked[i]] = after[checked[i]]
  /\ LET index == Len(checked) + 1
         k == IF Fault = "reorder" THEN Reads(before)[3-index] ELSE Reads(before)[index]
     IN checked' = Append(checked, k)
  /\ UNCHANGED <<before, after, rebuilt, reused, receipt, valueStamp, prediction,
                 predicted, revision, ticket, published>>

Finish ==
  /\ ~rebuilt /\ ~reused
  /\ Len(checked) = 2 \/ \E i \in 1..Len(checked) : before[checked[i]] # after[checked[i]]
  /\ LET mismatch == \E i \in 1..Len(checked) : before[checked[i]] # after[checked[i]]
     IN /\ rebuilt' = mismatch /\ reused' = ~mismatch
        /\ receipt' = IF mismatch /\ Fault # "staleTrace" THEN Reads(after) ELSE receipt
        /\ valueStamp' = IF Value(after) = Value(before) THEN 1 ELSE 2
  /\ UNCHANGED <<before, after, checked, prediction, predicted, revision, ticket, published>>

Predict ==
  /\ ~predicted
  /\ predicted' = TRUE
  /\ prediction' =
       IF \E i \in 1..2 : before[Reads(before)[i]] # after[Reads(before)[i]]
       THEN IF Fault = "missingReverse" THEN {"leaf"} ELSE Outputs
       ELSE {}
  /\ UNCHANGED <<before, after, checked, rebuilt, reused, receipt, valueStamp,
                 revision, ticket, published>>

Publish ==
  /\ ~published /\ (rebuilt \/ reused)
  /\ ticket = revision \/ Fault = "allowStale"
  /\ published' = TRUE
  /\ UNCHANGED <<before, after, checked, rebuilt, reused, receipt, valueStamp,
                 prediction, predicted, revision, ticket>>

Spec == Init /\ [][Validate \/ Finish \/ Predict \/ Publish]_vars
OrderedValidation ==
  /\ checked = SubSeq(Reads(before), 1, Len(checked))
  /\ \A i \in 1..(Len(checked)-1) : before[checked[i]] = after[checked[i]]
ValidReuse == reused => Value(before) = Value(after)
CurrentReadTrace == rebuilt => receipt = Reads(after)
EqualValueCutoff == (rebuilt \/ reused) => (valueStamp = 1) = (Value(before) = Value(after))
CurrentPublication == published => revision = ticket
NoMissedImpact == (predicted /\ Value(before) # Value(after)) => Outputs \subseteq prediction
BoundedImpactOnFixture == predicted => prediction \subseteq Outputs
====
