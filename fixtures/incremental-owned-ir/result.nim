proc compute(x: int32): int32 =
  x +% 4

proc resultValue(): int32 =
  compute(17)
