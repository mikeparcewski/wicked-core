category: fixed
When the event queue's lock file cannot be opened or locked, the daemon now says so once on stderr, with the path and the error. Events are still queued as before. (Refs #2247)
