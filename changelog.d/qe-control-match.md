category: fixed
A correct QE acceptance case with two tests of the same name no longer ends INCONCLUSIVE for that reason when both runs of its negative control list the same tests in the same order. A case whose tests log more than 64 KiB no longer does because of its log. (Fixes #2156)
