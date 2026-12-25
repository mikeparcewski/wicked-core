category: changed
A judge now receives the evidence from the attempt it is judging, and API clients get a new event when a unit review starts. The isolated QE reviewer no longer writes the QE ledger: core records its verdict, and a failed check sends the reviewer's findings back to the builder. `QE-INCONCLUSIVE:` now counts only on a line of its own.
