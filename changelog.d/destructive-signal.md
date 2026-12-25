category: fixed
An ordinary fix no longer pauses a power run as "a destructive change appeared" because a `package.json` script it did not write, or its own test's clean-up, removes files. In test and data files only a destructive command the change adds counts now; code files are read as before. (Fixes #2225)
