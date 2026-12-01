//! Orbit Pi — a native desktop workbench for the pi coding agent.
//!
//! Pure Rust on GPUI; the agent runtime is the `pi` CLI spoken to over its
//! JSONL RPC protocol (see `crates/orbit-rpc`). Quit with cmd-q.

// Windows release builds are GUI applications: this sets the PE subsystem to
// `WINDOWS`, so double-clicking `orbit-pi.exe` (or the installer launching it)
// never spawns a console window. Debug builds keep the console so `eprintln!`
// diagnostics stay visible while developing.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Compile every `locales/<locale>.yml` into the binary and make `en` the
// fallback for any key a translation is still missing. Must precede the
// `tr!` macro and every `mod` below so child modules inherit the macros.
rust_i18n::i18n!("locales", fallback = "en");

/// Translate a key in the active locale, returning an owned `String`.
///
/// Prefer [`tr_cow!`] on hot render paths — a literal lookup borrows when the
/// active locale is the fallback and only allocates for a real translation.
macro_rules! tr {
    ($key:expr) => {
        $crate::i18n::translate($key)
    };
    ($key:expr, $($args:tt)*) => {
        rust_i18n::t!($key, $($args)*).into_owned()
    };
}

/// Borrowed translation for hot render paths (no interpolation). Kept for
/// call sites that can borrow; plain `tr!` allocates and is the default.
#[allow(unused_macros)]
macro_rules! tr_cow {
    ($key:literal) => {
        rust_i18n::t!($key)
    };
}

mod access;
mod agent_call_display;
mod app;
mod app_icon;
mod archive;
mod ask;
mod assets;
mod attachments;
mod auth;
mod auto_compaction;
mod auto_review;
mod auto_title;
mod backdrop;
mod branch_picker;
mod bug_report;
mod bundled_extensions;
mod checkpoint;
mod command_palette;
mod commands;
mod commit_message;
mod commit_model;
mod composer;
mod composer_send;
mod context_meter;
mod custom_ui;
mod dialog;
mod diff_view;
mod explorer;
mod export_prefs;
mod favorites;
mod gh;
mod gh_templates;
mod git;
mod git_accounts;
mod git_activity;
mod git_ops;
mod git_panel;
mod hidden_models;
mod highlight;
mod http;
mod i18n;
mod issue_message;
mod layout;
mod main_window;
mod mcp;
mod mentions;
mod mermaid;
mod markdown_links;
mod message_scroller;
mod model_selector;
mod model_selector_match;
mod motion;
mod notifications;
mod onboarding;
mod palette_recents;
mod pi_install;
mod pi_update;
mod pins;
mod platform;
mod session_order;
// Frame-time sampling for the render baseline. Debug builds only: a release
// binary must not carry a frame hook or a recorder.
#[cfg(debug_assertions)]
mod perf;
mod permissions;
mod plugins;
mod project_trust;
mod provider_accounts;
mod providers;
mod quota;
mod quota_hidden;
mod recent_models;
mod remote_hosts;
mod remote_sessions;
mod repository_clone;
mod review;
mod rewind;
mod rewind_picker;
mod right_dock;
mod rpc_patches;
mod server_clone;
mod pi_network;
mod session_defaults;
mod session_retention;
mod sessions;
mod shimmer;
mod sidepane;
mod skills;
mod spellcheck;
mod subagent;
mod subagent_log;
mod subagent_file;
mod subagents;
mod terminal;
mod theme;
mod toast;
mod transcript;
mod transcript_view;
mod tray;
mod turn_review;
mod ui;
mod updater;
mod usage;
mod wallpaper;
mod wallpaper_builtin;
mod wallpaper_library;
mod wallpaper_fx;
mod watch;
mod widgets;
mod window_state;
mod workflow;
mod working_folder;
mod workspace_logo;
mod workspace_mark;
mod workspace_picker;
mod worktree;
mod worktree_setup;

use gpui::{actions, App, Application, KeyBinding, Menu, MenuItem, SystemMenuType};

// Composer-scoped actions (bound in the `Composer` key context).
actions!(
    composer_keys,
    [
        Backspace,
        Delete,
        DeleteWordBackward,
        Left,
        Right,
        Up,
        Down,
        Newline,
        SelectLeft,
        SelectRight,
        SelectAll,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        LineLeft,
        LineRight,
        SelectLineLeft,
        SelectLineRight,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Undo,
        Redo,
        AutocompleteAccept,
        Submit,
    ]
);

// App-level actions.
actions!(
    orbit_keys,
    [
        Quit,
        AbortRun,
        NewSession,
        RefreshSessions,
        OpenSettings,
        OpenAbout,
        ToggleUsage,
        ToggleCommandPalette,
        ToggleModelMenu,
        ToggleThinkingMenu,
        CopyLastResponse,
        PrevTurn,
        NextTurn,
        CheckForUpdates,
        SteerRun,
        SendAlternate,
        ToggleSearch,
        /// Record frame times while the user drives the app. The binding is
        /// debug-only; the action type is not, so the root can always register a
        /// handler and the handler body is what compiles away.
        RecordFrameTimes,
        SearchNext,
        SearchPrev,
        SearchClose,
        ToggleTerminal,
        ToggleProjectPanel,
        ToggleSidebar,
        FocusSessions,
        FocusSessionSearch,
        NextSession,
        PrevSession,
        ReviewChanges,
        OpenGit,
        OpenWorktrees,
        OpenShortcutHelp,
        CloseFiles,
        CloseFileTab,
        SaveFile,
        GitTabChanges,
        GitTabHistory,
        GitTabGraph,
        GitTabStashes,
        GitTabIssues,
        GitTabPulls,
        GitCommitSubmit
    ]
);

// Model-selector popup actions (bound to the `Picker` context, which rides
// on the popup's filter input).
actions!(
    picker_keys,
    [
        PickerCancel,
        PickerConfirm,
        PickerSelectNext,
        PickerSelectPrev
    ]
);
// New-task folder chip: native button activation while its focus handle owns
// the keyboard. Scoped so Enter cannot fall through to the composer's Submit.
actions!(new_task_keys, [OpenWorkspacePicker]);
actions!(switch_keys, [SwitchToggle]);
// A delegation card's child row, while its focus handle owns the keyboard:
// Enter/Space open that child's log, Escape closes it (and otherwise falls
// through to the global abort).
actions!(subagent_keys, [SubagentRowToggle, SubagentRowClose]);
// A transcript activity disclosure (a group's summary line, a tool row, a
// thought row), while its focus handle owns the keyboard: Enter/Space fold it.
actions!(activity_keys, [ActivityToggle]);
actions!(
    git_list_keys,
    [
        GitListPrev,
        GitListNext,
        GitListHome,
        GitListEnd,
        GitListConfirm
    ]
);
// Terminal-panel actions (bound to the `Terminal` context on the grid).
// `TerminalTab` exists so Tab reaches the shell's completion instead of the
// global focus-traversal binding. The rest are the panel's tab commands: they
// are scoped to `Terminal` and their chords avoid the shell's own editing keys.
actions!(
    terminal_keys,
    [
        TerminalEscape,
        TerminalTab,
        NewTerminalTab,
        CloseTerminalTab,
        NextTerminalTab,
        PrevTerminalTab
    ]
);

// Custom-UI surface action (bound to the `CustomUi` context on the surface's
// focus handle) so Escape reaches the component instead of aborting the run.
actions!(custom_ui_keys, [CustomUiEscape]);

// Composer "+" add-menu actions (bound to the `AddMenu` context, which
// rides on the open menu's focus handle).
actions!(
    add_menu_keys,
    [AddMenuNext, AddMenuPrev, AddMenuConfirm, AddMenuClose]
);

// Access-mode picker actions (bound to the `AccessMenu` context, which rides
// on the open popup's focus handle).
actions!(
    access_menu_keys,
    [
        AccessMenuNext,
        AccessMenuPrev,
        AccessMenuConfirm,
        AccessMenuClose
    ]
);

// Work-in picker actions (bound to the `WorkInMenu` context, which rides on
// the open popup's focus handle).
actions!(
    work_in_menu_keys,
    [
        WorkInMenuNext,
        WorkInMenuPrev,
        WorkInMenuFirst,
        WorkInMenuLast,
        WorkInMenuConfirm,
        WorkInMenuOpenSubmenu,
        WorkInMenuClose
    ]
);

actions!(
    clone_dialog_keys,
    [CloneDialogNext, CloneDialogPrev, CloneDialogActivate]
);

// Workflow-mode picker actions (bound to the `WorkflowMenu` context, which
// rides on the open popup's focus handle).
actions!(
    workflow_menu_keys,
    [
        WorkflowMenuNext,
        WorkflowMenuPrev,
        WorkflowMenuConfirm,
        WorkflowMenuClose
    ]
);

// Inline access-guard approval actions (bound to the `Approval` context on the
// approval bar above the composer).
actions!(
    approval_keys,
    [ApprovalNext, ApprovalPrev, ApprovalConfirm, ApprovalClose]
);

// Extension-dialog actions (bound to the `DialogSelect` context on the option
// card and `DialogInput` on its text field).
actions!(
    dialog_keys,
    [
        DialogCancel,
        DialogConfirm,
        DialogNext,
        DialogPrev,
        DialogFirst,
        DialogLast
    ]
);

// Inline ask questionnaire actions (bound to the `AskPanel` context on the
// panel and `AskInput` on its text field).
actions!(
    ask_keys,
    [AskNext, AskPrev, AskConfirm, AskSubmit, AskClose]
);

// Update-modal action (bound to the `UpdateDialog` context on the modal's
// focus handle) so Escape dismisses the modal instead of aborting the run.
actions!(update_dialog_keys, [UpdateDialogClose]);

// Explorer inline name-prompt actions (bound to the `ExplorerEntry` context on
// the prompt's text field, which also carries `Composer`). Registered after the
// Composer bindings so Enter confirms the name instead of submitting the
// composer and Escape cancels instead of aborting the run.
actions!(
    explorer_entry_keys,
    [ExplorerEntryConfirm, ExplorerEntryCancel]
);

// Queue-bar inline edit actions (bound to the `QueueEdit` context on the row's
// text field, which also carries `Composer`). Registered after the Composer
// bindings so Enter saves the edited message instead of submitting the
// composer, and Escape closes the field instead of aborting the run.
actions!(queue_edit_keys, [QueueEditConfirm, QueueEditCancel]);

// Sessions-sidebar keyboard navigation (bound to the `Sidebar` context, which
// rides the sidebar's focus handle while it is keyboard-focused). Arrow keys
// move the cursor, Enter activates the row, Escape hands focus back to the
// composer, and Option+↑/↓ move the row under the cursor — a project header,
// or a session inside its project (the keyboard twin of dragging a row).
actions!(
    sidebar_keys,
    [
        SidebarPrev,
        SidebarNext,
        SidebarHome,
        SidebarEnd,
        SidebarConfirm,
        SidebarClose,
        SidebarMoveRowUp,
        SidebarMoveRowDown,
        SidebarOpenRowMenu,
        SidebarPreviewUp,
        SidebarPreviewDown
    ]
);

// Review-pane tree navigation (bound to the `ReviewDiffTree` context on the
// pane's tree column). Rows move with the arrows; `n`/`p` jump files, `]`/`[`
// jump hunks in the diff, `e`/`c` expand or collapse every file, and Escape
// hands focus back to the composer.
actions!(
    review_keys,
    [
        ReviewTreeNext,
        ReviewTreePrev,
        ReviewTreeToggle,
        ReviewFileNext,
        ReviewFilePrev,
        ReviewHunkNext,
        ReviewHunkPrev,
        ReviewExpandAll,
        ReviewCollapseAll,
        ReviewClose
    ]
);

// Focus traversal: Tab / Shift-Tab walk the focusable surfaces. Contexts
// that own Tab for their own purpose (the terminal, the composer's
// autocomplete) re-bind it at their depth or fall through in their handler.
actions!(focus_keys, [FocusNext, FocusPrev]);

/// ⌘1–⌘9: open the Nth session in the sidebar's visible order. A payload
/// action because the slot is part of the keystroke, not the command.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = orbit_keys, no_json)]
pub struct OpenSessionSlot {
    pub slot: usize,
}

pub(crate) fn bind_keys(cx: &mut App) {
    // The app-command keymap comes from the command registry
    // (`commands::BINDINGS`), so a chord and the chip that advertises it can
    // never drift apart. Text-entry and modal keymaps below stay literal:
    // they are conventions, not commands.
    cx.bind_keys(commands::key_bindings());
    // ⌘⌥P starts or stops a frame-time capture (`src/perf.rs`). Debug builds
    // only, and deliberately outside the command registry: it is a developer
    // tool, not a user command, so it must not appear in the palette or help.
    // Two chords, on purpose: `alt` participates in macOS character composition
    // (⌥P types "π"), and a chord that never fires is indistinguishable from a
    // sampler that never ran. `⌘⇧P` carries no such ambiguity.
    #[cfg(debug_assertions)]
    cx.bind_keys([
        KeyBinding::new("secondary-alt-p", RecordFrameTimes, None),
        KeyBinding::new("secondary-shift-p", RecordFrameTimes, None),
    ]);
    cx.bind_keys([
        // Focus traversal: every surface with a focus handle is reachable
        // without the mouse. The composer's `Tab` (autocomplete accept) and
        // the terminal's re-bind below take precedence at their depth.
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        // Composer keys only apply while the input is focused.
        KeyBinding::new("backspace", Backspace, Some("Composer")),
        KeyBinding::new("delete", Delete, Some("Composer")),
        KeyBinding::new("left", Left, Some("Composer")),
        KeyBinding::new("right", Right, Some("Composer")),
        KeyBinding::new("shift-left", SelectLeft, Some("Composer")),
        KeyBinding::new("shift-right", SelectRight, Some("Composer")),
        // macOS: Cmd+Left/Right jumps to line ends; Alt+Left/Right moves by word.
        KeyBinding::new("secondary-left", LineLeft, Some("Composer")),
        KeyBinding::new("secondary-right", LineRight, Some("Composer")),
        KeyBinding::new("secondary-shift-left", SelectLineLeft, Some("Composer")),
        KeyBinding::new("secondary-shift-right", SelectLineRight, Some("Composer")),
        KeyBinding::new("alt-left", WordLeft, Some("Composer")),
        KeyBinding::new("alt-right", WordRight, Some("Composer")),
        KeyBinding::new("alt-shift-left", SelectWordLeft, Some("Composer")),
        KeyBinding::new("alt-shift-right", SelectWordRight, Some("Composer")),
        KeyBinding::new("ctrl-backspace", DeleteWordBackward, Some("Composer")),
        KeyBinding::new("alt-backspace", DeleteWordBackward, Some("Composer")),
        KeyBinding::new("secondary-a", SelectAll, Some("Composer")),
        KeyBinding::new("home", Home, Some("Composer")),
        KeyBinding::new("end", End, Some("Composer")),
        KeyBinding::new("secondary-v", Paste, Some("Composer")),
        KeyBinding::new("secondary-c", Copy, Some("Composer")),
        KeyBinding::new("secondary-x", Cut, Some("Composer")),
        KeyBinding::new("secondary-z", Undo, Some("Composer")),
        KeyBinding::new("secondary-shift-z", Redo, Some("Composer")),
        KeyBinding::new("enter", Submit, Some("Composer")),
        KeyBinding::new("secondary-enter", Submit, Some("Composer")),
        // Only the main chat input owns these sends, never a dialog or picker.
        // Alt+Enter uses the other mode; the explicit steering chord stays fixed.
        KeyBinding::new("secondary-shift-enter", SteerRun, Some("ChatComposer")),
        KeyBinding::new("alt-enter", SendAlternate, Some("ChatComposer")),
        // Tab accepts the highlighted `/`-command or `@`-file entry while
        // the autocomplete menu is open (Enter is the second way in).
        KeyBinding::new("tab", AutocompleteAccept, Some("Composer")),
        KeyBinding::new("shift-enter", Newline, Some("Composer")),
        KeyBinding::new("up", Up, Some("Composer")),
        KeyBinding::new("down", Down, Some("Composer")),
        // The Explorer's code editor reuses the composer's text actions but
        // keeps its own context: Enter inserts a newline (it must not submit a
        // chat message), and the primary modifier + S writes the file.
        KeyBinding::new("backspace", Backspace, Some("Editor")),
        KeyBinding::new("delete", Delete, Some("Editor")),
        KeyBinding::new("left", Left, Some("Editor")),
        KeyBinding::new("right", Right, Some("Editor")),
        KeyBinding::new("shift-left", SelectLeft, Some("Editor")),
        KeyBinding::new("shift-right", SelectRight, Some("Editor")),
        KeyBinding::new("secondary-left", LineLeft, Some("Editor")),
        KeyBinding::new("secondary-right", LineRight, Some("Editor")),
        KeyBinding::new("secondary-shift-left", SelectLineLeft, Some("Editor")),
        KeyBinding::new("secondary-shift-right", SelectLineRight, Some("Editor")),
        KeyBinding::new("alt-left", WordLeft, Some("Editor")),
        KeyBinding::new("alt-right", WordRight, Some("Editor")),
        KeyBinding::new("alt-shift-left", SelectWordLeft, Some("Editor")),
        KeyBinding::new("alt-shift-right", SelectWordRight, Some("Editor")),
        KeyBinding::new("ctrl-backspace", DeleteWordBackward, Some("Editor")),
        KeyBinding::new("alt-backspace", DeleteWordBackward, Some("Editor")),
        KeyBinding::new("secondary-a", SelectAll, Some("Editor")),
        KeyBinding::new("home", Home, Some("Editor")),
        KeyBinding::new("end", End, Some("Editor")),
        KeyBinding::new("secondary-v", Paste, Some("Editor")),
        KeyBinding::new("secondary-c", Copy, Some("Editor")),
        KeyBinding::new("secondary-x", Cut, Some("Editor")),
        KeyBinding::new("secondary-z", Undo, Some("Editor")),
        KeyBinding::new("secondary-shift-z", Redo, Some("Editor")),
        KeyBinding::new("up", Up, Some("Editor")),
        KeyBinding::new("down", Down, Some("Editor")),
        KeyBinding::new("enter", Newline, Some("Editor")),
        KeyBinding::new("shift-enter", Newline, Some("Editor")),
        KeyBinding::new("secondary-s", SaveFile, Some("Editor")),
        // On the Files surface, the primary modifier + W closes the active
        // file tab (the whole surface when it was the last tab); the shifted
        // chord closes the surface.
        KeyBinding::new("secondary-w", CloseFileTab, Some("Files")),
        KeyBinding::new("secondary-shift-w", CloseFiles, Some("Files")),
        // Model picker keys — the `Picker` context rides on the popup's
        // filter input, i.e. the *same* dispatch node as `Composer`, so these
        // bindings sit at the same depth as the composer ones. gpui breaks
        // depth ties by registration order, and these are registered later,
        // so enter/escape win over `Submit`/`AbortRun` while the popup is
        // open (arrows don't conflict — the input binds none).
        KeyBinding::new("escape", PickerCancel, Some("Picker")),
        KeyBinding::new("enter", PickerConfirm, Some("Picker")),
        KeyBinding::new("up", PickerSelectPrev, Some("Picker")),
        KeyBinding::new("down", PickerSelectNext, Some("Picker")),
        // New-task folder trigger — Enter and Space open its picker while the
        // chip, rather than the composer, owns focus.
        KeyBinding::new("enter", OpenWorkspacePicker, Some("NewTaskFolder")),
        KeyBinding::new("space", OpenWorkspacePicker, Some("NewTaskFolder")),
        // Add-menu keys — the `AddMenu` context rides on the menu's own
        // focus handle (deeper than the global escape/enter bindings, so
        // these win while the menu is open).
        KeyBinding::new("escape", AddMenuClose, Some("AddMenu")),
        KeyBinding::new("enter", AddMenuConfirm, Some("AddMenu")),
        KeyBinding::new("up", AddMenuPrev, Some("AddMenu")),
        KeyBinding::new("down", AddMenuNext, Some("AddMenu")),
        // Access-mode picker keys — same shape as the add menu: the
        // `AccessMenu` context rides the popup's own focus handle.
        KeyBinding::new("escape", AccessMenuClose, Some("AccessMenu")),
        KeyBinding::new("enter", AccessMenuConfirm, Some("AccessMenu")),
        KeyBinding::new("up", AccessMenuPrev, Some("AccessMenu")),
        KeyBinding::new("down", AccessMenuNext, Some("AccessMenu")),
        // Work-in picker keys — same shape again.
        KeyBinding::new("escape", WorkInMenuClose, Some("WorkInMenu")),
        KeyBinding::new("enter", WorkInMenuConfirm, Some("WorkInMenu")),
        KeyBinding::new("right", WorkInMenuOpenSubmenu, Some("WorkInMenu")),
        KeyBinding::new("up", WorkInMenuPrev, Some("WorkInMenu")),
        KeyBinding::new("down", WorkInMenuNext, Some("WorkInMenu")),
        KeyBinding::new("home", WorkInMenuFirst, Some("WorkInMenu")),
        KeyBinding::new("end", WorkInMenuLast, Some("WorkInMenu")),
        KeyBinding::new("tab", CloneDialogNext, Some("CloneDialog")),
        KeyBinding::new("shift-tab", CloneDialogPrev, Some("CloneDialog")),
        KeyBinding::new("enter", CloneDialogActivate, Some("CloneDialog")),
        KeyBinding::new("space", CloneDialogActivate, Some("CloneDialogButton")),
        // Workflow-mode picker keys — same shape again.
        KeyBinding::new("escape", WorkflowMenuClose, Some("WorkflowMenu")),
        KeyBinding::new("enter", WorkflowMenuConfirm, Some("WorkflowMenu")),
        KeyBinding::new("up", WorkflowMenuPrev, Some("WorkflowMenu")),
        KeyBinding::new("down", WorkflowMenuNext, Some("WorkflowMenu")),
        // Inline approval bar keys. Registered after the composer bindings so
        // Enter confirms the highlighted action instead of submitting, and
        // Escape dismisses (denies) instead of aborting the run.
        KeyBinding::new("escape", ApprovalClose, Some("Approval")),
        KeyBinding::new("enter", ApprovalConfirm, Some("Approval")),
        KeyBinding::new("up", ApprovalPrev, Some("Approval")),
        KeyBinding::new("down", ApprovalNext, Some("Approval")),
        // Extension-dialog keys. `DialogSelect` rides the option card;
        // `DialogInput` rides the dialog's text field (which also carries
        // `Composer`, so caret/clipboard keys stay live). Registered after
        // the Composer bindings so Enter confirms instead of submitting and
        // Escape cancels the dialog instead of aborting the run.
        KeyBinding::new("escape", DialogCancel, Some("DialogSelect")),
        KeyBinding::new("escape", DialogCancel, Some("DialogInput")),
        KeyBinding::new("enter", DialogConfirm, Some("DialogSelect")),
        KeyBinding::new("enter", DialogConfirm, Some("DialogInput")),
        KeyBinding::new("up", DialogPrev, Some("DialogSelect")),
        KeyBinding::new("down", DialogNext, Some("DialogSelect")),
        KeyBinding::new("home", DialogFirst, Some("DialogSelect")),
        KeyBinding::new("end", DialogLast, Some("DialogSelect")),
        // Inline ask questionnaire keys. Registered after the Composer
        // bindings so Enter answers instead of submitting the composer, and
        // Escape declines instead of aborting the run.
        KeyBinding::new("escape", AskClose, Some("AskPanel")),
        KeyBinding::new("escape", AskClose, Some("AskInput")),
        KeyBinding::new("enter", AskConfirm, Some("AskPanel")),
        KeyBinding::new("space", AskConfirm, Some("AskPanel")),
        KeyBinding::new("enter", AskSubmit, Some("AskInput")),
        KeyBinding::new("up", AskPrev, Some("AskPanel")),
        KeyBinding::new("down", AskNext, Some("AskPanel")),
        // Update modal. Registered after the Composer bindings so Escape
        // dismisses the modal instead of aborting the run.
        KeyBinding::new("escape", UpdateDialogClose, Some("UpdateDialog")),
        // In-transcript find (⌘F). The find field carries `Composer Search`,
        // so editing keys stay live; these bindings are registered after the
        // composer ones and win the same-depth tie, keeping Enter from
        // submitting the real composer while the bar is open.
        KeyBinding::new("enter", SearchNext, Some("Search")),
        KeyBinding::new("shift-enter", SearchPrev, Some("Search")),
        KeyBinding::new("escape", SearchClose, Some("Search")),
        // Terminal grid. Escape must reach the shell (vim, less, `read`), but
        // the global `escape`-to-`AbortRun` binding is always enabled, so the
        // `Terminal` context has to re-bind it. Registered last: gpui breaks
        // an equal-depth tie by registration order, so this wins while the
        // grid owns focus.
        KeyBinding::new("escape", TerminalEscape, Some("Terminal")),
        // Tab belongs to the shell (completion, `menu-complete`), so the
        // `Terminal` context swallows the global focus-traversal binding. The
        // grid's own key handler already forwarded the bytes to the PTY.
        // Ctrl+Tab is swallowed too: the shell may use it, and the grid
        // already sent the bytes.
        KeyBinding::new("tab", TerminalTab, Some("Terminal")),
        KeyBinding::new("shift-tab", TerminalTab, Some("Terminal")),
        KeyBinding::new("ctrl-tab", TerminalTab, Some("Terminal")),
        KeyBinding::new("ctrl-shift-tab", TerminalTab, Some("Terminal")),
        // Terminal tab open/close/cycle come from the command registry
        // (`commands::BINDINGS`), which scopes them to `Terminal`. Their chords
        // live in `platform::shortcuts` because they differ per platform.
        // Custom-UI surface: Escape must reach the component (which cancels
        // itself), but the global `escape`-to-`AbortRun` binding is always
        // enabled, so the `CustomUi` context re-binds it and forwards ESC.
        KeyBinding::new("escape", CustomUiEscape, Some("CustomUi")),
        // Explorer inline name prompt. The field carries `Composer
        // ExplorerEntry`, so caret/clipboard keys stay live; these win the
        // same-depth tie against `Submit`/`AbortRun` (registered later).
        KeyBinding::new("enter", ExplorerEntryConfirm, Some("ExplorerEntry")),
        KeyBinding::new("escape", ExplorerEntryCancel, Some("ExplorerEntry")),
        // Queue-bar inline edit. The same shape: the field carries `Composer
        // QueueEdit`, so caret/clipboard keys stay live while Enter saves the
        // message and Escape closes the field (issue #79).
        KeyBinding::new("enter", QueueEditConfirm, Some("QueueEdit")),
        KeyBinding::new("escape", QueueEditCancel, Some("QueueEdit")),
        // Git commit message. The field carries `Composer GitCommitMessage`,
        // so caret/clipboard keys stay live; Enter inserts a newline (a commit
        // message is edited, not sent) and the primary modifier + Enter
        // commits. Registered after the Composer and Picker bindings, so these
        // win the same-depth tie against `Submit`/`PickerConfirm`.
        KeyBinding::new("enter", Newline, Some("GitCommitMessage")),
        KeyBinding::new("secondary-enter", GitCommitSubmit, Some("GitCommitMessage")),
        // Sessions sidebar: focus it with the primary modifier + Shift + B,
        // then navigate the row list with the arrows (Zed/VS Code convention).
        // The `Sidebar` context rides the sidebar's own focus handle, so these
        // only win while it is focused and never collide with the composer's
        // caret keys. Escape is registered here (after the global abort) so it
        // returns focus to the composer instead of aborting the run.
        KeyBinding::new("up", SidebarPrev, Some("Sidebar")),
        KeyBinding::new("down", SidebarNext, Some("Sidebar")),
        KeyBinding::new("home", SidebarHome, Some("Sidebar")),
        KeyBinding::new("end", SidebarEnd, Some("Sidebar")),
        KeyBinding::new("enter", SidebarConfirm, Some("Sidebar")),
        KeyBinding::new("escape", SidebarClose, Some("Sidebar")),
        // Option+↑/↓ reorder the row under the cursor — the keyboard path to
        // what dragging a header or a session row does (issue #143).
        KeyBinding::new("alt-up", SidebarMoveRowUp, Some("Sidebar")),
        KeyBinding::new("alt-down", SidebarMoveRowDown, Some("Sidebar")),
        // The arrows are spent moving the row cursor, so the session preview
        // scrolls by the page. Nothing else in the sidebar pages.
        KeyBinding::new("pageup", SidebarPreviewUp, Some("Sidebar")),
        KeyBinding::new("pagedown", SidebarPreviewDown, Some("Sidebar")),
        // Shift-F10 / the Menu key open the cursor row's context menu — the
        // keyboard route to what a right-click opens.
        KeyBinding::new("shift-f10", SidebarOpenRowMenu, Some("Sidebar")),
        KeyBinding::new("menu", SidebarOpenRowMenu, Some("Sidebar")),
        // `j`/`k` move the row cursor too, but only while no text field is
        // focused: the sidebar's search input sits inside this context, and a
        // plain letter binding would otherwise swallow what the user types.
        KeyBinding::new("j", SidebarNext, Some("Sidebar && !Composer")),
        KeyBinding::new("k", SidebarPrev, Some("Sidebar && !Composer")),
        // The Git page's History, Issues and Pull requests lists: a keyboard
        // cursor that moves without opening anything (each open runs `git` or
        // `gh`), and Enter to open the row under it. The context rides the
        // list's scroller, which holds no text field.
        KeyBinding::new("up", GitListPrev, Some("GitList")),
        KeyBinding::new("down", GitListNext, Some("GitList")),
        KeyBinding::new("k", GitListPrev, Some("GitList && !Composer")),
        KeyBinding::new("j", GitListNext, Some("GitList && !Composer")),
        KeyBinding::new("home", GitListHome, Some("GitList")),
        KeyBinding::new("end", GitListEnd, Some("GitList")),
        KeyBinding::new("enter", GitListConfirm, Some("GitList")),
        // A focused switch flips with Space or Enter, the way a native toggle
        // does. Its context rides the switch's own focus handle.
        KeyBinding::new("space", SwitchToggle, Some("Switch")),
        KeyBinding::new("enter", SwitchToggle, Some("Switch")),
        // A focused subagent row opens and closes its child's log. Escape
        // only closes; on a closed row it propagates to the global abort.
        KeyBinding::new("enter", SubagentRowToggle, Some("SubagentRow")),
        KeyBinding::new("space", SubagentRowToggle, Some("SubagentRow")),
        KeyBinding::new("escape", SubagentRowClose, Some("SubagentRow")),
        // A focused activity disclosure folds or unfolds, like a native
        // disclosure button.
        KeyBinding::new("enter", ActivityToggle, Some("ActivityToggle")),
        KeyBinding::new("space", ActivityToggle, Some("ActivityToggle")),
    ]);
    // Ctrl+arrow moves by word off macOS; registered later so it wins over secondary-left/right.
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("ctrl-left", WordLeft, Some("Composer")),
        KeyBinding::new("ctrl-right", WordRight, Some("Composer")),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some("Composer")),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, Some("Composer")),
        KeyBinding::new("ctrl-left", WordLeft, Some("Editor")),
        KeyBinding::new("ctrl-right", WordRight, Some("Editor")),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some("Editor")),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, Some("Editor")),
    ]);
}

/// The native macOS menu bar. GPUI dispatches these as ordinary actions
/// (`cx.dispatch_action`), validated against the focused window, so each item
/// is enabled only where its handler is live and shows the key equivalent
/// bound in [`bind_keys`].
///
/// GPUI's menu API only exposes app/action menus and the system `Services`
/// submenu — there is no selector for the standard Hide/Hide Others/Show All
/// or Window items — so this is deliberately the smallest set that matches the
/// real commands the app can perform.
///
/// Rebuilt (see `set_app_menus`) whenever the interface language changes, so
/// the labels always read in the active locale.
pub(crate) fn app_menus() -> Vec<Menu> {
    let app = tr!("app.name");
    vec![
        Menu {
            name: app.clone().into(),
            items: vec![
                MenuItem::action(tr!("menu.about", app = app.clone()), OpenAbout),
                MenuItem::action(tr!("menu.check_for_updates"), CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.settings"), OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu(tr!("menu.services"), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.quit", app = app.clone()), Quit),
            ],
        },
        Menu {
            name: tr!("menu.file").into(),
            items: vec![
                MenuItem::action(tr!("menu.new_task"), NewSession),
                MenuItem::action(tr!("menu.refresh_sessions"), RefreshSessions),
            ],
        },
        // Editing keys ride the `Composer` context, so these enable while a
        // text field owns focus and grey out elsewhere.
        Menu {
            name: tr!("menu.edit").into(),
            items: vec![
                MenuItem::action(tr!("menu.cut"), Cut),
                MenuItem::action(tr!("menu.copy"), Copy),
                MenuItem::action(tr!("menu.paste"), Paste),
                MenuItem::action(tr!("menu.select_all"), SelectAll),
            ],
        },
        Menu {
            name: tr!("menu.view").into(),
            items: vec![
                MenuItem::action(tr!("menu.command_palette"), ToggleCommandPalette),
                MenuItem::action(tr!("menu.find_in_transcript"), ToggleSearch),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.toggle_sidebar"), ToggleSidebar),
                MenuItem::action(tr!("menu.toggle_terminal"), ToggleTerminal),
                MenuItem::action(tr!("explorer.toggle"), ToggleProjectPanel),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.usage"), ToggleUsage),
            ],
        },
    ]
}

/// Install the native menu bar for the active locale. Called once at startup
/// and again whenever the interface language changes.
pub(crate) fn set_app_menus(cx: &mut App) {
    cx.set_menus(app_menus());
}

fn main() {
    // A hidden re-exec of this binary performs the Unix install swap after
    // the app quits; it must run before any GPUI setup.
    if let Some(code) = updater::run_install_helper() {
        std::process::exit(code);
    }

    let mut application = Application::new().with_assets(assets::Assets);
    // Remote author avatars need an HTTP client; without one GPUI renders
    // nothing for `img("https://…")` and the monogram fallback shows instead.
    if let Some(client) = http::avatar_client() {
        application = application.with_http_client(client);
    }
    // The Dock's reopen request — a windowless app is asked to show one
    // again — is answered from `main_window` alongside the window itself.
    main_window::install_reopen_handler(&mut application);
    application.run(|cx: &mut App| {
        // Rename the process before the menu bar is built so macOS labels the
        // application menu "Orbit" instead of the executable (`orbit-pi`).
        platform::set_process_name("Orbit");
        bind_keys(cx);
        theme::init(cx);
        // Adopt the persisted interface language before the first paint (and
        // before the menu bar below reads its labels).
        i18n::set_language(theme::get(cx).ui.language);
        // The composer spell-checks its own text through AppKit, which a unit
        // test has no window server for. This is the running app on the main
        // thread, so the platform checker may be used from here on.
        spellcheck::start();
        // Install the native menu bar after the keymap exists so each item
        // picks up its key equivalent.
        set_app_menus(cx);
        // Arm the background updater before the app reads its global. Debug
        // builds, a keyless build, and a bare `cargo run` binary all leave it
        // dormant. The launch check runs on its own thread.
        let updater = updater::Updater::init();
        cx.set_global(updater::UpdaterState(updater));
        // Register bundled faces before the font pickers enumerate GPUI families.
        assets::register_zed_fonts(cx).expect("failed to register Zed fonts");
        assets::register_symbol_fonts(cx).expect("failed to register the symbols font");
        assets::register_bundled_fonts(cx).expect("failed to register bundled fonts");
        app_icon::set_dock_icon();

        // `main_window` owns the one window and the shell it renders; the
        // reopen handler registered above re-opens it from the Dock.
        main_window::open(cx);

        // If this launch replaced an older build, tell the waiting helper the
        // new window is up so it can commit the swap instead of rolling back.
        updater::signal_relaunch_ready();

        // `Quit` is an app-level action, but a fork in flight belongs to the
        // app entity: route the request through it so the quit can wait for
        // pi's reply instead of leaving a branch this run never adopted.
        cx.on_action(|_: &Quit, cx| main_window::request_quit(cx));
    });
}
