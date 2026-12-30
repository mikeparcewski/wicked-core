category: fixed
Container checks can now test a new npm project before its first lockfile is committed. The engine resolves dependencies in a separate pod, keeps the checkout unchanged and reruns checks if the resolved versions change. If the base has no lockfile either, a failed check stays failed because the engine cannot establish a comparable baseline.
