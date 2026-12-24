# Waiting on CI

A seed whose only open step is a CI run is not ready work and not work in
progress. It is `in_review`, which already keeps it out of `sd ready` and out of
the open and in-progress counts. A **wait** adds what `in_review` alone cannot
say: which run, on which head of which pull request, and since when.

```bash
sd waits start sd-a3f --resource <run IRI> --pr <pull request IRI> \
  --head <40-hex commit> --resource-graph <graph IRI> --workflow-run change-7
sd waits list                          # oldest first, with age_seconds
sd waits list --resource <run IRI>     # every seed waiting on that run
sd waits settle sd-a3f --resource <run IRI> --event <transition IRI> \
  --event-graph <graph IRI> --identity-graph <graph IRI>
```

`sd show --json` carries the same detail as `waits`: `status`, `active` and
`settled`. All three verbs read current state and refuse `--at`.

## Starting a wait

The caller names resources; seeds reads the rest from the graph the forge
ingress writes. The write is refused unless

- the run is a typed CI run that tests exactly `--head`;
- the pull request is in the same repository, is open, and `--head` is its
  latest observed head; and
- the run's latest attempt has not completed.

The reason (`ci`) comes from the run's class. An `open` or `in_progress` seed
moves to `in_review` in the same transaction; an `in_review` seed stays there.
Any other status is refused, so post-merge `awaiting_acceptance` is untouched. A
question for a person is refused too: it must stay visible.

A seed can wait on several runs and a run can have several waiters. Waiting on a
new head of the same pull request supersedes waits on its older heads.

## What is stored

| fact | meaning |
|---|---|
| `seeds:waitsOn <run>` | one edge per active wait: the lookup an event consumer uses |
| `seeds:waitState` | the binding: reason, repository, pull request, head, workflow run, start and actor, plus the last 16 settled waits |

The edge goes when the wait ends. Any other transition out of `in_review`
(reopened, closed, moved to acceptance) withdraws the seed's waits in the same
write.

## Settling a wait

Two independent pieces of evidence must agree:

1. the run's own completed activity, at the bound head, for its latest attempt;
2. a [shuttle](formulas.md) transition of the bound workflow run, signed by the
   one key registered for its performer. seeds verifies the Ed25519 signature
   over the `shuttle-transition-v1` message itself.

| run concluded | signed step | result |
|---|---|---|
| `success` | `ci-passed` | `passed`: the wait ends and the seed stays `in_review` for its next step |
| `failure`, `timed_out`, `startup_failure`, `action_required` | `ci-failed` | `failed`: the seed is `open` again with its owner, and its other waits are superseded |
| anything else, or still running | any | refused (exit 5); the seed still waits |

An event already applied reports `duplicate`. One for a wait that is no longer
active, or signed before the run completed, reports `stale`. Both exit 0 and
write nothing, so a consumer can replay events safely. A missing, unregistered
or invalid signature is refused.

## Limits

- **seeds does not poll and is not woken.** A consumer calls `settle` when an
  event arrives. If none does, the wait stays and its age grows.
- **A red run needs a `ci-failed` step** in the workflow definition. Without
  one, reopen the seed with `sd update --status open`, which withdraws the wait.
- The signed message names the workflow run, step and time, not the commit. The
  head comes from the CI run's activity, and the time check rejects a transition
  signed before that result.
- Like `shuttle verify`, seeds accepts any registered signer; it does not check
  which workflow the key was registered for.
