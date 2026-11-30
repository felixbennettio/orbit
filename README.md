# Orbit PI

[![CI](https://github.com/imrj05/orbit/actions/workflows/ci.yml/badge.svg)](https://github.com/imrj05/orbit/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.94%2B-orange.svg)](https://rustup.rs/)

![Orbit's banner: the headline "A native workbench for the pi coding agent", the tagline "Chat, review, and commit in one window — the same sessions as the terminal", and macOS, Windows, and Linux listed, beside a screenshot of Orbit's New task page with its projects sidebar, an orbit workspace picker, and the composer set to Build, deepseek-v4.1-flash:1017, and High thinking.](marketing/public/app-preview.webp)

**Orbit Pi** is a native desktop workbench for the [pi coding agent](https://github.com/earendil-works/pi) — a chat-style GUI rendered entirely in Rust on GPUI, the GPU-accelerated UI framework Zed is built on. It speaks the pi CLI's RPC protocol directly over stdio: no browser, no webview, no Node.

Sessions you create in Orbit and in the terminal are the same sessions (`~/.pi/agent/sessions/`), managed by pi's own session manager.

## Screenshots

A live session — streaming transcript, tool rows, and the composer:

![A completed Orbit session: the agent's summary of the open-in options change and a Changed 3 files card with per-file line counts, above the composer.](marketing/public/screens/session.png)

Usage — requests, tokens, cost, and cache, read from your own sessions; point at any
summary sparkline to read that day across the whole row:

![Orbit's Usage page with request, token, cost, and cache metrics above a tokens-over-time chart.](marketing/public/screens/usage.png)

| New task | Review |
| --- | --- |
| ![Orbit's new-task page with a workspace picker above the composer, and the workflow mode, model, and thinking level set in the composer.](marketing/public/screens/new-task.png) | ![The Orbit Review panel open beside a session, showing a selected file's diff on the left and the changed-file tree on the right.](marketing/public/screens/review.png) |
| **Git** | **Providers** |
| ![Orbit's Git page listing changed files with line counts and a commit box.](marketing/public/screens/git.png) | ![Orbit's Providers page listing built-in and custom providers with auth status and model counts.](marketing/public/screens/providers.png) |
| **Plugins** | **Skills** |
| ![Orbit's Plugins page listing installed pi packages with update and remove actions.](marketing/public/screens/plugins.png) | ![Orbit's Skills page listing project and global skills with the selected skill's SKILL.md rendered on the right.](marketing/public/screens/skills.png) |
| **Models** | **Appearance** |
| ![Orbit's Models page listing models grouped by provider with context sizes and favorite toggles.](marketing/public/screens/models.png) | ![Orbit's Appearance settings with the theme galleries, accent swatches, language, and background controls.](marketing/public/screens/appearance.png) |
| **General** | **Agent** |
| ![Orbit's General settings showing the connected pi agent, the local session store, the workspace, and notification toggles.](marketing/public/screens/general.png) | ![Orbit's Agent settings with follow-up delivery, auto-compaction, auto-retry, and session titles.](marketing/public/screens/agent.png) |

## Features

**Chat and transcript**

- **API retry recovery** — after a failed retry settles, Continue drafts a new message using the current session history when the composer and queue are empty. Copy diagnostics shares the retry outcome and any available attempt count.

- Chat-style agent sessions — composer with model selection, thinking effort, follow-up queueing, mid-run steering, cancel, and streaming replies
- The idle send control expands to name its action when a draft is ready; Reduce Motion shows the final state immediately.
- Tooltips and update-notice actions use subtle transitions that respect Reduce Motion.
- **Pages and Settings sections arrive instead of appearing.** Files, Git, Usage, Worktrees, an expanded terminal and each Settings section fade their content in over the card's own canvas; the card and the Settings nav never move, and Reduce Motion paints the page at once.
- **Panels that slide instead of snapping.** Opening or closing the sessions sidebar, Review (or a subagent tab), the Explorer or session details eases that panel's own width, and the bottom terminal its own height, with the chat taking the space back on the same curve. A panel can be caught mid-slide and reversed — it resumes from the width on screen rather than jumping — and a closed dock leaves the tree entirely. Reduce Motion takes the end state on the frame it changes.
- **Subagents beside the chat** — open a delegated child from its card as a tab in the right pane next to Review and watch its own transcript stream live: what it reads, runs and thinks, and its answer, drawn like the main chat. Each tab shows the child's state (running, done, failed), same-named agents are numbered, tabs follow their session, and a pane you hid stays hidden when you come back
- Transcript text selection like Pi's TUI: drag across messages, double-click a word (paths, `snake_case` and `kebab-case` select whole), triple-click a wrapped line, and drag after either to extend by words or lines
- A send is in flight from the keystroke: pressing Enter flips the composer to Stop and starts the live “Working for…” row at the send, instead of waiting for pi’s first streamed token. A second Enter queues a follow-up rather than racing a second prompt, and a prompt pi rejects unwinds that state
- **Enter behavior** — Settings → Agent → Behavior picks what Enter does: queue a follow-up (default) or steer the running task. Alt/Option+Enter uses the other mode, and ⌘⇧Enter / Ctrl+Shift+Enter always steers; the composer shows platform-aware keycap hints during a run
- **Spelling marks in the composer** — misspelled words get a wavy underline once you pause typing, the way a native text view marks them, and right-clicking one offers the checker's suggestions plus **Learn spelling** (Settings → Agent → Check spelling turns it off). The checker skips what is not prose: fenced and inline code, paths, identifiers, commands and `@`-mentions, so a prompt is only marked where it reads as English. No auto-correction, and no grammar checking — a prompt is mostly imperatives and code, which Apple's grammar checker flags even when it is right. macOS only
- Compact hints immediately left of the context-window indicator show both sending modes while the agent is working. Steering takes effect after the current response and tools finish; idle Enter sends normally, and Shift+Enter inserts a new line
- **Edit queued messages, or send one now** — the queue bar above the composer gives every pending steer and follow-up its own **Edit** (inline field, ⏎ saves, Esc cancels) and **Send now**, which moves that message to the front of the steering lane so pi delivers it before the next model call
- **Workflow modes** — scope a session to **Plan**, **Build**, or **Ask**: Plan and Ask are read-only (write tools disabled, bash gated), so you can explore and plan before switching to Build
- GPU-rendered transcript — virtualized so cost is independent of message count, with stick-to-latest streaming and coalesced commits
- GFM markdown and syntax-highlighted code; highlighting is paint-only so streaming code blocks never reflow. Markdown images (issue and PR bodies, agent replies) load inline over HTTPS at their own size, scaled to the column; an image that cannot load shows its alt text and an **Open** action for the browser
- **Mermaid flowcharts drawn natively** — a `flowchart`/`graph` fence paints as a real diagram
  (GPUI paths and text, no webview), `subgraph` groups included, with the copyable source one
  click away; every other Mermaid diagram type keeps the honest source block instead of a fake
  preview
- Click a Markdown file link to open it in the workspace’s preferred editor. Relative paths use the session’s working folder, including Git worktrees. Links also support `~/`, absolute paths, percent-encoded `file://` URLs, and line and column hints. Right-click to open, reveal, or copy the path. Remote sessions keep local file actions unavailable.
- In-transcript find (⌘F) and a full-window image lightbox
- **Session details side panel** — the top bar's `ⓘ` chip opens an inspector in the right dock — rename (or generate a title), the machine, folder and branch, model and thinking level, context usage, activity (prompts sent, replies received, tool calls and failures), session token and cost totals, working-tree changes with Review / Commit, and the copyable session id and file shown in full — beside the chat, sharing it with Review and the Explorer
- Save any settled response as Markdown from its footer, or export the **visible transcript** from the command palette. Both use a native save dialog and refuse to overwrite files. Exports omit thinking, tool output, and image data; the visible transcript may omit earlier history after compaction
- **Compressed image attachments** — images you attach or paste are downscaled and re-encoded at ingest (1400 px longest edge, 512 KiB base64, JPEG; transparency keeps lossless WebP), so a large screenshot no longer bloats the prompt or the session history; the status line reports the before/after size
- **An attachment tray for images, files, and long pastes** — every queued item is one chip above the input showing what it is (image thumbnail or file-type badge), its name, its size or line count, and its own remove button; two or more chips add a count header with **Clear**. Dropping or picking a non-image file, or pasting one copied in macOS Finder or Windows Explorer, queues it as a file chip instead of splicing a path into the sentence, and on send it folds into the prompt as an `@path` mention the agent opens with its tools. The sent message shows those files as the same chips under the bubble (the path stays selectable), so a reloaded session looks like the live send. Pasting an image file copied in Finder or Windows Explorer attaches its contents rather than its file icon. On Linux, file URI lists exposed as clipboard text are supported; file-only clipboard offers are not yet supported. The **+** menu picks several images or files at once. All three kinds share one eight-item budget
- Tool activity — bash, edit, read, and thinking rows drawn natively, expanding into Arguments/Output cards with per-section copy

**Sessions**

- Grouped by project, persistent, reopenable, and cross-workspace — or listed **By date** (Pinned, Today, Yesterday, This week, This month, Older) from the sidebar view menu
- **Agent on a VPS over SSH** (*Experimental*, tagged so in Settings and the Work in picker) — add a server in Settings → Remote hosts (SSH host or `~/.ssh/config` alias, optional user and port, remote directory, and a **Test connection** that checks ssh, the directory and `pi` without changing anything), then pick it in the new-task page's **Work in** picker (its **Remote** section; **Add remote host…** there opens the same form) and pi runs there — or use **Add this project to a server…** to clone the current project there with the server's own git and copy its `.env` files, its RPC carried over ssh's stdio. Agent only: Files, Git, Review and the Explorer stay off for a remote session, the access guard is installed on the host, and the host's mode is pinned to Supervised. Tries SSH keys first and asks for the password in a masked dialog when the server wants one (kept in memory only; macOS and Linux). Needs `pi` on the host's login PATH
- Search sidebar sessions with **⌘⇧F** (**Ctrl+Shift+F**); the empty input also shows the command palette shortcut **⌘P** (**Ctrl+P**)
- Session rows keep titles, prompt previews, age/status, and branches; the open session's row adds `↑n`/`↓n` against upstream, and every row's hover card carries the folder, branch, divergence and provider/model marks. Tinted project marks, semantic status badges, a monochrome branch glyph, one title weight, and a neutral selection fill with a distinct focus outline make the list easier to scan; flat and date lists name each row's workspace and branch, a grouped row adds that line only when its folder differs from the header's, and the section label shows how many sessions it lists
- Session hover and keyboard preview cards use viewport-bounded, scrollable layouts with aligned metadata columns; full paths, branches and all provider/model labels wrap without truncation. A short pointer handoff grace keeps the card open while moving from its row to scroll the details
- **Show first message** in the sidebar view menu toggles prompt previews in grouped and flat lists; off by default and remembered across restarts, without hiding other session metadata
- Orbit-owned project list: **New project** (beside **New session** on the sidebar row under search, and in the command palette) adds a folder to the sidebar without starting a task, **Rename…** gives a project a sidebar name without renaming its folder, **Delete project** drops the row without touching pi's sessions, and **Delete project & files** asks once (naming the folder) and then trashes it — refused for a filesystem root, the home folder, a folder holding another project, or a folder a live task is still using
- Sort projects by last activity, recently added, name, or session count
- Reorder projects by dragging a project header onto another one, with **⌥↑** / **⌥↓** from the keyboard cursor, or **Move up** / **Move down** in the header's ⋯ menu — the move edits the displayed order and switches the sort to manual so it stays put. Session rows rearrange the same way inside their own project (drag, **⌥↑** / **⌥↓**, or the row menu), with a newly created task still appearing at the top of its group
- Rename, pin, clone, branch from an earlier message, or delete sessions (including the open one, once its run has stopped), and copy a session id; pinned sessions sort first — right-click a row for its actions
- Address sessions by position — **⌘1…⌘9** (**Ctrl+1…9**) opens the Nth visible session; hold ⌘ (Ctrl on Windows/Linux) to reveal its shortcut in the sidebar. **Ctrl+Tab / Ctrl+Shift+Tab** cycle them
- Sessions written by the CLI or another window refresh the sidebar live
- Active and parked runs use per-process heartbeats to surface responsive stalls, confirmed finalization, or an unresponsive Pi process. Orbit can recover a missed settle when Pi 1.6.1 confirms the run has finished and no work remains. An unanswered Stop closes the run and can reconnect to its saved session, keeping drafts available without resending prompts.
- Execution status for sessions observed during this app launch — Running, Waiting for approval/input, Retrying, Compacting, Completed, Failed, Stopped, Disconnected, or Idle. Open and background sessions use the same real pi events; outcomes remain after reading and switching. Historical or externally written sessions get no guessed status
- A turn that ends while you are elsewhere leaves a separate unread mark on its row (a green eye plus "Needs review", or a red cross with a corner dot when it failed) until you open it in the foreground. Reading spends the mark and leaves the Completed/Failed state behind; unread and waiting sessions remain visible under collapsed project groups
- Native approvals and input dialogs stay pending when you switch sessions, and return with their answers intact when you reopen the session
- Background turn notifications — a desktop banner and alert sound when the window isn't frontmost, an in-app toast otherwise, and a heads-up when a run is waiting on an extension dialog

**Safeguards**

- **Explicit project trust** — unknown workspaces start with `--no-approve`: project settings, extensions, skills, and MCP servers stay off and MCP secrets are withheld. A native dialog remembers **Trust workspace** or **Continue untrusted** by canonical local folder or remote account+directory; **Trust workspace…** in the command palette revisits a denial. Delegated children inherit trust and MCP secrets only in that same canonical workspace
- Access modes — Supervised, Auto-accept edits, Auto Review, and Full access, chosen per session from the composer or Settings → Permissions
- Enforced by a bundled pi extension that hooks `tool_call` and confirms mutating calls the mode does not auto-approve
- An inline bar above the composer offers **Allow once / Always allow this tool / Deny** (↑ ↓ ⏎ esc), with the allowlist recorded per mode
- **Auto Review** uses the Auto-accept edits baseline and reviews default approval requests in local main sessions in Build. Choose the independent review model under Settings → Permissions. Its provider receives tool arguments and the latest user text. Explicit Ask and uncertain outcomes go to the approval bar. The approval bar shows the reviewer’s complete visible explanation as plain text. Deny blocks the call.
- **Approval history** in the sidebar shows reviewer decisions and recorded human responses, including approvals relayed by subagents. The Pi conversation stores UTC timestamps, reviewer models when invoked, fixed reason labels, and full shell commands when the guard finds no recognized credentials or configured secret values.
- **Permissions** — one row per tool family (commands, edits, reads, fetches, MCP, delegation, other) with `Inherit · Allow · Ask · Deny`, the resolved value shown beside it, and pattern rules beneath (`rm *` → Deny). Switch the scope between every session, main sessions only, or one subagent. Full access still means full access: it is answered before the rules, so nothing asks and nothing is refused there. "`bash` may run, but `rm` asks" needs no mode change; a subagent has no approval window, so its rules are what let a worker use a command at all
- A confirmation guard, not a sandbox — pi ships no sandbox, and Orbit does not add one. Permission rules change when Orbit asks; they are not a shell parser, so a chained command is never auto-approved by an `allow` rule
- **Subagents** — the model can delegate a scoped task to a child `pi` process with its own context window and get back a short report plus its cost. Children follow the parent’s access live by default. Settings → Subagents can set custom access per profile and allow per-task model overrides for the exact Pi models you check. The child’s tool ceiling and Plan or Ask restrictions still apply. Cross-workspace children never inherit project trust or MCP secrets
- **Read-only workflow enforcement** — Plan and Ask check every stage of static Bash chains and pipelines, including `cd` to a literal directory and input-only file redirects. They block runtime expansion, write redirects, and mutating utility options and subcommands. MCP, custom, and orchestration tools are denied by default even under Full access. Invalid persisted mode state falls back to the session's own branch record instead of silently becoming Build
- **Network and updater bounds** — quota credentials go only to exact official HTTPS origins; clone URLs lose embedded credentials before remote use; avatar responses have HTTPS, timeout, redirect, and size limits. The updater uses an owner-only scratch root and extracts the same open artifact whose signature was verified

**Review and Git**

Settings → **Git Accounts** inspects local Git author settings, generic and host-scoped credential helpers, SSH agent fingerprints and conventional public-key file presence, remote hosts and the GitHub CLI version without managing credentials. Git author identity is not authentication; a helper or loaded SSH key does not prove that a valid credential exists or that a remote accepts it. Remote access is not tested. The page does not run `gh auth status`, since it can contact hosts and refresh credentials, so GitHub CLI authentication remains unknown. An optional **Check for updates** action anonymously checks the latest stable GitHub CLI release and shows manual update commands; ordinary status refresh stays offline and Orbit does not run the update. Public-key file detection checks conventional names without opening their contents on Unix; it is unavailable on Windows. Environment-variable indicators reflect only Orbit’s process environment, which may differ from your terminal. Resolve authentication problems manually with your existing tools; credentials may be expired or lack permissions.

- Review side pane with selectable sources — **Last Turn** (exactly what one agent turn changed, from per-turn checkpoints), Uncommitted, Unstaged, Staged, Committed, and Branch; changes arriving during a refresh trigger a follow-up read
- Diff view controls: collapse or expand each file, wrap or pan long lines, unified or side-by-side rows, docked / full page / minimized, a changed-file count with previous / next arrows and the reader's place among the files, and full keyboard operation (Tab focus stops, arrows, `n` / `p` between files, `[` / `]` between hunks)
- In a local folder outside Git, the Git page offers **Initialize Git repository** and **Choose Git repository…**. Orbit remembers the chosen working tree for that workspace, shows its path on the Git page, and lets you change it or return to the workspace folder. The choice applies to the Git page and its GitHub activity. **Fix with agent** and **Review with agent** draft a new task in that repository. Files from a different checkout open in the system’s default app. On SSH sessions, Git shows the host’s repository, branch, upstream, changes, and last commit in a read-only view.
- Git page for Changes / History / Graph / Stashes (an opened commit shows its files, author and committer, and — with `gh` — its pull request, who merged it, and its CI checks): staging, commit (⌘↵), stash push/pop/apply/drop, sync, push (including force-with-lease), pull, fetch, merge, and rebase, with recovery actions for rejected pushes and conflicts
- The commit bar's **Generate** button has its own model picker — a searchable chip beside it — so commit messages can run on a different (or smaller, local) model than the chat session, with **Active session model** restoring the default
- The sidebar's Git button marks changed files and issues or pull requests opened since you last looked (with `gh`; Settings → Privacy turns the GitHub check off), and the Git page's tabs show those counts
- Git page's Issues and Pull requests tabs through `gh`: browse and filter, file issues and PRs, comment, apply labels, close/reopen, review, merge, and check out a PR's branch — with repository templates and an AI **Generate** action that drafts a title and body from the branch, its commits, optional notes, and the repo's own template
- Git worktrees as first-class workspaces — a Worktrees page lists and creates worktrees (`repo/.wt/113` → `feature/issue-113`), opens them as the active workspace so the Explorer, terminal, Git page, Review, and agent all run there, and supports rename / move / lock / remove / prune / repair
- The status bar's **Work in** chip (in a repository) and the new-task page's folder chip both name where the task runs. In a session the chip lists only that place (the current checkout, or its worktree); on the new-task page it offers the **current checkout**, a **new worktree** (quick create), an **existing worktree** from a searchable flyout (**Existing worktrees ›**), or a **remote host** from Settings → Remote hosts, with **Choose folder…** for any other local directory outside a repository. Renaming, moving, locking and removing worktrees and repository cloning stay on the Worktrees page
- An optional per-repository setup script runs asynchronously with `ORBIT_ROOT_PATH` and `ORBIT_WORKTREE_PATH`

**Explorer and Files**

- Project panel (⌘⇧E, or its own folder button in the top bar) — a gitignore-aware workspace tree with indent guides, expand/collapse, filter, hidden-files toggle, devicons, `M/A/D/R/U` git badges, and keyboard navigation
- The tree is walked *and* built on a background executor, so opening a very large workspace — including a folder with tens of thousands of files in one directory — never blocks a frame; a workspace switch retires a walk still in flight and its result is never shown over the newer one
- File operations from the tree: new file, new folder, rename, and delete to Trash, plus open / reveal / copy path actions
- Files page with a tab strip and an editor for the active workspace: syntax-highlighted editable buffers, Markdown Edit/Preview, images, debounced autosave (and ⌘S) with dirty/saving state, and honest read-only guards for binary, oversized, truncated, and non-UTF-8 files

**Terminal**

- Integrated terminal (⌘J) — a real login shell in a resizable bottom panel, built on `alacritty_terminal` for PTY and VT/ANSI emulation and rendered natively by GPUI: scrollback, click-drag selection (⌘C/⌘V), bracketed paste, a blinking cursor, a per-theme ANSI palette, and restart; the shell follows the active workspace
- **Terminal tabs** — ⌘T opens another shell in the current workspace, ⌘W closes the active one (the panel closes with its last tab), and ⌘⇧] / ⌘⇧[ (**Ctrl+Shift+] / Ctrl+Shift+[**) step between tabs
- The tab chords are scoped to the terminal, so Ctrl+Tab still reaches the shell. On Windows and Linux, where Ctrl+T and Ctrl+W belong to the shell, the tab chords are Ctrl+Shift+T / Ctrl+Shift+W
- A background tab keeps its PTY alive, so a build left running in one tab keeps running while you work in another, and switching sessions no longer kills the shells
- Each tab carries its login shell’s mark (zsh, bash, fish), with the shell name and start directory on hover

**Workbench**

- Usage, skills, plugins, models, providers, MCP, appearance, and agent/runtime settings, backed by pi's on-disk data; Settings uses the shared UI type and control scale and keeps navigation scrollable in short windows. Tab reaches the section list; arrow keys move focus and Enter opens a section.
- **Pi network defaults** — Settings → Runtime edits the preferred model transport, HTTP and WebSocket timeouts, and agent retry attempts and delays for local Pi. Changes are shared with the CLI and apply on the next Pi process start. Trusted project settings can override the defaults.
- **MCP** — manage pi's MCP servers (global and per project) in Settings → MCP: add / edit / validate, a `${NAME}` secret store, live status and tool lists from `pi mcp list --json`, and applying changes by respawning pi with the session preserved
- Providers — pi's live catalog plus custom endpoints (`models.json`), with API-key or OAuth sign-in and usage meters; connected and unconnected providers are rows on two grouped boards, and clicking a row opens its actions and its models as click-to-select chips (selected = offered by the composer's picker, context window where pi reports one, Hide all / Show all beside the count, and a per-provider **Search models…** field for model ids and names); the row's **Models**/**Configure** dialog edits the ids, endpoint and key without repeating the list. **Accounts** keeps more than one login per provider: each extra account is its own provider row (`ChatGPT (Codex) · Work`) with its own sign-in, and every account is usable in every session at once from the model picker
- Plugins — install pi packages from npm, git, or a local path, global or per project; update checks and update/remove in place
- Models — read from pi's own runtime, with a **default session model** and thinking level (Settings → Agent) applied to every new session; the choice lives in Orbit's own store and leaves pi's global settings alone
- **Auto session titles** — Orbit names untitled local sessions from their first exchange and refreshes its own titles when the topic changes substantially. It preserves manual and older untracked titles. **Generate title** puts a session back under automatic title management. Choose the model or turn off automatic updates in Settings → Agent.
- **Report a bug** — Settings → Report a bug takes an issue type (bug / feature / other) and the bug context, then **Generate draft** writes the title and description with the active session model or a separately selected model
- It files the issue against the project with your build details attached (Orbit version, app ID, OS and architecture, install kind, pi CLI, and `gh` account): through the `gh` CLI when it is signed in, or as a prefilled GitHub new-issue page otherwise
- Screenshots attach too. They upload with `gh issue create --attach` when permitted; otherwise, if the CLI cannot upload them before creating an issue, the web form and saved screenshot folder open so you can drag them in
- **Project and session archives** — the sidebar's **Filter projects** control defaults to Active. Use Archived to restore projects from their menus, including projects with no sessions. **Archive all sessions** controls session visibility independently. Search and restore archived sessions in **Settings → Archived sessions**, even when their project is absent from the sidebar.
- **Privacy** — Settings → Privacy archives or deletes idle `pi` sessions on a schedule you choose. Nothing is uploaded
- **Star from About** — with the GitHub CLI signed in, Settings → About stars (or unstars) Orbit's repository with your own `gh` account on click; without it, the same Star button opens the repository in the browser
- Appearance — **Light / Dark / System** as a segmented control, one design system whose thirteen palettes (the Orbit family, Flexoki, Onyx and the near-black, lime-accented **Operational** pair) are picked from compact **Dark theme** and **Light theme** dropdowns (each option previewed by a small swatch in your accent) with one remembered choice each, an **Accent color** dropdown with colour dots, **built-in backgrounds** (gradients, a nature photo, anime-style illustrations and Hokusai / Hiroshige woodblock prints, one click each), **your backgrounds** (the pictures in your own `~/.orbit-pi/wallpapers/library/` folder, listed beside them and never bundled or uploaded), a customizable background (hero or full-window, with artwork effects, effect-intensity and pixel-size controls, and translucent surfaces), bundled interface fonts (including Onest), code fonts, sizes, spacing density, and **interface language** (English, 简体中文, 日本語, 한국어, Español, Français, Deutsch, Português do Brasil, Русский, Italiano, or the system language)
- The workbench uses softly rounded shared controls and cards, with frosted floating surfaces where supported and opaque fallbacks for accessibility and platform preferences.
- **Desktop background** — a frosted-glass window: the system blurs your desktop behind Orbit (macOS vibrancy, Windows Acrylic) with contrast-floored translucent panes on top; dark palettes only
- **Dithered Hero** in Settings → Appearance → Background applies a fine dither and a bottom fade to your chosen image on the new-task screen. **Bottom fade** also works with Full window wallpapers.
- Wallpaper artwork effects come alive: with **Dither**, **Halftone**, **ASCII** or **Scanlines** on, the new-task page's drifting field, monogram and sweeping light move over the picture in that effect's own style (flowing grain, breathing dots, changing glyphs, lines that swell and thin) on the new-task page. The field is kept light: 10 frames a second, still behind chats and pages, paused while Orbit is in the background, and frozen under Reduce Motion
- In dark palettes on macOS, floating surfaces (menus, pickers, popovers, tooltips, notifications, modals) are frosted glass over the workbench even with no wallpaper; Reduce Transparency or Increase Contrast restores solid cards
- With a full-window wallpaper, every page (Git, Usage, Files, Worktrees, the expanded terminal) and the Review / Explorer / session-details docks are frosted glass cards over the picture, with sticky diff headers frosting the code beneath them
- Tool-call, thought and delegation cards, code blocks and Mermaid diagrams in answers, and the Review / Explorer / session-details docks share one **inspector glass** material: frosted over a wallpaper, and in dark palettes over the bare workbench too, with a contrast-floored tint, no outline, a recessed code well and a quiet lift on an open tool or delegation card (light palettes, Reduce Transparency and Increase Contrast keep opaque cards)
- System follows OS appearance changes live; new installations use System, while existing theme choices are preserved. A palette changes colour, never geometry
- With no wallpaper set, the new-task page carries a living ordered-dither field with the app monogram screened into it: it follows the palette, drifts slowly enough to breathe instead of strobe, and freezes under Reduce Motion
- No telemetry: no analytics client, no identifier, and no queue (see [PRIVACY.md](PRIVACY.md))

**Native**

- A command palette (⌘P / ⌘K) and a registry-driven shortcut layer: the keymap, palette chips, and the Settings → Shortcuts reference all read from one command table, with Tab focus traversal, context-aware keys (review tree, pickers, dialogs), custom macOS window chrome, native dialogs, and reduce-motion
- Zed-derived, Orbit-adapted design tokens in `theme/tokens.rs` for spacing, type, controls, elevation and motion. Dynamic spacing follows UI font size and Spacing Density; other tokens use their own resolvers and preferences. Settings, usage, the sidebar, transcript chrome, pickers, modals, the Explorer, Git and terminal use the shared vocabulary.
- **Open in** — open the workspace in a detected editor or terminal right from the header, with each app's real icon
- macOS window handling — closing the window keeps the session, its pi process, and any running stream alive; clicking the Dock icon reopens that same session, and a run that settles with no window open still posts its notification. The window's frame, display, maximized state, and native fullscreen state are restored on the next open; leaving fullscreen returns to the remembered ordinary frame
- A first-run dependency check for `pi`, `node`, and `git` that reports anything missing with its install command
- Signed releases: macOS `.dmg` (signed + notarized, universal) and `.tar.gz`, Windows `.exe` / `.zip`, Linux `.deb` / `.tar.gz`, with signed in-app updates on every platform

### Linux updates

Extract the release tarball into its own `orbit-pi` or `orbit-pi-*` directory and run `bin/orbit-pi` there. Do not merge it into a shared prefix such as `~/.local` or `/usr`. The in-app installer only replaces a dedicated directory with the known release layout and no extra files or symlinks; on unsupported layouts the updater is normally disabled, so update manually or through your package manager. `ORBIT_FORCE_UPDATER=1` enables checking without installation for development. Existing tarball layouts remain supported. Keep personal files outside the install directory. Linux updates retain the old directory as a hidden `.orbit-pi*.rollback-*` sibling; after checking the new version, you may remove that backup yourself. Release packaging changes must update the updater's layout validation before adding files.

## Structure

```
┌───────────────────────────────────────────┐
│  Orbit (Rust) — GPUI, Metal-rendered UI   │
│  crates/orbit-pi                          │
│  window, transcript, markdown, workbench  │
└──────────────┬────────────────────────────┘
               │ newline-delimited JSON RPC over stdio
┌──────────────▼────────────────────────────┐
│  pi CLI (child process, per open session) │
│  pi --mode rpc — sessions, models, tools  │
└──────────────┬────────────────────────────┘
               │
┌──────────────▼────────────────────────────┐
│  ~/.pi/agent/ — sessions, config, usage   │
│  (same data the pi CLI uses)              │
└───────────────────────────────────────────┘
```

Orbit spawns the `pi` CLI as a child process per open session and speaks its RPC protocol: JSON requests on stdin, JSON-line events on stdout (text/thinking deltas, tool calls, question dialogs, settle signals). Everything user-facing is painted by GPUI on Metal — no DOM, no CSS, no browser engine. The agent runtime stays `pi` itself, so the model catalog, thinking levels, and persistence remain pi's own.

### Project layout

```
crates/orbit-pi/      The GPUI app — window, transcript, markdown, workbench
                      (src/ui/ is the component layer: one owner per element)
crates/orbit-rpc/     pi CLI RPC client (process lifecycle + JSONL protocol)
contrib/              Bundled pi extensions (access guard, auth/quota bridges)
scripts/make-dmg.sh   Build a signed .app + DMG (arm64 / universal)
assets/icons/         App icon (logo-icon.png source, icon.icns, icon.png)
marketing/            Next.js landing page
PRODUCT.md            Product definition, capabilities, constraints
INTENT.md             Architecture decisions + phase plan
AGENTS.md             Conventions for agents and humans working on this repo
PRIVACY.md            What Orbit does and does not send
```

## Roadmap

Orbit is a workbench, not just a chat window. The confirmed direction lives in
[PRODUCT.md](PRODUCT.md), architecture decisions in [INTENT.md](INTENT.md), and
shipped work in [CHANGELOG.md](CHANGELOG.md). Every unchecked item below is open
for a pull request — read [CONTRIBUTING.md](CONTRIBUTING.md) and claim the linked
issue before starting.

### Planned features

| Feature | Area | Description | Status | Tracking |
| --- | --- | --- | --- | --- |
| Workflow modes | Composer | Start a session scoped to **Plan Mode**, **Build Mode**, or **Ask Mode** instead of one undifferentiated chat. | Shipped | — |
| Follow-up on settle | Transcript | Show a queued follow-up inline once a run ends, not only in the compose queue. | Planned | — |
| Suggested follow-ups | Transcript | Propose 2–3 context-grounded next prompts as composer inserts after a run settles. | Proposed | [#10](https://github.com/imrj05/orbit/issues/10) |
| GitHub client | Workbench | Browse and manage remote commits, graph, issues, and pull requests in-app. | In progress — Issues and Pull requests ship with comments, reviews, merges, and branch checkouts; a remote-commits view remains open ([#8](https://github.com/imrj05/orbit/issues/8) closed for the issues/PRs half) | — |
| Pi extension support | Workbench | First-class list / install / enable / configure / debug of pi extensions, including community ones. | In progress — Plugins installs, updates, and removes packages; a dedicated extensions surface with enable/configure/debug is still open | [#7](https://github.com/imrj05/orbit/issues/7) |
| Global default model | Models | Pin pi's global default model and thinking effort from within Orbit. | Shipped — Settings → Agent sets the model and thinking level every new session starts on (Orbit's own store; pi's global settings are untouched) | [#9](https://github.com/imrj05/orbit/issues/9) |
| Voice dictation | Composer | Dictate prompts into the composer. | Planned | — |
| Diff review and terminal | Workbench | Inline diff review and an integrated terminal. | Shipped — Review pane with per-turn checkpoints and view controls, plus a login-shell terminal (⌘J) | — |
| Terminal tabs | Terminal | Run several shells in the bottom panel without losing the ones in the background. | Shipped — ⌘T / ⌘W / ⌘⇧] / ⌘⇧[, each tab holding its own PTY | — |
| Git worktrees | Workbench | List, create, open, move, lock, repair, and prune worktrees, and work in one as the active workspace. | Shipped — Worktrees page, this-device / remote-host **Work in** on the status bar and the new-task page, plus an optional per-repository setup script. Clone from URL is implemented (Worktrees page), with the Windows job-object cancellation path covered on the Windows CI leg; manual GUI verification remains. | — |
| Session retention | Workbench | Keep pi's session store from growing without bound. | Shipped — Settings → Privacy archives or deletes idle sessions on a schedule, alongside Orbit and pi scratch-file cleanup | — |
| Remote agent over SSH | Sessions | Run the agent on a VPS while Orbit stays local. | Shipped (agent only) — host picker, guarded launch, remote-aware chrome, Plan/Build/Ask and the default model on the host; each server's sessions in the sidebar (inside the local project's group when the host entry is linked to it), resumed on the server; remote file/Git views and the quota/title/subagent extensions on the host remain open. GUI and real-VPS verification remain | — |
| Parallel sessions | Sessions | Run multiple agents / sessions side by side. | Planned | — |
| Explorer gaps | Explorer | Quick-open, sticky scroll, and directory folding in the file tree. | Planned — expand/collapse, filter, hidden toggle, and git badges ship today | — |
| Markdown export | Transcript | Save the visible transcript or an individual response as Markdown. | In progress — response footer and transcript palette actions are implemented; GUI verification remains | — |
| Conversation fork/rewind | Sessions | Branch and rewind a conversation. | In progress — user-message rewind, response-footer fork picker, and a palette action create a new session and leave the old one in the sidebar. The response footer opens a chooser because pi forks before user messages; GUI verification remains | — |
| Scroll-perf measurement | Performance | On-device measurement of transcript scroll performance. | Planned | — |
| Design-system unification | Design | One token layer (colour, geometry, state, motion) across every surface, with the interaction-state and motion contracts enforced by scripts. | Done — see [DESIGN.md](DESIGN.md) and [docs/design-system-audit.md](docs/design-system-audit.md) | — |

### Contributor checklist

- [x] **Workflow modes** — Plan Mode / Build Mode / Ask Mode
- [ ] **Follow-up on settle** — show a queued follow-up inline when a run ends
- [ ] **Suggested follow-ups** — context-grounded next prompts ([#10](https://github.com/imrj05/orbit/issues/10))
- [ ] **GitHub client** — remote commits view (issues and PRs ship today)
- [ ] **Pi extension support** — a dedicated extensions surface; Plugins manages packages today ([#7](https://github.com/imrj05/orbit/issues/7))
- [x] **Global default model** — set the default model and thinking level for new sessions ([#9](https://github.com/imrj05/orbit/issues/9))
- [ ] **Voice dictation** — dictate prompts into the composer
- [x] **Diff review and terminal** — inline review plus an integrated terminal
- [x] **Terminal tabs** — several shells in one panel, background PTYs kept alive
- [x] **Git worktrees** — open a worktree as the active workspace
- [x] **Session retention** — archive or delete idle sessions on a schedule
- [ ] **Parallel sessions** — multiple agents / sessions at once
- [ ] **Explorer gaps** — quick-open, sticky scroll, directory folding
- [x] **Conversation fork/rewind** — branch and rewind a session
- [ ] **Scroll-perf measurement** — on-device transcript scroll benchmark

---

## Credits

Orbit leans on a lot of other people's work. The full license texts ship in
[NOTICE](NOTICE) and beside each asset in the repo.

**The agent**

- [pi](https://github.com/earendil-works/pi) by earendil-works. Orbit ships no
  agent of its own: the CLI is a separate program, installed separately, and the
  model catalog, thinking levels, tools, and session store are all pi's.

**Framework and libraries**

- [GPUI](https://github.com/zed-industries/zed) by Zed Industries (Apache-2.0):
  the GPU UI framework Orbit is built on, and where the spacing, type, elevation,
  and motion tokens in `theme/tokens.rs` come from.
- [Waku](https://github.com/egoist/waku) by egoist (MIT): the review diff, turn
  checkpoints, syntax highlighting, and localization patterns in
  `crates/orbit-pi` follow its approach.
- [alacritty_terminal](https://github.com/alacritty/alacritty) (Apache-2.0): the
  terminal's PTY, grid, and VT/ANSI parsing.
- [rust-i18n](https://github.com/longbridge/rust-i18n) (MIT): the lookup behind
  the app's ten locales.

**Icons**

- [HugeIcons](https://hugeicons.com) (MIT): the interface icon set.
- [Simple Icons](https://simpleicons.org) (CC0-1.0): the zsh, bash, and fish
  marks on terminal tabs.
- [Nerd Fonts Symbols Only](https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/NerdFontsSymbolsOnly)
  (MIT, Ryan L McIntyre) and the [devicons](https://crates.io/crates/devicons)
  crate (Apache-2.0): the file-type glyphs in the Explorer, composer
  attachments, and tool rows.

**Fonts**

Every family in `crates/orbit-pi/assets/fonts/bundled/` ships under the SIL Open
Font License 1.1: Anonymous Pro, Atkinson Hyperlegible, Cascadia Code, Commit
Mono, DM Mono, DM Sans, Fira Code, Fixel Text, Geist, Geist Mono, IBM Plex Mono,
Inconsolata, Inter, Iosevka, JetBrains Mono, Manrope, Martian Mono, Noto Sans,
Noto Sans Mono, Onest, Roboto, Roboto Mono, Source Code Pro, Source Sans 3, and Space
Mono. IBM Plex Sans and Lilex come from Zed's font set, also OFL 1.1.

**Marketing site**

Built with [Next.js](https://nextjs.org), [React](https://react.dev),
[Tailwind CSS](https://tailwindcss.com), [Base UI](https://base-ui.com),
[HugeIcons for React](https://github.com/hugeicons/hugeicons-react), and
[shadcn/ui](https://ui.shadcn.com) patterns. Sora and Geist Mono are served
through `next/font`. The Apple mark in the download buttons follows
[gilbarbara/logos](https://github.com/gilbarbara/logos) (CC0), and the Tux mark
comes from [tandpfun/skill-icons](https://github.com/tandpfun/skill-icons) (MIT).

**People**

- Rajeshwar Kashyap ([@imrj05](https://github.com/imrj05)), maintainer
- Dumitru Moloșnic, for transcript scrolling and table fixes, per-workspace
  "Open in" preferences, and the configurable Enter behavior ([#11](https://github.com/imrj05/orbit/pull/11),
  [#17](https://github.com/imrj05/orbit/pull/17), [#33](https://github.com/imrj05/orbit/pull/33))
- Bougie ([@bougieL](https://github.com/bougieL)), for reopening the window from
  the macOS Dock ([#63](https://github.com/imrj05/orbit/pull/63))
- Everyone who filed an issue, opened a pull request, or sent a report through
  Settings → Report a bug

Something missing from this list is a bug. Open an issue and it gets fixed.

---

Setup, checks, and commit conventions live in [CONTRIBUTING.md](CONTRIBUTING.md). Orbit is licensed under [Apache-2.0](LICENSE); report vulnerabilities per [SECURITY.md](SECURITY.md). Data handling is documented in [PRIVACY.md](PRIVACY.md).
