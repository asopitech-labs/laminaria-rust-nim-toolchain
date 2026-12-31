---- MODULE CompilerClosure ----

Crates == {"core", "sql", "cli"}

Deps(c) ==
    CASE c = "core" -> {}
      [] c = "sql"  -> {"core"}
      [] c = "cli"  -> {"core", "sql"}

Keys == {"k_core_body", "k_shared", "k_sql", "k_cli"}

Owner(k) ==
    CASE k = "k_core_body" -> "core"
      [] k = "k_shared"    -> "core"
      [] k = "k_sql"       -> "sql"
      [] k = "k_cli"       -> "cli"

====
