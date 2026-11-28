# Operator-directive tiebreaking

The default `sd ready` order preserves priority and exact explicit work rank,
then prefers an item linked to an operator Directive before comparing due dates,
creation times and identifiers. Alternate requested sort policies retain their
existing behavior. No priority or rank facts are rewritten.

Evidence requires the explicit `directiveKind` value `operator`; a crew ruling
or a missing kind does not qualify. Direct links and links through typed,
canonically identified ancestor epics qualify. An ancestor path shadowed by
ephemeral facts is conservatively unboosted.

One advisory query covers at most 256 candidates before pagination. Native
remote transport uses a two-second deadline, no retries and a 64 KiB success
response bound. Unsupported scope, refused reads, incomplete or malformed
results and exceeded bounds retain the ordinary ready result and ordering.
Historical reads omit the current advisory query. A replica without the
directive dataset contributes no boost; no scope or credential is expanded.

The engine tests cover ordering before the page limit and read failure. The RDF
fixture covers direct and epic links, cycles, crew-ruling and missing-kind
negatives, and an ephemeral shadow. Removing the operator-kind condition changes
the expected result. Source tests do not establish installed acceptance.
