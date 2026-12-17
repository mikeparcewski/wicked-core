category: none
CI only: an opt-in `macos-on-mini` workflow (push to main and manual dispatch, off unless the repository variable `MINI_MACOS_TESTS` is `true`) runs the macOS cargo test leg on the private Mac mini as a separate, non-required check. The hosted macOS check is unchanged and stays required. (Refs #2268)
