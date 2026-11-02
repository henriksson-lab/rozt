# Property scale evidence

Measured 2026-11-03 using the release-only ignored benchmark
`scalar_predicates::tests::columnar_predicate_scale_100k_and_500k`:

| Rows | Two-range query | Matched | Row-sized storage |
|---:|---:|---:|---:|
| 100,000 | 1.843 ms | 37,979 | 1.7 MB |
| 500,000 | 3.914 ms | 189,905 | 8.5 MB |

The benchmark evaluates two numeric columns directly into one dense Boolean mask. It constructs no
per-row property bags or maps. The focused equivalence test applies the same compiled scalar plan
through object/collection masks and tracking-style row evaluation, including null, zero and
non-finite values.

This establishes the query baseline but does not by itself justify a generic property delta store.
Current high-cardinality user mutation is review state (`toggled`/`deleted`), which already uses a
sparse ID overlay plus dense read bitsets. No arbitrary high-cardinality property mutation API is
currently exposed. The conditional delta-overlay decision remains open until such an API has a
measured edit workload; adding a second speculative persistence format now would create migration
and compaction obligations without serving a current operation.
