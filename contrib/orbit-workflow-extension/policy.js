/**
 * Orbit workflow policy — pure, offline-testable decisions.
 *
 * A session runs in one of three workflow modes. This module answers, for a
 * given mode, which tools stay active, whether a tool call must be blocked,
 * and what prompt guidance to inject.
 *
 *   plan   read-only exploration; produce a numbered plan under a `Plan:` header
 *   build  normal agent work (default)
 *   ask    read-only question answering
 *
 * Plan and Ask disable the write tools, default-deny untrusted tools, and gate
 * bash to a read-only allowlist. This is a guard, not a sandbox — pi ships none,
 * and Orbit does not add one.
 *
 * The mode itself lives per session in `~/.orbit-pi/workflow.json` (a map of
 * pi session id → wire id) and is read fresh on every hook, so a change in the
 * app re-arms a live session without a restart.
 */

/** Fallback when nothing is stored, readable, or known. */
export const DEFAULT_MODE = "build";

/** Every mode the app can write. Kept in sync with `crate::workflow`. */
export const MODES = ["plan", "build", "ask"];

/** Custom session-entry type recording the mode (survives resume). */
export const WORKFLOW_ENTRY_TYPE = "orbit:workflow";

/** Custom message type carrying per-mode prompt guidance. */
export const CONTEXT_TYPE = "orbit-workflow-context";

/** Tools forced off per mode. Unknown names are ignored by pi. */
export const DISABLED_TOOLS = {
  plan: ["edit", "write"],
  ask: ["edit", "write"],
  build: [],
};

/** Pi's built-in tools that only observe the workspace. */
const READ_ONLY_TOOLS = new Set(["read", "grep", "find", "ls"]);

/** Tools that execute a process, where bash is gated by the allowlist. */
const EXEC_TOOLS = new Set(["bash", "powershell", "shell", "exec", "terminal"]);

/** Delegation is safe only because the child inherits this workflow policy. */
const DELEGATE_TOOLS = new Set(["subagent"]);

/** Whether a tool may stay active in Plan/Ask. Everything else is untrusted. */
function availableInReadOnlyMode(name) {
  return READ_ONLY_TOOLS.has(name) || EXEC_TOOLS.has(name) || DELEGATE_TOOLS.has(name);
}

/** Coerce an arbitrary value to a known mode, falling back to the default. */
export function normalizeMode(raw) {
  return typeof raw === "string" && MODES.includes(raw) ? raw : DEFAULT_MODE;
}

/** A readable label for a block reason: `plan` → `Plan`. */
function label(mode) {
  return normalizeMode(mode).replace(/^./, (c) => c.toUpperCase());
}

/**
 * The tools a mode leaves active. Build preserves pi's set; Plan/Ask subtract
 * the write tools and default-deny every tool outside the known read-only set.
 */
export function allowedTools(mode, baseTools = []) {
  const resolved = normalizeMode(mode);
  const disabled = new Set(DISABLED_TOOLS[resolved] ?? []);
  const seen = new Set();
  const out = [];
  for (const name of baseTools) {
    if (typeof name !== "string" || seen.has(name)) continue;
    const normalized = name.toLowerCase();
    if (disabled.has(normalized)) continue;
    // MCP and extension annotations cannot prove that a call is read-only.
    // Default-deny everything except known observers, gated shells, and the
    // subagent whose child is clamped by this same workflow mode.
    if (resolved !== "build" && !availableInReadOnlyMode(normalized)) continue;
    seen.add(name);
    out.push(name);
  }
  return out;
}

/**
 * The next active set for `mode`, derived read-modify-write from the tools
 * active *now* plus the names this extension previously removed.
 *
 * A session-start snapshot is not a safe base: other extensions activate
 * tools after `session_start` — the MCP extension turns on `codemode` (or
 * `tool_search`) when a server with that exposure connects — and a cached
 * snapshot would silently drop them on the next mode change.
 *
 * `restorable` names are this policy's own disabled tools that a *resumed*
 * session may re-activate. A restricted set outlives the process that applied
 * it: pi starts the next process with the tools the last one left active, so
 * `removedByUs` (per process) is empty while `edit`/`write` are simply gone.
 * Only names the caller has established are ours may ride here; the default
 * empty list keeps this function strictly "restore what I removed".
 *
 * Returns the new tool list and the updated set of names this extension has
 * removed, so switching to a mode that allows them restores exactly what it
 * took away (and never re-adds a tool another extension removed).
 */
export function applyToolScoping(mode, current = [], removedByUs = [], restorable = []) {
  const disabled = new Set(DISABLED_TOOLS[normalizeMode(mode)] ?? []);
  const removed = new Set(removedByUs);
  const restore = [];
  for (const name of removed) {
    if (disabled.has(name)) continue;
    restore.push(name);
    removed.delete(name);
  }
  for (const name of restorable) {
    if (disabled.has(name) || current.includes(name) || restore.includes(name)) continue;
    restore.push(name);
  }
  const base = [...new Set([...current, ...restore])];
  const tools = allowedTools(mode, base);
  for (const name of base) {
    if (!tools.includes(name)) removed.add(name);
  }
  return { tools, removed: [...removed] };
}

/**
 * Whether this session was scoped read-only by this extension at least once,
 * read from the `orbit:workflow` entries it appends as it applies a mode.
 *
 * That entry is the record of a restriction that may have outlived its
 * process: a resumed session can start with the write tools already gone, and
 * then there is nothing for a per-process memory to restore from. Once the
 * session says this extension took them away, Build may put the policy's own
 * disabled tools back without guessing at pi's defaults.
 */
export function wasScopedReadOnly(entries = []) {
  return (entries ?? []).some((entry) => {
    if (entry?.type !== "custom" || entry.customType !== WORKFLOW_ENTRY_TYPE) return false;
    const disabled = DISABLED_TOOLS[normalizeMode(entry.data?.mode)] ?? [];
    return disabled.length > 0;
  });
}

/** Every tool name this policy owns: what plan and ask force off. */
export function policyTools() {
  return [...new Set([...DISABLED_TOOLS.plan, ...DISABLED_TOOLS.ask])];
}

// Match complete argv words. A utility name or operator inside an argument
// has no effect on the shell structure or on which utility policy applies.
const READ_ONLY_UTILITIES = new Set([
  "cat", "head", "tail", "grep", "rg", "find", "fd", "ls", "pwd",
  "tree", "wc", "stat", "du", "df", "sort", "uniq", "diff", "which", "whereis",
  "uname", "whoami", "id", "date", "uptime", "ps", "env", "printenv", "eza", "jq",
]);
const GIT_READ_SUBCOMMANDS = new Set([
  "status", "log", "diff", "show", "blame", "rev-parse", "ls-files", "ls-tree",
]);
const NPM_READ_SUBCOMMANDS = new Set(["list", "ls", "view", "info", "search", "outdated", "audit"]);
const YARN_READ_SUBCOMMANDS = new Set(["list", "info", "why", "audit"]);

/** Check each simple command in a static Bash list without executing it. */
function assessShellList(command, allowCompound) {
  let words = [];
  let word = "";
  let started = false;
  let quotedOrEscaped = false;
  let quote = null;
  let hasInputRedirect = false;
  let needsInputPath = false;
  let needsCommand = false;
  let sawCommand = false;

  function finishWord() {
    if (!started) return true;
    if (needsInputPath) {
      // Bash treats these paths as network redirections.
      if (!word || /^\/dev\/(tcp|udp)\//.test(word)) return false;
      needsInputPath = false;
    } else {
      words.push(word);
    }
    word = "";
    started = false;
    quotedOrEscaped = false;
    return true;
  }

  for (let index = 0; index < command.length; index += 1) {
    const char = command[index];
    const next = command[index + 1];
    if (char === "\\" && quote !== "'") {
      if (next === undefined) return false;
      if (next === "\n") {
        index += 1;
        continue;
      }
      // Inside double quotes, a backslash only escapes these four bytes.
      if (quote === null || '$`"\\'.includes(next)) {
        word += next;
        started = quotedOrEscaped = true;
        index += 1;
        continue;
      }
    }
    if (quote !== null) {
      if (char === quote) quote = null;
      else if (quote === '"' && (char === "$" || char === "`")) return false;
      else word += char;
      continue;
    }
    if (char === "'" || char === '"') {
      quote = char;
      started = quotedOrEscaped = true;
      continue;
    }
    if (char === " " || char === "\t") {
      if (!finishWord()) return false;
      continue;
    }
    if (char === "#" && !started) {
      const newline = command.indexOf("\n", index);
      if (newline === -1) break;
      index = newline - 1;
      continue;
    }
    if (char === "<") {
      if (!allowCompound || needsInputPath) return false;
      // An unquoted number adjacent to '<' is a descriptor, not an operand.
      // Only stdin is supported. Quoted or escaped digits remain an argument.
      if (started && !quotedOrEscaped && /^[0-9]+$/.test(word)) {
        if (!/^0+$/.test(word)) return false;
        word = "";
        started = false;
      }
      if (!finishWord()) return false;
      hasInputRedirect = needsInputPath = true;
      continue;
    }
    if (";\n&|".includes(char)) {
      if (!allowCompound || !finishWord() || needsInputPath) return false;
      // Newlines can also appear before the first command and after a pipe or
      // conditional connector. They do not satisfy a pending command.
      if (char === "\n" && words.length === 0 && !hasInputRedirect) continue;
      if (char === "&" && next !== "&") return false;
      if (!isReadOnlyUtility(words, allowCompound)) return false;
      sawCommand = true;
      words = [];
      hasInputRedirect = false;
      needsCommand = char === "&" || char === "|";
      if (char === "&" || (char === "|" && (next === "|" || next === "&"))) index += 1;
      continue;
    }
    // Reject unquoted expansion, grouping, and every form of output redirect.
    if ('$`*?[]{}~!()>'.includes(char)) return false;
    word += char;
    started = true;
  }
  if (quote !== null || !finishWord() || needsInputPath) return false;
  if (words.length > 0) return isReadOnlyUtility(words, allowCompound);
  return sawCommand && !needsCommand && !hasInputRedirect;
}

/** `find` actions that delete, write a report, or execute another program. */
const FIND_MUTATING_ACTIONS = new Set([
  "-delete",
  "-exec",
  "-execdir",
  "-ok",
  "-okdir",
  "-fls",
  "-fprint",
  "-fprint0",
  "-fprintf",
]);

function readOnlyFind(args) {
  return !args.some((arg) => FIND_MUTATING_ACTIONS.has(arg));
}

// An option that takes a separate value can consume `--` instead of ending
// option parsing. Keep looking for unsafe flags when that is ambiguous.
function endsOptions(arg, previous) {
  return arg === "--" && (!previous?.startsWith("-") || previous === "-" ||
    (previous.startsWith("--") && previous.includes("=")));
}

/** ripgrep's preprocessor is an arbitrary command, even when its name is benign. */
function readOnlyRg(args) {
  for (const [index, arg] of args.entries()) {
    if (endsOptions(arg, args[index - 1])) return true;
    if (arg === "--pre" || arg.startsWith("--pre=")) return false;
    if (arg === "--hostname-bin" || arg.startsWith("--hostname-bin=")) return false;
  }
  return true;
}

/** fd's immediate and batch exec forms, including bundled short flags. */
function readOnlyFd(args) {
  for (const [index, arg] of args.entries()) {
    if (endsOptions(arg, args[index - 1])) return true;
    if (/^--exec(?:-batch)?(?:=|$)/.test(arg)) return false;
    if (/^-[^-]+/.test(arg) && /[xX]/.test(arg.slice(1))) return false;
  }
  return true;
}

function envAssignment(arg) {
  return /^[^=]+=/.test(arg);
}

/** env may print the environment, but may never reach a utility operand. */
function readOnlyEnv(args) {
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === "--") return args.slice(index + 1).every(envAssignment);
    if (arg.startsWith("--")) {
      if (arg === "--ignore-environment" || arg === "--null") continue;
      if (arg === "--unset") {
        index += 1;
        continue;
      }
      if (arg.startsWith("--unset=")) continue;
      // --split-string/--chdir/--argv0 and unknown future execution options
      // fail closed rather than being mistaken for printing options.
      return false;
    }
    if (arg.startsWith("-") && arg !== "-") {
      if (/^-[i0]+$/.test(arg)) continue;
      if (arg === "-u") {
        index += 1;
        continue;
      }
      if (/^-u.+/.test(arg)) continue;
      return false;
    }
    if (!envAssignment(arg)) return false;
  }
  return true;
}

/** Look for long options (including GNU abbreviations) and bundled short flags. */
function hasOption(args, longName, shortName) {
  for (const [index, arg] of args.entries()) {
    if (endsOptions(arg, args[index - 1])) return false;
    if (arg.startsWith("--")) {
      const option = arg.slice(2).split("=", 1)[0];
      // GNU long options may be abbreviated when unambiguous (`--out`).
      if (option !== "" && longName.startsWith(option)) return true;
    }
    // Utilities such as sort accept short-option bundles (`-ro output`).
    if (shortName && /^-[^-]+/.test(arg) && arg.slice(1).includes(shortName)) return true;
  }
  return false;
}

const GIT_BRANCH_MUTATING_OPTIONS = new Set([
  "--delete",
  "--move",
  "--copy",
  "--force",
  "--create-reflog",
  "--set-upstream-to",
  "--unset-upstream",
  "--edit-description",
  "--track",
  "--no-track",
  "--recurse-submodules",
]);

/** Options that make the remaining positional arguments filters, not a new branch name. */
const GIT_BRANCH_LIST_OPTIONS = new Set([
  "--list",
  "--show-current",
  "--contains",
  "--no-contains",
  "--merged",
  "--no-merged",
  "--points-at",
  "--sort",
  "--format",
]);

const GIT_BRANCH_READ_OPTIONS = new Set([
  ...GIT_BRANCH_LIST_OPTIONS,
  "--all",
  "--remotes",
  "--verbose",
  "--ignore-case",
  "--omit-empty",
  "--column",
  "--no-column",
  "--color",
  "--no-color",
  "--abbrev",
  "--no-abbrev",
]);

function readOnlyGitBranch(args) {
  let listing = false;
  let positional = false;
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === "--") {
      positional ||= index + 1 < args.length;
      break;
    }
    if (arg.startsWith("--")) {
      const option = arg.split("=", 1)[0];
      if (GIT_BRANCH_MUTATING_OPTIONS.has(option)) return false;
      if (!GIT_BRANCH_READ_OPTIONS.has(option)) return false;
      listing ||= GIT_BRANCH_LIST_OPTIONS.has(option);
      continue;
    }
    if (arg.startsWith("-") && arg !== "-") {
      // The read-only short flags are -a, -r and -v (including -vv). Every
      // creation/deletion/upstream flag and every unknown flag fails closed.
      if (!/^-[arv]+$/.test(arg)) return false;
      continue;
    }
    positional = true;
  }
  return listing || !positional;
}

function readOnlyGitRemote(args) {
  if (args.length === 0) return true;
  if (args.every((arg) => arg === "-v" || arg === "--verbose")) return true;
  // These subcommands inspect configuration or the remote without changing it.
  if (args[0] === "show") {
    return !args.slice(1).some((arg) => arg === "-p" || arg === "--prune");
  }
  if (args[0] === "get-url") return true;
  // Prune is allowed only in its explicitly non-mutating form.
  if (args[0] === "prune") {
    return args.slice(1).some((arg) => arg === "-n" || arg === "--dry-run");
  }
  // add/remove/rename/set-*/update and unknown future subcommands fail closed.
  return false;
}

function readOnlyGit(args) {
  const [subcommand, ...rest] = args;
  if (subcommand === "branch") return readOnlyGitBranch(rest);
  if (subcommand === "remote") return readOnlyGitRemote(rest);
  if (subcommand === "config") {
    return rest[0] === "--get" && (rest.length === 2 || rest.length === 3) &&
      rest.slice(1).every((arg) => arg && !arg.startsWith("-"));
  }
  if (!GIT_READ_SUBCOMMANDS.has(subcommand)) return false;
  // Diff output files and external diff programs are not read-only.
  return !rest.some((arg) => {
    if (!arg.startsWith("--")) return false;
    const option = arg.slice(2).split("=", 1)[0];
    return option !== "" && ["output", "ext-diff", "textconv"].some((name) => name.startsWith(option));
  });
}

function readOnlyNpm(args) {
  if (args[0]?.toLowerCase() !== "audit") return true;
  return !args.slice(1).some((arg) => {
    const option = arg.toLowerCase();
    return option === "fix" || option === "--fix" || option.startsWith("--fix=");
  });
}

function readOnlyDate(args) {
  // Portable display forms and GNU options with an explicit read-only value.
  const options = args.at(-1)?.startsWith("+") ? args.slice(0, -1) : args;
  return options.every((arg) => /^-[ujR]+$/.test(arg) ||
    /^--(?:utc|universal|rfc-email|(?:date|file|reference)=.*)$/.test(arg));
}

function readOnlyUniq(args) {
  let operands = 0;
  let options = true;
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (options && arg === "--") {
      options = false;
    } else if (options && arg !== "-" && arg.startsWith("-")) {
      if (/^-(?:[cduiz]+|[cduiz]*[fsw][0-9]+)$/.test(arg) ||
          /^--(?:count|repeated|unique|ignore-case|zero-terminated|(?:skip-fields|skip-chars|check-chars)=[0-9]+)$/.test(arg)) continue;
      if (!/^-[cduiz]*[fsw]$|^--(?:skip-fields|skip-chars|check-chars)$/.test(arg) ||
          !/^[0-9]+$/.test(args[index + 1] ?? "")) return false;
      index += 1;
    } else {
      // BSD option parsing stops at the first operand. A later token can
      // name an output file even when it starts with a dash.
      options = false;
      if (++operands > 1) return false;
    }
  }
  return true;
}

function isReadOnlyUtility(words, allowCompound) {
  const [utility, ...args] = words;
  if (utility === "cd" && allowCompound) {
    const explicitPath = args[0] === "--";
    const path = args[explicitPath ? 1 : 0];
    return args.length === (explicitPath ? 2 : 1) && !!path && path !== "-" &&
      (explicitPath || !path.startsWith("-"));
  }
  if (utility === "git") return readOnlyGit(args);
  if (utility === "npm") return NPM_READ_SUBCOMMANDS.has(args[0]) && readOnlyNpm(args);
  if (utility === "yarn") return YARN_READ_SUBCOMMANDS.has(args[0]);
  if (utility === "node" || /^python\d?$/.test(utility ?? "")) {
    return args.length === 1 && args[0] === "--version";
  }
  if (!READ_ONLY_UTILITIES.has(utility)) return false;
  // A bare date operand can set the clock, and uniq accepts an output file
  // as its second operand. Keep these forms inside the read-only subset.
  if (utility === "date") return readOnlyDate(args);
  if (utility === "uniq") return readOnlyUniq(args);
  if (utility === "find") return readOnlyFind(args);
  if (utility === "rg") return readOnlyRg(args);
  if (utility === "fd") return readOnlyFd(args);
  if (utility === "env") return readOnlyEnv(args);
  if (utility === "sort") {
    return !hasOption(args, "output", "o") && !hasOption(args, "compress-program");
  }
  if (utility === "tree") return !hasOption(args, "output", "o");
  return true;
}

/** Whether every segment of a static command passes the Plan/Ask allowlist. */
export function isSafeCommand(command, allowCompound = true) {
  if (typeof command !== "string" || /[\0\r]/.test(command)) return false;
  // Other exec tool names do not promise Bash syntax. Keep the simple-command
  // boundary for them, even when metacharacters appear inside quoted strings.
  if (!allowCompound && /[;&|`<>\n()$#]/.test(command)) return false;
  return assessShellList(command, allowCompound);
}

/**
 * Why a tool call is blocked under `mode`, or `undefined` when it may run.
 * `build` never blocks; plan/ask block write tools, unsafe bash, and every
 * MCP/custom/orchestration tool except the workflow-clamped subagent.
 */
export function blockReason(mode, toolName, input) {
  const resolved = normalizeMode(mode);
  if (resolved === "build") return undefined;

  const name = String(toolName ?? "").toLowerCase();
  if ((DISABLED_TOOLS[resolved] ?? []).includes(name)) {
    return `${label(resolved)} mode: ${name} is disabled. Switch to Build to make changes.`;
  }
  if (EXEC_TOOLS.has(name)) {
    const command = input?.command ?? input?.cmd ?? "";
    if (!isSafeCommand(command, name === "bash")) {
      return `${label(resolved)} mode: command blocked (not on the read-only allowlist). Switch to Build to run it.`;
    }
    return undefined;
  }
  if (availableInReadOnlyMode(name)) return undefined;
  return `${label(resolved)} mode: ${name || "tool"} is blocked. Only read-only built-ins, safe shell commands, and guarded subagents are available; switch to Build for MCP, custom, or other orchestration tools.`;
}

/**
 * The system-prompt addendum for a mode, or `""` when there is nothing to add
 * (Build keeps pi's own prompt untouched).
 */
export function guidance(mode) {
  const resolved = normalizeMode(mode);
  if (resolved === "plan") {
    return [
      "[WORKFLOW: PLAN MODE]",
      "You are in plan mode — read-only exploration for safe code analysis.",
      "Do not make changes: write tools are disabled and shell commands are limited to a read-only allowlist.",
      "Investigate, then present a numbered plan under a `Plan:` header, one line per step, e.g.",
      "Plan:",
      "1. First step",
      "2. Second step",
    ].join("\n");
  }
  if (resolved === "ask") {
    return [
      "[WORKFLOW: ASK MODE]",
      "Answer the user's question from the codebase. Do not modify anything — write tools are disabled and shell commands are limited to a read-only allowlist.",
      "Do not produce an implementation plan unless the user asks for one.",
    ].join("\n");
  }
  return "";
}
