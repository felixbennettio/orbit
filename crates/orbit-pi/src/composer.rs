//! Multi-line composer input: text wraps, the editor grows to
//! `MAX_LINES` and then scrolls internally, `Enter` submits, `Shift+Enter`
//! inserts a newline, and ↑/↓ move the caret between visual rows.
//!
//! Built on gpui's `shape_text`/`WrappedLine` (the 0.2.2 text system caches
//! shaped layouts, so re-shaping on keystrokes is cheap). IME composition is
//! tracked as a marked range: preedit updates replace the span in place and
//! commits/cancellations clear it (see `EntityInputHandler` below).

use std::ops::Range;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

use gpui::{
    div, fill, point, prelude::*, px, relative, size, AnyElement, App, Bounds, ClipboardEntry,
    ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, Image, InspectorElementId,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels,
    ScrollWheelEvent, SharedString, Style, Task, TextAlign, TextRun, Timer, UTF16Selection,
    UnderlineStyle, Window, WrappedLine,
};

use crate::ui::menu::{context_menu_entry, context_menu_separator, context_menu_surface};
use crate::ui::popover::{anchored_popover_at, PopoverExt};
use crate::ui::style::control::ControlExt;
use crate::{
    highlight::{self, Lang},
    mentions::{detect_trigger, tokenize_mentions, MentionKind, SharedAutocomplete, Trigger},
    theme, Backspace, Copy, Cut, Delete, DeleteWordBackward, Down, End, Home, Left, LineLeft, LineRight, Newline,
    Paste, Redo, Right, SelectAll, SelectLeft, SelectLineLeft, SelectLineRight, SelectRight,
    SelectWordLeft, SelectWordRight, Undo, Up, WordLeft, WordRight,
};

/// Visual rows the editor grows to before it scrolls internally.
const MAX_LINES: usize = 8;

/// Idle beat after an edit or caret move before the caret starts blinking —
/// the caret holds solid while typing, the way a native field behaves.
const BLINK_RESUME_DELAY: Duration = Duration::from_millis(300);
/// Caret on/off half-period (a ~1s cycle).
const BLINK_INTERVAL: Duration = Duration::from_millis(530);

/// Undo history bounds: at most this many snapshots, and this many bytes of
/// buffer across them. A whole-file editor produces large snapshots, so the
/// byte budget matters more than the count.
const UNDO_LIMIT: usize = 128;
const UNDO_BYTES: usize = 16 * 1024 * 1024;
/// Edits within this window coalesce into one undo step (a typing run).
const UNDO_COALESCE: Duration = Duration::from_millis(400);

/// A pause this long ends a typing run, so the spell check runs then instead of
/// on every keystroke. Long enough to skip mid-word states, short enough that
/// the squiggle lands while the sentence is still being read.
const SPELL_CHECK_DELAY: Duration = Duration::from_millis(350);

/// Sent-prompt recall for the composer (`up`/`down` walk it, terminal-style).
/// The app records every submitted prompt; the composer previews entries,
/// stashing the in-progress text on the first ↑ and restoring it when the
/// user cycles back past the newest entry. Pure state — unit-tested below.
pub struct PromptHistory {
    entries: std::collections::VecDeque<String>,
    /// Index previewed while cycling; `None` when not cycling.
    nav: Option<usize>,
    /// The composer's text before cycling started; restored past the newest.
    stash: String,
}

impl PromptHistory {
    const LIMIT: usize = 200;

    fn new() -> Self {
        Self {
            entries: std::collections::VecDeque::new(),
            nav: None,
            stash: String::new(),
        }
    }

    pub fn shared() -> SharedPromptHistory {
        std::rc::Rc::new(std::cell::RefCell::new(Self::new()))
    }

    /// A submitted prompt joins the log (newest last); consecutive dupes
    /// collapse, and any in-progress cycling ends.
    pub fn record(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.reset();
        if self.entries.back().is_some_and(|last| last == text) {
            return;
        }
        self.entries.push_back(text.to_string());
        while self.entries.len() > Self::LIMIT {
            self.entries.pop_front();
        }
    }

    /// The entry one step older than the preview (the newest on the first
    /// step), stashing the composer's current text on the way in.
    pub fn prev(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let nav = match self.nav {
            Some(nav) => nav.saturating_sub(1),
            None => {
                self.stash = current.to_string();
                self.entries.len() - 1
            }
        };
        self.nav = Some(nav);
        self.entries.get(nav).cloned()
    }

    /// One step newer; past the newest the stash comes back and cycling ends.
    pub fn next(&mut self) -> Option<String> {
        let nav = self.nav?;
        if nav + 1 < self.entries.len() {
            self.nav = Some(nav + 1);
            self.entries.get(nav + 1).cloned()
        } else {
            self.nav = None;
            Some(std::mem::take(&mut self.stash))
        }
    }

    /// True while ↑/↓ are cycling previews (an edit or caret move ends it).
    pub fn is_navigating(&self) -> bool {
        self.nav.is_some()
    }

    /// Stop cycling and drop the stash.
    pub fn reset(&mut self) {
        self.nav = None;
    }
}

pub type SharedPromptHistory = std::rc::Rc<std::cell::RefCell<PromptHistory>>;

/// What a masked field paints for each byte of its text.
const MASK_GLYPH: &str = "•";

/// One undo point: the buffer plus the caret/selection to restore.
#[derive(Clone)]
struct Snapshot {
    content: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

pub struct ComposerInput {
    focus_handle: FocusHandle,
    content: String,
    /// A secret field (an SSH password): paints one [`MASK_GLYPH`] per byte
    /// of the text and refuses copy and cut. See [`Self::with_masked`].
    masked: bool,
    placeholder: SharedString,
    /// Translation key for the placeholder, resolved at paint time so
    /// switching the interface language updates the field without rebuilding
    /// it. Preferred over [`Self::with_placeholder`] for user-facing copy;
    /// `with_placeholder` stays for literal text such as `sk-…` or a URL
    /// example. A field with neither paints no placeholder.
    placeholder_key: Option<SharedString>,
    /// Named `%{…}` values substituted into [`Self::placeholder_key`] at paint
    /// time. Empty for keys without interpolation.
    placeholder_vars: Vec<(SharedString, SharedString)>,
    /// Element id used in `render`. Defaults to `composer-input`; form
    /// fields override it so several inputs can coexist as siblings.
    element_id: SharedString,
    /// Key context flags for this input (space separated). Defaults to
    /// `Composer`; the model picker's filter input adds a `Picker` flag so
    /// the picker's enter/escape/arrow bindings can take precedence at the
    /// same dispatch depth.
    key_context: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    is_selecting: bool,
    /// Active IME composition span (byte offsets into `content`), or `None`
    /// outside a composition. Platform composition updates carry ranges
    /// relative to the composition text and often pass no replacement range,
    /// so the previous preedit span must be remembered to replace it in
    /// place instead of appending a new copy each keystroke.
    marked_range: Option<Range<usize>>,
    /// Whether the IME owns the next keystrokes, tracked separately from
    /// [`Self::marked_range`] because a composition session outlives its
    /// preedit: Sogou keeps the session and its candidate window open while
    /// the composition string is empty, e.g. once Backspace has deleted every
    /// pinyin letter, and reports that as an empty preedit update. Equating
    /// "composing" with "a marked span exists" ends the session there, so
    /// Enter submits the draft and Backspace deletes committed text while the
    /// IME is still waiting for them (issue #100).
    composing: bool,
    /// Layout snapshot from the last prepaint, for hit-testing and IME
    /// bounds outside the paint pass.
    last_lines: Vec<WrappedLine>,
    /// Byte offset of each logical line's first byte (`WrappedLine::len`
    /// excludes the newline that `shape_text` split off, hence +1 steps).
    last_line_starts: Vec<usize>,
    last_line_height: Pixels,
    last_bounds: Option<Bounds<Pixels>>,
    last_wrap_width: Option<Pixels>,
    /// Visual rows across all logical lines at the last wrap width.
    last_total_rows: usize,
    /// Vertical scroll in content pixels (0 until the editor exceeds
    /// `max_lines` rows).
    scroll_offset: Pixels,
    /// Caret byte offset at the last prepaint. The caret is only pulled back
    /// into view when it actually moves; a mouse-wheel scroll leaves it put,
    /// so the offset the wheel set is not snapped back on the next frame.
    last_caret: usize,
    max_lines: usize,
    /// Shared `/`-command and `@`-mention menu state. When the menu is
    /// open, ↑/↓ move the highlight instead of the caret (Enter/Escape are
    /// intercepted by the app, which owns those actions).
    autocomplete: Option<SharedAutocomplete>,
    /// Shared sent-prompt log: ↑ on the first row recalls the previous
    /// prompt, ↓ moves newer (or restores the in-progress text).
    prompt_history: Option<SharedPromptHistory>,
    /// Images pasted (or attached) since the app last drained them — the
    /// app turns these into message attachments.
    pub pasted_images: Vec<Image>,
    /// File URLs copied from the system file manager, awaiting attachment.
    pub pasted_files: Vec<std::path::PathBuf>,
    /// Long pasted text since the app last drained it — the app turns these
    /// into collapsible pills instead of flooding the box.
    pub pasted_texts: Vec<String>,
    /// Whether a paste may set files, images and long text aside in the
    /// `pasted_*` queues above. Only the chat composer's are ever drained, so
    /// any other field takes the clipboard's text inline instead.
    attachments: bool,
    /// Caret blink: whether the caret paints this frame, the epoch that
    /// invalidates superseded timers, and the pending timer task (dropped
    /// when a newer wake replaces it, which cancels it).
    caret_visible: bool,
    blink_active: bool,
    blink_epoch: usize,
    _blink_task: Option<Task<()>>,
    /// Content + selection at the last render, so an edit or caret move can
    /// hold the caret solid for a beat before it resumes blinking.
    blink_content: String,
    blink_selection: Range<usize>,
    /// When set, the editor paints syntax colors for `lang` (the Explorer's
    /// code files). `None` keeps the plain/mention ink.
    syntax: Option<Lang>,
    /// Paint a line-number gutter (the Explorer's editor).
    gutter: bool,
    /// Wrap long lines. The Explorer disables it so one logical line is one
    /// visual row and the gutter stays aligned.
    wrap: bool,
    /// Fill the parent's height and scroll internally, instead of auto-growing
    /// to `max_lines`.
    fill: bool,
    /// Bumped on every text mutation. Observers use it to tell an edit from a
    /// caret move or blink without cloning the buffer on each notify.
    revision: u64,
    /// Gutter width from the last prepaint, for mouse hit-testing.
    last_gutter: Pixels,
    /// Undo/redo history. Bounded by count and total bytes so a whole-file
    /// buffer cannot balloon memory.
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    undo_bytes: usize,
    /// Timestamp of the last recorded edit, for coalescing a typing run into
    /// one undo step. `None` after a caret move or undo/redo.
    last_edit: Option<Instant>,
    /// Underline misspelled words in this field (the chat composer opts in;
    /// the code editor and form fields do not). The preference gate and the
    /// platform check both live behind `spellcheck::enabled`.
    spell_check: bool,
    /// Misspelled byte ranges from the last check, painted as wavy underlines.
    /// They can lag the buffer by an edit, so the paint clamps them.
    spell_ranges: Vec<Range<usize>>,
    /// The `revision` [`Self::spell_ranges`] were computed for.
    spell_revision: u64,
    /// A debounce is already waiting to run the next check.
    spell_pending: bool,
    _spell_task: Option<Task<()>>,
    /// The right-click spelling menu: the word, its replacement candidates and
    /// where the pointer opened it. `None` while it is closed.
    spell_menu: Option<SpellMenu>,
}

/// A misspelled word's context menu.
struct SpellMenu {
    /// The word's byte range in the buffer; replacing it edits exactly this.
    range: Range<usize>,
    /// The word as it read when the menu opened, so a replacement can verify
    /// it is still the same text before touching the buffer.
    word: String,
    /// What the checker suggests, best first. Empty means "no guesses".
    guesses: Vec<String>,
    /// Window-space point the right-click landed on: the menu's top-left.
    at: gpui::Point<Pixels>,
    /// The buffer revision the menu was opened at. Any edit closes it: the
    /// word it was opened on no longer sits where it did.
    revision: u64,
}

impl ComposerInput {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx_focus_handle(_cx),
            content: String::new(),
            placeholder: "".into(),
            placeholder_key: None,
            placeholder_vars: Vec::new(),
            element_id: "composer-input".into(),
            key_context: "Composer".into(),
            selected_range: 0..0,
            selection_reversed: false,
            is_selecting: false,
            marked_range: None,
            composing: false,
            last_lines: Vec::new(),
            last_line_starts: Vec::new(),
            last_line_height: px(18.),
            last_bounds: None,
            last_wrap_width: None,
            last_total_rows: 1,
            scroll_offset: px(0.),
            last_caret: 0,
            masked: false,
            max_lines: MAX_LINES,
            autocomplete: None,
            prompt_history: None,
            pasted_texts: Vec::new(),
            pasted_images: Vec::new(),
            pasted_files: Vec::new(),
            attachments: false,
            caret_visible: true,
            blink_active: false,
            blink_epoch: 0,
            _blink_task: None,
            blink_content: String::new(),
            blink_selection: 0..0,
            syntax: None,
            gutter: false,
            wrap: true,
            fill: false,
            revision: 0,
            last_gutter: px(0.),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            undo_bytes: 0,
            last_edit: None,
            spell_check: false,
            spell_ranges: Vec::new(),
            spell_revision: 0,
            spell_pending: false,
            _spell_task: None,
            spell_menu: None,
        }
    }

    /// Override the placeholder with literal text (not translated). Prefer
    /// [`Self::with_placeholder_key`] for any copy a translator should see.
    pub fn with_placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self.placeholder_key = None;
        self.placeholder_vars.clear();
        self
    }

    /// Set the placeholder from a translation key, resolved at paint time so
    /// a language change updates it live. Pair with
    /// [`Self::with_placeholder_var`] when the key interpolates `%{…}`.
    pub fn with_placeholder_key(mut self, key: impl Into<SharedString>) -> Self {
        self.placeholder_key = Some(key.into());
        self.placeholder = SharedString::default();
        self.placeholder_vars.clear();
        self
    }

    /// Supply a named interpolation value for the placeholder key
    /// (`%{name}`), resolved at paint time.
    pub fn with_placeholder_var(
        mut self,
        name: impl Into<SharedString>,
        value: impl Into<SharedString>,
    ) -> Self {
        self.placeholder_vars.push((name.into(), value.into()));
        self
    }

    /// Switch the placeholder key at runtime — the chat composer names what
    /// Enter will do (describe the task / queue a follow-up / steer the live
    /// turn). A no-op when the key is unchanged, so it is safe to call from
    /// the heartbeat every tick.
    pub fn set_placeholder_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.placeholder_key.as_ref().map(|k| k.as_ref()) == Some(key) {
            return;
        }
        self.placeholder_key = Some(SharedString::from(key.to_string()));
        self.placeholder = SharedString::default();
        self.placeholder_vars.clear();
        cx.notify();
    }

    /// The placeholder text to paint in the current locale. Keyed and literal
    /// placeholders both converge here so the paint path and tests share one
    /// implementation.
    pub(crate) fn resolved_placeholder(&self) -> SharedString {
        resolve_placeholder(
            self.placeholder_key.as_ref().map(|key| key.as_ref()),
            &self.placeholder,
            &self.placeholder_vars,
            None,
        )
        .into()
    }

    /// Replace the key context flags for this input (space separated).
    pub fn with_key_context(mut self, context: impl Into<SharedString>) -> Self {
        self.key_context = context.into();
        self
    }

    /// Seed the content (used by the provider editor's form fields).
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.content = text.into();
        self.selected_range = self.content.len()..self.content.len();
        self
    }

    /// Override the element id so sibling inputs don't collide.
    pub fn with_element_id(mut self, id: impl Into<SharedString>) -> Self {
        self.element_id = id.into();
        self
    }

    /// Cap how many visual rows the editor grows to before scrolling.
    /// Form fields pass `1` so they stay a single line.
    /// Mask the field for a secret. The buffer is unchanged; only the paint
    /// differs, so editing, IME and undo behave as in any field. Offsets map
    /// between the text and the mask by a fixed factor (one glyph per byte),
    /// which keeps every caret, selection and hit-test conversion exact.
    pub fn with_masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    /// Display bytes per content byte: the mask glyph's width when masked.
    fn mask_scale(&self) -> usize {
        if self.masked {
            MASK_GLYPH.len()
        } else {
            1
        }
    }

    /// A display offset back to a content offset, on a character boundary so
    /// a click can never split a multi-byte character of the secret.
    fn content_offset_from_display(&self, display: usize) -> usize {
        let mut offset = (display / self.mask_scale()).min(self.content.len());
        while !self.content.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    pub fn with_max_lines(mut self, max_lines: usize) -> Self {
        self.max_lines = max_lines.max(1);
        self
    }

    /// Spell-check this field: misspelled words get a wavy underline once the
    /// typing pauses. Only the chat composer opts in — the Explorer's editor
    /// writes code, and a form field holds a name, a key or a path, none of
    /// which is prose. The Settings preference and the platform support are
    /// checked separately (`spellcheck::enabled`), so turning the switch off
    /// reaches an already-built composer.
    pub fn with_spell_check(mut self, spell_check: bool) -> Self {
        self.spell_check = spell_check;
        self
    }

    /// Set the syntax language after construction — the file's language is
    /// only known once the background read finishes.
    pub fn set_syntax(&mut self, lang: Option<Lang>, cx: &mut Context<Self>) {
        if self.syntax == lang {
            return;
        }
        self.syntax = lang;
        cx.notify();
    }

    /// Paint a line-number gutter down the left edge.
    pub fn with_gutter(mut self, gutter: bool) -> Self {
        self.gutter = gutter;
        self
    }

    /// Disable wrapping so one logical line is one visual row.
    pub fn with_wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Fill the parent's height and scroll internally, instead of growing to
    /// `max_lines`.
    pub fn with_fill(mut self, fill: bool) -> Self {
        self.fill = fill;
        self
    }

    /// Let a paste become attachments: files, images and long-text pills the
    /// app drains (chat composer only).
    pub fn with_attachments(mut self, attachments: bool) -> Self {
        self.attachments = attachments;
        self
    }

    /// Share the `/`+`@` autocomplete state (see `mentions::AutocompleteState`).
    pub fn with_autocomplete(mut self, state: SharedAutocomplete) -> Self {
        self.autocomplete = Some(state);
        self
    }

    /// Attach the sent-prompt log ↑/↓ recall pages through (chat composer).
    pub fn with_prompt_history(mut self, history: SharedPromptHistory) -> Self {
        self.prompt_history = Some(history);
        self
    }

    pub fn text(&self) -> String {
        self.content.clone()
    }

    /// Whether an IME composition session is open. Submit-like handlers must
    /// bail while this is set: Enter may be confirming an IME candidate, not
    /// asking to submit the draft. True even when the preedit string is empty
    /// — the session belongs to the IME, not to the span it currently marks.
    pub fn is_composing(&self) -> bool {
        self.composing
    }

    /// End the composition session: forget the preedit span and hand the keys
    /// back to the composer. Every path that means "the composition is over"
    /// (commit, cancel, `unmark_text`, a programmatic buffer replacement) goes
    /// through here, so the flag cannot outlive the span.
    fn end_composition(&mut self) {
        self.marked_range = None;
        self.composing = false;
    }

    /// Whether the IME has already let go of this field, from what the window
    /// can tell us.
    ///
    /// Focus leaving always ends a composition: the IME targets one control,
    /// so another one taking over means it is gone. A deactivated window ends
    /// it too on Windows — the IME cancels the composition there and gpui
    /// 0.2.2 drops `WM_IME_ENDCOMPOSITION` — where the flag would otherwise
    /// keep claiming every key after the user comes back from another app.
    /// macOS and X11 report the end themselves (`unmarkText`,
    /// `handle_ime_unmark`), so the caller passes `false` for them.
    fn composition_ended(&self, window: &Window, window_deactivation_ends: bool) -> bool {
        self.composing
            && (!self.focus_handle.is_focused(window)
                || (window_deactivation_ends && !window.is_window_active()))
    }

    /// Monotonic text-revision counter; changes only on actual edits, not on
    /// caret moves or blinks.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The active `/`-command or `@`-file trigger at the caret, if any.
    pub fn active_trigger(&self) -> Option<Trigger> {
        detect_trigger(&self.content, self.cursor_offset())
    }

    /// Whether any pasted images are waiting to be drained by the app.
    pub fn has_pasted_images(&self) -> bool {
        !self.pasted_images.is_empty()
    }

    pub fn has_pasted_texts(&self) -> bool {
        !self.pasted_texts.is_empty()
    }

    /// Replace `range` with `text` (used by autocomplete commits).
    pub fn replace_range(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.reset_prompt_nav();
        self.record_undo();
        let start = range.start.min(self.content.len());
        let end = range.end.min(self.content.len()).max(start);
        self.content = self.content[0..start].to_owned() + text + &self.content[end..];
        self.selected_range = start + text.len()..start + text.len();
        self.end_composition();
        self.revision = self.revision.wrapping_add(1);
        cx.notify();
    }
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.reset_prompt_nav();
        self.content.clear();
        self.forget_spelling();
        self.selected_range = 0..0;
        self.end_composition();
        self.scroll_offset = px(0.);
        self.revision = self.revision.wrapping_add(1);
        self.reset_history();
        cx.notify();
    }

    /// Replace the whole content and place the caret at the end. Used to seed
    /// form fields from app state (session rename, restored queue text).
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.reset_prompt_nav();
        self.content = text.into();
        self.forget_spelling();
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.end_composition();
        self.scroll_offset = px(0.);
        self.revision = self.revision.wrapping_add(1);
        self.reset_history();
        cx.notify();
    }

    /// Replace the whole content and place the caret at the start. The Explorer
    /// opens a file at the top, not scrolled to its last line.
    pub fn set_text_at_start(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.reset_prompt_nav();
        self.content = text.into();
        self.forget_spelling();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.end_composition();
        self.scroll_offset = px(0.);
        self.revision = self.revision.wrapping_add(1);
        self.reset_history();
        cx.notify();
    }

    /// Insert `text` at the caret (files dropped on the composer reference
    /// non-image attachments by path here).
    pub fn insert_at_caret(&mut self, text: &str, cx: &mut Context<Self>) {
        let at = self.cursor_offset();
        self.replace_range(at..at, text, cx);
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus_handle);
    }

    // ── caret blink ────────────────────────────────────────────────────

    /// Drive the caret blink from focus: start it when the input gains
    /// focus, stop it when focus leaves, and hold the caret solid for a beat
    /// after any edit or caret move before it resumes. Called once per render.
    fn sync_caret_blink(&mut self, window: &Window, cx: &mut Context<Self>) {
        let edited =
            self.content != self.blink_content || self.selected_range != self.blink_selection;
        if edited {
            self.blink_content = self.content.clone();
            self.blink_selection = self.selected_range.clone();
        }

        if !self.focus_handle.is_focused(window) {
            if self.blink_active {
                self.blink_active = false;
                self.blink_epoch += 1; // invalidate the pending timer
                self.caret_visible = true;
            }
            return;
        }

        if !self.blink_active {
            self.blink_active = true;
            self.wake_caret(cx);
        } else if edited {
            self.wake_caret(cx);
        }
    }

    /// Show the caret now and schedule the first blink after the idle delay.
    fn wake_caret(&mut self, cx: &mut Context<Self>) {
        self.caret_visible = true;
        self.blink_epoch += 1;
        let epoch = self.blink_epoch;
        self.schedule_blink(BLINK_RESUME_DELAY, epoch, cx);
    }

    /// Toggle the caret and schedule the next toggle, unless a newer wake has
    /// superseded this timer or focus has left.
    fn blink(&mut self, epoch: usize, cx: &mut Context<Self>) {
        if epoch != self.blink_epoch || !self.blink_active {
            return;
        }
        self.caret_visible = !self.caret_visible;
        cx.notify();
        self.schedule_blink(BLINK_INTERVAL, epoch, cx);
    }

    fn schedule_blink(&mut self, after: Duration, epoch: usize, cx: &mut Context<Self>) {
        self._blink_task = Some(cx.spawn(async move |this, cx| {
            Timer::after(after).await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |input, cx| input.blink(epoch, cx)).ok();
            }
        }));
    }

    // ── spell check ──────────────────────────────────────────────────────

    /// Start a spelling check once typing pauses.
    ///
    /// Called from `render`, so every edit path — keys, IME, paste,
    /// autocomplete, history recall — reaches it through [`Self::revision`]
    /// instead of each one remembering to check. The check itself is an AppKit
    /// call on the main thread, so it is debounced out of the keystroke and
    /// never runs inside a paint pass.
    fn sync_spell_check(&mut self, cx: &mut Context<Self>) {
        // Any edit invalidates the word an open menu was opened on.
        if self
            .spell_menu
            .as_ref()
            .is_some_and(|menu| menu.revision != self.revision)
        {
            self.spell_menu = None;
            cx.notify();
        }
        // Off (or unsupported): the paint gate drops the marks, and the last
        // result is kept — it still describes this text, so switching back on
        // only needs a fresh check when the draft changed meanwhile.
        if !self.spell_check || !crate::spellcheck::enabled(cx) {
            return;
        }
        if self.spell_pending || self.revision == self.spell_revision {
            return;
        }
        self.spell_pending = true;
        self._spell_task = Some(cx.spawn(async move |this, cx| {
            Timer::after(SPELL_CHECK_DELAY).await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |input, cx| input.check_spelling(cx)).ok();
            }
        }));
    }

    /// Check the buffer and repaint only when the marks actually changed — a
    /// paused composer is already repainting for the caret blink, and an
    /// unchanged result must not add a frame.
    fn check_spelling(&mut self, cx: &mut Context<Self>) {
        self.spell_pending = false;
        self.spell_revision = self.revision;
        let ranges = crate::spellcheck::misspelled_ranges(&self.content);
        if ranges != self.spell_ranges {
            self.spell_ranges = ranges;
            cx.notify();
        }
    }

    /// Drop the painted marks when the buffer is replaced wholesale: the old
    /// ranges describe text that is gone, and clamping would only move them.
    fn forget_spelling(&mut self) {
        self.spell_ranges.clear();
        self.spell_menu = None;
    }

    /// Right-click on a marked word: offer the checker's suggestions at the
    /// pointer, the way a native text view does.
    ///
    /// Only a *marked* word opens the menu. The squiggle is the promise that
    /// the word was checked; a menu on a word the checker approved would make
    /// the mark meaningless. Clicking anywhere else does nothing, exactly as
    /// before.
    fn on_right_click(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The preference and the platform are not re-checked here: off macOS
        // `spell_ranges` is always empty, and a field that was never asked to
        // spell-check has no marks to click.
        if !self.spell_check {
            return;
        }
        let offset = self.index_for_mouse_position(event.position);
        let marked = crate::spellcheck::clamp_ranges(&self.content, &self.spell_ranges);
        let Some(range) = spell_target_at(&self.content, &marked, offset) else {
            return;
        };
        let word = self.content[range.clone()].to_string();
        let guesses = crate::spellcheck::guesses(&word);
        self.spell_menu = Some(SpellMenu {
            range,
            word,
            guesses,
            at: event.position,
            revision: self.revision,
        });
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn close_spell_menu(&mut self, cx: &mut Context<Self>) {
        if self.spell_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Whether the right-click spelling menu is open (Escape's cascade asks).
    pub(crate) fn is_spell_menu_open(&self) -> bool {
        self.spell_menu.is_some()
    }

    /// Replace the marked word with suggestion `index`. One undo step, and the
    /// next check runs on the following render (the revision moved).
    ///
    /// It takes the menu, so a duplicate dispatch cannot apply a second edit at
    /// a range the first one already moved.
    fn apply_spell_guess(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.spell_menu.take() else {
            return;
        };
        let Some(guess) = menu.guesses.get(index).cloned() else {
            return;
        };
        // The word has to still be there: an edit between opening the menu and
        // picking a suggestion closes it on the next frame, and this is the
        // check that makes a replacement impossible even if that frame never
        // came.
        if self.content.get(menu.range.clone()) != Some(menu.word.as_str()) {
            return;
        }
        self.replace_range(menu.range, &guess, cx);
    }

    /// Add the marked word to the user's dictionary and re-check, so the mark
    /// it was opened from goes away instead of lingering as a stale squiggle.
    fn learn_spell_word(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.spell_menu.take() else {
            return;
        };
        crate::spellcheck::learn(&self.content[menu.range]);
        self.check_spelling(cx);
    }

    // ── movement ───────────────────────────────────────────────────────

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        // While the autocomplete menu is open the arrows navigate it, not
        // the caret.
        if self.autocomplete_navigate(-1, cx) {
            return;
        }
        if self.history_recall(-1, cx) {
            return;
        }
        self.move_vertically(-1., cx);
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.autocomplete_navigate(1, cx) {
            return;
        }
        if self.history_recall(1, cx) {
            return;
        }
        self.move_vertically(1., cx);
    }

    /// ↑ recalls older prompts (from the first visual row), ↓ steps newer and
    /// finally restores the text the user was writing. Returns true when the
    /// keystroke was consumed by history.
    fn history_recall(&mut self, delta: i32, cx: &mut Context<Self>) -> bool {
        let Some(history) = self.prompt_history.clone() else {
            return false;
        };
        if !self.selected_range.is_empty() {
            return false;
        }
        if history.borrow().is_navigating() {
            // Cycling: ↑/↓ keep paging regardless of where the caret sits.
        } else if delta > 0 {
            // Not cycling: ↓ is an ordinary caret move.
            return false;
        } else if self.caret_row() != 0 {
            return false;
        }
        let recalled = {
            let mut history = history.borrow_mut();
            if delta < 0 {
                history.prev(&self.content)
            } else {
                history.next()
            }
        };
        let Some(text) = recalled else {
            return false;
        };
        // One undo step back to the pre-cycling text (coalescing merges the
        // paging itself), caret at the end, without touching history's nav.
        self.record_undo();
        self.content = text;
        self.forget_spelling();
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.end_composition();
        self.scroll_offset = px(0.);
        self.revision = self.revision.wrapping_add(1);
        cx.notify();
        true
    }

    /// The caret's visual row (0-based) from the last layout; 0 before the
    /// first layout, which is only ever the single-line case.
    fn caret_row(&self) -> usize {
        if self.last_lines.is_empty() {
            return 0;
        }
        let y: f32 = self.position_for_offset(self.cursor_offset()).y.into();
        let line_height: f32 = self.last_line_height.into();
        (y / line_height.max(1.)) as usize
    }

    /// End any prompt-history cycling (every edit or deliberate caret move).
    fn reset_prompt_nav(&mut self) {
        if let Some(history) = &self.prompt_history {
            history.borrow_mut().reset();
        }
    }

    /// Move the autocomplete highlight when the menu is open. Returns true
    /// when the keystroke was consumed by the menu.
    fn autocomplete_navigate(&mut self, delta: i32, cx: &mut Context<Self>) -> bool {
        let Some(state) = &self.autocomplete else {
            return false;
        };
        let mut state = state.borrow_mut();
        if !state.open || state.count == 0 {
            return false;
        }
        state.move_highlight(delta);
        drop(state);
        cx.notify();
        true
    }

    /// Move the caret one visual row up/down, preserving the horizontal
    /// position when possible.
    fn move_vertically(&mut self, rows: f32, cx: &mut Context<Self>) {
        if self.last_lines.is_empty() {
            return;
        }
        let line_height = self.last_line_height;
        let caret = self.position_for_offset(self.cursor_offset());
        let target_y = caret.y + line_height * rows;
        if target_y < px(0.) {
            self.move_to(0, cx);
            return;
        }
        self.move_to(self.index_at_content_position(point(caret.x, target_y)), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.select_to(self.previous_boundary(self.cursor_offset()), cx)
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.select_to(self.next_boundary(self.selected_range.end), cx)
    }

    /// Option+Left / Option+Right: move one word at a time (macOS text-field
    /// convention).
    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.move_to(self.previous_word_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.move_to(self.next_word_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.select_to(self.previous_word_boundary(self.cursor_offset()), cx)
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.select_to(self.next_word_boundary(self.cursor_offset()), cx)
    }

    /// Cmd+Left / Cmd+Right: jump to the start/end of the wrapped row the
    /// caret is on (a logical line's edge when it doesn't wrap).
    fn line_left(&mut self, _: &LineLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.move_to(self.line_start(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn line_right(&mut self, _: &LineRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.move_to(self.line_end(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_line_left(&mut self, _: &SelectLineLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.select_to(self.line_start(self.cursor_offset()), cx)
    }

    fn select_line_right(&mut self, _: &SelectLineRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.select_to(self.line_end(self.selected_range.end), cx)
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.move_to(self.content.len(), cx);
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.replace_text_in_range(None, "\n", window, cx);
    }

    // ── undo / redo ────────────────────────────────────────────────────

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    /// Record the pre-edit buffer as an undo point. A run of edits within
    /// [`UNDO_COALESCE`] shares one point, so `cmd-z` rewinds a burst of typing
    /// rather than one keystroke at a time.
    fn record_undo(&mut self) {
        let now = Instant::now();
        let coalesce = self
            .last_edit
            .is_some_and(|at| now.duration_since(at) < UNDO_COALESCE);
        if !coalesce {
            self.push_undo(self.snapshot());
        }
        self.redo_stack.clear();
        self.last_edit = Some(now);
    }

    fn push_undo(&mut self, snapshot: Snapshot) {
        self.undo_bytes = self.undo_bytes.saturating_add(snapshot.content.len());
        self.undo_stack.push(snapshot);
        while self.undo_stack.len() > UNDO_LIMIT || self.undo_bytes > UNDO_BYTES {
            let dropped = self.undo_stack.remove(0);
            self.undo_bytes = self.undo_bytes.saturating_sub(dropped.content.len());
            if self.undo_stack.is_empty() {
                break;
            }
        }
    }

    /// A programmatic whole-buffer replacement (seeding a file, clearing a
    /// field) is a new document, not an edit: it starts a fresh history.
    fn reset_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.undo_bytes = 0;
        self.last_edit = None;
    }

    fn apply_snapshot(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.content = snapshot.content;
        self.selected_range = snapshot.selected_range;
        self.selection_reversed = snapshot.selection_reversed;
        self.end_composition();
        self.scroll_offset = px(0.);
        self.revision = self.revision.wrapping_add(1);
        self.last_edit = None;
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        let Some(snapshot) = self.undo_stack.pop() else {
            return;
        };
        self.undo_bytes = self.undo_bytes.saturating_sub(snapshot.content.len());
        let current = self.snapshot();
        self.redo_stack.push(current);
        self.apply_snapshot(snapshot, cx);
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        let Some(snapshot) = self.redo_stack.pop() else {
            return;
        };
        self.push_undo(self.snapshot());
        self.apply_snapshot(snapshot, cx);
    }

    // ── editing ────────────────────────────────────────────────────────

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        // Protect a real preedit and Windows' empty-preedit IME session (#100).
        // On macOS GPUI offers Backspace to AppKit first. If the action still
        // reaches us with no marked text, a lingering composition flag must
        // not swallow the key. The replacement below clears that flag.
        if self.is_composing() && (!cfg!(target_os = "macos") || self.marked_range.is_some()) {
            return;
        }
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_word_backward(&mut self, _: &DeleteWordBackward, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_word_boundary(self.cursor_offset()), cx)
        }
        self.backspace(&Backspace, window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // While the spelling menu is open a press belongs to it: a row handles
        // its own click, and the popover's outside handler closes the menu.
        // The caret must not move under a context menu — and moving it here
        // would repaint between a row's mouse-down and mouse-up, which drops
        // the row's click entirely.
        if self.spell_menu.is_some() {
            return;
        }
        // Focus on press, like a native field: the arrows and clipboard keys
        // are live before the button is released, and the input does not
        // depend on an ancestor's mouse-up handler to claim focus.
        window.focus(&self.focus_handle);
        self.is_selecting = true;
        let offset = self.index_for_mouse_position(event.position);
        match event.click_count {
            // Double-click selects the run under the pointer; triple-click
            // selects the whole logical line.
            2 => self.select_word_at(offset, cx),
            n if n >= 3 => self.select_line_at(offset, cx),
            // Shift extends the existing selection, a plain click drops it.
            _ if event.modifiers.shift => self.select_to(offset, cx),
            _ => self.move_to(offset, cx),
        }
    }

    /// Select the character-class run (word, punctuation, or whitespace)
    /// containing `offset`.
    fn select_word_at(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = word_range_at(&self.content, offset);
        self.selection_reversed = false;
        cx.notify();
    }

    /// Select the logical line containing `offset` (its trailing newline
    /// included, so deleting the selection merges the lines like a native
    /// field).
    fn select_line_at(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = line_range_at(&self.content, offset);
        self.selection_reversed = false;
        cx.notify();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx)
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.last_total_rows.max(1);
        let visible = rows.min(self.max_lines);
        // A field whose text all fits has nothing to scroll: leave the wheel
        // to the page so hovering an input never stalls it.
        if rows <= visible {
            return;
        }
        // An overflowing field owns the wheel. Left to bubble, the scroll
        // view behind it (the Report a bug form) scrolls too (issue #126).
        cx.stop_propagation();
        let max_scroll = ((rows - visible) as f32 * self.last_line_height).max(px(0.));
        let dy = event.delta.pixel_delta(self.last_line_height).y;
        self.scroll_offset = (self.scroll_offset - dy).clamp(px(0.), max_scroll);
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        // Only the chat composer's attachment queues are ever drained. Any
        // other field (Report a bug, dialogs, commit messages) would swallow
        // what it set aside, so it pastes the clipboard's text, however long
        // (issue #125).
        if self.attachments {
            // Finder also supplies a generic file icon as an image; use the
            // actual file URL before considering that preview.
            let files = crate::platform::clipboard_file_paths();
            if !files.is_empty() {
                self.pasted_files.extend(files);
                cx.notify();
                return;
            }
        }
        let item = cx.read_from_clipboard();
        if self.attachments {
            // Pasted images become message attachments ("Show pasted
            // images as attachments") — the app drains `pasted_images` and
            // renders chips above the composer.
            let mut images: Vec<Image> = item
                .as_ref()
                .map(|item| {
                    item.entries()
                        .iter()
                        .filter_map(|entry| match entry {
                            ClipboardEntry::Image(image) => Some(image.clone()),
                            ClipboardEntry::String(_) => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            // GPUI misses the formats screenshot tools actually write: a
            // CF_DIB bitmap on Windows, and a TIFF that it never reaches on
            // macOS once the pasteboard also carries a path or caption. Read
            // that image before the text branch, or the shortcut pastes the
            // caption and drops the picture.
            if images.is_empty() {
                if let Some(bytes) = crate::platform::clipboard_image_png() {
                    images.push(Image::from_bytes(gpui::ImageFormat::Png, bytes));
                }
            }
            if !images.is_empty() {
                self.pasted_images.extend(images);
                cx.notify();
                return;
            }
        }
        if let Some(text) = item.as_ref().and_then(|item| item.text()) {
            // Windows terminals copy `\r\n`; lines here split on `\n` alone,
            // so a bare `\r` would linger at the end of every pasted row.
            let text = normalize_newlines(&text);
            #[cfg(target_os = "linux")]
            if self.attachments {
                if let Some(files) = crate::platform::clipboard_uri_list(&text) {
                    self.pasted_files.extend(files);
                    cx.notify();
                    return;
                }
            }
            // A long paste collapses into a pill above the composer — pasting
            // 200 lines of log must not turn the box into a scroll trap. The
            // app drains `pasted_texts` and folds the text back in on send.
            if self.attachments && should_pill_paste(&text) {
                self.pasted_texts.push(text);
                cx.notify();
            } else {
                self.replace_text_in_range(None, &text, window, cx)
            }
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        // A secret never reaches the clipboard.
        if self.masked {
            return;
        }
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() || self.masked {
            return;
        }
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    // ── geometry ───────────────────────────────────────────────────────

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.reset_prompt_nav();
        self.selected_range = offset..offset;
        // A caret move ends the current undo run.
        self.last_edit = None;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    /// Window position → position in content coordinates (scroll applied).
    fn content_position(&self, position: gpui::Point<Pixels>) -> gpui::Point<Pixels> {
        let Some(bounds) = self.last_bounds else {
            return point(px(0.), px(0.));
        };
        point(
            position.x - bounds.origin.x - self.last_gutter,
            position.y - bounds.origin.y + self.scroll_offset,
        )
    }

    /// The byte index under a point in *content* coordinates.
    fn index_at_content_position(&self, pos: gpui::Point<Pixels>) -> usize {
        if self.content.is_empty() || self.last_lines.is_empty() {
            return 0;
        }
        let line_height = self.last_line_height;
        let mut y_acc = px(0.);
        for (i, line) in self.last_lines.iter().enumerate() {
            let height = line.size(line_height).height;
            let is_last = i == self.last_lines.len() - 1;
            // `<` so a point exactly on a line boundary (e.g. the target of a
            // vertical caret move) belongs to the line below, not the one above.
            if pos.y < y_acc + height || is_last {
                let local_x = pos.x.clamp(px(0.), line.width());
                let local_y = pos.y.clamp(y_acc, y_acc + height - px(0.5)) - y_acc;
                // `closest_index_for_position` indexes within this logical
                // line; add the line's byte start to get a content offset.
                let local = line
                    .closest_index_for_position(point(local_x, local_y), line_height)
                    .unwrap_or_else(|ix| ix);
                let display = self.last_line_starts.get(i).copied().unwrap_or(0) + local;
                return self.content_offset_from_display(display);
            }
            y_acc += height;
        }
        self.content.len()
    }

    fn index_for_mouse_position(&self, position: gpui::Point<Pixels>) -> usize {
        self.index_at_content_position(self.content_position(position))
    }

    /// The (x, y) of a byte offset in content coordinates — y is the top of
    /// the visual row the offset sits on, counting all preceding lines.
    fn position_for_offset(&self, offset: usize) -> gpui::Point<Pixels> {
        let offset = offset * self.mask_scale();
        let line_height = self.last_line_height;
        let line_lens: Vec<usize> = self.last_lines.iter().map(|line| line.len()).collect();
        if let Some((i, local)) = line_at_offset(&self.last_line_starts, &line_lens, offset) {
            let line = &self.last_lines[i];
            let line_y: Pixels = self.last_lines[..i]
                .iter()
                .fold(px(0.), |acc, line| acc + line.size(line_height).height);
            let pos = line
                .position_for_index(local, line_height)
                .unwrap_or_else(|| {
                    point(
                        line.width(),
                        line.wrap_boundaries().len() as f32 * line_height,
                    )
                });
            return point(pos.x, line_y + pos.y);
        }
        point(px(0.), px(0.))
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf16_offset_to_utf8(&self.content, offset)
    }

    /// The document span a platform text replacement targets: the explicit
    /// range when the platform supplies one, else the active composition
    /// span, else the current selection. Windows IME passes `None` for both
    /// incremental updates and the final commit, so the marked range is what
    /// keeps those edits from landing on the wrong span.
    fn replacement_range(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        if let Some(range) = range_utf16 {
            return clamp_range(&self.content, self.range_from_utf16(&range));
        }
        if let Some(marked) = self.marked_range.clone() {
            return marked;
        }
        clamp_range(&self.content, self.selected_range.clone())
    }

    /// The marked span handed to the platform, in UTF-16.
    ///
    /// `ime_gate` is true on Windows, the one place where this value is read
    /// purely as gpui's "does the keystroke belong to the IME?" test
    /// (`handle_keydown_msg`). There an open session with an empty preedit
    /// reports the caret as an empty marked span, so gpui calls
    /// `translate_message` and hands Enter/Backspace to the IME instead of
    /// dispatching `Submit`/`Backspace` — an empty preedit is exactly Sogou's
    /// state after Backspace emptied the pinyin buffer, and gpui 0.2.2 exposes
    /// no other way to say "composing" (issue #100). Everywhere else the
    /// value *is* the marked text (AppKit's `hasMarkedText`, X11/Wayland's IME
    /// delete), so the substitution must stay off there.
    fn platform_marked_range(&self, ime_gate: bool) -> Option<Range<usize>> {
        let marked = self
            .marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range));
        if marked.is_none() && ime_gate && self.composing {
            let caret = self.offset_to_utf16(self.cursor_offset());
            return Some(caret..caret);
        }
        marked
    }

    /// Splice `new_text` over `range` and return the inserted byte span.
    /// The range is clamped to character boundaries first, so a stale or
    /// malformed platform range can never slice mid-character.
    fn splice(&mut self, range: Range<usize>, new_text: &str) -> Range<usize> {
        let range = clamp_range(&self.content, range);
        self.content.replace_range(range.clone(), new_text);
        range.start..range.start + new_text.len()
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    /// The start of the word before `offset`, skipping any separators between.
    /// Words are alphanumeric + `_`, the same classes double-click selects.
    fn previous_word_boundary(&self, offset: usize) -> usize {
        let text = &self.content;
        let mut i = offset.min(text.len());
        while i > 0 {
            let prev = prev_char_boundary(text, i);
            if text[prev..i].chars().next().is_some_and(is_word_char) {
                break;
            }
            i = prev;
        }
        while i > 0 {
            let prev = prev_char_boundary(text, i);
            if text[prev..i].chars().next().is_some_and(is_word_char) {
                i = prev;
            } else {
                break;
            }
        }
        i
    }

    /// The end of the word after `offset`, skipping any separators between.
    fn next_word_boundary(&self, offset: usize) -> usize {
        let text = &self.content;
        let mut i = offset.min(text.len());
        while i < text.len() {
            let next = next_char_boundary(text, i);
            if text[i..next].chars().next().is_some_and(is_word_char) {
                break;
            }
            i = next;
        }
        while i < text.len() {
            let next = next_char_boundary(text, i);
            if text[i..next].chars().next().is_some_and(is_word_char) {
                i = next;
            } else {
                break;
            }
        }
        i
    }

    /// Start of the visual row containing `offset` (a wrapped row's left edge,
    /// or the logical line start when it doesn't wrap).
    fn line_start(&self, offset: usize) -> usize {
        if !self.last_lines.is_empty() {
            let row = self.position_for_offset(offset).y;
            return self.index_at_content_position(point(px(0.), row));
        }
        let offset = offset.min(self.content.len());
        self.content[..offset]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    /// End of the visual row containing `offset`.
    fn line_end(&self, offset: usize) -> usize {
        if !self.last_lines.is_empty() {
            let row = self.position_for_offset(offset).y;
            return self.index_at_content_position(point(px(1_000_000.), row));
        }
        let offset = offset.min(self.content.len());
        self.content[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(self.content.len())
    }
}

/// Whether a character is part of a word for Option+arrow / double-click
/// purposes (alphanumeric or underscore).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn cx_focus_handle(cx: &mut Context<ComposerInput>) -> FocusHandle {
    cx.focus_handle()
}

/// Longest source edge — no wait, the paste gate: at this many lines (or
/// characters on one line) a paste collapses into a removable pill rather
/// than landing inline in the composer.
pub(crate) const PASTE_PILL_MIN_LINES: usize = 10;
pub(crate) const PASTE_PILL_MIN_CHARS: usize = 1000;

/// `text` with Windows (`\r\n`) and classic Mac (`\r`) line endings turned
/// into the `\n` the editor splits lines on.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// True when pasted `text` is long enough to become an attachment-style pill
/// instead of flooding the box (see `paste` above).
pub(crate) fn should_pill_paste(text: &str) -> bool {
    text.lines().count() >= PASTE_PILL_MIN_LINES || text.chars().count() >= PASTE_PILL_MIN_CHARS
}

impl Focusable for ComposerInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for ComposerInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        // The trait's ranges are UTF-16 (see `text_for_range` and
        // `replace_text_in_range`), and Linux platforms feed this value back
        // into those methods, so `platform_marked_range` converts the tracked
        // byte span and keeps the Windows key-gate substitution local to it.
        self.platform_marked_range(cfg!(target_os = "windows"))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.end_composition();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A plain replacement ends any active composition. On Windows the
        // commit (`GCS_RESULTSTR`) and cancel (`lparam == 0`) paths both route
        // here with `None`, so the marked span — not the selection — is what
        // gets replaced; otherwise the preedit text would be left behind and
        // the final text duplicated.
        let range = self.replacement_range(range_utf16);
        self.reset_prompt_nav();
        self.record_undo();
        let inserted = self.splice(range, new_text);
        self.selected_range = inserted.end..inserted.end;
        self.end_composition();
        self.revision = self.revision.wrapping_add(1);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.replacement_range(range_utf16);
        self.reset_prompt_nav();
        self.record_undo();
        let inserted = self.splice(range, new_text);
        // Preserve the open session after an empty update for the Windows
        // IME key gate (issue #100). Only the span is cleared below. On macOS,
        // a Backspace that AppKit declined can still edit when no span remains.
        self.composing = true;
        if new_text.is_empty() {
            // An empty composition clears the preedit text rather than
            // leaving an empty marked span behind.
            self.selected_range = inserted.start..inserted.start;
            self.marked_range = None;
        } else {
            // The IME's selection is relative to the composition text, so map
            // it against `new_text` and offset by the splice start. Converting
            // it against the whole document and offsetting by `new_text.len()`
            // (the old stub) produced ranges past the end of the buffer — for
            // example, composing "n" with selection 1..1 gave a 2..2 selection
            // on a one-byte document — which the next update then sliced and
            // panicked on.
            self.selected_range = new_selected_range_utf16
                .map(|selection| {
                    let start = inserted.start + utf16_offset_to_utf8(new_text, selection.start);
                    let end = inserted.start + utf16_offset_to_utf8(new_text, selection.end);
                    start..end.max(start)
                })
                .unwrap_or_else(|| inserted.end..inserted.end);
            self.selection_reversed = false;
            self.marked_range = Some(inserted);
        }
        self.revision = self.revision.wrapping_add(1);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let start = self.position_for_offset(range.start);
        let end = self.position_for_offset(range.end);
        let origin = point(
            bounds.origin.x + start.x,
            bounds.origin.y + start.y - self.scroll_offset,
        );
        Some(Bounds::from_corners(
            origin,
            point(
                origin.x + (end.x - start.x).abs(),
                origin.y + self.last_line_height,
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.index_for_mouse_position(point))
    }
}

/// Locate the logical line that contains byte `offset`, returning the line
/// index and the local byte index within it. `line_starts[i]` is the byte
/// offset of line `i`; `line_lens[i]` is its length excluding the trailing
/// newline that `shape_text` split off.
///
/// A caret can sit on a newline byte, which belongs to no line's text; we
/// attribute it to the end of the preceding line. `offset` can also be stale
/// relative to freshly shaped lines, so the local index saturates instead of
/// underflowing (which would panic in debug builds).
fn line_at_offset(
    line_starts: &[usize],
    line_lens: &[usize],
    offset: usize,
) -> Option<(usize, usize)> {
    let last = line_lens.len().checked_sub(1)?;
    line_starts
        .iter()
        .zip(line_lens)
        .enumerate()
        .find_map(|(i, (&start, &len))| {
            (offset <= start + len || i == last).then(|| (i, offset.saturating_sub(start).min(len)))
        })
}

/// The byte before `offset`, or 0 at the start. `offset` must be a char
/// boundary.
fn prev_char_boundary(text: &str, offset: usize) -> usize {
    text[..offset]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

/// Clamp `offset` to `text.len()` and walk back to the nearest character
/// boundary, so it is always safe to slice `text` there.
fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Clamp a byte range to `text` and snap its ends to character boundaries.
/// Platform IME ranges are UTF-16 conversions that can go stale between a
/// preedit update and the next key event; this keeps them from slicing
/// mid-character (or out of bounds) and panicking.
fn clamp_range(text: &str, range: Range<usize>) -> Range<usize> {
    let start = floor_char_boundary(text, range.start);
    let end = floor_char_boundary(text, range.end).max(start);
    start..end
}

/// Convert a UTF-16 offset within `text` to a UTF-8 byte offset. Offsets past
/// the end (or landing inside a surrogate pair) clamp to the nearest scalar
/// boundary, so the result always slices `text` safely.
fn utf16_offset_to_utf8(text: &str, offset: usize) -> usize {
    let mut utf8_offset = 0;
    let mut utf16_count = 0;
    for ch in text.chars() {
        if utf16_count >= offset {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_offset += ch.len_utf8();
    }
    utf8_offset
}

/// The byte after the char at `offset`, or the end. `offset` must be a char
/// boundary.
fn next_char_boundary(text: &str, offset: usize) -> usize {
    text[offset..]
        .chars()
        .next()
        .map(|c| offset + c.len_utf8())
        .unwrap_or(text.len())
}

/// The double-click selection range: the run of the same character class
/// (word / punctuation / whitespace) around `offset`. Returning the class run
/// rather than only a word means double-clicking punctuation selects it too,
/// matching native text views.
pub(crate) fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let class = |c: char| -> u8 {
        if c.is_alphanumeric() || c == '_' {
            0
        } else if c.is_whitespace() {
            2
        } else {
            1
        }
    };
    let offset = offset.min(text.len());
    let probe = if offset < text.len() {
        offset
    } else {
        prev_char_boundary(text, offset)
    };
    let target = match text[probe..].chars().next() {
        Some(c) => class(c),
        None => return probe..probe,
    };
    let mut start = probe;
    while start > 0 {
        let prev = prev_char_boundary(text, start);
        if text[prev..start].chars().next().map(class) != Some(target) {
            break;
        }
        start = prev;
    }
    let mut end = probe;
    while end < text.len() {
        let next = next_char_boundary(text, end);
        if text[end..next].chars().next().map(class) != Some(target) {
            break;
        }
        end = next;
    }
    start..end
}

/// The triple-click selection range: the logical line around `offset`,
/// including its trailing newline so deleting the selection joins lines.
fn line_range_at(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    let start = text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = text[offset..]
        .find('\n')
        .map(|i| offset + i + 1)
        .unwrap_or(text.len());
    start..end
}

/// Split `runs` so every misspelled span carries a wavy underline.
///
/// An underline is a paint channel only: the total of the runs' `len` is
/// unchanged, so the shaped layout — and with it the caret, the selection and
/// the wrap points — is identical to the unmarked text. Ranges are a subset of
/// the run coverage (`clamp_ranges` guarantees they land on boundaries), and
/// runs that fall outside every range keep whatever style they were given.
fn underline_misses(
    runs: Vec<TextRun>,
    misspelled: &[Range<usize>],
    theme: &theme::Theme,
) -> Vec<TextRun> {
    let mark = UnderlineStyle {
        thickness: px(1.),
        color: Some(theme.error),
        wavy: true,
    };
    let mut out: Vec<TextRun> = Vec::with_capacity(runs.len() + misspelled.len() * 2);
    let mut offset = 0;
    for run in runs {
        let run_end = offset + run.len;
        let mut cursor = offset;
        for span in misspelled {
            let start = span.start.max(offset);
            let end = span.end.min(run_end);
            if start >= end {
                continue;
            }
            if start > cursor {
                out.push(slice_run(&run, start - cursor, false, &mark));
            }
            out.push(slice_run(&run, end - start, true, &mark));
            cursor = end;
        }
        if cursor < run_end {
            out.push(slice_run(&run, run_end - cursor, false, &mark));
        }
        offset = run_end;
    }
    // `shape_text` must not see a zero-length run.
    out.retain(|run| run.len > 0);
    out
}

/// One slice of `run` of `len` bytes, underlined when `misspelled`.
fn slice_run(run: &TextRun, len: usize, misspelled: bool, mark: &UnderlineStyle) -> TextRun {
    let mut out = run.clone();
    out.len = len;
    if misspelled {
        out.underline = Some(*mark);
    }
    out
}

/// The marked word a click at `offset` lands on, if any.///
/// `ranges` are the misspelled spans (already clamped to `content`). A word
/// has to sit *inside* one of them — the squiggle is what the menu is about, so
/// a click on correctly spelled text, punctuation or whitespace opens nothing.
fn spell_target_at(content: &str, ranges: &[Range<usize>], offset: usize) -> Option<Range<usize>> {
    if content.is_empty() || ranges.is_empty() {
        return None;
    }
    let word = word_range_at(content, offset.min(content.len()));
    if word.is_empty() || !content[word.clone()].chars().any(char::is_alphabetic) {
        return None;
    }
    ranges
        .iter()
        .any(|range| range.start <= word.start && word.end <= range.end)
        .then_some(word)
}

/// The right-click spelling menu: the checker's suggestions, then the row that
/// adds the word to the user's dictionary.
///
/// It is a context menu at the pointer, so it takes the shared menu surface and
/// entry metrics, no entrance travel (a menu with no anchor edge has none), and
/// the picker's definite width — never content-sized, so a long suggestion
/// truncates instead of stretching the popover.
fn spell_menu_popup(
    menu: &SpellMenu,
    this: Entity<ComposerInput>,
    theme: theme::Theme,
) -> AnyElement {
    use crate::theme::tokens::picker;

    let theme = theme.for_floating();
    let mut rows: Vec<AnyElement> = Vec::with_capacity(menu.guesses.len() + 2);
    if menu.guesses.is_empty() {
        // Honest emptiness: the word is marked and the checker has nothing to
        // offer, which is a real answer rather than a failed lookup.
        rows.push(
            context_menu_entry(div(), &theme)
                .text_color(theme.text_muted)
                .child(tr!("composer.no_spelling_guesses"))
                .into_any_element(),
        );
    }
    for (index, guess) in menu.guesses.iter().enumerate() {
        let label = guess.clone();
        let pick = this.clone();
        rows.push(
            context_menu_entry(
                div()
                    .id(gpui::ElementId::Name(
                        format!("spell-suggestion-{index}").into(),
                    ))
                    .debug_selector(move || format!("spell-suggestion-{index}")),
                &theme,
            )
            .cursor_pointer()
            .hover_state(&theme)
            // Release, not `on_click`: these rows are deferred children of the
            // composer, and `on_click`'s press→release pairing does not survive
            // the frame the press itself triggers — measured, the release lands
            // but the click never fires.
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                pick.update(cx, |input, cx| input.apply_spell_guess(index, cx))
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(theme.text_secondary)
                    .child(label),
            )
            .into_any_element(),
        );
    }
    rows.push(context_menu_separator(&theme).into_any_element());
    {
        let this = this.clone();
        rows.push(
            context_menu_entry(
                div()
                    .id("spell-learn")
                    .debug_selector(|| "spell-learn".into()),
                &theme,
            )
            .cursor_pointer()
            .hover_state(&theme)
            // Release, for the same reason as the suggestion rows.
            .on_mouse_up(MouseButton::Left, {
                let this = this.clone();
                move |_, _, cx| this.update(cx, |input, cx| input.learn_spell_word(cx))
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(theme.text_secondary)
                    .child(tr!("composer.learn_spelling")),
            )
            .into_any_element(),
        );
    }

    let popup = context_menu_surface(div().id("spell-menu-surface"), &theme)
        .w(picker::compact_width(&theme))
        .flex()
        .flex_col()
        .dismiss_on_outside({
            let this = this.clone();
            move |_, _, cx| this.update(cx, |input, cx| input.close_spell_menu(cx))
        })
        .children(rows);

    anchored_popover_at(menu.at, popup, "spell-menu", &theme)
}

/// Overlay scrollbar thumb height. `Ord::clamp` panics when min > max, so
/// the 24px minimum is lowered when the track itself is shorter — a
/// one-line form field is typically ~18px and used to abort if a wrapped
/// session name overflowed it.
fn scrollbar_thumb_height(track: Pixels, visible_rows: usize, total_rows: usize) -> Pixels {
    if track <= px(0.) || total_rows == 0 {
        return px(0.);
    }
    let ratio = (visible_rows as f32 / total_rows as f32).clamp(0.0, 1.0);
    let min_thumb = px(24.).min(track);
    (track * ratio).clamp(min_thumb, track)
}

/// Horizontal scroll that keeps the caret inside a `visible_width`-wide field
/// of non-wrapping text, like a native single-line input. Capped so it never
/// scrolls past the line's end, and zero once the caret is back in view.
fn horizontal_scroll(caret_x: Pixels, line_width: Pixels, visible_width: Pixels) -> Pixels {
    let max_scroll = (line_width - visible_width).max(px(0.));
    if caret_x > visible_width {
        (caret_x - visible_width).min(max_scroll)
    } else {
        px(0.)
    }
}

/// Resolve a placeholder for `locale` (or the active locale when `locale` is
/// `None`). Shared by the paint path and tests so both agree on precedence:
/// explicit key (+ interpolated vars) → literal.
fn resolve_placeholder(
    placeholder_key: Option<&str>,
    placeholder: &str,
    vars: &[(SharedString, SharedString)],
    locale: Option<&str>,
) -> String {
    let Some(key) = placeholder_key else {
        return placeholder.to_owned();
    };
    let mut text = match locale {
        Some(locale) => crate::i18n::translate_in(locale, key),
        None => crate::i18n::translate(key),
    };
    if !vars.is_empty() {
        let names: Vec<&str> = vars.iter().map(|(name, _)| name.as_ref()).collect();
        let values: Vec<String> = vars.iter().map(|(_, value)| value.to_string()).collect();
        text = rust_i18n::replace_patterns(&text, &names, &values);
    }
    text
}

/// Split the composer text into paint runs: the base ink plus the
/// `/command` and `@file` token colors. Gaps keep `base`'s color. Runs span
/// the whole text (newlines included) so `shape_text` never runs dry.
fn mention_runs(text: &str, base: &TextRun, theme: &theme::Theme) -> Vec<TextRun> {
    let spans = tokenize_mentions(text);
    if spans.is_empty() {
        return vec![TextRun {
            len: text.len(),
            ..base.clone()
        }];
    }
    let mut runs = Vec::with_capacity(spans.len() * 2 + 1);
    let mut cursor = 0usize;
    for span in spans {
        if span.range.start > cursor {
            runs.push(TextRun {
                len: span.range.start - cursor,
                ..base.clone()
            });
        }
        let color = match span.kind {
            MentionKind::Command => theme.mention_command(),
            MentionKind::File => theme.mention_file(),
        };
        // A whisper of the token's own hue behind it: enough that a `/command`
        // or `@file` reads as one object instead of loose colored words,
        // quiet enough to stay text and not become a chip.
        let tint = match span.kind {
            MentionKind::Command => 0.10,
            MentionKind::File => 0.07,
        };
        runs.push(TextRun {
            len: span.range.end - span.range.start,
            color,
            background_color: Some(color.opacity(tint)),
            ..base.clone()
        });
        cursor = span.range.end;
    }
    if cursor < text.len() {
        runs.push(TextRun {
            len: text.len() - cursor,
            ..base.clone()
        });
    }
    runs
}

/// Build syntax-colored runs over the whole content for `shape_text`.
///
/// The lexer returns one token list per `\n`-split line; runs must cover the
/// text byte-for-byte, newlines included, so the shaped layout is identical to
/// the plain path and caret/selection geometry stays valid.
fn syntax_runs(text: &str, lang: Lang, base: &TextRun, theme: &theme::Theme) -> Vec<TextRun> {
    let tokens = highlight::tokenize_cached(lang, text);
    let mut runs: Vec<TextRun> = Vec::new();
    let lines: Vec<&str> = text.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        let spans = tokens.get(i).map(Vec::as_slice).unwrap_or(&[]);
        let mut offset = 0usize;
        for token in spans {
            let start = token.range.start.min(line.len());
            let end = token.range.end.min(line.len());
            if start > offset {
                runs.push(TextRun {
                    len: start - offset,
                    color: base.color,
                    ..base.clone()
                });
            }
            if end > start {
                runs.push(TextRun {
                    len: end - start,
                    color: theme.token_color(token.class),
                    ..base.clone()
                });
            }
            offset = offset.max(end);
        }
        if offset < line.len() {
            runs.push(TextRun {
                len: line.len() - offset,
                color: base.color,
                ..base.clone()
            });
        }
        if i + 1 < lines.len() {
            runs.push(TextRun {
                len: 1,
                color: base.color,
                ..base.clone()
            });
        }
    }
    if runs.is_empty() {
        runs.push(TextRun {
            len: text.len(),
            ..base.clone()
        });
    }
    runs
}

/// The painted text element for the input.
struct TextElement {
    input: Entity<ComposerInput>,
}

impl IntoElement for TextElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

struct PrepaintState {
    lines: Vec<WrappedLine>,
    /// y offset of each logical line in content coordinates.
    line_y: Vec<Pixels>,
    scroll_offset: Pixels,
    /// Horizontal content offset: keeps the caret on screen in a
    /// non-wrapping (single-line) field, like a native text input.
    scroll_x: Pixels,
    /// Selection wash quads, painted under the text.
    selection: Vec<PaintQuad>,
    /// Caret quad, painted over the text (focused only).
    caret: Option<PaintQuad>,
    /// Scroll thumb, painted at the right edge while the text overflows.
    scrollbar: Option<PaintQuad>,
    /// Line-number rows for the visible slice (empty without a gutter).
    numbers: Vec<WrappedLine>,
    /// Index of the first painted line number.
    number_first: usize,
    /// Gutter width, so the text paints to its right.
    gutter: Pixels,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let line_height = window.line_height();
        let input = self.input.read(cx);
        // Auto-grow: one line up to `max_lines`, then the height pins and
        // the content scrolls internally.
        let visible_rows = input.last_total_rows.max(1).min(input.max_lines);
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = if input.fill {
            // A full-height editor fills its pane; prepaint derives the visible
            // row count from the real bounds.
            relative(1.).into()
        } else {
            (visible_rows as f32 * line_height).into()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let line_height = window.line_height();
        let (
            content,
            selected_range,
            cursor,
            max_lines,
            caret_visible,
            last_caret,
            fill_height,
            gutter,
            wrap,
            syntax,
            mask_scale,
            misspelled,
        ) = {
            let input = self.input.read(cx);
            // Spelling marks only reach a plain prose buffer: a masked field,
            // a code file and a placeholder are never checked.
            let misspelled = if input.spell_check
                && input.syntax.is_none()
                && !input.masked
                && crate::spellcheck::enabled(cx)
            {
                crate::spellcheck::clamp_ranges(&input.content, &input.spell_ranges)
            } else {
                Vec::new()
            };
            (
                input.content.clone(),
                input.selected_range.clone(),
                input.cursor_offset(),
                input.max_lines,
                input.caret_visible,
                input.last_caret,
                input.fill,
                input.gutter,
                input.wrap,
                input.syntax,
                input.mask_scale(),
                misspelled,
            )
        };
        let masked = mask_scale > 1;
        // The caret and selection are content offsets; the shaped text is the
        // mask when masked, so scale them into display offsets.
        let cursor = cursor * mask_scale;
        let selected_range = selected_range.start * mask_scale..selected_range.end * mask_scale;
        let style = window.text_style();
        let theme = theme::get(cx);

        // Base ink run; token runs override only the color, so the shaped
        // layout (and therefore caret/selection geometry) is unchanged.
        let base = TextRun {
            len: 0,
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let (display_text, runs) = if content.is_empty() {
            let placeholder = self.input.read(cx).resolved_placeholder();
            let mut run = base.clone();
            run.len = placeholder.len();
            run.color = theme.text_muted;
            (placeholder, vec![run])
        } else if masked {
            let mask = MASK_GLYPH.repeat(content.len());
            let run = TextRun {
                len: mask.len(),
                ..base.clone()
            };
            (SharedString::from(mask), vec![run])
        } else if let Some(lang) = syntax {
            // Code files: paint the whole buffer with the same lexer the
            // read-only viewer uses.
            (
                SharedString::from(content.clone()),
                syntax_runs(&content, lang, &base, theme),
            )
        } else {
            // Token colors belong to mention-capable inputs (the main
            // composer); plain form fields keep one ink.
            let mut runs = if self.input.read(cx).autocomplete.is_some() {
                mention_runs(&content, &base, theme)
            } else {
                vec![TextRun {
                    len: content.len(),
                    ..base.clone()
                }]
            };
            if !misspelled.is_empty() {
                runs = underline_misses(runs, &misspelled, theme);
            }
            (SharedString::from(content.clone()), runs)
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let wrap_width = (wrap && bounds.size.width > px(0.)).then_some(bounds.size.width);
        let gutter_width = if gutter {
            px(content.split('\n').count().to_string().len().max(3) as f32 * 7.0 + 16.0)
        } else {
            px(0.)
        };
        let lines: Vec<WrappedLine> = window
            .text_system()
            .shape_text(display_text, font_size, &runs, wrap_width, None)
            .map(|shaped| shaped.to_vec())
            .unwrap_or_default();

        // Byte offset and y of each logical line (`WrappedLine::len`
        // excludes the newline that `shape_text` split off).
        let mut line_starts = Vec::with_capacity(lines.len());
        let mut line_lens = Vec::with_capacity(lines.len());
        let mut line_y = Vec::with_capacity(lines.len());
        let mut byte_acc = 0usize;
        let mut y_acc = px(0.);
        for line in &lines {
            line_starts.push(byte_acc);
            line_lens.push(line.len());
            line_y.push(y_acc);
            byte_acc += line.len() + 1;
            y_acc += line.size(line_height).height;
        }
        let total_rows: usize = lines
            .iter()
            .map(|line| line.wrap_boundaries().len() + 1)
            .sum::<usize>()
            .max(1);
        // A full-height editor pins the visible row count to the pane, not to
        // `max_lines` (the auto-growing composer's cap).
        let visible_rows = if fill_height {
            ((bounds.size.height / line_height).floor() as usize).max(1)
        } else {
            total_rows.min(max_lines)
        };
        let content_height = total_rows as f32 * line_height;
        let visible_height = visible_rows as f32 * line_height;

        // Clamp the scroll so the caret stays on screen after edits. Only do
        // this when the caret actually moved: a scroll-wheel event leaves the
        // caret where it was, and snapping to it every frame would undo the
        // scroll instead of letting the reader browse the text.
        let mut scroll_offset = self.input.read(cx).scroll_offset;
        let max_scroll = (content_height - visible_height).max(px(0.));
        scroll_offset = scroll_offset.min(max_scroll).max(px(0.));
        if cursor != last_caret && !lines.is_empty() {
            if let Some((i, local)) = line_at_offset(&line_starts, &line_lens, cursor) {
                if let Some(pos) = lines[i].position_for_index(local, line_height) {
                    let caret_y = line_y[i] + pos.y;
                    scroll_offset = scroll_offset.max(caret_y + line_height - visible_height);
                    scroll_offset = scroll_offset.min(caret_y).min(max_scroll).max(px(0.));
                }
            }
        }

        let caret_fallback = |line: &WrappedLine| -> gpui::Point<Pixels> {
            point(
                line.width(),
                line.wrap_boundaries().len() as f32 * line_height,
            )
        };

        // Caret anchor in content coordinates. Computed before `map` so the
        // horizontal scroll below can keep it on screen.
        let mut caret_pos: Option<gpui::Point<Pixels>> = None;
        if !lines.is_empty() {
            if content.is_empty() {
                caret_pos = Some(point(px(0.), px(0.)));
            } else if let Some((i, local)) = line_at_offset(&line_starts, &line_lens, cursor) {
                let line = &lines[i];
                let raw = line
                    .position_for_index(local, line_height)
                    .unwrap_or_else(|| caret_fallback(line));
                caret_pos = Some(point(raw.x, line_y[i] + raw.y));
            }
        }

        // Non-wrapping text can overflow its width, so slide it left until
        // the caret is inside the field — a native single-line input. Wrapping
        // text never overflows, so its scroll stays at 0.
        let visible_width = (bounds.size.width - gutter_width).max(px(0.));
        let mut scroll_x = px(0.);
        if !wrap {
            if let Some(caret) = caret_pos {
                let line_width = line_at_offset(&line_starts, &line_lens, cursor)
                    .and_then(|(i, _)| lines.get(i))
                    .map(|line| line.width())
                    .unwrap_or(px(0.));
                scroll_x = horizontal_scroll(caret.x, line_width, visible_width);
            }
        }

        // Window-coordinate mapping of a content point.
        let map = |x: Pixels, y: Pixels| -> gpui::Point<Pixels> {
            point(
                bounds.origin.x + gutter_width + x - scroll_x,
                bounds.origin.y + y - scroll_offset,
            )
        };

        // Selection wash per logical line: one rect per visual row.
        let mut selection: Vec<PaintQuad> = Vec::new();
        let sel = selected_range.start..selected_range.end;
        if !sel.is_empty() {
            for (i, line) in lines.iter().enumerate() {
                let line_start = line_starts[i];
                let line_end = line_start + line.len();
                let overlap_start = sel.start.max(line_start);
                let overlap_end = sel.end.min(line_end);
                if overlap_start >= overlap_end {
                    continue;
                }
                let start_pos = line
                    .position_for_index(overlap_start - line_start, line_height)
                    .unwrap_or_else(|| point(px(0.), px(0.)));
                let end_pos = line
                    .position_for_index(overlap_end - line_start, line_height)
                    .unwrap_or_else(|| caret_fallback(line));
                let row_start = (start_pos.y / line_height).floor() as i32;
                let row_end = (end_pos.y / line_height).floor() as i32;
                for row in row_start..=row_end {
                    let (x0, x1) = if row == row_start && row == row_end {
                        (start_pos.x, end_pos.x)
                    } else if row == row_start {
                        (start_pos.x, line.width())
                    } else if row == row_end {
                        (px(0.), end_pos.x)
                    } else {
                        (px(0.), line.width())
                    };
                    let y = line_y[i] + row as f32 * line_height;
                    selection.push(fill(
                        Bounds::from_corners(
                            map(x0, y),
                            point(map(x1, y).x, map(x1, y).y + line_height),
                        ),
                        theme.accent.opacity(0.25),
                    ));
                }
            }
        }

        // Caret: 2px accent bar spanning the visual row.
        let caret = if caret_visible {
            caret_pos.map(|caret| {
                let origin = map(caret.x, caret.y);
                fill(
                    Bounds::new(
                        point(origin.x, origin.y + px(2.)),
                        size(px(2.), line_height - px(4.)),
                    ),
                    theme.accent_text,
                )
            })
        } else {
            None
        };

        // Overlay scrollbar: a thin thumb at the right edge, sized to the
        // visible share of the text and positioned by the scroll offset. Only
        // painted while the content overflows `max_lines` *and* the track is
        // tall enough — a one-line form field is shorter than the 24px
        // minimum thumb, and `Ord::clamp(24, track)` panics when min > max.
        let track = bounds.size.height;
        let scrollbar = (max_scroll > px(0.) && track >= px(24.)).then(|| {
            let thumb_height = scrollbar_thumb_height(track, visible_rows, total_rows);
            let travel = track - thumb_height;
            let thumb_top = (scroll_offset / max_scroll) * travel;
            let width = px(4.);
            let inset = px(2.);
            fill(
                Bounds::new(
                    point(
                        bounds.origin.x + bounds.size.width - width - inset,
                        bounds.origin.y + thumb_top,
                    ),
                    size(width, thumb_height),
                ),
                theme.text_muted.opacity(0.45),
            )
        });

        // Gutter numbers: shape only the visible slice. Wrapping is off for
        // the Explorer editor, so a logical line is exactly one row and the
        // numbers align with `line_y` without extra measurement.
        let number_first = if gutter {
            (scroll_offset / line_height).floor().max(0.) as usize
        } else {
            0
        };
        let number_lines: Vec<WrappedLine> = if gutter && !lines.is_empty() {
            let last = (number_first + visible_rows + 1).min(lines.len());
            if number_first < last {
                let text = (number_first..last)
                    .map(|i| (i + 1).to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut run = base.clone();
                run.len = text.len();
                run.color = theme.text_muted.opacity(0.7);
                window
                    .text_system()
                    .shape_text(text.into(), font_size, &[run], None, None)
                    .map(|shaped| shaped.to_vec())
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        let width_changed = self.input.read(cx).last_wrap_width != wrap_width;
        let rows_changed = self.input.read(cx).last_total_rows != total_rows;
        let snapshot = (lines.clone(), line_starts.clone(), scroll_offset);
        self.input.update(cx, |input, _| {
            input.last_lines = snapshot.0;
            input.last_line_starts = snapshot.1;
            input.scroll_offset = snapshot.2;
            input.last_caret = cursor;
            input.last_line_height = line_height;
            input.last_bounds = Some(bounds);
            input.last_wrap_width = wrap_width;
            input.last_total_rows = total_rows;
            input.last_gutter = gutter_width;
        });
        // A resize changed the wrap width *and* the row count — the height
        // used at request_layout was one frame stale; re-layout.
        if width_changed && rows_changed {
            window.refresh();
        }

        PrepaintState {
            lines,
            line_y,
            scroll_offset,
            scroll_x,
            selection,
            caret,
            scrollbar,
            numbers: number_lines,
            number_first,
            gutter: gutter_width,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let focused = focus_handle.is_focused(window);
        let scroll = prepaint.scroll_offset;
        let scroll_x = prepaint.scroll_x;
        let gutter = prepaint.gutter;
        let line_height = window.line_height();
        let selection = std::mem::take(&mut prepaint.selection);
        let caret = prepaint.caret.take();
        let scrollbar = prepaint.scrollbar.take();
        // Text lives right of the gutter and clips there, so a horizontal
        // scroll never slides the text under the line numbers.
        let text_bounds = Bounds {
            origin: point(bounds.origin.x + gutter, bounds.origin.y),
            size: size((bounds.size.width - gutter).max(px(0.)), bounds.size.height),
        };

        // Clip everything to the element: wrapping keeps text inside, the
        // mask handles the scrolled state past `max_lines`.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // Line numbers, right-aligned in the gutter (never x-scrolled).
            for (k, number) in prepaint.numbers.iter().enumerate() {
                let i = prepaint.number_first + k;
                if let Some(y) = prepaint.line_y.get(i).copied() {
                    let x = bounds.origin.x + gutter - px(9.) - number.width();
                    if let Err(error) = number.paint(
                        point(x, bounds.origin.y + y - scroll),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    ) {
                        eprintln!("Orbit composer: could not paint a line number: {error}");
                    }
                }
            }
            window.with_content_mask(
                Some(ContentMask {
                    bounds: text_bounds,
                }),
                |window| {
                    // Selection wash under the text.
                    for quad in selection {
                        window.paint_quad(quad);
                    }
                    for (i, line) in prepaint.lines.iter().enumerate() {
                        if let Err(error) = line.paint(
                            point(
                                bounds.origin.x + gutter - scroll_x,
                                bounds.origin.y + prepaint.line_y[i] - scroll,
                            ),
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        ) {
                            eprintln!("Orbit composer: could not paint a text line: {error}");
                        }
                    }
                    // Caret over the text.
                    if focused {
                        if let Some(caret) = caret {
                            window.paint_quad(caret);
                        }
                    }
                },
            );
            // Scroll thumb last, so it sits above the text and caret.
            if let Some(scrollbar) = scrollbar {
                window.paint_quad(scrollbar);
            }
        });
    }
}

/// Whether any of a form's fields is mid-composition.
///
/// Confirm actions read [`ComposerInput::text`], which includes the preedit, so
/// a Save clicked while an IME candidate window is open would store text the
/// user is still choosing. Keyboard confirms call `is_composing` at their own
/// action; this is the same rule for the mouse path (issue #100).
pub(crate) fn any_composing(cx: &App, fields: &[&Entity<ComposerInput>]) -> bool {
    fields.iter().any(|field| field.read(cx).is_composing())
}

impl Render for ComposerInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the caret blink in step with focus and this frame's edit.
        self.sync_caret_blink(window, cx);
        // Schedule the spelling check once typing pauses (debounced; never in
        // the paint pass).
        self.sync_spell_check(cx);
        // A composition cannot outlive focus: once another control takes over,
        // the IME has ended the session and gpui 0.2.2 never says so (it never
        // handles `WM_IME_ENDCOMPOSITION`), so the flag would keep claiming
        // keystrokes — on Windows, every one of them (`platform_marked_range`).
        // Close it on the first frame the window says the IME is done with it.
        if self.composition_ended(window, cfg!(target_os = "windows")) {
            self.end_composition();
        }
        // Transparent: the floating composer box in app.rs provides the
        // background/border; this is just the editable (auto-growing) area.
        let debug_selector = self.element_id.to_string();
        div()
            .id(self.element_id.clone())
            .debug_selector(move || debug_selector)
            .flex_1()
            .min_w_0()
            .key_context(self.key_context.as_ref())
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_backward))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::line_left))
            .on_action(cx.listener(Self::line_right))
            .on_action(cx.listener(Self::select_line_left))
            .on_action(cx.listener(Self::select_line_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .child(TextElement { input: cx.entity() })
            .children({
                let this = cx.entity();
                let theme = *theme::get(cx);
                self.spell_menu
                    .as_ref()
                    .map(|menu| spell_menu_popup(menu, this, theme))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        horizontal_scroll, line_at_offset, line_range_at, mention_runs, normalize_newlines,
        resolve_placeholder, scrollbar_thumb_height, spell_target_at, underline_misses,
        word_range_at, ComposerInput, PromptHistory, SpellMenu,
    };
    use gpui::{point, px, AppContext as _, MouseButton, SharedString, TextRun};

    /// `/command` and `@file` tokens carry a whisper of their own hue behind
    /// them, so each reads as one object rather than loose colored words —
    /// and the base text between them stays untinted.
    #[test]
    fn mentions_carry_a_tint_and_plain_text_does_not() {
        use crate::theme::{Theme, ThemeId};

        let theme = Theme::for_id(ThemeId::Orbit);
        let base = TextRun {
            len: 0,
            font: gpui::font("Test"),
            color: theme.text_primary,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = "refactor @src/main.rs now";
        let runs = mention_runs(text, &base, &theme);

        // Runs cover the text byte-for-byte, so the shaped layout stays valid.
        assert_eq!(runs.iter().map(|run| run.len).sum::<usize>(), text.len());

        let tinted = runs
            .iter()
            .filter(|run| run.background_color.is_some())
            .collect::<Vec<_>>();
        assert_eq!(tinted.len(), 1, "only the @file token is tinted");
        assert_eq!(tinted[0].len, "@src/main.rs".len());

        // A whisper: present, but never a solid chip behind the words.
        let alpha = tinted[0].background_color.expect("tint").a;
        assert!(alpha > 0. && alpha <= 0.10, "tint alpha {alpha} too loud");

        // Plain prose keeps the base ink and no background.
        assert!(runs[0].background_color.is_none());
        assert_eq!(runs[0].len, "refactor ".len());
    }

    /// Spelling marks are a paint channel on top of whatever the run builder
    /// produced: the runs still cover the text byte-for-byte (so the shaped
    /// layout, the caret and the wrap points do not move), each mark edge is a
    /// run boundary, and only the marked slice carries the wavy underline.
    #[test]
    fn spelling_marks_split_runs_without_moving_text() {
        use crate::spellcheck::clamp_ranges;
        use crate::theme::{Theme, ThemeId};

        let theme = Theme::for_id(ThemeId::Orbit);
        let base = TextRun {
            len: 0,
            font: gpui::font("Test"),
            color: theme.text_primary,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = "fix teh bug in @src/main.rs";
        // The mention tint splits the runs before spelling ever runs.
        let runs = mention_runs(text, &base, &theme);
        let misspelled = clamp_ranges(text, std::slice::from_ref(&(4..7)));
        let marked = underline_misses(runs, &misspelled, &theme);

        assert_eq!(
            marked.iter().map(|run| run.len).sum::<usize>(),
            text.len(),
            "marking must not change the covered length"
        );
        let underlined: Vec<_> = marked
            .iter()
            .filter(|run| run.underline.is_some())
            .collect();
        assert_eq!(underlined.len(), 1, "only the misspelled word is marked");
        assert_eq!(underlined[0].len, "teh".len());
        let style = underlined[0].underline.expect("underline");
        assert!(style.wavy, "a misspelling is a wavy mark, not a rule");
        assert_eq!(style.color, Some(theme.error));

        // The marked run sits between the two unmarked halves of the word run.
        let marked_at = marked
            .iter()
            .position(|run| run.underline.is_some())
            .expect("marked run");
        assert_eq!(marked[marked_at - 1].len, "fix ".len());
        assert_eq!(marked[marked_at + 1].len, " bug in ".len());

        // Nothing marked means the runs come back untouched.
        let plain = underline_misses(mention_runs(text, &base, &theme), &[], &theme);
        assert_eq!(plain.len(), mention_runs(text, &base, &theme).len());
    }

    /// A right-click only offers suggestions on a word the squiggle already
    /// marks, so the menu and the mark never disagree.
    #[test]
    fn only_a_marked_word_opens_the_spelling_menu() {
        use crate::spellcheck::clamp_ranges;

        let text = "fix teh bug";
        let marked = clamp_ranges(text, std::slice::from_ref(&(4..7)));
        // Inside `teh`.
        assert_eq!(spell_target_at(text, &marked, 5), Some(4..7));
        // `fix` and `bug` are spelled correctly: nothing to offer.
        assert_eq!(spell_target_at(text, &marked, 1), None);
        assert_eq!(spell_target_at(text, &marked, 9), None);
        // The space between words is not a word.
        assert_eq!(spell_target_at(text, &marked, 3), None);
        // A mark that only covers part of a word does not claim the word.
        let partial = clamp_ranges(text, std::slice::from_ref(&(4..6)));
        assert_eq!(spell_target_at(text, &partial, 5), None);
    }

    /// Choosing a suggestion edits exactly the marked word, in one undo step,
    /// and drops the menu.
    #[gpui::test]
    fn accepting_a_suggestion_replaces_only_the_marked_word(cx: &mut gpui::TestAppContext) {
        let input = cx.update(|cx| {
            cx.set_global(crate::theme::Theme::dark());
            cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_text("fix teh bug")
                    .with_spell_check(true)
            })
        });
        cx.update(|cx| {
            input.update(cx, |input, cx| {
                input.spell_ranges = std::slice::from_ref(&(4..7)).to_vec();
                input.spell_menu = Some(SpellMenu {
                    range: 4..7,
                    word: "teh".into(),
                    guesses: vec!["ten".into(), "the".into()],
                    at: point(px(4.), px(4.)),
                    revision: input.revision,
                });
                input.apply_spell_guess(1, cx);
                assert_eq!(input.text(), "fix the bug");
                assert!(input.spell_menu.is_none(), "the menu closes on choice");
                assert_eq!(input.selected_range, 7..7, "caret follows the word");
                // A duplicate dispatch cannot edit twice.
                input.apply_spell_guess(1, cx);
                assert_eq!(input.text(), "fix the bug");
            });
        });
    }

    /// An edit between opening the menu and picking a suggestion must not
    /// replace whatever now sits at the old offsets: the menu closes on the
    /// next frame, and a stale pick is refused even if that frame never came.
    #[gpui::test]
    fn an_edit_invalidates_the_open_spelling_menu(cx: &mut gpui::TestAppContext) {
        let input = cx.update(|cx| {
            cx.set_global(crate::theme::Theme::dark());
            cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_text("fix teh bug")
                    .with_spell_check(true)
            })
        });
        cx.update(|cx| {
            input.update(cx, |input, cx| {
                input.spell_ranges = std::slice::from_ref(&(4..7)).to_vec();
                input.spell_menu = Some(SpellMenu {
                    range: 4..7,
                    word: "teh".into(),
                    guesses: vec!["the".into()],
                    at: point(px(4.), px(4.)),
                    revision: input.revision,
                });
                input.insert_at_caret("x", cx);
                assert_ne!(input.revision, input.spell_menu.as_ref().unwrap().revision);

                // The frame that would close it, without waiting for one.
                input.sync_spell_check(cx);
                assert!(input.spell_menu.is_none(), "an edit closes the menu");
            });
        });
    }

    /// A pick against a buffer that no longer holds the menu's word is refused
    /// rather than editing the wrong bytes.
    #[gpui::test]
    fn a_stale_pick_never_touches_the_buffer(cx: &mut gpui::TestAppContext) {
        let input = cx.update(|cx| {
            cx.set_global(crate::theme::Theme::dark());
            cx.new(|cx| ComposerInput::new(cx).with_text("fix the bug"))
        });
        cx.update(|cx| {
            input.update(cx, |input, cx| {
                input.spell_menu = Some(SpellMenu {
                    range: 4..7,
                    word: "teh".into(),
                    guesses: vec!["ten".into()],
                    at: point(px(0.), px(0.)),
                    revision: input.revision,
                });
                input.apply_spell_guess(0, cx);
                assert_eq!(input.text(), "fix the bug", "the pick is refused");
                assert!(input.spell_menu.is_none());
            });
        });
    }

    /// The painted menu: a right-click on the marked word lays the suggestions
    /// out at the pointer, and clicking one applies it.
    #[gpui::test]
    fn the_menu_paints_at_the_pointer_and_a_row_replaces_the_word(cx: &mut gpui::TestAppContext) {
        use crate::theme::{Theme, ThemeId};

        let input = cx.update(|cx| {
            cx.set_global(Theme::for_id(ThemeId::Orbit));
            cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_text("fix teh bug")
                    .with_spell_check(true)
            })
        });
        let cx = cx.add_empty_window();
        let draw = |cx: &mut gpui::VisualTestContext| {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(420.), px(160.)),
                |_, _| input.clone(),
            );
        };
        draw(cx);
        cx.update(|_, cx| {
            input.update(cx, |input, _| {
                input.spell_ranges = std::slice::from_ref(&(4..7)).to_vec()
            })
        });

        // Right-click on `teh` (byte 5), using the layout the draw just made.
        let at = cx.update(|_, cx| {
            let input = input.read(cx);
            let origin = input.last_bounds.expect("laid out").origin;
            origin + input.position_for_offset(5) + point(px(1.), px(6.))
        });
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::none());
        draw(cx);
        cx.update(|_, cx| {
            let menu = input.read(cx).spell_menu.as_ref().expect("menu open");
            assert_eq!(menu.range, 4..7, "the menu is about the marked word");
            assert_eq!(menu.at, at, "it opens where the pointer clicked");
        });
        // The guesses come from the checker, which is dark in a test, so the
        // menu shows its honest empty state next to the learn row.
        assert!(
            cx.debug_bounds("spell-learn").is_some(),
            "the learn row is always offered"
        );

        cx.update(|_, cx| {
            input.update(cx, |input, cx| {
                input.spell_menu = Some(SpellMenu {
                    range: 4..7,
                    word: "teh".into(),
                    guesses: vec!["the".into(), "ten".into()],
                    at,
                    revision: input.revision,
                });
                cx.notify();
            });
        });
        draw(cx);
        let row = cx
            .debug_bounds("spell-suggestion-1")
            .expect("second suggestion painted")
            .center();
        // A test window resolves the hit path from the pointer's last move, so
        // settle the pointer on the row before clicking it.
        cx.simulate_mouse_move(row, None, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_down(row, MouseButton::Left, gpui::Modifiers::none());
        // A press on the menu repaints (the row takes the press); the release
        // is the gesture that acts, exactly as in the running app.
        draw(cx);
        cx.simulate_mouse_up(row, MouseButton::Left, gpui::Modifiers::none());
        cx.update(|_, cx| {
            assert_eq!(input.read(cx).text(), "fix ten bug");
            assert!(input.read(cx).spell_menu.is_none());
        });
    }

    /// The placeholder names what Enter does: the idle key normally, a
    /// send-mode key while a turn is in flight.
    #[test]
    fn running_placeholders_name_the_send_mode() {
        let idle = resolve_placeholder(Some("composer.placeholder"), "", &[], Some("en"));
        let queue =
            resolve_placeholder(Some("composer.placeholder_follow_up"), "", &[], Some("en"));
        let steer = resolve_placeholder(Some("composer.placeholder_steer"), "", &[], Some("en"));
        assert_eq!(idle, "Describe the task · @ files, / commands");
        assert_eq!(queue, "Queue a follow-up…");
        assert_eq!(steer, "Steer the current task…");
        assert_ne!(idle, queue);
        assert_ne!(queue, steer);
    }

    /// A placeholder built from a translation key must follow the locale it is
    /// painted in, so switching the interface language updates search fields
    /// that were constructed long before (the provider/model/settings filters).
    #[test]
    fn placeholder_keys_follow_the_locale() {
        let en = resolve_placeholder(Some("app.search_providers"), "", &[], Some("en"));
        let zh = resolve_placeholder(Some("app.search_providers"), "", &[], Some("zh-CN"));
        assert_eq!(en, "Search providers…");
        assert_ne!(en, zh, "keyed placeholder still renders English in zh-CN");
        assert!(!zh.is_empty());

        // A literal placeholder (`sk-…`, a URL example) is never translated.
        assert_eq!(
            resolve_placeholder(None, "sk-…", &[], Some("zh-CN")),
            "sk-…"
        );

        // A field with neither a key nor literal text paints nothing.
        assert_eq!(resolve_placeholder(None, "", &[], Some("en")), "");

        // The chat composer's idle key follows the locale too.
        assert_ne!(
            resolve_placeholder(Some("composer.placeholder"), "", &[], Some("en")),
            resolve_placeholder(Some("composer.placeholder"), "", &[], Some("zh-CN")),
        );
    }

    /// Prompt history: ↑ pages older (stashing the draft), ↓ pages newer and
    /// finally hands the draft back.
    #[test]
    fn prompt_history_recalls_and_restores_the_draft() {
        let mut history = PromptHistory::new();
        history.record("first");
        history.record("second");
        history.record("third");

        // ↑ from a half-written draft: newest first, then older, then stuck
        // at the oldest (like a terminal).
        assert_eq!(history.prev("draft in progress"), Some("third".into()));
        assert!(history.is_navigating());
        assert_eq!(history.prev("third"), Some("second".into()));
        assert_eq!(history.prev("second"), Some("first".into()));
        assert_eq!(history.prev("first"), Some("first".into()));

        // ↓ pages back and finally restores the stash, ending the cycle.
        assert_eq!(history.next(), Some("second".into()));
        assert_eq!(history.next(), Some("third".into()));
        assert_eq!(history.next(), Some("draft in progress".into()));
        assert!(!history.is_navigating());
        assert_eq!(history.next(), None);
    }

    /// Recording ends any cycle and collapses consecutive duplicates.
    #[test]
    fn prompt_history_dedupes_and_caps() {
        let mut history = PromptHistory::new();
        history.record("same");
        history.record("same");
        history.record("");
        assert_eq!(history.entries.len(), 1);
        for ix in 0..(PromptHistory::LIMIT + 50) {
            history.record(&format!("prompt {ix}"));
        }
        assert_eq!(history.entries.len(), PromptHistory::LIMIT);
        // A mid-cycle send drops the cycle, not the log.
        history.prev("x");
        history.record("newest");
        assert!(!history.is_navigating());
        assert_eq!(history.prev("y"), Some("newest".into()));
    }

    /// `%{…}` values in a keyed placeholder are interpolated at paint time.
    #[test]
    fn keyed_placeholder_vars_are_interpolated() {
        let vars = [(SharedString::from("workspace"), SharedString::from("orbit"))];
        let text =
            resolve_placeholder(Some("branch_picker.search_branches"), "", &vars, Some("en"));
        assert!(text.contains("orbit"), "{text}");
        assert!(!text.contains("%{workspace}"), "{text}");
    }

    /// The paint path resolves against the *active* locale (`None`), not a
    /// string baked when the field was built. Tests never change the global
    /// locale, so the active one is English here.
    #[test]
    fn resolved_placeholder_uses_the_active_locale() {
        let live = resolve_placeholder(Some("app.search_providers"), "", &[], None);
        let en = resolve_placeholder(Some("app.search_providers"), "", &[], Some("en"));
        assert_eq!(live, en);
    }

    /// A caret on the newline byte (`"abc\n"` at offset 3) must resolve to
    /// the end of the preceding line, not underflow into the next line's
    /// start (the panic this guard was added for).
    #[test]
    fn caret_on_newline_belongs_to_preceding_line() {
        let starts = [0, 4];
        let lens = [3, 0];
        assert_eq!(line_at_offset(&starts, &lens, 3), Some((0, 3)));
    }

    #[test]
    fn caret_positions_map_to_their_line() {
        let starts = [0, 4, 8];
        let lens = [3, 3, 2];
        assert_eq!(line_at_offset(&starts, &lens, 0), Some((0, 0)));
        assert_eq!(line_at_offset(&starts, &lens, 3), Some((0, 3)));
        assert_eq!(line_at_offset(&starts, &lens, 4), Some((1, 0)));
        assert_eq!(line_at_offset(&starts, &lens, 7), Some((1, 3)));
        assert_eq!(line_at_offset(&starts, &lens, 8), Some((2, 0)));
        assert_eq!(line_at_offset(&starts, &lens, 10), Some((2, 2)));
    }

    /// A stale offset past the shaped lines clamps to the last line instead
    /// of panicking.
    #[test]
    fn stale_offset_clamps_to_last_line() {
        let starts = [0, 4];
        let lens = [3, 0];
        assert_eq!(line_at_offset(&starts, &lens, 99), Some((1, 0)));
    }

    #[test]
    fn no_lines_yields_none() {
        assert_eq!(line_at_offset(&[], &[], 0), None);
    }

    #[test]
    fn double_click_selects_the_run_under_the_caret() {
        let text = "hello world";
        // Anywhere in a word selects the whole word.
        assert_eq!(word_range_at(text, 1), 0..5);
        assert_eq!(word_range_at(text, 4), 0..5);
        // On the space, the whitespace run.
        assert_eq!(word_range_at(text, 5), 5..6);
        // In the second word.
        assert_eq!(word_range_at(text, 8), 6..11);
        // At the very end, the last word.
        assert_eq!(word_range_at(text, text.len()), 6..11);
        // Punctuation is its own run, like a native text view.
        assert_eq!(word_range_at("foo.bar", 3), 3..4);
        assert_eq!(word_range_at("foo.bar", 1), 0..3);
        // Empty input is a no-op, not a panic.
        assert_eq!(word_range_at("", 0), 0..0);
    }

    #[test]
    fn triple_click_selects_the_whole_line() {
        let text = "one\ntwo\nthree";
        // The middle line, including its trailing newline.
        assert_eq!(line_range_at(text, 4), 4..8);
        // The first line ends at the newline.
        assert_eq!(line_range_at(text, 0), 0..4);
        // The last line has no trailing newline.
        assert_eq!(line_range_at(text, 9), 8..13);
        // An offset at the end still selects the last line.
        assert_eq!(line_range_at(text, text.len()), 8..13);
    }

    /// A one-line form field is shorter than the 24px thumb minimum.
    /// `Ord::clamp(24, track)` panics when min > max — the crash opening
    /// the session-details rename field with a wrapped title.
    #[test]
    fn scrollbar_thumb_fits_a_short_track() {
        assert_eq!(scrollbar_thumb_height(px(18.), 1, 8), px(18.));
        assert_eq!(scrollbar_thumb_height(px(0.), 1, 8), px(0.));
        assert_eq!(scrollbar_thumb_height(px(100.), 1, 8), px(24.));
        assert_eq!(scrollbar_thumb_height(px(100.), 8, 8), px(100.));
    }

    /// A long single-line value scrolls so the caret stays inside the field,
    /// capped at the line's own width and zero once the caret is back in view.
    /// Windows and classic Mac line endings become the `\n` lines split on.
    #[test]
    fn pasted_line_endings_normalize() {
        assert_eq!(normalize_newlines("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(normalize_newlines("\r\n\r\n"), "\n\n");
        assert_eq!(normalize_newlines("plain"), "plain");
    }

    #[test]
    fn horizontal_scroll_follows_the_caret() {
        // Caret already inside the field: no scroll.
        assert_eq!(horizontal_scroll(px(40.), px(80.), px(100.)), px(0.));
        // Caret past the right edge: scroll by exactly the overflow.
        assert_eq!(horizontal_scroll(px(150.), px(200.), px(100.)), px(50.));
        // Capped so the line's end lands on the field's right edge.
        assert_eq!(horizontal_scroll(px(150.), px(120.), px(100.)), px(20.));
        // Nothing to scroll.
        assert_eq!(horizontal_scroll(px(0.), px(0.), px(100.)), px(0.));
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use gpui::{
        point, size, FocusHandle, KeyBinding, Modifiers, MouseButton, ScrollDelta, ScrollHandle,
        TestAppContext, VisualTestContext,
    };

    struct Harness {
        input: Entity<ComposerInput>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Bottom-anchored like the app: a flex-1 spacer above the input, so
            // the input's top moves up when its height grows.
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(div().flex_1())
                .child(div().p(px(12.)).child(self.input.clone()))
        }
    }

    fn draw(cx: &mut VisualTestContext, harness: &Entity<Harness>) {
        let _ = cx.draw(point(px(0.), px(0.)), size(px(500.), px(400.)), |_, _| {
            harness.clone()
        });
    }

    /// A masked field paints one glyph per byte, a click maps back onto a
    /// character boundary of the secret, and copy never reaches the
    /// clipboard.
    #[gpui::test]
    fn a_masked_field_hides_its_text_and_maps_clicks_exactly(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(|cx| ComposerInput::new(cx).with_masked(true).with_max_lines(1))
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });
        cx.update(|_, cx| {
            input.update(cx, |input, cx| input.set_text("aé!".to_string(), cx));
        });
        draw(cx, &harness);

        cx.update(|_, cx| {
            let input = input.read(cx);
            assert_eq!(input.text(), "aé!", "the buffer keeps the real text");
            // `a` (1 byte), `é` (2 bytes), `!` (1 byte): four glyphs.
            let shaped: usize = input.last_lines.iter().map(|line| line.len()).sum();
            assert_eq!(shaped, 4 * MASK_GLYPH.len(), "one glyph per byte");
            // Display offset 2 glyphs in falls inside `é`: snap back to its start.
            assert_eq!(input.content_offset_from_display(2 * MASK_GLYPH.len()), 1);
            assert_eq!(input.content_offset_from_display(3 * MASK_GLYPH.len()), 3);
            assert_eq!(input.content_offset_from_display(99), 4);
        });

        cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
            input.update(cx, |input, cx| {
                input.selected_range = 0..input.content.len();
                input.copy(&Copy, window, cx);
                input.cut(&Cut, window, cx);
            });
            let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
            assert_eq!(
                clipboard.as_deref(),
                Some("before"),
                "a secret is never copied"
            );
            assert_eq!(input.read(cx).text(), "aé!", "and cut does nothing");
        });
    }

    /// Clicking a visual row must land on that row's start even after the
    /// editor grows to fit pasted text and its top edge moves up.
    #[gpui::test]
    fn click_mapping_survives_a_paste_growth(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(ComposerInput::new)
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });

        draw(cx, &harness);

        // A pasted block: several short lines plus one long line that wraps.
        let text = format!("alpha\nbravo\n{}\ndelta", "x".repeat(400));
        cx.update(|_, cx| {
            input.update(cx, |input, cx| input.set_text(text.clone(), cx));
        });

        draw(cx, &harness);

        let mapped = cx.update(|_, cx| input.read(cx).last_bounds.expect("bounds"));
        let painted = cx.debug_bounds("composer-input").expect("painted bounds");
        assert_eq!(mapped, painted, "click mapping uses stale bounds");

        let (lines, line_starts, line_height, bounds, scroll) = cx.update(|_, cx| {
            let input = input.read(cx);
            (
                input.last_lines.clone(),
                input.last_line_starts.clone(),
                input.last_line_height,
                input.last_bounds.expect("bounds"),
                input.scroll_offset,
            )
        });
        assert!(
            line_starts.len() >= 4,
            "expected the wrapped lines to shape"
        );

        // Walk each logical line's visual rows and click at its first column:
        // every click must resolve to that line's byte start.
        let mut y = px(0.);
        for (ix, line) in lines.iter().enumerate() {
            let start = line_starts[ix];
            let pos = point(
                bounds.origin.x + px(1.),
                bounds.origin.y + y + line_height / 2. - scroll,
            );
            let idx =
                cx.update(|_, cx| input.update(cx, |input, _| input.index_for_mouse_position(pos)));
            assert_eq!(
                idx, start,
                "click at the start of line {ix} maps to {start}"
            );
            y += line.size(line_height).height;
        }

        // A click on the wrapped line's second visual row resolves inside that
        // line, not back at the start of the buffer.
        let wrapped_start = line_starts[2];
        let wrapped_end = line_starts[3] - 1;
        let wrapped_line_y = lines[0].size(line_height).height + lines[1].size(line_height).height;
        let mid = cx.update(|_, cx| {
            input.update(cx, |input, _| {
                input.index_for_mouse_position(point(
                    bounds.origin.x + px(200.),
                    bounds.origin.y + wrapped_line_y + line_height * 1.5 - scroll,
                ))
            })
        });
        assert!(
            mid > wrapped_start && mid < wrapped_end,
            "click inside the wrapped line stayed inside it: {mid} not in {wrapped_start}..{wrapped_end}"
        );
    }

    /// A field inside a scrolling page, like the Report a bug form: a spacer
    /// tall enough that the page always has room to scroll.
    struct ScrollingPage {
        input: Entity<ComposerInput>,
        page: ScrollHandle,
    }

    impl Render for ScrollingPage {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("page")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.page)
                .child(div().p(px(12.)).child(self.input.clone()))
                .child(div().h(px(2000.)))
        }
    }

    /// The wheel over an overflowing field scrolls the field, never the page
    /// behind it; over a field whose text fits, it still scrolls the page
    /// (issue #126).
    #[gpui::test]
    fn an_overflowing_field_keeps_the_wheel(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(|cx| ComposerInput::new(cx).with_max_lines(6))
        });
        let page = ScrollHandle::new();
        let harness = cx.update(|_, cx| {
            cx.new(|_| ScrollingPage {
                input: input.clone(),
                page: page.clone(),
            })
        });
        let draw = |cx: &mut VisualTestContext| {
            let _ = cx.draw(point(px(0.), px(0.)), size(px(500.), px(400.)), |_, _| {
                harness.clone()
            });
        };
        let wheel_over_input = |cx: &mut VisualTestContext| {
            let bounds = cx.update(|_, cx| input.read(cx).last_bounds.expect("bounds"));
            cx.simulate_event(ScrollWheelEvent {
                position: bounds.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
                ..Default::default()
            });
            draw(cx);
        };

        // Forty short lines: the field pins at six rows and scrolls inside.
        let text = (1..=40)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        cx.update(|_, cx| input.update(cx, |input, cx| input.set_text(text, cx)));
        draw(cx);
        wheel_over_input(cx);
        let field = cx.update(|_, cx| input.read(cx).scroll_offset);
        assert!(field > px(0.), "the field scrolled: {field:?}");
        assert_eq!(page.offset().y, px(0.), "the page stayed still");

        // One line fits, so the field has nothing to scroll and the page does.
        cx.update(|_, cx| input.update(cx, |input, cx| input.set_text("short", cx)));
        draw(cx);
        wheel_over_input(cx);
        assert!(page.offset().y < px(0.), "the page scrolled");
    }

    /// A field outside the chat composer has nobody to drain a long-paste
    /// pill, so a multi-line terminal copy must land inline, whole, with its
    /// `\r\n` endings folded to `\n` (issue #125).
    #[gpui::test]
    fn a_plain_field_pastes_long_terminal_text_inline(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(|cx| ComposerInput::new(cx).with_max_lines(8))
        });
        let lines: Vec<String> = (1..=40).map(|n| format!("pi output {n}  ")).collect();
        let copied = lines.join("\r\n");
        assert!(
            should_pill_paste(&copied),
            "long enough to pill in the composer"
        );
        cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
            input.update(cx, |input, cx| input.paste(&Paste, window, cx));
        });
        let (text, pills) = cx.update(|_, cx| {
            let input = input.read(cx);
            (input.text(), input.pasted_texts.len())
        });
        assert_eq!(text, lines.join("\n"));
        assert_eq!(
            pills, 0,
            "nothing was set aside for a drain that never runs"
        );
    }

    /// Up/Down move the caret one visual row across logical lines, the way a
    /// native multi-line field behaves.
    #[gpui::test]
    fn vertical_caret_movement_spans_lines(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(ComposerInput::new)
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });
        draw(cx, &harness);
        cx.update(|_, cx| {
            input.update(cx, |input, cx| {
                input.set_text("alpha\nbravo\ncharlie\ndelta", cx)
            })
        });
        draw(cx, &harness);

        // Start at the beginning of "bravo" (byte 6).
        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(6, cx)));
        let caret =
            |cx: &mut VisualTestContext| cx.update(|_, cx| input.read(cx).selected_range.start);

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_vertically(1., cx)));
        assert_eq!(caret(cx), 12, "down from line 1 lands on line 2");
        cx.update(|_, cx| input.update(cx, |input, cx| input.move_vertically(1., cx)));
        assert_eq!(caret(cx), 20, "down again lands on line 3");
        cx.update(|_, cx| input.update(cx, |input, cx| input.move_vertically(-1., cx)));
        assert_eq!(caret(cx), 12, "up returns to line 2");
    }

    /// The arrow keys bound in the `Composer` context must move the caret
    /// while the input is focused.
    #[gpui::test]
    fn arrow_keys_move_the_caret(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.bind_keys([
                KeyBinding::new("left", Left, Some("Composer")),
                KeyBinding::new("right", Right, Some("Composer")),
                KeyBinding::new("up", Up, Some("Composer")),
                KeyBinding::new("down", Down, Some("Composer")),
            ]);
            cx.new(ComposerInput::new)
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });
        draw(cx, &harness);
        cx.update(|_, cx| input.update(cx, |input, cx| input.set_text("abc\ndef", cx)));
        cx.update(|window, cx| input.update(cx, |input, _| input.focus(window)));
        draw(cx, &harness);

        // Caret starts at the end (byte 7); two lefts land on byte 5.
        cx.simulate_keystrokes("left left");
        assert_eq!(
            cx.update(|_, cx| input.read(cx).selected_range.start),
            5,
            "left arrow moves the caret"
        );
        cx.simulate_keystrokes("right");
        assert_eq!(
            cx.update(|_, cx| input.read(cx).selected_range.start),
            6,
            "right arrow moves the caret"
        );

        // Byte 1 is on the first line; Down drops to the same column on the
        // second line (byte 5), and Up returns.
        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(1, cx)));
        cx.simulate_keystrokes("down");
        assert_eq!(
            cx.update(|_, cx| input.read(cx).selected_range.start),
            5,
            "down arrow moves to the line below"
        );
        cx.simulate_keystrokes("up");
        assert_eq!(
            cx.update(|_, cx| input.read(cx).selected_range.start),
            1,
            "up arrow moves to the line above"
        );
    }

    /// The app focuses the composer from the box's mouse-up handler; a click on
    /// the input must leave the arrows working, exactly like the real flow.
    #[gpui::test]
    fn clicking_the_input_keeps_arrow_keys_working(cx: &mut TestAppContext) {
        struct ClickHarness {
            input: Entity<ComposerInput>,
            root_focus: FocusHandle,
        }

        impl Render for ClickHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .track_focus(&self.root_focus)
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("test-composer-box")
                            .debug_selector(|| "test-composer-box".to_string())
                            .p(px(12.))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.input.read(cx).focus(window);
                                }),
                            )
                            .child(self.input.clone()),
                    )
            }
        }

        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.bind_keys([
                KeyBinding::new("left", Left, Some("Composer")),
                KeyBinding::new("right", Right, Some("Composer")),
                KeyBinding::new("up", Up, Some("Composer")),
                KeyBinding::new("down", Down, Some("Composer")),
            ]);
            cx.new(ComposerInput::new)
        });
        let harness = cx.update(|_, cx| {
            cx.new(|cx| ClickHarness {
                input: input.clone(),
                root_focus: cx.focus_handle(),
            })
        });
        let _ = cx.draw(point(px(0.), px(0.)), size(px(500.), px(400.)), |_, _| {
            harness.clone()
        });
        cx.update(|_, cx| input.update(cx, |input, cx| input.set_text("abc\ndef", cx)));
        let _ = cx.draw(point(px(0.), px(0.)), size(px(500.), px(400.)), |_, _| {
            harness.clone()
        });

        let bounds = cx.debug_bounds("composer-input").expect("input bounds");
        cx.simulate_click(bounds.center(), Modifiers::none());
        let _ = cx.draw(point(px(0.), px(0.)), size(px(500.), px(400.)), |_, _| {
            harness.clone()
        });

        let focused = cx.update(|window, cx| input.read(cx).focus_handle(cx).is_focused(window));
        assert!(focused, "the input is focused after clicking it");

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(1, cx)));
        cx.dispatch_action(Left);
        assert_eq!(
            cx.update(|_, cx| input.read(cx).selected_range.start),
            0,
            "Left action dispatches to the focused input"
        );

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(7, cx)));
        cx.simulate_keystrokes("left left");
        assert_eq!(
            cx.update(|_, cx| input.read(cx).selected_range.start),
            5,
            "arrows still work after clicking the input"
        );
    }

    /// Option+Left/Right move by word; Cmd+Left/Right jump to the line edges.
    #[gpui::test]
    fn word_and_line_navigation(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.bind_keys([
                KeyBinding::new("alt-left", WordLeft, Some("Composer")),
                KeyBinding::new("alt-right", WordRight, Some("Composer")),
                KeyBinding::new("secondary-left", LineLeft, Some("Composer")),
                KeyBinding::new("secondary-right", LineRight, Some("Composer")),
            ]);
            cx.new(ComposerInput::new)
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });
        draw(cx, &harness);
        cx.update(|_, cx| input.update(cx, |input, cx| input.set_text("hello world\nfoo bar", cx)));
        cx.update(|window, cx| input.update(cx, |input, _| input.focus(window)));
        draw(cx, &harness);
        let caret =
            |cx: &mut VisualTestContext| cx.update(|_, cx| input.read(cx).selected_range.start);

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(3, cx)));
        cx.simulate_keystrokes("alt-left");
        assert_eq!(caret(cx), 0, "alt-left moves to the word start");

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(0, cx)));
        cx.simulate_keystrokes("alt-right");
        assert_eq!(caret(cx), 5, "alt-right moves past the word");

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(15, cx)));
        cx.simulate_keystrokes("secondary-left");
        assert_eq!(
            caret(cx),
            12,
            "the primary modifier + left moves to the line start"
        );

        cx.update(|_, cx| input.update(cx, |input, cx| input.move_to(0, cx)));
        cx.simulate_keystrokes("secondary-right");
        assert_eq!(
            caret(cx),
            11,
            "the primary modifier + right moves to the line end"
        );
    }

    /// A fixed-height harness: `with_fill(true)` needs a definite parent
    /// height to derive its visible row count from.
    struct EditorHarness {
        input: Entity<ComposerInput>,
    }

    impl Render for EditorHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // A column, like the Explorer's body: `flex_1` must grow vertically
            // and the editor must fill the parent's (definite) height.
            div()
                .flex()
                .flex_col()
                .w(px(500.))
                .h(px(300.))
                .child(self.input.clone())
        }
    }

    fn draw_editor(cx: &mut VisualTestContext, harness: &Entity<EditorHarness>) {
        let _ = cx.draw(point(px(0.), px(0.)), size(px(500.), px(300.)), |_, _| {
            harness.clone()
        });
    }

    /// The Explorer editor path — gutter, no wrap, fill, syntax runs — paints
    /// without panicking, and hit-testing subtracts the gutter width.
    #[gpui::test]
    fn gutter_syntax_editor_paints_and_hit_tests(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            let input = cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_gutter(true)
                    .with_wrap(false)
                    .with_fill(true)
            });
            input.update(cx, |input, cx| {
                input.set_syntax(Some(Lang::Rust), cx);
                input.set_text_at_start("fn main() {\n    let x = 1;\n}\n", cx);
            });
            input
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| EditorHarness {
                input: input.clone(),
            })
        });
        draw_editor(cx, &harness);

        let (gutter, rows) = cx.update(|_, cx| {
            let input = input.read(cx);
            (input.last_gutter, input.last_total_rows)
        });
        assert!(gutter > px(0.), "the gutter took width");
        assert!(rows >= 3, "the three logical lines are rows");

        // A click just right of the gutter maps to column 0 of the first line.
        let bounds = cx.update(|_, cx| input.read(cx).last_bounds.expect("bounds"));
        // Regression guard: the editor must actually occupy the pane. A row
        // parent left it zero-height and the file rendered blank.
        assert!(
            bounds.size.height >= px(100.),
            "editor collapsed to {}px",
            bounds.size.height
        );
        let idx = cx.update(|_, cx| {
            input.update(cx, |input, _| {
                input.index_for_mouse_position(point(
                    bounds.origin.x + gutter + px(1.),
                    bounds.origin.y + px(2.),
                ))
            })
        });
        assert_eq!(idx, 0, "click to the right of the gutter is line start");
    }

    /// Undo rewinds an edit and redo replays it; a programmatic `set_text`
    /// starts a clean history.
    #[gpui::test]
    fn undo_and_redo_round_trip(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(ComposerInput::new)
        });
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_text("abc", cx);
                // Two separate commits (the caret move breaks coalescing).
                input.replace_range(3..3, "d", cx);
                input.move_to(0, cx);
                input.replace_range(0..0, "X", cx);
            });
            assert_eq!(input.read(cx).text(), "Xabcd");

            input.update(cx, |input, cx| input.undo(&Undo, window, cx));
            assert_eq!(input.read(cx).text(), "abcd");
            input.update(cx, |input, cx| input.undo(&Undo, window, cx));
            assert_eq!(input.read(cx).text(), "abc");
            // Nothing left to undo is a no-op, not a panic.
            input.update(cx, |input, cx| input.undo(&Undo, window, cx));
            assert_eq!(input.read(cx).text(), "abc");

            input.update(cx, |input, cx| input.redo(&Redo, window, cx));
            assert_eq!(input.read(cx).text(), "abcd");
            input.update(cx, |input, cx| input.redo(&Redo, window, cx));
            assert_eq!(input.read(cx).text(), "Xabcd");
        });
    }

    fn ime_input(cx: &mut VisualTestContext) -> Entity<ComposerInput> {
        cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(ComposerInput::new)
        })
    }

    /// Issue #51 regression: incremental IME composition ("n" → "ni" → "你")
    /// replaces the previous preedit in place. The old stub mapped the
    /// composition-relative selection against the whole document, producing
    /// out-of-range selections that the next update sliced and panicked on.
    #[gpui::test]
    fn ime_composition_replaces_the_previous_preedit_in_place(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|window, cx| {
            // Windows sends `GCS_COMPSTR` updates with no replacement range and
            // a selection relative to the composition text.
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "n", Some(1..1), window, cx);
                input.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
                input.replace_and_mark_text_in_range(None, "你", Some(1..1), window, cx);
            });
            let (text, marked, selected, composing) = input.update(cx, |input, cx| {
                (
                    input.text(),
                    input.marked_text_range(window, cx),
                    input.selected_range.clone(),
                    input.is_composing(),
                )
            });
            assert_eq!(text, "你", "each update replaced the previous preedit");
            assert_eq!(marked, Some(0..1), "marked range is UTF-16");
            assert_eq!(selected, "你".len().."你".len());
            assert!(composing);

            // The commit path (`GCS_RESULTSTR`) replaces the marked span, not
            // the selection, and ends the composition.
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "你好", window, cx)
            });
            let (text, marked, composing) = input.update(cx, |input, cx| {
                (
                    input.text(),
                    input.marked_text_range(window, cx),
                    input.is_composing(),
                )
            });
            assert_eq!(text, "你好", "commit replaced the preedit, not appended");
            assert_eq!(marked, None);
            assert!(!composing, "submit works again once composition ends");
        });
    }

    /// Composing inside existing text splices over the marked span, and the
    /// IME's selection — relative to the preedit — maps into the document.
    #[gpui::test]
    fn ime_composition_splices_inside_existing_text(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|_, cx| {
            input.update(cx, |input, cx| {
                input.set_text("hello world", cx);
                input.move_to(6, cx); // before "world"
            });
        });
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "n", None, window, cx);
                input.replace_and_mark_text_in_range(None, "ni", Some(1..1), window, cx);
            });
            let (text, marked, selected, composing) = input.update(cx, |input, cx| {
                (
                    input.text(),
                    input.marked_text_range(window, cx),
                    input.selected_range.clone(),
                    input.is_composing(),
                )
            });
            assert_eq!(text, "hello niworld");
            assert_eq!(marked, Some(6..8));
            assert_eq!(selected, 7..7, "selection is relative to the preedit");
            assert!(composing);

            // Cancel: the platform replaces the marked span with an empty
            // string, removing the preedit without touching the rest.
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "", window, cx)
            });
            let (text, marked, composing) = input.update(cx, |input, cx| {
                (
                    input.text(),
                    input.marked_text_range(window, cx),
                    input.is_composing(),
                )
            });
            assert_eq!(text, "hello world", "cancellation removed the preedit");
            assert_eq!(marked, None);
            assert!(!composing);
        });
    }

    /// An empty platform range and an empty composition both clamp instead of
    /// slicing, and `unmark_text` ends the composition without dropping text.
    #[gpui::test]
    fn ime_stale_ranges_clamp_and_unmark_clears(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|window, cx| {
            // A selection that overruns the short preedit clamps to its end
            // instead of setting an invalid document selection.
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "n", Some(99..120), window, cx)
            });
            let (text, marked, selected) = input.update(cx, |input, cx| {
                (
                    input.text(),
                    input.marked_text_range(window, cx),
                    input.selected_range.clone(),
                )
            });
            assert_eq!(text, "n");
            assert_eq!(marked, Some(0..1));
            assert_eq!(selected, 1..1);

            // An out-of-bounds replacement range clamps to the buffer rather
            // than panicking: 0..900 covers the preedit and commits "ok".
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..900), "ok", window, cx)
            });
            assert_eq!(input.read(cx).text(), "ok");
            assert!(!input.read(cx).is_composing());

            // A range entirely past the end clamps to the end (append).
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(400..900), "!", window, cx)
            });
            assert_eq!(input.read(cx).text(), "ok!");

            // `unmark_text` ends composition but keeps the text, like
            // NSTextView. An empty composition clears the preedit and keeps the
            // session open: the IME still owns the next keystroke, and only
            // `unmark_text` or a commit hands it back (issue #100).
            input.update(cx, |input, cx| {
                input.clear(cx);
                input.replace_and_mark_text_in_range(None, "n", None, window, cx);
                input.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
            assert_eq!(input.read(cx).text(), "", "empty composition cleared");
            assert!(
                input.read(cx).is_composing(),
                "an empty preedit keeps the composition session"
            );

            input.update(cx, |input, cx| {
                input.clear(cx);
                input.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                input.unmark_text(window, cx);
            });
            assert_eq!(input.read(cx).text(), "ni", "unmark keeps the text");
            assert!(!input.read(cx).is_composing());
        });
    }

    /// Non-BMP characters are two UTF-16 units; a selection inside a surrogate
    /// pair clamps to the scalar's end and commit spans all four bytes.
    #[gpui::test]
    fn ime_non_bmp_composition_tracks_utf16_offsets(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "😀", Some(1..1), window, cx);
            });
            let (marked, selected) = input.update(cx, |input, cx| {
                (
                    input.marked_text_range(window, cx),
                    input.selected_range.clone(),
                )
            });
            assert_eq!(marked, Some(0..2));
            assert_eq!(selected, 4..4, "a surrogate-half selection clamps");

            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "😀!", Some(3..3), window, cx);
            });
            let (text, marked, selected) = input.update(cx, |input, cx| {
                (
                    input.text(),
                    input.marked_text_range(window, cx),
                    input.selected_range.clone(),
                )
            });
            assert_eq!(text, "😀!");
            assert_eq!(marked, Some(0..3));
            assert_eq!(selected, 5..5, "3 UTF-16 units = 5 bytes");

            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "😀!", window, cx)
            });
            assert_eq!(input.read(cx).text(), "😀!");
            assert!(!input.read(cx).is_composing());
        });
    }

    /// Issue #100 regression: Sogou keeps the composition session — and its
    /// candidate window — open after Backspace has emptied the pinyin buffer,
    /// which it reports as an empty preedit update. Enter and Backspace belong
    /// to the IME there, so they must not reach the composer's bindings: the
    /// draft was being submitted and committed text deleted while the IME was
    /// still waiting for the keystroke.
    #[gpui::test]
    fn ime_empty_preedit_keeps_the_keys_away_from_the_composer(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|window, cx| {
            input.update(cx, |input, cx| input.set_text("draft", cx));
            input.update(cx, |input, cx| {
                // "nihao", then Backspace down to an empty pinyin buffer.
                input.replace_and_mark_text_in_range(None, "nihao", Some(5..5), window, cx);
            });
            // Backspace inside the composition deletes the preedit, not the
            // buffer: the guard holds even though a marked span exists.
            input.update(cx, |input, cx| input.backspace(&Backspace, window, cx));
            assert_eq!(input.read(cx).text(), "draftnihao");

            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "", None, window, cx)
            });
            assert!(
                input.read(cx).is_composing(),
                "the session outlives its span"
            );

            // Keep the IME-owned keys away from the draft. On macOS only a
            // dispatched Backspace may fall through an empty preedit.
            input.update(cx, |input, cx| {
                input.newline(&Newline, window, cx);
                #[cfg(not(target_os = "macos"))]
                input.backspace(&Backspace, window, cx);
                input.delete(&Delete, window, cx);
                input.left(&Left, window, cx);
                input.up(&Up, window, cx);
            });
            let (text, selected) =
                input.update(cx, |input, _| (input.text(), input.selected_range.clone()));
            assert_eq!(text, "draft", "no edit reached the buffer");
            assert_eq!(selected, text.len()..text.len(), "the caret did not move");

            // The commit (`GCS_RESULTSTR`) ends the session; the composer owns
            // the keys again.
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "你好", window, cx)
            });
            assert!(!input.read(cx).is_composing());
            input.update(cx, |input, cx| input.backspace(&Backspace, window, cx));
            assert_eq!(input.read(cx).text(), "draft你");
        });
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn macos_backspace_dispatch_edits_the_draft_after_an_empty_preedit(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });
        draw(cx, &harness);
        cx.update(|window, cx| {
            window.focus(&input.read(cx).focus_handle(cx));
            input.update(cx, |input, cx| {
                input.set_text("draft", cx);
                input.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            });
        });
        draw(cx, &harness);
        cx.dispatch_action(Backspace);
        assert_eq!(cx.update(|_, cx| input.read(cx).text()), "draftni");

        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
            assert!(input.read(cx).is_composing());
            assert_eq!(input.read(cx).platform_marked_range(false), None);
        });
        // AppKit declined the key. Start at GPUI action dispatch, where the
        // composer must edit the committed text even without an unmark call.
        cx.dispatch_action(Backspace);
        assert_eq!(cx.update(|_, cx| input.read(cx).text()), "draf");
        assert!(!cx.update(|_, cx| input.read(cx).is_composing()));
    }

    /// The composer guard alone would swallow Enter and Backspace; the IME has
    /// to receive them. On Windows gpui decides that by asking for the marked
    /// span, so a session with an empty preedit reports one at the caret —
    /// while other platforms, where the value is the real marked text, keep
    /// saying `None` (issue #100).
    #[gpui::test]
    fn ime_empty_preedit_is_marked_for_the_windows_key_gate(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|window, cx| {
            input.update(cx, |input, cx| input.set_text("draft", cx));
            assert_eq!(
                input.read(cx).platform_marked_range(true),
                None,
                "no session, nothing marked"
            );

            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "nihao", None, window, cx)
            });
            assert_eq!(
                input.read(cx).platform_marked_range(true),
                Some(5..10),
                "a real preedit is its own span"
            );

            // Sogou after Backspace emptied the pinyin buffer: the candidate
            // window stays open, the preedit is empty.
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "", None, window, cx)
            });
            assert_eq!(
                input.read(cx).platform_marked_range(true),
                Some(5..5),
                "Windows hands the key to the IME instead of submitting"
            );
            assert_eq!(
                input.read(cx).platform_marked_range(false),
                None,
                "other platforms keep AppKit's hasMarkedText contract"
            );

            // The commit ends the session, so the gate closes with it.
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "你好", window, cx)
            });
            assert_eq!(input.read(cx).platform_marked_range(true), None);
        });
    }

    /// gpui 0.2.2 never reports `WM_IME_ENDCOMPOSITION`, so a session the IME
    /// abandoned on focus loss would keep claiming keys — every key, once the
    /// Windows gate reports an empty marked span. The first unfocused frame
    /// closes it.
    #[gpui::test]
    fn ime_session_ends_when_the_composer_loses_focus(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.new(ComposerInput::new)
        });
        let harness = cx.update(|_, cx| {
            cx.new(|_| Harness {
                input: input.clone(),
            })
        });
        draw(cx, &harness);

        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_text("draft", cx);
                input.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                input.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
            assert!(input.read(cx).is_composing());
            window.focus(&input.read(cx).focus_handle(cx));
            // gpui's test window reports itself inactive until it is asked to
            // activate, and on Windows an inactive window ends the session on
            // the next frame (the IME cancels the composition there, which is
            // the separate case below). Activate it so this test exercises the
            // focus rule instead of the deactivation rule, on every platform.
            window.activate_window();
        });
        cx.run_until_parked();
        assert!(
            cx.update(|window, _| window.is_window_active()),
            "the window activation reached the window"
        );

        draw(cx, &harness);
        assert!(
            cx.update(|_, cx| input.read(cx).is_composing()),
            "a focused session outlives a frame"
        );

        cx.update(|window, _| window.blur());
        draw(cx, &harness);
        assert!(
            !cx.update(|_, cx| input.read(cx).is_composing()),
            "an abandoned session must not keep claiming keys"
        );
    }

    /// Deactivating the window is the other way a Windows composition is
    /// abandoned: Alt-Tab mid-composition, come back, and the IME's own
    /// `WM_IME_ENDCOMPOSITION` was never reported. Focus is still on the field
    /// there, so only the window's activation says the session is over.
    #[gpui::test]
    fn ime_session_ends_with_the_windows_window(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let input = ime_input(cx);
        cx.update(|window, cx| {
            window.focus(&input.read(cx).focus_handle(cx));
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                input.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
            assert!(input.read(cx).is_composing());

            // The test platform reports its window as inactive, which is a
            // deactivated window on Windows: the IME has cancelled the
            // composition there, so the flag must not survive.
            assert!(
                input.read(cx).composition_ended(window, true),
                "a deactivated window ends the session on Windows"
            );
            // macOS and X11 end it through `unmarkText` instead, and the
            // inactive test window must not end it for them.
            assert!(
                !input.read(cx).composition_ended(window, false),
                "the other platforms keep the session until the IME unmarks"
            );
        });
    }

    /// The mouse path needs the same rule as the keyboard: a form's Save reads
    /// `text()`, which still holds the preedit, so one field mid-composition
    /// holds the whole form (issue #100).
    #[gpui::test]
    fn a_form_confirm_waits_while_any_field_composes(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let title = ime_input(cx);
        let body = ime_input(cx);
        cx.update(|window, cx| {
            assert!(!super::any_composing(cx, &[&title, &body]));

            title.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                input.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
            assert!(
                super::any_composing(cx, &[&title, &body]),
                "one field mid-composition holds the form"
            );
            assert!(
                !super::any_composing(cx, &[&body]),
                "fields that are not on the form do not"
            );

            title.update(cx, |input, cx| {
                input.replace_text_in_range(None, "你好", window, cx)
            });
            assert!(
                !super::any_composing(cx, &[&title, &body]),
                "the commit releases the form"
            );
        });
    }
}
