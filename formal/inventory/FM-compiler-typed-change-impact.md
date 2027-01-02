# FM compiler typed change and impact

The model exercises an ordered conditional read, same-value early cutoff,
a separate reverse lookup, and the publication token.

| Invariant | Mutation |
| --- | --- |
| `OrderedValidation` | `reorder` evaluates the second edge first |
| `CurrentReadTrace` | `staleTrace` retains the old edge after a branch change |
| `CurrentPublication` | `allowStale` allows a retired ticket |
| `NoMissedImpact` | `missingReverse` drops the callers and artifact roots |

The impact oracle evaluates the old and new input values directly. The
prediction uses old dependencies. The fixture models one conditional
producer and its reachable roots.
