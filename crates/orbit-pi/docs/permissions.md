# Permissions — per-command and per-agent rules

Orbit stores each session's access mode in `~/.orbit-pi/access-sessions/`. The
mode decides whether a whole class of tool call asks first. Rules express
exceptions such as “`bash` may run, but `rm` must ask” and can apply per subagent.

Settings → **Permissions** writes the missing layer to
`~/.orbit-pi/access-rules.json`. The bundled guard extension
(`contrib/orbit-guard-extension/`) reads that file **fresh on every tool call**,
so a saved rule applies to running sessions with no restart.

## The page

One row per kind of tool call, four states each:

```
Applies to   [Every session] [Main sessions only] [scout] [worker]

Commands   bash, powershell, shell, exec, terminal      → Ask
  [Inherit] [Allow] [Ask] [Deny]                    + Add pattern
  "git status*"                                          → Allow
    [Allow] [Ask] [Deny]                                   Remove
  "rm *"                                                 → Deny
    [Allow] [Ask] [Deny]                                   Remove
```

- **`Inherit`** stores nothing: the row resolves to the access mode's default,
  which the `→ …` label names. Choosing `Allow`/`Ask`/`Deny` stores an explicit
  rule, and choosing `Inherit` again deletes it, so the file only ever holds
  decisions a person made.
- **The `→ …` label** is what the guard will actually do: the most specific scope
  with a matching rule (page scope, then `any`), then the mode's default.
- **A pattern** narrows one kind to the calls it matches — commands for
  `Commands`, paths for file tools, URLs for fetches, the tool name for MCP. It
  carries its own three-state control.
- **The scope chips** switch the whole page between every session, main sessions
  only, and one subagent. There is no second editor and no separate per-agent
  page.
- **Under Full access** the main session skips the rule table. Child tool
  ceilings, child Deny rules, and workflow restrictions still apply. Stored rules
  reappear when the mode is confined again.

This page is a *guard*, not a sandbox — the same disclaimer as the access modes.
It changes when Orbit asks; it cannot stop a process that has already been
allowed to run from doing something else.

## A rule

```json
{ "scope": "any", "target": "exec", "pattern": "rm *", "action": "deny" }
```

A rule is written by the page, but the file is plain JSON:

| Field | Values |
| --- | --- |
| `scope` | `any` (every session) · `session` (main sessions only) · `agent:<name>` (one subagent) |
| `target` | `read` · `edit` · `exec` · `net` · `mcp` · `delegate` · `other` · `any` (`any` is for hand-written rules; the page lists the families) |
| `pattern` | A glob with one metacharacter: `*` matches any run of characters. Empty matches every call of the family. |
| `action` | `allow` (run it) · `ask` (confirm it) · `deny` (refuse it) |

The families are the guard's own classification, so a rule can never name a
category the decision table does not understand. `net` (`webfetch`,
`websearch`) is its own family because a network request can disclose data or
have external effects. Auto Review reviews these calls by default.

### What the pattern is matched against

The text the approval bar would show, so "what I read is what the rule matches":

- `exec` — the command;
- `read`, `edit` — the path (falling back to a search pattern);
- `net` — the URL or query;
- `mcp`, `other` — the tool name and its arguments;
- `delegate` — the task text.

Three consequences worth knowing:

1. **Anchored.** `git status` does not match `git status --short`; write
   `git status*`. `*` spans `/`, so `*.log` works for a path.
2. **Literal otherwise.** `.`, `(`, `[` and friends are literal characters, not
   regex syntax.
3. **Different binary, different text.** `/bin/rm -rf x` is not `rm -rf x`.

## Precedence

0. **Full access skips the rule table.** A matching child Deny still blocks.
   Use a confined mode such as Supervised, Auto-accept edits, or Auto Review
   to apply Ask rules.
1. The subagent **ceiling** — derived from the agent's `tools:` line — is
   enforced first. No rule can widen it.
2. Then scopes, **most specific first**: `agent:<name>` (only in that child),
   then `session` (main sessions only), then `any`. The first scope with a
   matching rule decides.
3. Inside that scope: `deny` beats `ask` beats `allow`.
4. No matching rule ⇒ the access mode's default for that family.

A rule therefore both narrows and widens: a subagent-scoped `allow` can loosen
a broader `ask`, and an `agent:worker` `deny` cannot be overridden by anything
broader inside a confined mode.

## Two safety behaviours

- **An `allow` rule never covers a compound command.** `ls` may be allowed;
  `ls; rm -rf build` is not, because the pattern described the whole line and
  only the first command is checked by eye (`[&|;<>`\n]` or `$(` anywhere in
  the command is compound). `ask` and `deny` rules *do* apply per segment, so
  `cd x && rm -rf y` still hits `rm *`.
- **Child approvals use the parent's approval bar.** A local Build child can
  relay a call for one-time approval when the parent has a UI. The bar names
  the child and shows the applicable restriction when policy requires approval.
  Without a relay, a call that needs approval is blocked. Parent coordination
  tools such as `todo` are filtered from the child's active tool list before
  a run and blocked by the call guard.

## Auto Review

Select **Auto Review** from the composer or the Permissions baseline for a
local main session. Settings → Permissions shows the independent review model
picker while that session is in Auto Review. Switching access modes keeps the
saved model. In Build, Auto Review makes the same tool families available as
Full access. The default exemption applies to Pi's registered core read tools
and exact inspection commands such as `pwd` through Pi's core `bash` tool.
An extension or SDK tool that uses the same name goes through the normal
review path. File changes, network calls, and other unverified calls can go to
the reviewer. Explicit Ask still prompts you and
Deny blocks the call. Plan and Ask retain their read-only limits, remote
sessions stay Supervised, and child tool ceilings still apply.

A local child that inherits Auto Review can use the parent's reviewer across
Build, Plan, and Ask workflows as well as resumed sessions, mid-run Steer and
Follow-up messages, and Retry/Continue turns. When a delegated child runs in
another working directory, the reviewer receives `subagentCwd` so it can verify
whether the user authorized working in that path. A missing per-session access
mode falls back to Supervised.

Every tool call that requires approval in Auto Review (unless matched by an
explicit Ask or Deny rule) is forwarded to the configured review model along
with the active user request text from the session branch, the active workflow
mode, attachment presence, and tool arguments (with raw base64 image payloads
replaced by size-free placeholders). An exact `ALLOW` applies to that single
call; any other reply or failure falls back to manual approval and displays the
reviewer's complete visible explanation as scrollable plain text. Virtual
models are unsupported for Auto Review; choose a nonvirtual model in
Settings → Permissions.

The sidebar’s **Approval history** lists every recorded approval across shell
commands, file edits, network requests, MCP tools, and custom tools, including
the tool name, subagent name (when delegated), full command or JSON arguments,
reviewer model and expandable opinion, and escalation chain (`auto_allowed`,
`Auto Review → Manual`, `manual`, `cancelled`, `superseded`). Older entries
keep their original fields. If a refresh fails, the page shows a notice and
keeps the previously loaded entries visible.

## Storage and failure behaviour

`~/.orbit-pi/access-rules.json` is written only by the app
(`crate::permissions::Rules::save`: temp file + rename, owner-only `0600`) and
read only by the extension. The extension's own "Always allow this tool" grants
stay in `access-allow.json`, written only by the extension, so there is never a
two-writer race on one file.

A missing file means **no rules**, as on first launch. An unreadable or
malformed file, including an invalid rule or pattern, blocks tool calls until
`access-rules.json` is repaired. This applies even in Full access: the guard
cannot safely determine which rules were intended. The app stores at most 200
rules and truncates patterns to 200 characters when creating them.

## Where the code lives

| Path | Role |
| --- | --- |
| `crates/orbit-pi/src/permissions.rs` | The rules model, the file, the mode defaults table, validation |
| `crates/orbit-pi/src/app/permissions_ui.rs` | Settings → Permissions: baseline select, scope chips, one row per family, pattern rules + inline form |
| `contrib/orbit-guard-extension/policy.js` | The enforcing copy: `classify`, `defaultAction`, `ruleDecision`, `decide` |
| `contrib/orbit-guard-extension/index.js` | Reads the rules and the agent name, blocks on `deny`, prompts on `ask` |

`permissions.rs::Target::default_action` and `policy.js::defaultAction` are the
same table written twice — the app cannot import the extension. Both have tests
asserting their own copy; change one, change both.
