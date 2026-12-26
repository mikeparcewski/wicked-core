category: fixed
An ordinary fix no longer pauses a power run because of an unchanged `package.json` script near its edit, or because a separate test file (not shell or YAML) deletes files with calls such as `rmSync` or `rm -r`. Code outside test paths, shell files and YAML files are read as before. (Fixes #2225)
