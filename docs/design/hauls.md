# Hauls: linked seeds an ephemeral agent works in one context window

Status: Accepted 2026-12-22. Phase 0 measured. Phase 1 introduces manual
grouping in seeds. Dispatch and handoff remain future work.
Author: hammond, 2026-12-22.

Directive (Stiwi, 2026-12-22, verbatim): "i want to support this idea of seeds
'hauls' like gastown convoys. These are linked seeds that can be accomplished
in the same context window. Open to other names too."

Review (Stiwi, 2026-12-22, verbatim, voice-typed): "Haul beeds ti be
overloaded.to mean what im taloing about for ephemeral agents. Persistent crew
cam tldetermine when to handoff, eph agents should have a lomited breakglass
ability to and this should go into our reasoning of what and how many seeds fit
into the conext window we need to leverage. Not approved yet"

Decision (Stiwi, 2026-12-22, verbatim): "I'll go with your recommendation for
the hall design questions. Hall, not hole." (voice input; "hall" is "haul")

## Summary

A haul is the work one agent carries in one session. The word already exists
in shantytown, and this design keeps it and gives it a second mode:

| | Open haul (persistent crew, today) | Bound haul (ephemeral agents, new) |
|---|---|---|
| What it is | The rolling feed from the worker's own queue | A fixed, ordered list of linked seeds, set at spawn |
| Size | Not fixed | Sized in advance to fit one context window |
| Who decides to hand off | The crew member | The job runs to the end; one limited break-glass handoff |
| Changes in this design | None | Everything below |

The gain for ephemeral agents: the job loads the repository, the design and
the prior decisions once and then closes several seeds, instead of one job,
one load, one pull request and one CI run per seed.

The seeds stay ordinary seeds. The bound haul is a grouping stored in the
tracker, not a workflow engine.

## The name: "haul", overloaded

Shantytown documents "haul delivery", "haul advance" and "plates and hauls"
(`docs/cli-dispatch.md`, `docs/configuration.md`). There it is the automatic
next-work feed for one worker. Per the review, the word is kept and widened:
a haul is what an agent carries in one session, open for crew and bound for
ephemeral agents. Shantytown's docs gain that one definition; no command is
renamed. Where this document says "haul" without a qualifier it means a bound
haul.

Persistent crew are out of scope for the sizing and enforcement here. A crew
member keeps the open haul and decides for themselves when to hand off or
cycle, as now.

## The problem

Today an ephemeral job takes exactly one `--item`. Each job pays a fixed cost
before any work starts:

- session start: anchor, primer, process rules, the item's context read;
- Quipu and Bobbin reads for prior decisions on the same subject;
- reading the same files and the same design document again;
- about 47 Seeds requests at spawn for a recruited job;
- a worktree, a pull request, a CI run and a review per seed.

Related seeds repeat all of that. Ten small documentation fixes in one
repository are ten jobs, ten pull requests and ten CI runs. Most of each job's
context window is never used.

Phase 0 measured context use at three points in one-seed jobs. The first
edit includes initial reading and gives a proxy for shared startup costs.
Only a trial can show how much of that reading a second seed shares.

| Harness | Jobs | Peak p50 | First request p75 | First edit p75 |
|---|---:|---:|---:|---:|
| Claude | 1,369 | 31% | 57k tokens | 113k tokens (n = 521) |
| Codex | 1,515 | 19% | 26k tokens | 58k tokens (n = 294) |

Claude percentages use the configured 300k token budget. The model limit
may differ. Codex jobs used 258k and 475k windows.

## What a bound haul is

- a title;
- two or more member seeds, in an order;
- one repository;
- a context plan (see Sizing) and an estimate per member;
- a state: `forming`, `ready`, `running`, `done` or `handed-off`.

Rules:

1. A seed is in at most one open bound haul.
2. Members stay ordinary seeds. Each keeps its own priority, parent epic,
   acceptance and close reason, and is closed one at a time.
3. One ephemeral job, one session, one worktree. A bound haul never spans a
   context reset.
4. A haul is not an epic. An epic groups by outcome, lasts weeks and has many
   workers. A haul groups by shared context and lasts one job.

### How it differs from a Gas Town convoy

A convoy (`gt convoy create "Feature X" gt-abc12 gt-def34 --notify`) is a named
set of beads tracked together, usually across several agents. Gas Town created
one on every dispatch. A bound haul keeps "linked items with one name" and
changes the rest: it is opt-in, sized to one context window, and run by one
job. Shantytown's "no convoys" principle stands: `st` gets no convoy verb and
a single-seed job runs exactly as today.

## Sizing: how many seeds fit the window we want to use

The aim is to use the window, not to leave most of it empty and not to run it
to the wall. The plan for one job:

```text
start allowance + sum of member estimates + handoff reserve  <=  plan fraction x window
```

- **Window** is the harness's context window. Ephemeral jobs alternate between
  Claude and Codex, whose windows differ, so a haul is sized for the harness
  it is spawned on, or for the smaller of the two if that is not known when it
  is formed.
- **Start allowance** is what a job spends before its first edit. Measured in
  phase 0.
- **Member estimate** is additional context in thousands of tokens. The
  initial configurable fallback is 30k per seed, marked as a default. Replace
  it with measured growth by repository and type as trials accumulate.
- **Plan fraction** starts at 70% of the window. The **handoff reserve** of
  5% of the whole window sits inside that 70%, leaving 65% for startup and
  member work combined.

No haul has run yet. The following capacities are model estimates at 70%.

| Harness and window | Cost from first edit | Cost including own reading |
|---|---:|---:|
| Claude 300k | 2 | 2 |
| Codex 258k | 10 | 3 |
| Codex 475k | 3 | 2 |

Start at the conservative end with ceilings of **2 for Claude and 3 for
Codex**, subject to the fit check on the actual plan. Raise these only
after measuring context growth per additional member.

Work quality late in a full context is a real risk and is not assumed away:
the plan fraction is moved by evidence (see Calibration), down as well as up.

## Break-glass: the ephemeral agent's limited handoff

Persistent crew judge their own handoffs. An ephemeral agent normally does
not: it runs its haul to the end. It gets one limited exit.

**What it is.** `st haul handoff --reason <code>`: the agent stops taking new
members, checkpoints, and ends the job. The unfinished members go back to the
pool at their own ranks.

**When it is allowed.** One of a short list of reasons, recorded on the haul:

| Code | Meaning |
|---|---|
| `context` | Context used has reached the handoff reserve, or the next member's estimate no longer fits |
| `oversize` | The current member is far larger than its estimate |
| `blocked` | The rest cannot proceed: every remaining member waits on something outside the haul |
| `failing` | The same member has failed its own acceptance repeatedly |

**The limits.**

- Once per job. It ends the job; it is not a pause.
- It grants nothing. The turn budget, the context budget and the deadline
  still apply and still stop the job if the agent does not hand off first.
- It cannot skip a member and continue. Dropping one member while working the
  rest is the ordinary "mark blocked and carry on" path.
- It cannot spawn. An ephemeral agent still cannot start another one. The
  handoff is a record; `st` or Chaski recruits the successor by rank.
- It must leave a checkpoint: work committed and pushed, each finished member
  closed, and one note per unfinished member saying what was done and what is
  left. A handoff without the checkpoint is refused and the job is treated as
  a failure.
- The successor is not owed the same grouping. The remaining members are
  re-formed or run singly by whoever ranks next.

**Why it belongs in the sizing.** The break-glass rate is the measure of
whether hauls are the right size:

- near zero means hauls are too small and the window is being wasted;
- high means estimates are too low or the plan fraction too high;
- the target is a band (provisional 5% to 15% of hauls ending in a `context` or
  `oversize` handoff), and the plan fraction and the estimates are tuned to
  stay inside it.

## Storage

Seeds stores four relations today: `blocks`, `parent-child`, `related` and
`discovered-from`. A bound haul adds one item type and one relation.

| Thing | Stored as |
|---|---|
| The haul | A seed of type `haul`: title, state, repository, plan, actuals |
| Membership | A new relation `in-haul` from member to haul, with a position |
| Estimate | A per-member context estimate, in thousands of tokens |
| Actuals | At close: members done, tokens per member, wall time, pull requests, CI runs, and the handoff reason if any |

Predicate names belong to the Camayoc vocabulary and the shape goes through
the normal proposal. A haul is left out of board counts and the 200-item cap,
as Asks are; only members count. Seeds stores and checks the grouping. It runs
nothing; the formulas page already rules out a second engine.

## Commands

```bash
sd haul create "Reasoner doc parity" sd-a1 sd-a2
sd haul show sd-h7                 # members in order, state, plan against window
sd haul add sd-h7 sd-a3            # refused once the haul is running
sd haul remove sd-h7 sd-a2
sd haul suggest --parent sd-epic   # proposes groupings; creates nothing
sd ready --hauls                   # ready hauls and ready loose seeds, by rank
st agent spawn --ephemeral --job task --item sd-h7    # one job, the whole haul
st haul handoff --reason context   # break-glass, from inside the job
```

`sd haul create` refuses, with the reason, when:

- a member is closed, or already in another open haul;
- a member lacks a repository or the members name multiple repositories;
- fewer than two members or more than the harness ceiling are supplied;
- a member is blocked by something outside the haul that is still open;
- the members' own `blocks` edges contradict the given order;
- the plan does not fit the window (it says by how much).

File overlap checking is deferred. A future warning will flag when
another open haul touches the same files. This serves the 2026-12-17 directive that no two
  workers take overlapping tasks.

## Ranking and dispatch

A haul is served at the rank of its first member. To stop that becoming a way
to jump the queue:

1. **Yield at every boundary.** Between members, `st` checks whether a ready
   item outranks the next member. If one does, the job ends there as a
   handoff and the ranked item is recruited. A haul is a preferred
   continuation, never a rank override.
2. **Riders are visible.** `sd haul show` marks members whose priority is
   lower than the head's.

A bound haul takes one ephemeral slot (`max_agents`), not one per member.
Chaski recruits one job per ready haul.

## Running a bound haul

1. The job's first prompt lists the members in order, each with its
   acceptance, and the plan.
2. The agent works member one, commits, closes it with a before and after,
   then moves on. One commit per member at least.
3. At each boundary `st` reports context used against the plan. The agent
   continues, or breaks glass.
4. The job ends as `done`, or as `handed-off` with the reason and the
   unfinished members named.

If one member fails or blocks, the agent marks it and continues with members
that do not depend on it. Members that depend on it leave the haul.

### Pull requests

Recommended: one pull request per haul, one commit per member, split into two
if the risk classifier rates the combined change high. That cuts pull requests
and CI runs by the haul size. The cost is a larger review, and one bad member
holds the others. The alternative, one pull request per member from one job,
keeps reviews small and gives up most of the CI saving.

## Who forms bound hauls

- Leads and masrani (backlog stewardship lane) form them by hand from the Next
  lane.
- `sd haul suggest` proposes groupings from the graph: same repository, same
  parent, a `blocks` chain, overlapping files from Bobbin and Yupana. It only
  proposes.
- Nothing forms a haul automatically in this design.

## What changes where

| Component | Change |
|---|---|
| Seeds | `haul` type, `in-haul` relation, `sd haul` verbs, creation checks, `sd ready --hauls`, actuals at close |
| Camayoc | Vocabulary and shape for the haul, membership and handoff reason |
| Shantytown | Ephemeral job accepts a haul; boundary report; `st haul handoff`; successor recruitment; the docs define open and bound hauls |
| Chaski | Recruit one job per ready haul |
| Sprint dashboard | Hauls on the sprint view: members, state, plan against actual, handoff rate |

## Phases

| Phase | Deliver | Done when |
|---|---|---|
| 0. Baseline | One-seed window use and startup context by harness | Measured above. CI runs per seed and reopens were unmeasurable |
| 1. Bound hauls by hand | Type, relation, `create/show/add/remove`, creation checks; an ephemeral job runs a haul in order | Ten hauls run on real sprint work |
| 2. Break-glass and yield | `st haul handoff`, checkpoint check, boundary report, rank yield, actuals recorded | A forced overrun ends in a clean handoff; a ready P0 is never served after a lower-ranked member |
| 3. Calibrate | Estimates from actuals; plan fraction tuned to the handoff band | Handoff rate inside the band for two weeks |
| 4. Suggest and recruit | `sd haul suggest`; Chaski recruits per haul | Leads accept at least half of the suggestions |

First trial candidate: the documentation parity epic, whose
children are many small fixes in one repository.

## How this is judged

Compare with the one-seed medians above. Establish CI runs per seed and
reopens during trials because phase 0 could measure neither. Trial targets:

- share of the window used per job: up, toward the plan fraction;
- tokens per closed seed: down by 30% or more;
- pull requests and CI runs per closed seed: down in line with haul size;
- handoff rate inside the provisional 5–15% band;
- no ready higher-ranked item waiting behind a haul member;
- no merge conflict traced to two hauls on the same files.

If tokens per closed seed do not fall, the idea is wrong for that kind of work
and the bound haul is removed, not kept as ceremony.

## Risks

| Risk | Guard |
|---|---|
| Queue jumping behind a P0 head | Yield at every boundary; riders shown |
| Break-glass used as a habit to dodge hard members | Once per job, coded reasons, checkpoint required, rate tracked per harness and repository |
| Later members get worse work as the context fills | Plan fraction tuned by evidence; review findings per member position are tracked |
| A large pull request is harder to review and one member blocks the rest | Split on a high risk rating; one commit per member |
| Estimates are guesses | Defaults first, actuals at every close, initial ceilings of 2 (Claude) and 3 (Codex) |
| Claude and Codex windows differ | Sized per harness at spawn |
| A failed member wastes the job | Independent members continue; dependents are released |
| Stale seeds hide inside a haul | A haul not started in a set number of days dissolves and says so |

## Settled by the review

- The name is "haul", overloaded: open for crew, bound for ephemeral agents.
- Bound hauls are for ephemeral agents. Persistent crew decide their own
  handoffs.
- Ephemeral agents get a limited break-glass handoff, and it is part of the
  sizing.

## Settled by the operator's decision (recommendations accepted)

1. Break-glass: once per job, with the four reasons above.
2. Plan fraction: start at 70% of the window, tuned by evidence.
3. One pull request per haul, one commit per member, split when the risk
   classifier rates the combined change high.
4. Leads and masrani form bound hauls; other crew do not, at first.
5. A haul may cross epics, provided it stays in one repository.

## Delivery

One P0 epic in Seeds, "Bound hauls for ephemeral agents", naming the directive
above, one child per phase.
