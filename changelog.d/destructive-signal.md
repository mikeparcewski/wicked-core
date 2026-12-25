category: fixed
An ordinary fix no longer pauses a power run as "a destructive change appeared" because a `package.json` script it did not write, or its own test's clean-up, removes files. In test files and data files such as `package.json` only a destructive command the change adds counts now; code, shell and YAML files are read as before. (Fixes #2225)
