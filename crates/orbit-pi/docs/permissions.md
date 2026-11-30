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

A local Build child that inherits Auto Review can use the parent's reviewer.
The guard requires the same parent session and active user run that launched
the child (including across mid-run Steer and Follow-up messages), with
original text captured before Pi's prompt expansion. When a delegated child
runs in another working directory, the reviewer receives `subagentCwd` so it
can verify whether the user authorized working in that path. Missing or stale
intent falls back to the parent's approval bar. A missing per-session access
mode falls back to Supervised.

For eligible reviews with user text, the selected model provider receives the
proposed tool arguments and the verified text of the active user request
(including mid-run Steer and Follow-up messages, and across Retry/Continue in
the same session). If
the prompt includes images, the provider receives an attachment flag. Images
and assistant summaries are excluded. If the reviewer needs to see an image
to verify a call, it should ask for manual approval. For image-only prompts,
the reviewer receives the tool name and attachment flag, with the arguments
withheld. Any `ALLOW` for an image-only prompt still requires manual approval.
Otherwise, an exact `ALLOW` applies to that single call. The guard rechecks the
active access mode, workflow, rules, and saved model before using a verdict.
Only Auto Review uses the saved model.

The approval bar shows the reviewer's full visible reply as scrollable plain
text. Skipped, failed, and empty reviews show a localized explanation.
Virtual models are unsupported for Auto Review.
Choose a nonvirtual model in Settings → Permissions to use the reviewer.
Expanded and unverified input still require manual approval. The guard skips
sending evidence containing recognized credentials, configured secret values,
or image payloads. Other secrets may appear as ordinary text, so use manual
approval for sensitive requests. Tool arguments that exceed the
24,000-character evidence limit require manual approval. Auto Review cannot
authorize a call from partial evidence.

The sidebar’s **Approval history** lists the recorded disposition and human
choice, when available. New shell approval records include the full command as
plain text. Orbit shows `[…]` instead of the command when its evidence check
finds recognized credentials or configured secret values. Older entries keep
their original fields. If a refresh fails, the page shows a notice and keeps
the previously loaded entries visible.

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
