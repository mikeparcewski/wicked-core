category: fixed
A run that works on wicked-garden can read `scripts/mcp/install.py` from its shell (`cat`, `sed -n`, `grep`, `git diff`). Running it, or piping it into another program, is still refused. (Fixes #2117)
