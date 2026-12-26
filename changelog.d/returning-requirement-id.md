category: fixed
When every statement on a piece of code is retired and a later domain-model build states one again, its requirement gets its old id back, so an override on that id no longer shows as orphaned. Ids dropped before this version, and requirements an operator retired, do not come back. (Fixes #1927)
