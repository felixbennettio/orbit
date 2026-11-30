# Subagents in Orbit

A **subagent** is a child `pi` process that does one scoped job and returns only
a short report. The parent session keeps its own context; the child burns its
own. Delegation pays when the work is broad — "find where auth is wired",
"review this diff", "a second opinion" — and does not pay for one file you
already know.

The tool is one bundled pi extension
([`contrib/orbit-subagents-extension/`](../../../contrib/orbit-subagents-extension/)),
loaded with `--extension` on every session Orbit spawns. Nothing about it is in
the RPC protocol: the call arrives as an ordinary tool call, and its `details`
carry the run state.

## Agents

An agent is a markdown file in `~/.pi/agent/agents/` — the same path the
`pi-subagents` package reads, so an agent written for one works in the other:

```markdown
---
name: scout
description: Fast local codebase recon — relevant files, entry points, data flow, risks.
model: anthropic/claude-haiku-4-5   # optional; absent inherits the session model
thinking: medium                    # optional; absent inherits the session level
tools: read, grep, find, ls
---

You are a scout. Find, do not change. Return a compressed map: …
```

Only `name` and `description` are required. `tools` absent means pi's own
defaults (which include `bash`); `tools:` with nothing after it means the child
gets no tools at all. A malformed file is skipped with a diagnostic and never
takes down discovery of the others.

Three ship built in: **scout** (read only — recon), **worker** (runs commands —
implementation) and **reviewer** (read only — review). A user file with the same
name overrides the builtin. Because the names are shared with `pi-subagents`,
writing `scout.md` also overrides its `scout`.

## What a child may do

The `tools:` line decides a **ceiling**:

| Declared tools | Ceiling | The child may |
|---|---|---|
| `read`, `grep`, `find`, `ls`, `webfetch`, … | `read` | observe only |
| + `edit`, `write` | `edit` | change files |
| + `bash`, `powershell` | `exec` | run commands |
| an MCP or extension tool | `all` | anything the tool can |

The ceiling is enforced twice: the child's `--tools` list narrows what it is
offered, and the access guard blocks anything above the ceiling even under Full
access. `--tools` alone is a declaration, not a boundary — pi keeps MCP tools
reachable through `codemode`, which is why the guard clamp exists.

The parent workflow and the child's resolved access mode govern launch. Plan and Ask cap every child at `read`:

| Access mode | Build | Plan / Ask |
|---|---|---|
| Supervised | read | read |
| Auto-accept edits | edit | read |
| Auto Review | all | read |
| Full access | exec / all | read |

If neither a matching permission grant nor a manual approval route supports the declared capability, preflight can refuse the delegation before spawning.

A child is a normal `pi` in the same workspace and trust context, with the same
project instructions and skills. It also loads the extensions pi discovers for
that user and project. Approval and the exact MCP secret-name set are inherited
only when the child's canonical cwd equals the parent's trusted workspace; a
model-supplied different cwd gets `--no-approve` and no MCP secrets, and Orbit's
guardrail variables are re-applied after secret removal. Workflow resolution
mirrors the parent (store → env → newest valid session entry), so missing or
invalid state cannot turn a resumed Plan/Ask into Build. The access guard applies to individual tool calls. It does not sandbox child processes.

## The three shapes

```
subagent({ agent: "scout", task: "find where auth is wired" })
subagent({ agent: "scout", task: "find where auth is wired", model: "provider/model" })

subagent({ chain: [
  { agent: "scout",  task: "find where auth is wired" },
  { agent: "worker", task: "add the validation: {previous}" },
] })

subagent({ tasks: [
  { agent: "reviewer", task: "review src/auth.rs" },
  { agent: "scout",    task: "find the callers of that file" },
] })
```

In **Settings → Subagents**, enable **Allow parent model overrides**, check the
exact models this profile may use for overrides, and save. Pass one of these
`provider/model` IDs in a single call, a `chain` step, or a parallel `tasks`
entry. Pi must report the model as available, and the ID must be within the
session’s model scope when one is configured. Omit `model` to use the profile’s
fixed model or inherit the parent’s current model when the profile has no pin.
A disabled switch or an empty allowlist rejects explicit model requests. A child
that cannot load the requested model fails before sending the task to a model.

Limits: **8 tasks per run, 4 concurrent, 24 children per session, depth 1**. A
child cannot start another subagent. Every cap is reported in the error text
rather than silently dropped.

The child sees only its `task` — not the conversation. Put everything it needs
in the task: paths, what was decided, and what to return.

## What comes back

One line per child (agent, status, usage) plus each report, capped at 4 KiB per
child so a delegation cannot replace one context problem with another. The full
report (up to 64 KiB) is in `details`. A failed child's line carries its reason
*and* the stderr pi wrote (`child exited 1: Error: …`), so the parent can act on
the real cause instead of an exit code. The child's transcript, tool arguments
and file contents are never returned.

The child's token and cost usage rides the tool result, so it lands in the
session's usage meter. A delegation that fails or is aborted still reports what
it spent.

## Reading the card

A delegation is one card in the transcript, and it answers the questions you
would otherwise have to open a log for.

**Collapsed**, one line per child: the agent, the capability it ran under, what
it is doing *right now* (the tool call, not the task), how many tools it has
called, how long it has run, and the model it actually used. A running child's
glyph is accent-colored; a finished one is ink.

```
⠿ scout     read only   grep /auth/ in src/   12 tools   0:34   haiku-4-5
⠿ reviewer  read only   thinking                8 tools   0:21   sonnet-4-5
✓ worker    runs commands   edit src/auth.rs   24 tools   1:41   ↑8.2k ↓1.4k <$0.03
```

Under the rows, the run footer says the state and the cost — `2 of 3 running`,
`3 done · 44 tools`, `↑12.1K ↓2.6K <$0.05` — and a chain adds `step 2 of 3`.

**A reason line** appears when a run was refused before it started (`worker is a
command-running agent; this session is Build · Supervised…`), when the mode
blocked a call (`blocked by Plan · edit src/auth.rs`), or when a child failed.
That line is the whole "why did it stop?" answer; nothing is inferred. A
failed child that wrote to stderr before it stopped has that output printed
under the sentence in the mono face — the child's own words, capped by the
extension at 2 KiB, never a paraphrase. A process that never started has
nothing to say there.

**Expanded** (click a child, or ⌘O), that child's real steps — `grep`, `read`,
`edit`, `bash`, with the argument preview — then the report it returned,
rendered as Markdown. One child at a time: the row you clicked keeps the
selected fill, and clicking it again closes the card. A one-child delegation
needs no choice, so opening the card is opening its log. A child that settled
with nothing to say reads `no closing message for the parent`; it is not shown
as a failure.

While a child runs, the parent's own working line names it — `scout ·
grep /auth/ in src/`, or `2 agents working` — and the turn header reads
`Delegated to 2 agents` rather than counting the child's calls as your work.

## Managing agents

**Settings → Subagents** is the whole library in one page. The left column
groups **Built in** and **Your agents**; the right column edits the selected
one:
- **What it can do** — read only, edits files, or runs commands. This is the
  single input: it writes the file's `tools:` line and it is what the child's
  ceiling is derived from, so the page cannot claim a capability the child does
  not have. A hand-written tool list that matches no tier is shown as a custom
  list rather than silently narrowed.
- **Mode** — inherit the session, or pin Plan / Build / Ask. The more
  restrictive of this and the session's mode wins.
- **Access** — Inherit follows the parent session live, including its remembered grants. A custom mode applies to new children and uses its own baseline without the parent’s remembered grants. In Auto Review, eligible local subagents in the same workspace use the parent's reviewer. Requests the reviewer declines or cannot review go to the parent’s manual approval bar. Tool ceilings, Plan and Ask, explicit denies, and remote Supervised access still apply.
- **Model and thinking** — inherit the session model or pin a model from Pi’s
  catalog. The independent **Allow parent model overrides** switch lets a task
  request a model from the profile’s checkbox allowlist. Orbit stores the switch
  and the exact IDs in `subagents.json`, separate from the markdown `model:` pin.
  Turning the switch off retains the checked IDs. Saved models that disappear
  from the local catalog stay visible and can be unchecked. On upgrade, existing
  **Parent chooses** profiles have the switch on and start with an empty
  allowlist. Thinking can inherit the session level or use a pinned level from
  `off` to `max`.
- **Description** — paid for on every turn of every session, so the page counts
  the characters and warns past 200.
- **Prompt** — appended to the child's system prompt.
- **What the model sees** — a preview of the tool description, with disabled
  agents omitted. Pi refreshes the description when a session starts. The tool
  reads the saved profile settings on every delegation.

**Save** changes only the five keys Orbit owns (`name`, `description`, `model`,
`thinking`, `tools`) and the prompt. Comments, key order, another extension's
`memory:` or `skills:` keys, and the rest of the file survive byte-for-byte. If
the file changed on disk since it was loaded, the save is refused until you
reload — an external edit is never clobbered silently.

| Row | Action |
|---|---|
| builtin | **Disable** (the model stops seeing it; the shipped file is untouched) |
| your file | **Delete**, with **Undo** restoring the exact bytes |
| your file that shadows a builtin | **Reset to builtin** |
| any | **Duplicate** (starts a `<name>-copy`), **Reveal file**, **Open in editor** |

The page saves changes to Orbit-only model overrides in `subagents.json`.
Editing only these settings leaves the agent’s Markdown file intact. Other
changes to a builtin’s profile create `~/.pi/agent/agents/<name>.md`, which
shadows the shipped definition for Orbit and `pi-subagents`. The page labels that
row *modified*.

### When another extension provides `subagent`

Orbit's tool is named `subagent`, and a session can only have one. If something
else already registered that name — usually the `pi-subagents` package — Orbit
stands down instead of colliding, and the page says so in a banner above the
list, naming the file that owns it. The model then calls that extension's tool.

The page stays editable in that state on purpose: agents are markdown files in
`~/.pi/agent/agents/`, and the extension that owns the name reads the same
directory. The model override switch and allowlist are specific to Orbit’s tool.
Turn the other extension off under **Settings → Plugins** to use Orbit’s tool again.
The banner clears at the next session.

## Running the checks

```sh
node --test contrib/orbit-subagents-extension/*.test.mjs
node --test contrib/orbit-guard-extension/*.test.mjs
cargo test -p orbit-pi --bin orbit-pi bundled_extensions
```

## Current state

The delegation tool, Settings → Subagents, and inspectable child transcripts
are shipped. Profiles support inherited or fixed default models and a separate
allowlist for per-task overrides. The original design is in
[`docs/plans/subagents.md`](../../../docs/plans/subagents.md).
