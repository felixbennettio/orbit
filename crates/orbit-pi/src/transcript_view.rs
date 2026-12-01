//! Transcript paint — transcript layout, honest Orbit data.
//!
//! Rows are plain GPUI flex trees (no component library): user turns are
//! End-aligned neutral bubbles, assistant turns are Start-aligned prose. A
//! ghost copy/timestamp footer reveals on row hover. Settled: **Worked for**
//! fold → thinking/tool cards → answer → files → copy footer. Live: thinking
//! and activity cards → answer → files → **Working for** — work stays in
//! sequence with the text as it arrives from the agent.
//!
//! Timestamps render on the footer when pi provides one (snapshot
//! `timestamp` fields, or a wall-clock stamp taken at `message_end`).
//! Not painted (pi does not provide them): git Review, conversation fork,
//! per-tool checkpoint diffs — an edit/write tool instead shows an inline
//! diff built from its own `oldText`/`newText` arguments.

use std::{
    cell::{Cell, RefCell},
    collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    canvas, deferred, div, img, point, prelude::*, px, relative, Animation, AnimationExt,
    AnyElement, App, Bounds, ClipboardItem, CursorStyle, DispatchPhase, Element, ElementId, Font,
    FontFeatures, FontStyle, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla, Image,
    ImageSource, InspectorElementId, InteractiveText, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, ScrollHandle, ScrollWheelEvent, SharedString,
    StrikethroughStyle, StyledText, TextAlign, TextLayout, TextRun, TransformationMatrix,
    UnderlineStyle, Window,
};

use std::ops::Range;

mod color_swatches;

use unicode_segmentation::UnicodeSegmentation;

use serde_json::Value;

use orbit_rpc::MessageUsage;

use crate::ui::button::disclosure_toggle;
use crate::ui::button::{Button, ButtonVariant};
use crate::agent_call_display::AgentCallDisplay;
use crate::app::OrbitApp;
use crate::context_meter::{format_tokens, hit_percent_label};
use crate::highlight::{self, Token, TokenClass};
use crate::markdown_links::{self, FileLinkAction, MarkdownLink};
use crate::message_scroller::{self, MessageScrollerState};
use crate::motion::Hover;
use crate::shimmer::ShimmerText;
use crate::theme::tokens::{
    context_menu, looping, panel, picker, popover, BufferLineHeight, ButtonSize, DynamicSpacing,
    IconSize, Motion, Radius, StyledExt, TextSize, BORDER_WIDTH,
};
use crate::theme::{self, Theme, ThemeMode};
use crate::transcript::{ChatMessage, HistoryCard, Step, SummaryRow, ToolCall, ToolFacts};
use crate::turn_review::{ChangedFile, TurnFiles};
use crate::ui::button::{IconButton, IconButtonVariant};
use crate::ui::chip::{Badge, BadgeFill, ChipButton, ChipStyle, FileChip, Pill};
use crate::ui::glyph::{icon_tile, TileLook};
use crate::ui::popover::{popover_list, PopoverExt};
use crate::ui::prelude::{
    anchored_popover_at, disclosure_chevron, file_badge, file_glyph, file_icon_tile,
    icon_button_frame, nerd_font_family, picker_entry, press, ControlExt, TipExt, BUTTON_GROUP,
};
use crate::ui::style::surface::{inspector_inner_radius, SurfaceExt};
use crate::ui::banner::{Banner, BannerTone};

/// A transcript card's fill (tool calls, thoughts, delegations, summaries):
/// inspector glass wherever it frosts — the wallpaper's card tint over a
/// picture, the contrast-floored tint over the bare workbench in dark
/// palettes — and the opaque `overlay` plane everywhere else, so text never
/// sits over an unblurred backdrop. On a full-window wallpaper the chat column
/// is already glass, so the card adds only the frost and a light lift
/// ([`Theme::on_page_glass_fill`]) and reads as the sidebar's material.
fn frosted_transcript_fill(theme: Theme) -> Hsla {
    if let Some(fill) = theme.on_page_glass_fill(theme.surface_secondary) {
        return fill;
    }
    match theme.floating_glass_sigma() {
        Some(_) => theme.inspector_fill(theme.surface_secondary),
        None => theme.overlay,
    }
}

/// The code well inside a transcript card (a tool call's arguments and
/// output): [`Theme::on_page_glass_well`] on a full-window wallpaper, so an
/// open tool card is the same glass as every other card, and the
/// contrast-floored [`Theme::inspector_well`] everywhere else.
fn transcript_well_fill(theme: Theme) -> Hsla {
    theme
        .on_page_glass_well(theme.code_bg)
        .unwrap_or_else(|| theme.inspector_well(theme.code_bg))
}

/// Opens the changed-files Review in the side pane (see `sidepane.rs`) —
/// handed down from the app so the transcript's Review buttons can point
/// at it without knowing the pane exists.
pub(crate) type ReviewOpener = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Opens one attachment image in the app's full-window lightbox. Handed down
/// from the app so an image tile can open a surface it doesn't own.
pub(crate) type ImageOpener = Rc<dyn Fn(Arc<Image>, &mut Window, &mut App)>;

/// Opens a delegated child's log as a tab in the right pane. Handed down from
/// the app like [`ImageOpener`]; `None` (tests, previews) hides the button.
pub(crate) type DockOpener = Rc<dyn Fn(crate::right_dock::SubagentTab, &mut Window, &mut App)>;

/// Opens the rewind picker on the `usize`-th user turn. Handed down from the
/// app so a message footer can offer a fork without owning session state.
pub(crate) type RewindOpener = Rc<dyn Fn(usize, &mut Window, &mut App)>;
/// Forks at the `usize`-th row's prompt and sends it again on the new branch.
/// Handed down like [`RewindOpener`]; `None` draws no regenerate action.
pub(crate) type RegenerateOpener = Rc<dyn Fn(usize, &mut Window, &mut App)>;
/// Saves the exact response text selected by its footer.
pub(crate) type ResponseExporter = Rc<dyn Fn(String, bool, usize, &mut Window, &mut App)>;

/// The transcript content column's max width.
/// Normal message content keeps this centered measure. Assistant tables
/// break out to the transcript pane's width; their scroll viewport must not
/// inherit this cap.
const CONTENT_MAX_WIDTH: f32 = 960.0;
/// User-bubble max width.
const USER_BUBBLE_MAX_WIDTH: f32 = 540.0;
/// Message-footer action button size; the footer row, its timestamp, and
/// its usage metric share the button's height.
const FOOTER_BUTTON: ButtonSize = ButtonSize::Medium;
const COPY_FEEDBACK: Duration = Duration::from_secs(2);
/// The copy affordance is quiet at rest and brightens while the pointer is
/// over its code section. In is shorter than out so crossing the plane does
/// not flicker; both are motion roles rather than typed durations — the fade in
/// is `Interaction`, the fade out is `Layout`, which is exactly the spec's
/// 120–160 and 160–220 bands.
const COPY_REST_OPACITY: f32 = 0.45;
const NAVIGATION_RAIL_LEFT: f32 = 16.0;
const NAVIGATION_RAIL_WIDTH: f32 = crate::ui::rail::WIDTH;
const NAVIGATION_RAIL_TURN_HEIGHT: f32 = crate::ui::rail::STOP_HEIGHT;
/// The rail caps at 80% of the viewport and hides below an 872px transcript
/// container.
const NAVIGATION_RAIL_MAX_HEIGHT: f32 = 0.8;
const NAVIGATION_RAIL_MIN_MAIN_WIDTH: f32 = 1040.0;
const CHANGED_FILES_PREVIEW_LIMIT: usize = 3;
const NAVIGATION_RAIL_CONTENT_GAP: f32 = crate::ui::rail::CARD_GAP;
const NAVIGATION_RAIL_PREVIEW_WIDTH: f32 = 320.0;
const NAVIGATION_RAIL_PREVIEW_MAX_HEIGHT: f32 = 126.0;
/// Detail JSON/outputs are truncated to keep one virtualized row bounded.
const DETAIL_TEXT_CAP: usize = 4000;
/// Tool *output* gets a much larger budget than arguments — logs are the
/// point of the Output section. The collapsed preview keeps the row small;
/// expanding paints up to [`OUTPUT_EXPANDED_PAINT_LINES`] lines.
const OUTPUT_TEXT_CAP: usize = 100_000;
/// A detail section taller than this collapses to a preview…
const OUTPUT_COLLAPSE_LINES: usize = 16;
/// …showing this many lines collapsed.
const OUTPUT_PREVIEW_LINES: usize = 12;
/// Reasoning is bounded by height, not characters: a "Thought" card taller
/// than this scrolls, so a long chain of thought stays readable without
/// burying the answer below it.
const THINKING_MAX_HEIGHT: f32 = 260.0;
/// Line height of an open thought's compact secondary prose.
const THINKING_LINE_HEIGHT: f32 = 19.0;
/// Reasoning budget once the card scrolls — far larger than
/// [`DETAIL_TEXT_CAP`], since the max height keeps the virtualized row
/// bounded regardless of how much text is retained.
const THINKING_TEXT_CAP: usize = 40_000;
/// Even expanded, one virtualized row paints at most this many output lines
/// (the copy button always carries the full captured text).
const OUTPUT_EXPANDED_PAINT_LINES: usize = 400;
/// A settled code block taller than this collapses to a preview…
const CODE_COLLAPSE_LINES: usize = 28;
/// …showing this many lines collapsed. Live (streaming) rows never collapse
/// — a growing block's edge must stay visible.
const CODE_PREVIEW_LINES: usize = 24;
/// Code-block copy feedback shares the detail-section feedback map; section
/// `2` never collides with Arguments (`0`) / Output (`1`).
const CODE_COPY_SECTION: u8 = 2;
const CODE_COPY_BUTTON: ButtonSize = ButtonSize::Medium;
/// Inline edit diff — an edit/write tool's `oldText`/`newText` shown as a
/// compact diff. Row height and text size track the Review pane's diff.
const EDIT_DIFF_TEXT_SIZE: f32 = 12.5;
const EDIT_DIFF_ROW_HEIGHT: f32 = 19.0;
/// Copy feedback for an inline edit diff; section `3` never collides with
/// Arguments (`0`) / Output (`1`) / code block (`2`).
const EDIT_DIFF_COPY_SECTION: u8 = 3;
/// Copy feedback for a subagent child's report: section `16 + child`, clear
/// of every section above, so each child's report acknowledges on its own.
const SUBAGENT_REPORT_COPY_SECTION: u8 = 16;
/// What the parent model receives of a child's report, in bytes. Mirrors
/// `BOUNDS.contentReport` in `contrib/orbit-subagents-extension/run.js`: the
/// card holds the full report (≤64 KiB), the parent only this prefix, and the
/// card says so when the two differ.
const SUBAGENT_PARENT_REPORT_BYTES: usize = 4 * 1024;
/// A diff taller than this collapses to a preview so one virtualized row
/// stays bounded; expanding paints at most [`EDIT_DIFF_PAINT_LINES`].
const EDIT_DIFF_COLLAPSE_LINES: usize = 40;
const EDIT_DIFF_PREVIEW_LINES: usize = 24;
const EDIT_DIFF_PAINT_LINES: usize = 400;

type ExpandedActivities = Rc<RefCell<HashMap<(usize, usize), bool>>>;
type ExpandedTools = Rc<RefCell<HashSet<(usize, usize)>>>;
/// Which child's log is open on a delegation card, keyed `(message_ix, tool_ix)`.
/// One child at a time, so a parallel run's card keeps a predictable height
/// (§9.3). A closed card has no entry.
type OpenChildLogs = Rc<RefCell<HashMap<(usize, usize), usize>>>;
type CopiedSections = Rc<RefCell<HashMap<(usize, usize, u8), Instant>>>;
/// Tool detail sections expanded past their collapsed preview, keyed
/// `(message_ix, flat_tool_ix, section)`.
type ExpandedSections = Rc<RefCell<HashSet<(usize, usize, u8)>>>;
/// Per-section hover transition. A reversal starts from the current painted
/// opacity, so entering and leaving the code plane never snaps.
#[derive(Clone, Copy)]
pub(crate) struct SectionHover {
    from: f32,
    to: f32,
    started: Instant,
    duration: Duration,
    /// Changes on every retarget so the GPUI animation element restarts from
    /// the value captured in `from`.
    generation: u64,
}

impl Default for SectionHover {
    fn default() -> Self {
        Self {
            from: COPY_REST_OPACITY,
            to: COPY_REST_OPACITY,
            started: Instant::now(),
            // Settled: `opacity_at` treats a zero duration as "already there",
            // which is also what Reduce Motion resolves a role to.
            duration: Duration::ZERO,
            generation: 0,
        }
    }
}

impl SectionHover {
    fn opacity_at(&self, elapsed: Duration) -> f32 {
        // A zero duration is the Reduce Motion answer: the transition is
        // already at its target, so it must not divide by zero here.
        let progress = if self.duration.is_zero() {
            1.0
        } else {
            (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
        };
        let eased = 1.0 - (1.0 - progress).powi(3);
        self.from + (self.to - self.from) * eased
    }

    /// Point the transition at the hovered or resting opacity. Returns true
    /// when the target actually changed, so the caller knows to repaint.
    ///
    /// The durations come from the roles, so Reduce Motion resolves them to
    /// zero and the fade collapses to the new opacity instead of animating.
    fn retarget(&mut self, hovered: bool, theme: &Theme) -> bool {
        let target = if hovered { 1.0 } else { COPY_REST_OPACITY };
        if (self.to - target).abs() < f32::EPSILON {
            return false;
        }
        let now = Instant::now();
        self.from = self.opacity_at(now.saturating_duration_since(self.started));
        self.to = target;
        self.started = now;
        self.duration = if hovered {
            Motion::Interaction.duration(theme)
        } else {
            Motion::Layout.duration(theme)
        };
        self.generation = self.generation.wrapping_add(1);
        true
    }
}

pub(crate) type HoveredSections = Rc<RefCell<HashMap<(usize, usize, u8), SectionHover>>>;
/// Code blocks expanded past their collapsed preview, keyed
/// `(message_ix, prose_namespace, block_ix)`.
type ExpandedBlocks = Rc<RefCell<HashSet<(usize, u64, usize)>>>;
/// Persistent scroll handles for expandable "Thought" cards, keyed
/// `(message_ix, step_ix)`. The handle lets the card read its own
/// offset/limit so a wheel that no longer scrolls the card can be chained
/// to the transcript (rather than swallowed by `occlude`).
pub(crate) type ThinkingScrolls = Rc<RefCell<HashMap<(usize, usize), ScrollHandle>>>;
/// The reader's own collapse choice per "Thought" row, keyed
/// `(message_ix, step_ix)`: `true` collapsed, `false` expanded. Missing means
/// the default — open while the thought streams, folded once it settles.
pub(crate) type CollapsedThoughts = Rc<RefCell<HashMap<(usize, usize), bool>>>;
/// Live "Thought" cards the reader scrolled away from the newest line,
/// keyed `(message_ix, step_ix)`. Missing means following: while a card
/// streams, its view stays pinned to the bottom so each new line of
/// reasoning is visible. Present means detached — the reader scrolled up
/// and the card stops chasing the stream until they return to the bottom.
pub(crate) type ThinkingDetached = Rc<RefCell<HashSet<(usize, usize)>>>;

pub(crate) struct TranscriptView {
    pub messages: Rc<RefCell<Vec<ChatMessage>>>,
    /// Cross-block text selection + the right-click copy menu.
    pub text_selection: TextSelectionState,
    pub scroller: MessageScrollerState,
    pub streaming: Rc<Cell<Option<usize>>>,
    pub stream_started: Rc<Cell<Option<Instant>>>,
    /// A prompt is out and nothing has streamed yet: the tail slot shows the
    /// live row so the send is acknowledged before the first token.
    pub awaiting_reply: Rc<Cell<bool>>,
    /// When the current turn's provider request began (`turn_start`). The
    /// live rate divides by this clock, the same basis as pi's settled
    /// `durationMs`, so a bursty stream is not read as the generation.
    pub turn_started: Rc<Cell<Option<Instant>>>,
    pub expanded_turns: Rc<RefCell<HashSet<usize>>>,
    pub expanded_files: Rc<RefCell<HashSet<usize>>>,
    pub expanded_activities: ExpandedActivities,
    /// What an agent call the reader has not toggled should do (Settings →
    /// Agent). See [`crate::agent_call_display`].
    pub agent_calls: AgentCallDisplay,
    /// Per-tool detail-card open state, keyed `(message_ix, tool_ix)`.
    pub expanded_tools: ExpandedTools,
    /// Which child's log a delegation card shows, keyed `(message_ix, tool_ix)`.
    pub open_child_logs: OpenChildLogs,
    pub copied: Rc<RefCell<HashMap<usize, Instant>>>,
    /// Per detail-section copy feedback, keyed `(message_ix, tool_ix, section)`.
    pub copied_sections: CopiedSections,
    /// Per detail-section hover transition, keyed `(message_ix, tool_ix, section)`.
    pub hovered_sections: HoveredSections,
    /// Tool output sections expanded past their collapsed preview.
    pub expanded_sections: ExpandedSections,
    /// Code blocks expanded past their collapsed preview.
    pub expanded_blocks: ExpandedBlocks,
    /// Persistent scroll handles for the "Thought" cards.
    pub thinking_scrolls: ThinkingScrolls,
    /// "Thought" cards collapsed by the reader.
    pub collapsed_thoughts: CollapsedThoughts,
    /// Live "Thought" cards the reader scrolled away from the newest line.
    pub thinking_detached: ThinkingDetached,
    /// Rail tick currently hovered (drives the turn preview card).
    pub hovered_turn: Rc<Cell<Option<usize>>>,
    /// Assistant row whose footer usage metric is hovered (drives the
    /// per-message token/cost breakdown card).
    pub hovered_usage: Rc<Cell<Option<usize>>>,
    /// One-time rail hint: dismissal state (per install) + when it was
    /// first shown (drives its self-dismiss timeout).
    pub rail_hint_dismissed: Rc<Cell<bool>>,
    pub rail_hint_shown_at: Rc<Cell<Option<Instant>>>,
    /// Workspace of the open session — roots the Review git diff.
    pub workspace: Option<PathBuf>,
    /// Viewport height (caps the rail at 80%).
    pub viewport_height: Pixels,
    /// Main-area width (gates the rail at 872px).
    pub main_width: Pixels,
    /// Rail scroll position + last auto-scrolled turn.
    pub rail_scroll: ScrollHandle,
    pub rail_autoscroll: Rc<Cell<Option<usize>>>,
    /// End-of-task changed-files summary — `Some` renders one extra row
    /// after the last message (the list's tail slot).
    pub summary_files: Option<TurnFiles>,
    pub summary_turn: Option<usize>,
    pub history_cards: Vec<HistoryCard>,
    pub suppress_trailing_error: bool,
    /// When the settled run finished (last message's timestamp) — shown in
    /// the summary card's footer next to the copy affordance.
    pub summary_finished_at: Option<i64>,
    /// The whole run's reported usage — carried onto the summary footer so
    /// the copy/time/usage details are shown once, on the last element,
    /// instead of duplicated above and below the changed-files card.
    pub summary_usage: Option<MessageUsage>,
    /// Opens the changed-files Review in the side pane (the cards'
    /// "Review" buttons); `None` hides the buttons.
    pub review_changes: Option<ReviewOpener>,
    /// Opens an attachment image in the full-window lightbox; `None` leaves
    /// the tiles non-interactive.
    pub image_opener: Option<ImageOpener>,
    /// Opens a delegated child in the right pane; `None` hides the button.
    pub dock_opener: Option<DockOpener>,
    /// Opens the rewind picker from a user message's footer. The app always
    /// supplies it; `None` (tests, previews) simply draws no rewind action.
    pub rewind: Option<RewindOpener>,
    /// Forks at an assistant response's prompt and sends it again.
    pub regenerate: Option<RegenerateOpener>,
    /// Opens the native save dialog for an assistant response.
    pub export_response: Option<ResponseExporter>,
    /// Message indices matching the open find query; `None` when find is
    /// closed. Rows get a quiet wash.
    pub search_hits: Option<Rc<RefCell<HashSet<usize>>>>,
    /// The selected find hit (stronger wash + a ring); `None` when find is
    /// closed.
    pub search_active: Option<Rc<Cell<Option<usize>>>>,
    /// User-turn row indices, cached in `Transcript` and shared here so the
    /// rail's O(message-count) pass does not run every frame.
    pub user_turns: Rc<Vec<usize>>,
}

// ── text selection ─────────────────────────────────────────────────────────

/// One rendered text block from the last painted frame, in visual order.
/// Registered by [`SelectableText`] so the transcript panel's mouse handlers
/// can hit-test a window position to a (block, byte offset) without owning
/// the layout themselves.
struct TextBlock {
    key: ElementId,
    /// The block's plain text — what a selection contributes to the clipboard.
    text: SharedString,
    /// Message this block rendered from — right-click "Copy Message" target.
    message_ix: usize,
    /// Link ranges inside `text` (markdown links), resolved on a plain click.
    links: Vec<(Range<usize>, String)>,
    layout: TextLayout,
    bounds: Bounds<Pixels>,
}

/// A block captured when a selection began; the selection's `blocks` list is
/// the visual order at that moment, so copying does not depend on later
/// frames or virtualization.
struct SelectedBlock {
    key: ElementId,
    text: SharedString,
}

/// One endpoint of a selection: index into [`Selection::blocks`] plus a byte
/// offset into that block's text.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SelectPoint {
    block: usize,
    offset: usize,
}

/// How far a press-and-drag grows. Character is a plain click; word and line
/// are the double- and triple-click grains, and stay in force until mouse-up
/// so a twitch does not collapse the span back to a caret.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectGranularity {
    Character,
    Word,
    Line,
}

/// The span a word or line press started on. Drags snap against this instead
/// of the raw caret, matching Pi's `selectionInitialRange`.
#[derive(Clone, Copy)]
struct SelectionOrigin {
    block: usize,
    start: usize,
    end: usize,
}

/// An active cross-block selection. Intermediate blocks are fully selected;
/// only the anchor and focus blocks carry partial ranges.
struct Selection {
    blocks: Vec<SelectedBlock>,
    anchor: SelectPoint,
    focus: SelectPoint,
    granularity: SelectGranularity,
    /// Set for word and line presses; character drags leave it empty.
    initial: Option<SelectionOrigin>,
}

impl Selection {
    fn normalized(&self) -> (SelectPoint, SelectPoint) {
        if (self.focus.block, self.focus.offset) < (self.anchor.block, self.anchor.offset) {
            (self.focus, self.anchor)
        } else {
            (self.anchor, self.focus)
        }
    }
}

/// The right-click menu over transcript text: `Copy Selection` reads the live
/// selection, `Copy Message` carries the message text captured on open.
#[derive(Clone)]
struct TextMenu {
    position: gpui::Point<Pixels>,
    message_text: String,
    file: Option<(String, FileLinkHandler)>,
    /// The menu takes keyboard focus while open (the transcript itself has no
    /// keyboard owner), so arrows, Enter and Escape reach it.
    focus: gpui::FocusHandle,
    /// What held focus when the menu opened; every close hands it back.
    restore: Option<gpui::FocusHandle>,
    /// The keyboard cursor over [`TextMenuItem::ALL`], painted only once a key
    /// has moved it (a pointer-opened menu stays quiet).
    highlight: crate::ui::menu::MenuState,
    keyed: bool,
}

/// The text menu's actions, top to bottom: one list for pointer and keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextMenuItem {
    CopySelection,
    CopyMessage,
    QuoteSelection,
    QuoteMessage,
    File(FileLinkAction),
}

impl TextMenuItem {
    const ALL: [Self; 4] = [
        Self::CopySelection,
        Self::CopyMessage,
        Self::QuoteSelection,
        Self::QuoteMessage,
    ];

    const FILE: [Self; 3] = [
        Self::File(FileLinkAction::Open),
        Self::File(FileLinkAction::Reveal),
        Self::File(FileLinkAction::CopyPath),
    ];

    fn for_menu(menu: &TextMenu) -> &'static [Self] {
        if menu.file.is_some() { &Self::FILE } else { &Self::ALL }
    }

    fn enabled(self, has_selection: bool, can_quote: bool, has_message: bool) -> bool {
        match self {
            Self::CopySelection => has_selection,
            Self::CopyMessage | Self::File(_) => true,
            Self::QuoteSelection => can_quote && has_selection,
            Self::QuoteMessage => can_quote && has_message,
        }
    }

    fn is_quote(self) -> bool {
        matches!(self, Self::QuoteSelection | Self::QuoteMessage)
    }
}

/// Close the text menu and give focus back to whatever held it before.
fn close_text_menu(state: &TextSelectionState, window: &mut Window) {
    let restore = state.borrow_mut().menu.take().and_then(|menu| menu.restore);
    if let Some(restore) = restore {
        window.focus(&restore);
    }
    window.refresh();
}

/// Run one text-menu action — the click path and the Enter path.
fn run_text_menu_item(
    state: &TextSelectionState,
    item: TextMenuItem,
    window: &mut Window,
    cx: &mut App,
) {
    if let TextMenuItem::File(action) = item {
        let file = state.borrow().menu.as_ref().and_then(|menu| menu.file.clone());
        close_text_menu(state, window);
        if let Some((target, handler)) = file {
            handler(target, action, cx);
        }
        return;
    }
    let (text, quote_text) = {
        let state = state.borrow();
        let text = match item {
            TextMenuItem::CopySelection | TextMenuItem::QuoteSelection => state.selected_text(),
            TextMenuItem::CopyMessage | TextMenuItem::QuoteMessage => {
                state.menu.as_ref().map(|menu| menu.message_text.clone())
            }
            TextMenuItem::File(_) => None,
        };
        (text, state.quote_text.clone())
    };
    close_text_menu(state, window);
    if let Some(text) = text {
        match item {
            TextMenuItem::CopySelection | TextMenuItem::CopyMessage => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            TextMenuItem::QuoteSelection | TextMenuItem::QuoteMessage => {
                if let Some(quote_text) = quote_text {
                    quote_text(text, cx);
                }
            }
            TextMenuItem::File(_) => {}
        }
    }
}

/// The keys the open text menu answers.
const TEXT_MENU_KEYS: [&str; 7] = ["escape", "up", "down", "home", "end", "enter", "space"];

/// Keys while the text menu is open. Disabled entries are skipped.
fn text_menu_key(state: &TextSelectionState, key: &str, window: &mut Window, cx: &mut App) {
    if key == "escape" {
        close_text_menu(state, window);
        return;
    }
    let enabled = state.borrow().enabled_menu_items();
    let has_file = state.borrow().menu.as_ref().is_some_and(|menu| menu.file.is_some());
    let enabled = |ix: usize| has_file || enabled[ix];
    let run = {
        let mut guard = state.borrow_mut();
        let Some(menu) = guard.menu.as_mut() else {
            return;
        };
        let items = TextMenuItem::for_menu(menu);
        let len = items.len();
        let was_keyed = menu.keyed;
        match key {
            "down" | "up" | "home" | "end" if !was_keyed => {
                // The first key shows the cursor on the first entry that can act.
                menu.keyed = true;
                menu.highlight.first(len, enabled);
                None
            }
            "down" => {
                menu.highlight.next_enabled(len, enabled);
                None
            }
            "up" => {
                menu.highlight.prev_enabled(len, enabled);
                None
            }
            "home" => {
                menu.highlight.first(len, enabled);
                None
            }
            "end" => {
                menu.highlight.last(len, enabled);
                None
            }
            "enter" | "space" if was_keyed => menu
                .highlight
                .selected(len)
                .filter(|ix| enabled(*ix))
                .map(|ix| items[ix]),
            _ => None,
        }
    };
    match run {
        Some(item) => run_text_menu_item(state, item, window, cx),
        None => window.refresh(),
    }
}

/// Shared text-selection state — one per transcript, cloned into every text
/// element and the panel's mouse handlers so all of them see the same drag.
pub(crate) struct TextSelection {
    /// Blocks registered by the current frame's paint, in visual order.
    blocks: Vec<TextBlock>,
    /// Key -> index into [`TextSelection::blocks`] (dedupe + lookup).
    index: HashMap<ElementId, usize>,
    /// Bumped once per transcript render; the first block painted after a
    /// bump drops the previous frame's registrations.
    frame: u64,
    painted_frame: u64,
    selection: Option<Selection>,
    dragging: bool,
    /// The drag moved away from the anchor — mouse-up is not a link click.
    moved: bool,
    /// The press that started the drag, for link resolution on release.
    /// Word and line presses leave this empty so mouse-up does not open a link.
    down: Option<(ElementId, usize)>,
    /// Previous text press, for the 1-2-3 click cycle. GPUI's `click_count`
    /// ignores word identity and never wraps back to a single click.
    last_click: Option<LastClick>,
    menu: Option<TextMenu>,
    pub(crate) quote_text: Option<QuoteText>,
    stream_fades: HashMap<ElementId, StreamFade>,
}

/// One text press remembered long enough to recognize a double- or triple-click.
struct LastClick {
    at: Instant,
    count: usize,
    block: ElementId,
    line_start: usize,
    line_end: usize,
    word_start: usize,
    word_end: usize,
}

pub(crate) type TextSelectionState = Rc<RefCell<TextSelection>>;
pub(crate) type QuoteText = Rc<dyn Fn(String, &mut App)>;

impl TextSelection {
    pub(crate) fn new() -> Self {
        Self {
            blocks: Vec::new(),
            index: HashMap::new(),
            frame: 0,
            painted_frame: 0,
            selection: None,
            dragging: false,
            moved: false,
            down: None,
            last_click: None,
            menu: None,
            quote_text: None,
            stream_fades: HashMap::new(),
        }
    }

    fn enabled_menu_items(&self) -> [bool; TextMenuItem::ALL.len()] {
        let has_selection = self.selected_text().is_some();
        let can_quote = self.quote_text.is_some();
        let has_message = self
            .menu
            .as_ref()
            .is_some_and(|menu| !menu.message_text.trim().is_empty());
        TextMenuItem::ALL.map(|item| item.enabled(has_selection, can_quote, has_message))
    }

    /// Start a new render frame: blocks registered by the next paint replace
    /// the previous frame's registrations.
    fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    fn register(&mut self, block: TextBlock) {
        if self.painted_frame != self.frame {
            self.painted_frame = self.frame;
            self.blocks.clear();
            self.index.clear();
        }
        match self.index.get(&block.key).copied() {
            Some(existing) => self.blocks[existing] = block,
            None => {
                self.index.insert(block.key.clone(), self.blocks.len());
                self.blocks.push(block);
            }
        }
    }

    /// Index and byte offset of the text under `position`: the containing
    /// block, or the nearest one when the pointer sits in a gutter.
    ///
    /// The bool is set when the pointer is past that row's last glyph.
    /// `index_for_position` then returns the next row's first byte, which
    /// word and line hits must step back from. Character drags keep it.
    fn hit(&self, position: gpui::Point<Pixels>) -> Option<(usize, usize, bool)> {
        let index = self
            .blocks
            .iter()
            .position(|block| block.bounds.contains(&position))
            .or_else(|| self.nearest_block(position))?;
        let block = &self.blocks[index];
        let local = point(
            position.x.clamp(block.bounds.left(), block.bounds.right()),
            position.y.clamp(block.bounds.top(), block.bounds.bottom()),
        );
        let (offset, past_end) = match block.layout.index_for_position(local) {
            Ok(offset) => (offset, false),
            Err(offset) => {
                // Err is either shy of the row or past its glyphs. The caret
                // for a past-the-end hit sits at or left of the pointer.
                let past_end = match block.layout.position_for_index(offset) {
                    Some(caret) => local.x >= caret.x,
                    None => true,
                };
                (offset, past_end)
            }
        };
        Some((index, offset.min(block.text.len()), past_end))
    }

    fn nearest_block(&self, position: gpui::Point<Pixels>) -> Option<usize> {
        self.blocks
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                let da = gutter_distance(a, position);
                let db = gutter_distance(b, position);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(index, _)| index)
    }

    fn begin_selection(&mut self, position: gpui::Point<Pixels>) {
        self.begin_selection_at(position, Instant::now());
    }

    /// Press at `position`. A hit inside a text block cycles the click count
    /// the way Pi's `getClickCount` does (1 caret, 2 word, 3 visual line); a
    /// press in the gutter clears that count and keeps the character drag on
    /// the nearest block, without starting a word.
    fn begin_selection_at(&mut self, position: gpui::Point<Pixels>, now: Instant) {
        self.menu = None;
        self.moved = false;
        self.down = None;
        let inside = self
            .blocks
            .iter()
            .position(|block| block.bounds.contains(&position));
        let Some((hit_index, offset, past_end)) = self.hit(position) else {
            self.last_click = None;
            self.selection = None;
            self.dragging = false;
            return;
        };
        let Some(index) = inside else {
            self.last_click = None;
            self.place_character(hit_index, offset, position);
            return;
        };
        let text = self.blocks[index].text.clone();
        let probe = unit_probe(&text, offset, past_end);
        let word = word_range_at(&text, probe);
        if word.is_empty() {
            self.last_click = None;
            self.place_character(index, offset, position);
            return;
        }
        let line = visual_line_range(&text, &self.blocks[index].layout, probe);
        match self.note_click(index, &word, &line, now) {
            2 => self.place_unit(index, word, SelectGranularity::Word),
            3 => self.place_unit(index, line, SelectGranularity::Line),
            _ => self.place_character(index, offset, position),
        }
    }

    fn note_click(
        &mut self,
        index: usize,
        word: &Range<usize>,
        line: &Range<usize>,
        now: Instant,
    ) -> usize {
        let key = self.blocks[index].key.clone();
        let count = next_click_count(self.last_click.as_ref(), now, &key, line, word);
        self.last_click = Some(LastClick {
            at: now,
            count,
            block: key,
            line_start: line.start,
            line_end: line.end,
            word_start: word.start,
            word_end: word.end,
        });
        count
    }

    fn snapshot_blocks(&self) -> Vec<SelectedBlock> {
        self.blocks
            .iter()
            .map(|block| SelectedBlock {
                key: block.key.clone(),
                text: block.text.clone(),
            })
            .collect()
    }

    /// A plain press: a caret that a drag grows character by character.
    fn place_character(&mut self, index: usize, offset: usize, position: gpui::Point<Pixels>) {
        let point = SelectPoint {
            block: index,
            offset,
        };
        // Gutter presses can start a selection, but must never activate the
        // nearest text block's link (for example, when clicking a card).
        let block = &self.blocks[index];
        if block.bounds.contains(&position) {
            if let Ok(actual_offset) = block.layout.index_for_position(position) {
                self.down = Some((block.key.clone(), actual_offset));
            }
        }
        self.selection = Some(Selection {
            blocks: self.snapshot_blocks(),
            anchor: point,
            focus: point,
            granularity: SelectGranularity::Character,
            initial: None,
        });
        self.dragging = true;
    }

    /// Word or line press. `down` stays empty: the release must not open a link.
    fn place_unit(&mut self, index: usize, range: Range<usize>, granularity: SelectGranularity) {
        self.down = None;
        self.selection = Some(Selection {
            blocks: self.snapshot_blocks(),
            anchor: SelectPoint {
                block: index,
                offset: range.start,
            },
            focus: SelectPoint {
                block: index,
                offset: range.end,
            },
            granularity,
            initial: Some(SelectionOrigin {
                block: index,
                start: range.start,
                end: range.end,
            }),
        });
        self.dragging = true;
    }

    fn extend_selection(&mut self, position: gpui::Point<Pixels>) {
        if !self.dragging {
            return;
        }
        let Some((index, offset, past_end)) = self.hit(position) else {
            return;
        };
        let key = self.blocks[index].key.clone();
        let Some(granularity) = self.selection.as_ref().map(|selection| selection.granularity)
        else {
            return;
        };
        let Some(target) = self
            .selection
            .as_ref()
            .and_then(|selection| selection.blocks.iter().position(|block| block.key == key))
        else {
            return;
        };
        if granularity == SelectGranularity::Character {
            let Some(selection) = self.selection.as_mut() else {
                return;
            };
            let next = SelectPoint {
                block: target,
                offset,
            };
            if next != selection.anchor {
                self.moved = true;
            }
            selection.focus = next;
            return;
        }
        let Some(text) = self
            .selection
            .as_ref()
            .map(|selection| selection.blocks[target].text.clone())
        else {
            return;
        };
        let probe = unit_probe(&text, offset, past_end);
        let unit = if granularity == SelectGranularity::Word {
            word_range_at(&text, probe)
        } else {
            let live = &self.blocks[index];
            if live.text.as_ref() == text.as_ref() {
                visual_line_range(&text, &live.layout, probe)
            } else {
                logical_line_range(&text, probe)
            }
        };
        self.retarget_unit(target, unit);
    }

    /// Move the word or line selection so `unit` is the end under the pointer.
    fn retarget_unit(&mut self, target_block: usize, unit: Range<usize>) {
        if unit.is_empty() {
            return;
        }
        let Some(selection) = self.selection.as_mut() else {
            return;
        };
        if target_block >= selection.blocks.len() {
            return;
        }
        let Some(origin) = selection.initial else {
            let next = SelectPoint {
                block: target_block,
                offset: unit.start,
            };
            if next != selection.anchor {
                self.moved = true;
            }
            selection.focus = next;
            return;
        };
        let (anchor, focus) = snap_to_unit(origin, target_block, unit);
        if anchor != selection.anchor || focus != selection.focus {
            self.moved = true;
        }
        selection.anchor = anchor;
        selection.focus = focus;
    }

    fn file_link_at(&self, position: gpui::Point<Pixels>) -> Option<String> {
        let block = self.blocks.iter().find(|block| block.bounds.contains(&position))?;
        let offset = block.layout.index_for_position(position).ok()?;
        block.links.iter().find_map(|(range, target)| {
            if !range.contains(&offset) {
                return None;
            }
            match markdown_links::classify(target) {
                MarkdownLink::File(path) => Some(path.to_owned()),
                _ => None,
            }
        })
    }

    /// End a drag; a press that never moved resolves to the link under it.
    fn finish_selection(&mut self, position: gpui::Point<Pixels>) -> Option<String> {
        self.dragging = false;
        if self.moved {
            self.down = None;
            return None;
        }
        let (key, offset) = self.down.take()?;
        let block = self.blocks.iter().find(|block| block.key == key)?;
        if !block.bounds.contains(&position) {
            return None;
        }
        let release_offset = block.layout.index_for_position(position).ok()?;
        block
            .links
            .iter()
            .find(|(range, _)| range.contains(&offset) && range.contains(&release_offset))
            .map(|(_, url)| url.clone())
    }

    fn clear_selection(&mut self) -> bool {
        let had = self.selection.take().is_some();
        self.dragging = false;
        self.down = None;
        self.moved = false;
        self.last_click = None;
        had
    }

    /// Drop the selection and any open menu (session switch, outside click).
    pub(crate) fn clear(&mut self) {
        self.clear_selection();
        self.menu = None;
    }

    /// Message index of the block under `position` (context menu). A press in
    /// the row padding between blocks still counts when it lands close to one.
    fn message_at(&self, position: gpui::Point<Pixels>) -> Option<usize> {
        if let Some(index) = self
            .blocks
            .iter()
            .position(|block| block.bounds.contains(&position))
        {
            return Some(self.blocks[index].message_ix);
        }
        let (index, distance) = self
            .blocks
            .iter()
            .enumerate()
            .map(|(index, block)| (index, gutter_distance(block, position)))
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))?;
        (distance < 24.).then(|| self.blocks[index].message_ix)
    }

    /// Byte range of this block that is selected, clamped to its current
    /// text and snapped to char boundaries (the text can shrink mid-stream).
    fn range_for(&self, key: &ElementId, text: &str) -> Option<Range<usize>> {
        let selection = self.selection.as_ref()?;
        let (start, end) = selection.normalized();
        let index = selection
            .blocks
            .iter()
            .position(|block| &block.key == key)?;
        if index < start.block || index > end.block {
            return None;
        }
        let from = if index == start.block {
            byte_boundary(text, start.offset)
        } else {
            0
        };
        let to = if index == end.block {
            byte_boundary(text, end.offset)
        } else {
            text.len()
        };
        (from < to).then_some(from..to)
    }

    /// The selected text, one line per selected block (the clipboard form).
    pub(crate) fn selected_text(&self) -> Option<String> {
        let selection = self.selection.as_ref()?;
        let (start, end) = selection.normalized();
        if start == end {
            return None;
        }
        let mut parts: Vec<&str> = Vec::new();
        for (index, block) in selection.blocks.iter().enumerate() {
            if index < start.block || index > end.block {
                continue;
            }
            let from = if index == start.block {
                byte_boundary(&block.text, start.offset)
            } else {
                0
            };
            let to = if index == end.block {
                byte_boundary(&block.text, end.offset)
            } else {
                block.text.len()
            };
            if from < to {
                parts.push(&block.text[from..to]);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }
}

fn gutter_distance(block: &TextBlock, position: gpui::Point<Pixels>) -> f32 {
    let dx: f32 = (position.x - position.x.clamp(block.bounds.left(), block.bounds.right()))
        .abs()
        .into();
    let dy: f32 = (position.y - position.y.clamp(block.bounds.top(), block.bounds.bottom()))
        .abs()
        .into();
    dx + dy
}

/// Snap a byte offset back to a char boundary (layout offsets are glyph
/// boundaries already; this guards stale offsets from a streaming edit).
fn byte_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Pi fullscreen selection waits this long between presses (`DOUBLE_CLICK_INTERVAL_MS`).
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);

/// iTerm2's default "characters considered part of a word", which Pi copies
/// for fullscreen mouse selection.
fn is_word_joiner(c: char) -> bool {
    matches!(c, '/' | '-' | '+' | '\\' | '~' | '_' | '.')
}

/// One UAX #29 word-break segment, plus whether Pi would treat it as part of
/// a selectable run.
struct WordSegment {
    start: usize,
    end: usize,
    selectable: bool,
    joiner: bool,
}

/// Word span under `offset`, matching Pi TUI `getWordSelection`: split on
/// UAX #29, then merge a segment into its neighbors when both sides are
/// selectable and at least one is a joiner. A click on whitespace or other
/// punctuation stays on that segment.
fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let segments = word_segments(text);
    let probe = probe_offset(text, offset);
    let Some(index) = segments
        .iter()
        .position(|segment| probe >= segment.start && probe < segment.end)
    else {
        return probe..probe;
    };
    let mut start = segments[index].start;
    let mut end = segments[index].end;
    let mut cursor = index;
    while cursor > 0 && can_join_words(&segments[cursor - 1], &segments[cursor]) {
        cursor -= 1;
        start = segments[cursor].start;
    }
    cursor = index;
    while cursor + 1 < segments.len() && can_join_words(&segments[cursor], &segments[cursor + 1]) {
        cursor += 1;
        end = segments[cursor].end;
    }
    start..end
}

fn word_segments(text: &str) -> Vec<WordSegment> {
    text.split_word_bound_indices()
        .map(|(start, piece)| {
            let joiner = is_joiner_segment(piece);
            WordSegment {
                start,
                end: start + piece.len(),
                // Letters and digits, or a run of joiners. A segmenter that
                // glues `--` into one piece still joins `a--b`.
                selectable: joiner || piece.chars().any(|c| c.is_alphanumeric()),
                joiner,
            }
        })
        .collect()
}

/// True when every character is a word joiner. Pi asks this of a one-character
/// segment; a run of the same joiners is the same answer when the segmenter
/// does not split them.
fn is_joiner_segment(piece: &str) -> bool {
    let mut chars = piece.chars();
    match chars.next() {
        Some(first) if is_word_joiner(first) => chars.all(is_word_joiner),
        _ => false,
    }
}

fn can_join_words(left: &WordSegment, right: &WordSegment) -> bool {
    left.selectable && right.selectable && (left.joiner || right.joiner)
}

/// Offset used for a word or line hit. A pointer past the row's glyphs is
/// reported as the next row's first byte; step back one character so the
/// unit stays on the row under the pointer. Character drags do not use this.
fn unit_probe(text: &str, offset: usize, past_end: bool) -> usize {
    let offset = offset.min(text.len());
    if !past_end || offset == 0 {
        return offset;
    }
    let offset = byte_boundary(text, offset);
    text[..offset]
        .char_indices()
        .next_back()
        .map(|(index, _)| index)
        .unwrap_or(offset)
}

/// Caret at the end of the text belongs to the last character, so a click
/// past the final glyph still selects that word.
fn probe_offset(text: &str, offset: usize) -> usize {
    let offset = byte_boundary(text, offset);
    if offset < text.len() {
        return offset;
    }
    text.char_indices().next_back().map(|(index, _)| index).unwrap_or(0)
}

/// The logical line around `offset`, excluding its trailing newline.
fn logical_line_range(text: &str, offset: usize) -> Range<usize> {
    let offset = byte_boundary(text, offset);
    let start = text[..offset].rfind('\n').map(|index| index + 1).unwrap_or(0);
    let end = text[offset..]
        .find('\n')
        .map(|index| offset + index)
        .unwrap_or(text.len());
    start..end
}

/// The wrapped row containing `offset`. Boundaries come from the laid-out
/// line; a layout that is not ready falls back to the logical line.
fn visual_line_range(text: &str, layout: &TextLayout, offset: usize) -> Range<usize> {
    let logical = logical_line_range(text, offset);
    if logical.is_empty() {
        return logical;
    }
    let Some(wrapped) = layout.line_layout_for_index(offset.min(text.len())) else {
        return logical;
    };
    let local = offset.min(text.len()).saturating_sub(logical.start);
    let mut start = 0usize;
    let mut end = wrapped.len().min(logical.len());
    for boundary in wrapped.wrap_boundaries() {
        let Some(run) = wrapped.unwrapped_layout.runs.get(boundary.run_ix) else {
            continue;
        };
        let Some(glyph) = run.glyphs.get(boundary.glyph_ix) else {
            continue;
        };
        if local < glyph.index {
            end = glyph.index;
            break;
        }
        start = glyph.index;
    }
    let abs_start = logical.start + start;
    let abs_end = (logical.start + end).min(logical.end);
    if abs_start < abs_end {
        abs_start..abs_end
    } else {
        logical
    }
}

/// Pi's `getClickCount`: same block, same visual line, same word, within
/// [`DOUBLE_CLICK_INTERVAL`]. The count cycles 1 → 2 → 3 → 1.
fn next_click_count(
    previous: Option<&LastClick>,
    now: Instant,
    block: &ElementId,
    line: &Range<usize>,
    word: &Range<usize>,
) -> usize {
    match previous {
        Some(previous)
            if now.saturating_duration_since(previous.at) <= DOUBLE_CLICK_INTERVAL
                && &previous.block == block
                && previous.line_start == line.start
                && previous.line_end == line.end
                && previous.word_start == word.start
                && previous.word_end == word.end =>
        {
            (previous.count % 3) + 1
        }
        _ => 1,
    }
}

/// Anchor and focus after a word- or line-granularity drag. Staying inside
/// the original span keeps it whole; moving past either end takes that end
/// of the unit under the pointer.
fn snap_to_unit(
    origin: SelectionOrigin,
    target_block: usize,
    target: Range<usize>,
) -> (SelectPoint, SelectPoint) {
    let before = target_block < origin.block
        || (target_block == origin.block && target.start < origin.start);
    if before {
        (
            SelectPoint {
                block: origin.block,
                offset: origin.end,
            },
            SelectPoint {
                block: target_block,
                offset: target.start,
            },
        )
    } else {
        (
            SelectPoint {
                block: origin.block,
                offset: origin.start,
            },
            SelectPoint {
                block: target_block,
                offset: target.end,
            },
        )
    }
}

/// Split `runs` so the selected byte range carries the selection wash as a
/// run background — gpui paints run backgrounds itself, so the highlight
/// needs no separate layout math and never reflows text.
fn highlight_runs(runs: Vec<TextRun>, range: Option<Range<usize>>, color: Hsla) -> Vec<TextRun> {
    let Some(range) = range else {
        return runs;
    };
    if range.is_empty() {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut offset = 0usize;
    for run in runs {
        let start = offset;
        let end = offset + run.len;
        offset = end;
        let hi_from = range.start.max(start);
        let hi_to = range.end.min(end);
        if hi_from >= hi_to {
            out.push(run);
            continue;
        }
        if hi_from > start {
            out.push(TextRun {
                len: hi_from - start,
                ..run.clone()
            });
        }
        out.push(TextRun {
            len: hi_to - hi_from,
            background_color: Some(color),
            ..run.clone()
        });
        if hi_to < end {
            out.push(TextRun {
                len: end - hi_to,
                ..run
            });
        }
    }
    out
}

fn selection_color(theme: Theme) -> Hsla {
    theme.accent.opacity(if theme.mode == ThemeMode::Dark {
        0.30
    } else {
        0.20
    })
}

thread_local! {
    /// The active selectable-text scope, set while a transcript row's element
    /// tree is built. `None` outside the transcript (the skills viewer), where
    /// prose keeps the plain clickable [`InteractiveText`].
    static TEXT_SCOPE: RefCell<Option<TextScope>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct TextScope {
    state: TextSelectionState,
    message_ix: usize,
    color_swatches: bool,
}

struct TextScopeGuard(Option<TextScope>);

impl TextScopeGuard {
    fn enter(scope: TextScope) -> Self {
        Self(TEXT_SCOPE.with(|current| current.replace(Some(scope))))
    }
}

impl Drop for TextScopeGuard {
    fn drop(&mut self) {
        TEXT_SCOPE.with(|current| current.replace(self.0.take()));
    }
}

fn text_scope() -> Option<TextScope> {
    TEXT_SCOPE.with(|current| current.borrow().clone())
}

/// A [`StyledText`] that registers itself with the transcript's selection
/// state so the panel can hit-test it. Styling comes from the caller's wrapper
/// div, exactly as with a bare [`StyledText`].
struct SelectableText {
    key: ElementId,
    text: StyledText,
    /// Plain text this block contributes to the clipboard.
    plain: SharedString,
    links: Vec<(Range<usize>, String)>,
    /// Byte ranges whose font glyph is blanked and replaced by a hugeicon
    /// painted over the reserved space — the external-link arrow after a
    /// bare URL in prose.
    marks: Vec<Range<usize>>,
    mark_color: Hsla,
    mark_size: Pixels,
    scope: Option<TextScope>,
}

impl SelectableText {
    fn new(
        key: ElementId,
        text: StyledText,
        plain: SharedString,
        links: Vec<(Range<usize>, String)>,
        scope: Option<TextScope>,
    ) -> Self {
        Self {
            key,
            text,
            plain,
            links,
            marks: Vec::new(),
            mark_color: Hsla::transparent_black(),
            mark_size: px(0.),
            scope,
        }
    }

    /// Paint the given byte ranges as hugeicon arrows in `color`; their font
    /// glyphs must already be invisible (see [`hide_autolink_marks`]).
    fn with_marks(mut self, marks: Vec<Range<usize>>, color: Hsla, size: Pixels) -> Self {
        self.marks = marks;
        self.mark_color = color;
        self.mark_size = size;
        self
    }
}

/// Draw the hugeicon external-link arrow over the glyph space an autolink
/// reserves. `range` covers just the arrow character: the runs keep its
/// advance (so the mark stays part of the clickable link and the copied
/// selection), while the icon centers on the box where the font glyph sat.
fn paint_link_mark(
    layout: &TextLayout,
    range: &Range<usize>,
    color: Hsla,
    size: Pixels,
    window: &mut Window,
    cx: &App,
) {
    let Some(start) = layout.position_for_index(range.start) else {
        return;
    };
    // A mark that wrapped alone still sits on its own line; the end position
    // must share it for the box to be the arrow's, not a whole row's.
    let center_x = match layout.position_for_index(range.end) {
        Some(end) if end.y == start.y => (start.x + end.x) * 0.5,
        _ => start.x + size * 0.5,
    };
    let top = start.y + (layout.line_height() - size) * 0.5;
    let bounds = Bounds::new(point(center_x - size * 0.5, top), gpui::size(size, size));
    let _ = window.paint_svg(
        bounds,
        "icons/arrow-up-right.svg".into(),
        TransformationMatrix::unit(),
        color,
        cx,
    );
}

impl Element for SelectableText {
    type RequestLayoutState = ();
    type PrepaintState = (Hitbox, TextLayout);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.text.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> (Hitbox, TextLayout) {
        self.text
            .prepaint(None, inspector_id, bounds, &mut (), window, cx);
        let layout = self.text.layout().clone();
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        (hitbox, layout)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        (hitbox, layout): &mut (Hitbox, TextLayout),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text
            .paint(None, inspector_id, bounds, &mut (), &mut (), window, cx);
        for mark in &self.marks {
            paint_link_mark(layout, mark, self.mark_color, self.mark_size, window, cx);
        }
        if let Some(scope) = self.scope.as_ref() {
            // The cursor rides this block's own hitbox: an I-beam over text,
            // a hand on links. A block's request wins only while the pointer
            // is actually on the text, so in-row buttons keep their pointer.
            if hitbox.is_hovered(window) {
                let position = window.mouse_position();
                let offset = match layout.index_for_position(position) {
                    Ok(offset) | Err(offset) => offset,
                };
                let over_link = self.links.iter().any(|(range, _)| range.contains(&offset));
                let style = if over_link {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                };
                window.set_cursor_style(style, hitbox);
            }
            scope.state.borrow_mut().register(TextBlock {
                key: self.key.clone(),
                text: self.plain.clone(),
                message_ix: scope.message_ix,
                links: self.links.clone(),
                layout: layout.clone(),
                bounds,
            });
        }
    }
}

impl IntoElement for SelectableText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Register the transcript panel's mouse handlers: drag-select (cross-block),
/// right-click menu, link clicks, and click-outside clearing. The canvas
/// listener receives every window mouse event, so a drag that leaves the
/// panel keeps updating (clamped to the nearest text block).
fn register_text_selection(
    state: TextSelectionState,
    messages: Rc<RefCell<Vec<ChatMessage>>>,
    bounds: Bounds<Pixels>,
    hitbox: Hitbox,
    file_links: Option<FileLinkHandler>,
    window: &mut Window,
) {
    window.on_mouse_event({
        let state = state.clone();
        let file_links = file_links.clone();
        move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox.is_hovered(window) {
                return;
            }
            let menu_open = state.borrow().menu.is_some();
            match event.button {
                MouseButton::Left => {
                    // The open menu owns the next press; its outside-click
                    // handler dismisses it without disturbing the selection.
                    if menu_open {
                        return;
                    }
                    // The selection counts clicks itself (1 caret, 2 word,
                    // 3 line, then back to 1): GPUI's `click_count` neither
                    // checks the word nor wraps.
                    state.borrow_mut().begin_selection(event.position);
                    window.refresh();
                }
                MouseButton::Right => {
                    let Some(message_ix) = state.borrow().message_at(event.position) else {
                        return;
                    };
                    let message_text = messages
                        .borrow()
                        .get(message_ix)
                        .map(ChatMessage::text)
                        .unwrap_or_default();
                    let focus = cx.focus_handle();
                    // A menu re-opened over an open one keeps the original
                    // opener to return to.
                    let restore = state
                        .borrow()
                        .menu
                        .as_ref()
                        .map(|menu| menu.restore.clone())
                        .unwrap_or_else(|| window.focused(cx));
                    let file = file_links.as_ref().and_then(|handler| {
                        state.borrow().file_link_at(event.position).map(|target| (target, handler.clone()))
                    });
                    window.focus(&focus);
                    state.borrow_mut().menu = Some(TextMenu {
                        position: event.position,
                        message_text,
                        file,
                        focus,
                        restore,
                        highlight: crate::ui::menu::MenuState::default(),
                        keyed: false,
                    });
                    window.refresh();
                }
                _ => {}
            }
        }
    });
    window.on_mouse_event({
        let state = state.clone();
        move |event: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Capture || !state.borrow().dragging {
                return;
            }
            state.borrow_mut().extend_selection(event.position);
            window.refresh();
        }
    });
    window.on_mouse_event({
        let state = state.clone();
        move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            let url = state.borrow_mut().finish_selection(event.position);
            if let Some(url) = url {
                if let Some(value) = url.strip_prefix("orbit-color-copy:") {
                    cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
                } else {
                    open_markdown_text_link(&url, file_links.as_ref(), cx);
                }
            }
            window.refresh();
        }
    });
    window.on_mouse_event({
        let state = state.clone();
        move |event: &MouseDownEvent, phase, window, _| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            if bounds.contains(&event.position) {
                return;
            }
            if state.borrow_mut().clear_selection() {
                window.refresh();
            }
        }
    });
}

/// The right-click menu for copying or quoting the selection or clicked message.
fn text_selection_menu(menu: &TextMenu, state: TextSelectionState, theme: Theme) -> AnyElement {
    let theme = theme.for_floating();
    let (enabled, can_quote) = {
        let state = state.borrow();
        (state.enabled_menu_items(), state.quote_text.is_some())
    };
    let actions = TextMenuItem::for_menu(menu);
    let highlighted = menu.keyed.then(|| menu.highlight.selected(actions.len())).flatten();
    let items = actions.iter().enumerate().filter_map(|(ix, item)| {
        if item.is_quote() && !can_quote {
            return None;
        }
        let (id, icon_path, label) = match item {
            TextMenuItem::CopySelection => (
                "transcript-copy-selection",
                "icons/copy.svg",
                tr!("transcript.copy_selection"),
            ),
            TextMenuItem::CopyMessage => (
                "transcript-copy-message",
                "icons/chat.svg",
                tr!("transcript.copy_message"),
            ),
            TextMenuItem::QuoteSelection => (
                "transcript-quote-selection",
                "icons/chat.svg",
                tr!("transcript.quote_selection"),
            ),
            TextMenuItem::QuoteMessage => (
                "transcript-quote-message",
                "icons/chat.svg",
                tr!("transcript.quote_message"),
            ),
            TextMenuItem::File(FileLinkAction::Open) => (
                "transcript-open-file", "icons/arrow-up-right.svg", tr!("transcript.open_file"),
            ),
            TextMenuItem::File(FileLinkAction::Reveal) => (
                "transcript-reveal-file", "icons/folder.svg",
                if cfg!(target_os = "macos") { tr!("transcript.reveal_in_finder") } else { tr!("explorer.reveal") },
            ),
            TextMenuItem::File(FileLinkAction::CopyPath) => (
                "transcript-copy-file-path", "icons/copy.svg", tr!("explorer.copy_path"),
            ),
        };
        let item = *item;
        let run = state.clone();
        Some(selection_menu_item(
            id,
            icon_path,
            label,
            menu.file.is_some() || enabled[ix],
            highlighted == Some(ix),
            theme,
            move |window, cx| {
                cx.stop_propagation();
                run_text_menu_item(&run, item, window, cx);
            },
        ))
    });
    let dismiss = state.clone();
    let keys = state.clone();
    anchored_popover_at(
        menu.position,
        popover_list(div().id("transcript-text-menu"), &theme)
            .track_focus(&menu.focus)
            .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let modified = event.keystroke.modifiers.modified();
                // Only the menu's own keys stop here; a chord (⌘C) still
                // reaches its binding.
                if !modified && TEXT_MENU_KEYS.contains(&key) {
                    cx.stop_propagation();
                    text_menu_key(&keys, key, window, cx);
                }
            })
            .w(picker::compact_width(&theme))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .dismiss_on_outside(move |_, window, _| close_text_menu(&dismiss, window))
            .children(items),
        "anchored_popover_at-in-1",
        &theme,
    )
}

fn selection_menu_item(
    id: &'static str,
    icon_path: &'static str,
    label: String,
    enabled: bool,
    highlighted: bool,
    theme: Theme,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    picker_entry(div().id(id), &theme)
        .h(picker::entry_height(&theme))
        .flex_none()
        // The keyboard cursor reads as the pointer's hover.
        .when(highlighted, |item| item.bg(theme.hover_wash()))
        .text_color(if enabled {
            theme.text_secondary
        } else {
            theme.text_muted
        })
        .when(enabled, |item| {
            item.cursor_pointer().hover_state(&theme).on_mouse_down(
                MouseButton::Left,
                move |_, window, cx| {
                    on_click(window, cx);
                },
            )
        })
        .child(crate::ui::prelude::icon(
            icon_path,
            context_menu::ICON.px(&theme),
            theme.text_muted,
        ))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .into_any_element()
}

struct RowPaint {
    messages: Rc<RefCell<Vec<ChatMessage>>>,
    /// Selection state threaded to every text block this row renders.
    text_selection: TextSelectionState,
    ix: usize,
    row_count: usize,
    theme: Theme,
    /// The Nerd Fonts family for devicons file glyphs, resolved once per
    /// frame; `None` when no Nerd Font is available (extension badges fall
    /// back).
    nerd: Option<SharedString>,
    /// What an agent call the reader has not toggled should do — the
    /// Settings → Agent preference (issue #80).
    agent_calls: AgentCallDisplay,
    live: bool,
    live_elapsed: Option<Duration>,
    /// Live output rate for the streaming row (`None` until meaningful).
    live_tps: Option<f64>,
    fold_open: bool,
    copied: bool,
    /// True for the last message when the tail summary owns the footer, so
    /// the per-message footer is not drawn a second time above it.
    suppress_footer: bool,
    suppress_error: bool,
    expanded_turns: Rc<RefCell<HashSet<usize>>>,
    expanded_activities: ExpandedActivities,
    copied_at: Rc<RefCell<HashMap<usize, Instant>>>,
    scroller: MessageScrollerState,
    expanded_tools: ExpandedTools,
    open_child_logs: OpenChildLogs,
    copied_sections: CopiedSections,
    hovered_sections: HoveredSections,
    expanded_sections: ExpandedSections,
    expanded_blocks: ExpandedBlocks,
    thinking_scrolls: ThinkingScrolls,
    collapsed_thoughts: CollapsedThoughts,
    thinking_detached: ThinkingDetached,
    /// The session's working folder, for tool-row previews that drop a
    /// redundant `cd <workspace> &&` prelude.
    workspace: Option<Rc<Path>>,
    hovered_usage: Rc<Cell<Option<usize>>>,
    image_opener: Option<ImageOpener>,
    dock_opener: Option<DockOpener>,
    /// The rewind action, present only on user rows.
    rewind: Option<RewindOpener>,
    /// The regenerate action, present only on assistant rows.
    regenerate: Option<RegenerateOpener>,
    export_response: Option<ResponseExporter>,
    search_hit: bool,
    search_active: bool,
    /// Tables alone can extend beyond the centered message column.
    table_breakout: TableBreakout,
}

/// The last message's own footer is suppressed when the tail summary owns
/// the run footer (copy + time + usage), so those details render exactly once
/// — on the last element, after the changed-files card.
fn suppress_message_footer(has_summary: bool, ix: usize, row_count: usize) -> bool {
    has_summary && ix + 1 == row_count
}

pub(crate) fn render_transcript(view: TranscriptView, cx: &gpui::App) -> impl IntoElement + use<> {
    let file_links = FILE_LINK_HANDLER.with(|handler| handler.borrow().clone());
    let theme = *theme::get(cx);
    let messages = view.messages.clone();
    let text_selection = view.text_selection.clone();
    {
        let mut selection = text_selection.borrow_mut();
        selection.begin_frame();
        if view.streaming.get().is_none() || theme.reduce_motion() {
            selection.stream_fades.clear();
        }
    }
    // Clones the list closure cannot move: the panel's mouse handlers and
    // right-click menu need them after the list (and its rows) have captured
    // the originals.
    let events_selection = text_selection.clone();
    let events_messages = messages.clone();
    let menu_selection = text_selection.clone();
    let streaming = view.streaming.clone();
    let stream_started = view.stream_started.clone();
    let awaiting_reply = view.awaiting_reply.clone();
    let turn_started = view.turn_started.clone();
    let expanded_turns = view.expanded_turns.clone();
    let expanded_files = view.expanded_files.clone();
    let expanded_activities = view.expanded_activities.clone();
    // Copy: the mode is a three-way enum, so every row carries its own copy
    // instead of sharing a cell.
    let agent_calls = view.agent_calls;
    let expanded_tools = view.expanded_tools.clone();
    let open_child_logs = view.open_child_logs.clone();
    let copied = view.copied.clone();
    let copied_sections = view.copied_sections.clone();
    let hovered_sections = view.hovered_sections.clone();
    let expanded_sections = view.expanded_sections.clone();
    let expanded_blocks = view.expanded_blocks.clone();
    let thinking_scrolls = view.thinking_scrolls.clone();
    let collapsed_thoughts = view.collapsed_thoughts.clone();
    let thinking_detached = view.thinking_detached.clone();
    let hovered_turn = view.hovered_turn.clone();
    let hovered_usage = view.hovered_usage.clone();
    let rail_hint_dismissed = view.rail_hint_dismissed.clone();
    let rail_hint_shown_at = view.rail_hint_shown_at.clone();
    let workspace = view.workspace.clone();
    let workspace_rc: Option<Rc<Path>> = workspace.as_deref().map(Rc::from);
    let rail_scroll = view.rail_scroll.clone();
    let rail_autoscroll = view.rail_autoscroll.clone();
    let scroller = view.scroller.clone();
    let summary_files = view.summary_files.clone();
    let summary_turn = view.summary_turn;
    let history_cards = view.history_cards.clone();
    let summary_finished_at = view.summary_finished_at;
    let summary_usage = view.summary_usage.clone();
    let review_changes = view.review_changes.clone();
    let image_opener = view.image_opener.clone();
    let dock_opener = view.dock_opener.clone();
    let rewind = view.rewind.clone();
    let regenerate = view.regenerate.clone();
    let export_response = view.export_response.clone();
    let suppress_trailing_error = view.suppress_trailing_error;
    let search_hits = view.search_hits.clone();
    let search_active = view.search_active.clone();

    // `user_turns` is cached in `Transcript` (rebuilt only when the message
    // list changes); only `active_turn` depends on the live scroll position
    // and is recomputed per frame.
    let user_turns = view.user_turns.clone();
    let active_turn = {
        let messages = messages.borrow();
        // While the reader sits at the live edge the indicator tracks the
        // streaming/latest turn; once they scroll away it follows the
        // viewport instead (fixes the tick staying pinned to the newest
        // turn while reading earlier ones).
        let viewport_hint = if scroller.is_following_tail() {
            None
        } else {
            Some(scroller.first_visible_index())
        };
        active_user_index(&messages, streaming.get(), viewport_hint)
    };
    let show_rail = user_turns.len() >= 2
        && view.main_width >= px(NAVIGATION_RAIL_MIN_MAIN_WIDTH)
        && scroller.is_scrollable();
    // Reserve the rail's gutter only from spare space outside the normal
    // text strip, so expanding a table never makes it narrower than prose.
    let table_inset = if show_rail {
        ((view.main_width - px(40. + CONTENT_MAX_WIDTH)) / 2.).clamp(
            px(0.),
            px(NAVIGATION_RAIL_LEFT + NAVIGATION_RAIL_WIDTH + NAVIGATION_RAIL_CONTENT_GAP - 20.),
        )
    } else {
        px(0.)
    };
    let available_width = (view.main_width - px(40.)).max(px(0.));
    let column_width = available_width.min(px(CONTENT_MAX_WIDTH));
    let table_breakout = TableBreakout {
        max_width: (available_width - table_inset * 2.).max(column_width),
        column_width,
    };
    // The one-time rail hint shows while the rail is up, until the reader
    // uses it (tick click or turn jump) or its TTL lapses. While it shows,
    // it takes the preview card's slot so the two never stack.
    let rail_hint_active = show_rail && !rail_hint_dismissed.get();
    if rail_hint_active && rail_hint_shown_at.get().is_none() {
        rail_hint_shown_at.set(Some(Instant::now()));
    }

    // The rail's hover card is the only consumer of the preview text, and it
    // shows one turn at a time. Snapshot just the turn under the cursor: doing
    // this for every turn materialized the whole conversation on every repaint
    // and made long sessions crawl while a run streamed.
    let hover_info: Option<(String, String)> = if show_rail {
        hovered_turn.get().and_then(|ix| {
            let messages = messages.borrow();
            // The hovered index is persistent panel state and can outlive a
            // transcript swap (session switch), so never index unguarded.
            let prompt = snippet(&messages.get(ix)?.text(), 100);
            let response = messages
                .get(ix + 1..)
                .unwrap_or(&[])
                .iter()
                .take_while(|message| !message.user)
                .find(|message| message.has_text())
                .map(|message| snippet(&message.text(), 240))
                .unwrap_or_default();
            Some((prompt, response))
        })
    } else {
        None
    };

    // Devicons resolve once per frame: every file row in the list shares the
    // same Nerd Fonts family (or falls back to extension badges).
    let nerd = nerd_font_family(cx);
    let list_file_links = file_links.clone();
    let list_el =
        crate::ui::list::virtual_list(view.scroller.list_state(), move |ix, _window, cx| {
            let live = streaming.get() == Some(ix);
            // The card can appear while a turn is still streaming. Its Copy
            // footer belongs to a settled answer, so a live turn keeps the
            // message row's own footer.
            let card_owns_footer =
                summary_files.is_some() && streaming.get().is_none() && !awaiting_reply.get();
            // The rate's clock: prefer the turn's request start (`turn_start`),
            // the same basis as pi's `durationMs`; fall back to the stream start
            // when an older pi build never emitted one.
            let rate_clock = turn_started
                .get()
                .or_else(|| stream_started.get())
                .map(|started| started.elapsed());
            // The "Working for…" clock measures the whole turn, so it must not
            // share the rate's clock: `turn_start` re-arms on every provider
            // request inside an agentic turn (once per tool-call step), which
            // restarted the timer mid-run (#59). `stream_started` is armed once
            // per turn and matches the settled `worked_for` duration.
            let live_elapsed = if live {
                stream_started.get().map(|started| started.elapsed())
            } else {
                None
            };
            // Tokens/sec for the streaming row: the provider's cumulative
            // output (or a chars/4 estimate) over the turn's request clock.
            let live_tps = if live {
                messages.borrow().get(ix).and_then(|message| {
                    streaming_tps(message, live_generation_clock(message, rate_clock))
                })
            } else {
                None
            };
            let fold_open = expanded_turns.borrow().contains(&ix);
            let copied_now = copied
                .borrow()
                .get(&ix)
                .is_some_and(|at| at.elapsed() < COPY_FEEDBACK);
            let row_count = messages.borrow().len();
            // The list's tail slot (ix == row_count) is the end-of-task
            // changed-files summary — pinned after the last message, in the
            // same centered column as every other row.
            if ix >= row_count {
                let theme = *theme::get(cx);
                // The prompt is out; the answer has not started. Show the same live
                // row the streaming turn will wear, so pressing Enter is answered by
                // the transcript itself and not only by the composer's Stop button.
                if awaiting_reply.get() && streaming.get().is_none() {
                    let elapsed = stream_started
                        .get()
                        .map(|started| started.elapsed())
                        .unwrap_or_default();
                    return div()
                        .id(ElementId::NamedInteger("transcript-row".into(), ix as u64))
                        .w_full()
                        .flex()
                        .justify_center()
                        .px(DynamicSpacing::Base20.px(&theme))
                        .pb(px(14.))
                        .child(
                            div()
                                .w_full()
                                .max_w(px(CONTENT_MAX_WIDTH))
                                .min_w_0()
                                .child(render_working_indicator(elapsed, None, None, theme)),
                        )
                        .into_any_element();
                }
                let Some(files) = summary_files.as_ref() else {
                    return div().into_any_element();
                };
                let card = render_changed_files(
                    files,
                    theme,
                    nerd.as_ref(),
                    ix,
                    workspace.as_deref(),
                    expanded_files.borrow().contains(&ix),
                    expanded_files.clone(),
                    scroller.clone(),
                    summary_turn.and_then(|turn| review_changes.clone().map(|open| (turn, open))),
                );
                // One run footer, after the changed-files card (turn order:
                // answer → files card → Copy): the copy affordance copies the
                // answer, with the settled time and the run's usage. The last
                // message's own footer is suppressed (see `suppress_footer`) so
                // these details are not shown twice.
                let last_ix = row_count.saturating_sub(1);
                let copy_text = messages
                    .borrow()
                    .get(last_ix)
                    .filter(|message| message.is_assistant())
                    .map(|message| message.text())
                    .unwrap_or_default();
                let copied_last = copied
                    .borrow()
                    .get(&last_ix)
                    .is_some_and(|at| at.elapsed() < COPY_FEEDBACK);
                // Regenerate belongs to a response; an interrupted run's tail is a
                // user prompt with no answer to replace.
                let summary_regenerate = messages
                    .borrow()
                    .get(last_ix)
                    .is_some_and(|message| message.is_assistant() && message.has_text())
                    .then(|| regenerate.clone())
                    .flatten();
                let stamp = summary_finished_at
                    .map(|millis| footer_time_stamp(summary_time_label(millis), theme));
                let summary_generation = messages
                    .borrow()
                    .get(last_ix)
                    .and_then(|message| message.generation_time());
                let footer = div()
                    .mt(px(10.))
                    .px(DynamicSpacing::Base04.px(&theme))
                    .child(render_message_footer(
                        copy_text,
                        last_ix,
                        stamp,
                        summary_usage.clone(),
                        summary_generation,
                        copied_last,
                        false,
                        theme,
                        copied.clone(),
                        hovered_usage.clone(),
                        rewind.clone(),
                        summary_regenerate,
                        export_response.clone(),
                    ));
                return div()
                    .id(ElementId::NamedInteger("transcript-row".into(), ix as u64))
                    .w_full()
                    .flex()
                    .justify_center()
                    .px(DynamicSpacing::Base20.px(&theme))
                    .pb(px(22.))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(CONTENT_MAX_WIDTH))
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(card)
                            .when(card_owns_footer, |column| column.child(footer)),
                    )
                    .into_any_element();
            }
            let paint = || {
                render_row(
                RowPaint {
                    messages: messages.clone(),
                    text_selection: text_selection.clone(),
                    ix,
                    row_count,
                    theme: *theme::get(cx),
                    nerd: nerd.clone(),
                    agent_calls,
                    live,
                    live_elapsed,
                    live_tps,
                    fold_open,
                    copied: copied_now,
                    suppress_footer: suppress_message_footer(card_owns_footer, ix, row_count),
                    suppress_error: suppress_trailing_error && ix + 1 == row_count,
                    expanded_turns: expanded_turns.clone(),
                    expanded_activities: expanded_activities.clone(),
                    copied_at: copied.clone(),
                    scroller: scroller.clone(),
                    expanded_tools: expanded_tools.clone(),
                    open_child_logs: open_child_logs.clone(),
                    copied_sections: copied_sections.clone(),
                    hovered_sections: hovered_sections.clone(),
                    expanded_sections: expanded_sections.clone(),
                    expanded_blocks: expanded_blocks.clone(),
                    thinking_scrolls: thinking_scrolls.clone(),
                    collapsed_thoughts: collapsed_thoughts.clone(),
                    thinking_detached: thinking_detached.clone(),
                    workspace: workspace_rc.clone(),
                    hovered_usage: hovered_usage.clone(),
                    image_opener: image_opener.clone(),
                    dock_opener: dock_opener.clone(),
                    rewind: rewind.clone(),
                    regenerate: regenerate.clone(),
                    export_response: export_response.clone(),
                    search_hit: search_hits
                        .as_ref()
                        .is_some_and(|hits| hits.borrow().contains(&ix)),
                    search_active: search_active
                        .as_ref()
                        .is_some_and(|active| active.get() == Some(ix)),
                    table_breakout,
                },
                cx,
            )
                .into_any_element()
            };
            let row = match &list_file_links {
                Some(handler) => with_file_link_handler(handler.clone(), paint),
                None => paint(),
            };
            if let Some((_, turn, files)) = history_cards.iter().find(|(last, _, _)| *last == ix) {
                let card = render_changed_files(
                    files,
                    *theme::get(cx),
                    nerd.as_ref(),
                    ix,
                    workspace.as_deref(),
                    expanded_files.borrow().contains(&ix),
                    expanded_files.clone(),
                    scroller.clone(),
                    review_changes.clone().map(|open| (*turn, open)),
                );
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(row)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .px(DynamicSpacing::Base20.px(theme::get(cx)))
                            .pb(px(22.))
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(CONTENT_MAX_WIDTH))
                                    .min_w_0()
                                    .child(card),
                            ),
                    )
                    .into_any_element()
            } else {
                row
            }
        })
        .w_full();

    // Same height chain as the sessions sidebar: this panel is a `flex_1` +
    // `min_h_0` child of a column, so `h_full` on the list is a definite
    // height. Jump-to-latest and the bottom fade live on the scroller wrap.
    let scroller = message_scroller::render_scroller(view.scroller.clone(), theme, list_el);
    // Selection handlers ride a transparent canvas over the panel: its paint
    // callback registers global mouse listeners, so a drag that leaves the
    // panel keeps extending (clamped to the nearest text block) instead of
    // freezing at the edge.
    let events = {
        let state = events_selection;
        let messages = events_messages;
        canvas(
            // One hitbox for the whole panel: `is_hovered` respects occluding
            // overlays (the find bar, popovers), so presses there never start
            // a selection behind them.
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                register_text_selection(state, messages, bounds, hitbox, file_links, window);
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    };
    let mut panel = div()
        .id(ElementId::Name("transcript-panel".into()))
        .w_full()
        .min_w_0()
        .h_full()
        .min_h_0()
        .relative()
        .child(scroller)
        .child(events)
        .when(show_rail, |shell| {
            shell.child(render_navigation_rail(
                hover_info,
                user_turns.as_slice(),
                active_turn,
                hovered_turn.clone(),
                view.scroller.clone(),
                view.viewport_height,
                rail_scroll,
                rail_autoscroll,
                theme,
                rail_hint_active,
                rail_hint_dismissed,
                rail_hint_shown_at,
            ))
        });
    let menu = menu_selection.borrow().menu.clone();
    if let Some(menu) = menu {
        panel = panel.child(text_selection_menu(&menu, menu_selection, theme));
    }
    panel
}

/// The conversation rail: ticks per user turn, vertically centered,
/// capped at 80% of the viewport, wheel-scrollable with edge fades. Tick
/// widths fan out around the *hovered* turn only; the active turn is the
/// full-opacity tick while idle.
#[allow(clippy::too_many_arguments)]
fn render_navigation_rail(
    hover_info: Option<(String, String)>,
    user_turns: &[usize],
    active_turn: Option<usize>,
    hovered: Rc<Cell<Option<usize>>>,
    scroller: MessageScrollerState,
    viewport_height: Pixels,
    rail_scroll: ScrollHandle,
    rail_autoscroll: Rc<Cell<Option<usize>>>,
    theme: Theme,
    rail_hint_active: bool,
    rail_hint_dismissed: Rc<Cell<bool>>,
    rail_hint_shown_at: Rc<Cell<Option<Instant>>>,
) -> AnyElement {
    let pitch = px(NAVIGATION_RAIL_TURN_HEIGHT);
    let content_height = px(user_turns.len() as f32 * NAVIGATION_RAIL_TURN_HEIGHT);
    let rail_height = content_height.min(viewport_height * NAVIGATION_RAIL_MAX_HEIGHT);
    let scrollable = content_height > rail_height + px(1.);
    let scroll_offset = rail_scroll.offset().y;

    // Scroll the active tick into view whenever it changes.
    let active_pos =
        active_turn.and_then(|ix| user_turns.iter().position(|candidate| *candidate == ix));
    if scrollable {
        if let Some(pos) = active_pos {
            let top = px(pos as f32 * NAVIGATION_RAIL_TURN_HEIGHT);
            let visible_bottom = scroll_offset + rail_height;
            if rail_autoscroll.get() != Some(pos)
                && (top < scroll_offset || top + pitch > visible_bottom)
            {
                let target = (top + pitch / 2. - rail_height / 2.)
                    .clamp(px(0.), content_height - rail_height);
                rail_scroll.set_offset(point(px(0.), target));
            }
            rail_autoscroll.set(Some(pos));
        }
    }
    let scroll_offset = rail_scroll.offset().y;
    let at_top = !scrollable || scroll_offset <= px(0.5);
    let at_bottom = !scrollable || scroll_offset >= content_height - rail_height - px(0.5);

    // The emphasized (hovered) turn anchors the width fan-out; with nothing
    // hovered every tick rests at the 0.25 scale.
    let emphasized_turn = hovered.get();
    let emphasized_pos =
        emphasized_turn.and_then(|ix| user_turns.iter().position(|candidate| *candidate == ix));
    // The card's position comes from the hovered tick; its text was snapshotted
    // by the caller for that one turn only.
    let hover_info = match (emphasized_pos, hover_info) {
        (Some(pos), Some((prompt, response))) => Some((pos, prompt, response)),
        _ => None,
    };

    let ticks: Vec<(usize, f32, Hsla)> = user_turns
        .iter()
        .copied()
        .enumerate()
        .map(|(turn_pos, user_ix)| {
            let width =
                crate::ui::rail::tick_width(emphasized_pos.map(|pos| pos.abs_diff(turn_pos)));
            let prominent = emphasized_turn == Some(user_ix) || active_turn == Some(user_ix);
            (user_ix, width, crate::ui::rail::tick_ink(prominent, &theme))
        })
        .collect();

    let shell_hover = hovered.clone();
    // The ticks map consumes one clone of the hint cells; the hint card at
    // the end of this function needs its own.
    let tick_hint_dismissed = rail_hint_dismissed.clone();
    let tick_hint_shown_at = rail_hint_shown_at.clone();
    let mut body = div()
        .relative()
        .w(px(NAVIGATION_RAIL_WIDTH))
        .h(rail_height)
        .child(
            div()
                .id(ElementId::Name("rail-ticks".into()))
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom_0()
                .overflow_y_scroll()
                .track_scroll(&rail_scroll)
                .flex()
                .flex_col()
                .children(ticks.into_iter().map(move |(user_ix, width, color)| {
                    let scroller = scroller.clone();
                    let hover_state = hovered.clone();
                    let tick_hint_dismissed = tick_hint_dismissed.clone();
                    let tick_hint_shown_at = tick_hint_shown_at.clone();
                    div()
                        .id(ElementId::NamedInteger("nav-tick".into(), user_ix as u64))
                        .w(px(NAVIGATION_RAIL_WIDTH))
                        .h(px(NAVIGATION_RAIL_TURN_HEIGHT))
                        .flex_none()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_hover({
                            let hover_state = hover_state.clone();
                            move |hovering: &bool, _, cx| {
                                // On leave, clear only when this tick
                                // owns the hover state (moving between
                                // ticks hands it to the next one).
                                let next = if *hovering {
                                    Some(user_ix)
                                } else if hover_state.get() == Some(user_ix) {
                                    None
                                } else {
                                    hover_state.get()
                                };
                                if hover_state.get() != next {
                                    hover_state.set(next);
                                    cx.refresh_windows();
                                }
                            }
                        })
                        .on_click({
                            move |_, _, cx| {
                                // Using the rail is the lesson — dismiss the
                                // one-time hint (persists per install).
                                crate::transcript::dismiss_rail_hint_state(
                                    &tick_hint_dismissed,
                                    &tick_hint_shown_at,
                                );
                                scroller.scroll_to_item(user_ix);
                                cx.refresh_windows();
                            }
                        })
                        .child(crate::ui::rail::tick_bar(
                            ElementId::NamedInteger("nav-tick-bar".into(), user_ix as u64),
                            width,
                            color,
                            &theme,
                        ))
                })),
        )
        .when(!at_top, |rail| rail.child(render_rail_fade(true, theme)))
        .when(!at_bottom, |rail| {
            rail.child(render_rail_fade(false, theme))
        });

    // Hover preview, clamped inside the rail body's vertical span so it stays
    // within the rail bounds. While the one-time hint is up it owns this slot,
    // so the two floating cards never stack.
    if let Some((pos, prompt, response)) = hover_info {
        let visible_center =
            px(pos as f32 * NAVIGATION_RAIL_TURN_HEIGHT) + pitch / 2. - scroll_offset;
        let preview_top = (visible_center - px(NAVIGATION_RAIL_PREVIEW_MAX_HEIGHT / 2.))
            .max(px(0.))
            .min((rail_height - px(NAVIGATION_RAIL_PREVIEW_MAX_HEIGHT)).max(px(0.)));
        body = body.child(render_rail_preview(
            &prompt,
            &response,
            theme,
            preview_top,
            pos + 1,
            user_turns.len(),
        ));
    } else if rail_hint_active {
        body = body.child(render_rail_hint(
            theme,
            rail_hint_dismissed,
            rail_hint_shown_at,
        ));
    }

    div()
        .id(ElementId::Name("conversation-navigation-rail".into()))
        .absolute()
        .top_0()
        .left(px(NAVIGATION_RAIL_LEFT))
        .w(px(NAVIGATION_RAIL_WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .justify_center()
        // Belt and braces: leaving the rail entirely clears the preview even
        // if an individual tick's leave event was missed (e.g. scrolling).
        .on_hover({
            let hover_state = shell_hover;
            move |hovering: &bool, _, cx| {
                if !hovering && hover_state.get().is_some() {
                    hover_state.set(None);
                    cx.refresh_windows();
                }
            }
        })
        .child(body)
        .into_any_element()
}

/// Rail edge fade: a 20px gradient from the background so scrolling
/// ticks dissolve instead of clipping.
fn render_rail_fade(top: bool, theme: Theme) -> impl IntoElement {
    // The page's own fill, for the same reason the transcript's bottom fade
    // uses it: over a wallpaper an opaque palette stop would print a band.
    let (clear, page) = crate::message_scroller::fade_stops(theme);
    crate::ui::rail::edge_fade(top, clear, page)
}

/// Rail hover card: the turn's number, the turn's prompt, and a
/// short response snippet, vertically positioned by the caller (clamped to
/// the rail's span) at a 60px left offset (rail width + gap).
fn render_rail_preview(
    prompt: &str,
    response: &str,
    theme: Theme,
    top: Pixels,
    turn_number: usize,
    turn_total: usize,
) -> impl IntoElement {
    crate::ui::rail::side_card(top, px(NAVIGATION_RAIL_PREVIEW_WIDTH), &theme)
        .max_h(px(NAVIGATION_RAIL_PREVIEW_MAX_HEIGHT))
        .overflow_hidden()
        .px(px(15.))
        .py(DynamicSpacing::Base12.px(&theme))
        .flex()
        .flex_col()
        .gap(px(7.))
        .child(
            div()
                .text_size(TextSize::XSmall.px(&theme))
                .line_height(theme.ui_px(14.))
                .text_color(theme.text_muted)
                .child(tr!(
                    "transcript_view.turn_of_total_hint",
                    current = turn_number,
                    total = turn_total
                )),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(TextSize::Default.px(&theme))
                .line_height(theme.ui_px(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(prompt.to_string()),
        )
        .when(!response.is_empty(), |card| {
            card.child(
                div()
                    .w_full()
                    .max_h(px(60.))
                    .overflow_hidden()
                    .whitespace_normal()
                    .text_size(TextSize::Default.px(&theme))
                    .line_height(theme.ui_px(20.))
                    .text_color(theme.text_muted)
                    .child(response.to_string()),
            )
        })
}

/// One-time affordance hint beside the rail: teaches what the ticks are,
/// that they jump, and the keyboard mirror — then never shows again on
/// this install (dismissed by use, click, or TTL).
fn render_rail_hint(
    theme: Theme,
    rail_hint_dismissed: Rc<Cell<bool>>,
    rail_hint_shown_at: Rc<Cell<Option<Instant>>>,
) -> impl IntoElement {
    crate::ui::rail::side_card(px(0.), px(216.), &theme)
        .id(ElementId::Name("rail-hint".into()))
        .px(px(13.))
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base03.px(&theme))
        .cursor_pointer()
        .child(
            div()
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(16.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary)
                .child(tr!("transcript_view.jump_between_turns")),
        )
        .child(
            div()
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(16.))
                .text_color(theme.text_muted)
                .child(tr!(
                    "transcript_view.click_a_line_or_press_to_revisit_any_prompt"
                )),
        )
        .on_click(move |_, _, cx| {
            crate::transcript::dismiss_rail_hint_state(&rail_hint_dismissed, &rail_hint_shown_at);
            cx.refresh_windows();
        })
}

/// Whitespace-normalized grapheme snippet
/// (the presentation navigation previews use).
fn snippet(text: &str, max_graphemes: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut graphemes = normalized.graphemes(true);
    let head: String = graphemes.by_ref().take(max_graphemes).collect();
    if graphemes.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn render_row(paint: RowPaint, cx: &gpui::App) -> AnyElement {
    let messages = paint.messages.borrow();
    let Some(message) = messages.get(paint.ix) else {
        return div().into_any_element();
    };
    // Every text block built below registers with the row's selection scope
    // (thread-local, mirroring the block-parse memo), so the low-level text
    // builders stay unaware of the transcript panel's selection state.
    let _scope = TextScopeGuard::enter(TextScope {
        state: paint.text_selection.clone(),
        message_ix: paint.ix,
        color_swatches: !message.user && message.summary.is_none(),
    });
    let followup = starts_followup_turn(&messages, paint.ix);
    let first = paint.ix == 0;
    let last = paint.ix + 1 == paint.row_count;

    let inner = if let Some(summary) = message.summary.as_ref() {
        render_summary_card(summary, &paint)
    } else if message.user {
        render_user_bubble(message, &paint, cx).into_any_element()
    } else {
        render_assistant(message, &paint).into_any_element()
    };

    div()
        .id(ElementId::NamedInteger(
            "transcript-row".into(),
            paint.ix as u64,
        ))
        .w_full()
        .flex()
        .justify_center()
        .px(DynamicSpacing::Base20.px(&paint.theme))
        .py(DynamicSpacing::Base08.px(&paint.theme))
        .when(first, |row| row.pt(DynamicSpacing::Base24.px(&paint.theme)))
        .when(followup, |row| {
            row.pt(DynamicSpacing::Base32.px(&paint.theme))
        })
        .when(last, |row| row.pb(DynamicSpacing::Base24.px(&paint.theme)))
        // In-transcript find: matched rows get a quiet wash; the selected
        // hit is stronger. Painted on the full-width row so it reads as a
        // band, like a browser's find.
        .when(paint.search_hit, |row| {
            row.bg(paint.theme.overlay.opacity(0.5))
        })
        .when(paint.search_active, |row| {
            row.bg(paint.theme.accent.opacity(0.14))
        })
        .child(
            div()
                // Resolve the normal measure before any wide table is
                // measured; percentage widths can otherwise collapse during
                // GPUI's intrinsic sizing pass on a narrow pane.
                .w(paint.table_breakout.column_width)
                .flex_none()
                .min_w_0()
                .child(inner),
        )
        .into_any_element()
}

/// A context-boundary card: pi compacted the conversation, or summarized an
/// abandoned branch on `/tree` navigation. Collapsed by default (a summary
/// can be long); clicking the header toggles the markdown body — the same
/// per-row disclosure set the turn fold uses.
fn render_summary_card(row: &SummaryRow, paint: &RowPaint) -> AnyElement {
    let theme = paint.theme;
    let ix = paint.ix;
    let expanded = paint.fold_open;
    let (icon, label) = if row.branch {
        ("icons/branch.svg", tr!("transcript.branch_summary"))
    } else {
        ("icons/archive.svg", tr!("transcript.compaction"))
    };
    let detail = row
        .tokens_before
        .map(|tokens| {
            tr!(
                "transcript.compacted_from",
                tokens = crate::context_meter::format_tokens(tokens)
            )
        })
        .unwrap_or_default();
    let has_detail = !detail.is_empty();

    let header = div()
        .id(ElementId::NamedInteger("summary-head".into(), ix as u64))
        .h(DynamicSpacing::Base32.px(&theme))
        .px(DynamicSpacing::Base08.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        // Square hover fill over a rounded card otherwise; see the tool card.
        .rounded_t(inspector_inner_radius(&theme))
        .when(!expanded, |header| {
            header.rounded_b(inspector_inner_radius(&theme))
        })
        .cursor_pointer()
        .hover_on_glass(&theme)
        .on_click({
            let expanded_turns = paint.expanded_turns.clone();
            let scroller = paint.scroller.clone();
            move |_, _, cx| {
                toggle_index(&expanded_turns, ix);
                scroller.remeasure_toggle(ix);
                cx.refresh_windows();
            }
        })
        .child(activity_badge(icon, theme.accent_text, &theme))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(label),
        )
        .when(has_detail, |header| {
            header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(TextSize::Small.px(&theme))
                    .text_color(theme.text_muted)
                    .child(detail),
            )
        })
        .when(!has_detail, |header| header.child(div().flex_1()))
        // The card's own caret: one glyph turning a quarter turn, keyed to the
        // row so two summary cards never share a transition.
        .child(disclosure_chevron(
            format!("summary-caret-{ix}"),
            expanded,
            IconSize::XSmall.px(&theme),
            theme.text_muted,
            &theme,
        ));

    let mut card = div()
        .id(ElementId::NamedInteger("summary-card".into(), ix as u64))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .inspector_card(&theme, frosted_transcript_fill(theme))
        .child(header);
    if expanded {
        card = card.child(
            div()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(theme.hairline())
                .px(DynamicSpacing::Base12.px(&theme))
                .py(DynamicSpacing::Base08.px(&theme))
                .child(render_prose(
                    &row.summary,
                    ix,
                    4096,
                    theme,
                    paint.copied_sections.clone(),
                    paint.expanded_blocks.clone(),
                    true,
                    true,
                    paint.scroller.clone(),
                    Some(paint.table_breakout),
                )),
        );
    }
    card.into_any_element()
}

/// End-aligned user row: neutral raised bubble, persistent quiet
/// footer below. Attached images render as a tile grid above the text
/// bubble.
fn render_user_bubble(message: &ChatMessage, paint: &RowPaint, cx: &gpui::App) -> impl IntoElement {
    let theme = paint.theme;
    let ix = paint.ix;
    let text = message.text();
    // A prompt that carried files ends with the mention block the composer
    // folded in. Render that block as file rows — the same tile the composer
    // tray uses — while the typed prose stays prose. The split is read back
    // from the text itself, so a session reloaded from pi shows exactly what
    // the live send showed.
    let (body, attached) = match OrbitApp::split_attached_files(&text) {
        Some((body, paths)) => (body, paths),
        None => (text.as_str(), Vec::new()),
    };
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .items_end()
        .gap(DynamicSpacing::Base04.px(&theme))
        // Attachment tiles (images queued with the prompt). Cover-cropped
        // squares; wrap when a message carries several.
        .when(!message.images.is_empty(), |column| {
            column.child(
                div()
                    .max_w(px(USER_BUBBLE_MAX_WIDTH))
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .children(message.images.iter().enumerate().map(|(image_ix, image)| {
                        let image = image.clone();
                        let opener = paint.image_opener.clone();
                        div()
                            .id(ElementId::NamedInteger(
                                "user-image".into(),
                                (ix as u64) << 20 | image_ix as u64,
                            ))
                            .size(px(112.))
                            .rounded(panel::RADIUS.px(&theme))
                            .border_1()
                            .border_color(theme.hairline())
                            .overflow_hidden()
                            .bg(theme.surface_elevated)
                            .when(opener.is_some(), |tile| {
                                tile.cursor_pointer().hover_border(&theme)
                            })
                            .child(
                                img(ImageSource::Image(image.clone()))
                                    .size_full()
                                    .object_fit(ObjectFit::Cover),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(opener) = &opener {
                                    opener(image.clone(), window, cx);
                                }
                            })
                    })),
            )
        })
        .when(!body.trim().is_empty(), |column| {
            column.child(
                user_message_bubble(body, theme, Some(paint.table_breakout.column_width)).child(
                    render_prose(
                        body,
                        ix,
                        0,
                        theme,
                        paint.copied_sections.clone(),
                        paint.expanded_blocks.clone(),
                        true,
                        true,
                        paint.scroller.clone(),
                        None,
                    ),
                ),
            )
        })
        // The files the prompt referenced, in the order they were folded.
        .when(!attached.is_empty(), |column| {
            column.child(
                div()
                    .max_w(px(USER_BUBBLE_MAX_WIDTH))
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .children(
                        attached
                            .iter()
                            .enumerate()
                            .map(|(file_ix, path)| user_file_chip(cx, path, ix, file_ix, theme)),
                    ),
            )
        })
        .child(render_message_footer(
            text,
            ix,
            message
                .finished_at
                .and_then(format_time)
                .map(|time| footer_time_stamp(time, theme)),
            message.usage(),
            message.generation_time(),
            paint.copied,
            true,
            theme,
            paint.copied_at.clone(),
            paint.hovered_usage.clone(),
            paint.rewind.clone(),
            None,
            None,
        ))
}

fn user_message_bubble(body: &str, theme: Theme, column_width: Option<Pixels>) -> gpui::Div {
    div()
        // A definite width ensures wrapped text is measured at the bubble's
        // actual width, rather than the wider transcript column.
        .when(
            parse_blocks_cached(body)
                .iter()
                .any(|block| matches!(block, Block::Code(..) | Block::Table { .. })),
            |bubble| match column_width {
                Some(width) => bubble.w(width.min(px(USER_BUBBLE_MAX_WIDTH))),
                None => bubble.w_full(),
            },
        )
        .max_w(px(USER_BUBBLE_MAX_WIDTH))
        // Over wallpaper glass the reader's bubble is frosted like the cards
        // beside it: the contrast-floored tint over a blurred backdrop, so the
        // picture reads as a material and never as sharp detail under their
        // text. Without glass it keeps the palette's opaque surface.
        .edgeless_card(&theme, theme.surface_elevated)
        .text_color(theme.text_primary)
        .px(DynamicSpacing::Base12.px(&theme))
        .py(DynamicSpacing::Base08.px(&theme))
        .text_size(TextSize::Default.px(&theme))
        .whitespace_normal()
}

/// One attached file under a sent user message: the same 20px file-type tile
/// the composer tray uses, beside the path the agent was given. The path is
/// real selectable text, not decoration — what a reader copies out of the chip
/// is what pi received.
fn user_file_chip(
    cx: &gpui::App,
    path: &str,
    ix: usize,
    file_ix: usize,
    theme: Theme,
) -> AnyElement {
    let key = ElementId::NamedInteger("user-file".into(), (ix as u64) << 16 | file_ix as u64);
    let scope = text_scope();
    let range = scope
        .as_ref()
        .and_then(|scope| scope.state.borrow().range_for(&key, path));
    let runs = highlight_runs(
        vec![code_run(path.len(), theme.text_secondary, &ui_font())],
        range,
        selection_color(theme),
    );
    // A read-out FileChip: no remove, no open, so it takes no hover. The
    // bubble's glass-aware face keeps it legible over wallpaper.
    FileChip::new(
        key.clone(),
        div()
            .debug_selector(move || format!("user-file-tile-{ix}-{file_ix}"))
            .flex_none()
            .child(file_icon_tile(cx, path, theme.ui_px(20.), theme)),
        path.to_string(),
    )
    .selector(format!("user-file-{ix}-{file_ix}"))
    .face(theme.card_fill(theme.surface_elevated))
    // A deep path is clipped, never allowed to push the bubble past its
    // reading column; the full text still rides the selection and copy.
    .max_name_width(px(360.))
    .name_element(SelectableText::new(
        key,
        StyledText::new(path.to_string()).with_runs(runs),
        path.to_string().into(),
        Vec::new(),
        scope,
    ))
    .render(&theme)
}

/// Whether a turn's trailing work is pulled up above its answer.
///
/// A model that thinks again after writing leaves a lone thought below a
/// finished answer — a "1 thought" pill stranded at the bottom, reading as if it
/// came after the reply. When everything after the first answer text is thinking
/// (no tool calls), that thought joins the reasoning above the answer, where the
/// reader expects it. The test is the *kind* of work, not the count of text
/// blocks: a thought has no side effects and no order to preserve.
///
/// Tool calls never hoist: they have effects, they interleave with what the agent
/// says about them, and a turn that speaks and then runs commands must show those
/// commands where they happened.
pub(crate) fn hoists_trailing_thought(steps: &[Step], answer_start: Option<usize>) -> bool {
    answer_start.is_none_or(|answer| steps[answer + 1..].iter().all(|step| step.tools.is_empty()))
}

fn render_assistant(message: &ChatMessage, paint: &RowPaint) -> impl IntoElement {
    let theme = paint.theme;
    let ix = paint.ix;
    let mut content = div()
        // Resolve the reading width at the shared ancestor, not on individual
        // prose blocks: GPUI must measure Thinking cards at their actual width
        // rather than reserve their height cap during intrinsic layout.
        .w(paint.table_breakout.column_width)
        .max_w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .items_start()
        .gap(DynamicSpacing::Base08.px(&theme));

    // The turn fold precedes the run's first work (collapsed turns
    // hide the pre-answer work behind a single "Worked for" divider).
    if !paint.live && message.has_hidden_work() {
        content = content.child(render_turn_fold(
            ix,
            paint.fold_open,
            message.elapsed,
            theme,
            paint.expanded_turns.clone(),
            paint.scroller.clone(),
        ));
    }

    // Every thought and tool call of the turn collects into ONE collapsible
    // activity group: a tool-heavy turn reads as a single summary line
    // ("Ran 2 commands · 3 file reads · 4 thoughts") that expands into all
    // of its cards, instead of a stack of per-step "Ran …" rows.
    let answer_start = message
        .steps
        .iter()
        .position(|step| !step.text.trim().is_empty());
    let work_start = message
        .steps
        .iter()
        .position(|step| step.has_thinking() || !step.tools.is_empty());
    // A turn with ONE answer block hoists all of its work above that block:
    // reasoning and tool calls are what produced the answer, and a model that
    // thinks again after writing would otherwise leave a "1 thought" pill
    // stranded under a finished answer. A turn that interleaves — text, work,
    // more text — keeps each group where it happened, because hoisting would
    // rewrite the order the work actually arrived in.
    let hoist = hoists_trailing_thought(&message.steps, answer_start);
    let group_at = work_start.map(|work| {
        if hoist {
            answer_start.map_or(work, |answer| answer.min(work))
        } else {
            work
        }
    });
    // First step index whose post-answer work is NOT yet absorbed into a
    // rendered activity group (see the in-sequence group block below).
    let mut covered_until = 0usize;

    for (step_ix, step) in message.steps.iter().enumerate() {
        // The group sits where the turn's first work happened, so any text
        // that preceded it stays above; the rest of the text follows below.
        if Some(step_ix) == group_at {
            let before_answer =
                work_start.is_some_and(|work| answer_start.is_some_and(|answer| work < answer));
            // Pre-answer work hides behind the turn fold; later work stays
            // visible as a collapsed, expandable group.
            let show_work = paint.live || paint.fold_open || !before_answer;
            if show_work {
                // A single-answer turn: the group covers every step, so a
                // thought the model had after writing sits with the reasoning
                // that produced the answer instead of below it.
                // An interleaved turn: the group stops at the first answer
                // block and later work gets its own group further down, so the
                // order the work arrived in survives — hoisting there would
                // rewrite history.
                let group_end = if hoist {
                    message.steps.len()
                } else {
                    answer_start.map_or(message.steps.len(), |answer| answer + 1)
                };
                let group_live = activity_group_is_live(paint.live, group_end, &message.steps);
                let open = paint
                    .expanded_activities
                    .borrow()
                    .get(&(ix, 0))
                    .copied()
                    .unwrap_or_else(|| paint.agent_calls.open_by_default(group_live));
                let group_has_work = message.steps[..group_end]
                    .iter()
                    .any(|step| step.has_thinking() || !step.tools.is_empty());
                if group_has_work {
                    content = content.child(render_activity_group(
                        ix,
                        0..group_end,
                        &message.steps,
                        open,
                        group_live,
                        theme,
                        paint.nerd.as_ref(),
                        paint.agent_calls,
                        paint.expanded_activities.clone(),
                        paint.expanded_tools.clone(),
                        paint.open_child_logs.clone(),
                        paint.copied_sections.clone(),
                        paint.hovered_sections.clone(),
                        paint.expanded_sections.clone(),
                        paint.scroller.clone(),
                        paint.thinking_scrolls.clone(),
                        paint.collapsed_thoughts.clone(),
                        paint.thinking_detached.clone(),
                        paint.image_opener.clone(),
                        paint.dock_opener.clone(),
                        paint.workspace.as_deref(),
                    ));
                }
            }
        }

        if !step.text.is_empty() {
            // Live rows never collapse code blocks — a growing block's tail
            // edge must stay visible while it streams.
            let prose = step.text.as_str();
            content = content.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pt(DynamicSpacing::Base04.px(&theme))
                    .child(render_prose(
                        prose,
                        ix,
                        (step_ix as u64 + 1) * 4096,
                        theme,
                        paint.copied_sections.clone(),
                        paint.expanded_blocks.clone(),
                        !paint.live,
                        !paint.live,
                        paint.scroller.clone(),
                        Some(paint.table_breakout),
                    )),
            );
        }

        // Interleaved turns only: work in a step that FOLLOWS an earlier
        // answer block renders as its own group here, in sequence, instead of
        // being pulled up into the first group. A trailing *thought* is the
        // one exception (`hoists_trailing_thought`).
        // The group absorbs every following work-only step, so a run of
        // tool calls between two text blocks is ONE group ("Ran 4
        // commands · 5 thoughts"), never a stack of per-step rows. While
        // live, the currently streaming work-only step is absorbed too,
        // so the group sits where the agent actually resumed working.
        if !hoist
            && answer_start.is_some_and(|answer| step_ix > answer)
            && step_ix >= covered_until
            && (step.has_thinking() || !step.tools.is_empty())
        {
            let has_work = |j: usize| {
                let s = &message.steps[j];
                s.has_thinking() || !s.tools.is_empty()
            };
            let mut group_end = step_ix + 1;
            while group_end < message.steps.len()
                && message.steps[group_end].text.trim().is_empty()
                && has_work(group_end)
            {
                group_end += 1;
            }
            covered_until = group_end;
            let group_live = activity_group_is_live(paint.live, group_end, &message.steps);
            let open = paint
                .expanded_activities
                .borrow()
                .get(&(ix, step_ix))
                .copied()
                .unwrap_or_else(|| paint.agent_calls.open_by_default(group_live));
            content = content.child(render_activity_group(
                ix,
                step_ix..group_end,
                &message.steps,
                open,
                group_live,
                theme,
                paint.nerd.as_ref(),
                paint.agent_calls,
                paint.expanded_activities.clone(),
                paint.expanded_tools.clone(),
                paint.open_child_logs.clone(),
                paint.copied_sections.clone(),
                paint.hovered_sections.clone(),
                paint.expanded_sections.clone(),
                paint.scroller.clone(),
                paint.thinking_scrolls.clone(),
                paint.collapsed_thoughts.clone(),
                paint.thinking_detached.clone(),
                paint.image_opener.clone(),
                paint.dock_opener.clone(),
                paint.workspace.as_deref(),
            ));
        }
    }

    // Changed files render ONLY in the end-of-task summary card pinned
    // after the last row (once the run settles) — not per message.

    // A turn that ended in a provider/agent error (e.g. an unsupported
    // model). pi carries the message in `errorMessage`; render it so a
    // failed turn is never an empty row.
    if let Some(error) = message.error.as_ref().filter(|_| !paint.suppress_error) {
        // With text, the response footer already offers regenerate; without
        // it, this card is the only place the failure can be retried.
        let retry = (!paint.live && !message.has_text())
            .then(|| paint.regenerate.clone())
            .flatten();
        content = content.child(render_assistant_error(error, ix, theme, retry));
    }

    // A cancelled turn keeps its partial content and says so, quietly —
    // "Stopped", never an error card (the user asked for the stop).
    if message.aborted && !paint.live {
        content = content.child(render_stopped_marker(theme));
    }

    if paint.live {
        let activity = message.steps.last().and_then(working_activity_label);
        content = content.child(render_working_indicator(
            paint.live_elapsed.unwrap_or(Duration::ZERO),
            activity,
            paint.live_tps,
            theme,
        ));
    }

    let mut row = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .items_start()
        .child(content);

    if !paint.live && !paint.suppress_footer && message.has_text() {
        row = row.child(render_message_footer(
            message.text(),
            ix,
            message
                .finished_at
                .and_then(format_time)
                .map(|time| footer_time_stamp(time, theme)),
            message.usage(),
            message.generation_time(),
            paint.copied,
            false,
            theme,
            paint.copied_at.clone(),
            paint.hovered_usage.clone(),
            paint.rewind.clone(),
            paint.regenerate.clone(),
            paint.export_response.clone(),
        ));
    }

    row
}

/// A settled assistant turn that failed: the provider/agent `errorMessage`
/// pi carries on the message, as a red card. Mirrors the app-level error
/// banner so the failure is visible in context too.
///
/// `retry` is the same fork-and-resend as the response footer's regenerate;
/// it is supplied only when the turn has no text of its own, so the card never
/// duplicates a footer action.
fn render_assistant_error(
    error: &str,
    ix: usize,
    theme: Theme,
    retry: Option<RegenerateOpener>,
) -> AnyElement {
    let retry_button = retry.map(|opener| {
        Button::keyed(ElementId::NamedInteger("retry-response".into(), ix as u64), ButtonVariant::Secondary)
.size(ButtonSize::Default)
.render(&theme)
        .debug_selector(move || format!("retry-response-{ix}"))
        .flex_none()
        .tip(tr!("transcript.retry_hint"))
        .child(glyph(
            "icons/refresh.svg",
            ButtonSize::Default.icon_size().px(&theme),
            theme.text_muted,
        ))
        .child(tr!("transcript.retry"))
        .on_click(move |_, window, cx| opener(ix, window, cx))
    });
    let detail = div()
        .text_size(TextSize::Small.px(&theme))
        .text_color(theme.text_secondary)
        .whitespace_normal()
        .child({
            let text: SharedString = error.to_string().into();
            let key = ElementId::NamedInteger("agent-error".into(), ix as u64);
            let scope = text_scope();
            let range = scope
                .as_ref()
                .and_then(|scope| scope.state.borrow().range_for(&key, &text));
            let runs = highlight_runs(
                vec![code_run(text.len(), theme.text_secondary, &ui_font())],
                range,
                selection_color(theme),
            );
            SelectableText::new(
                key,
                StyledText::new(text.clone()).with_runs(runs),
                text,
                Vec::new(),
                scope,
            )
        });
    // The app's one error notice: the same anatomy, tint and glyph as every
    // other failed operation, with the message selectable for copying.
    let banner = Banner::new(BannerTone::Error)
        .title(tr!("transcript_view.agent_error"))
        .line(detail);
    match retry_button {
        Some(retry) => banner.action(retry),
        None => banner,
    }
    .render(&theme)
}

/// The turn's activity summary: counts every tool kind and every thought
/// across the turn's steps — "Ran 7 commands · 4 thoughts", "Read 1 file
/// · 1 thought", "Ran 2 commands · Read 3 files · Edited 1 file".
fn activity_title(steps: &[Step], live: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    let (mut delegations, mut commands, mut reads, mut edits, mut other, mut thoughts) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut failed = 0usize;
    for step in steps {
        for tool in &step.tools {
            if tool.failed {
                failed += 1;
            }
            if crate::subagent::is_subagent_tool(&tool.name) {
                delegations += 1;
                continue;
            }
            match tool.name.as_str() {
                "bash" | "shell" | "terminal" | "exec" | "run" => commands += 1,
                "read" | "view" | "grep" | "find" | "glob" | "search" | "list" | "ls" | "tree" => {
                    reads += 1
                }
                "edit" | "write" => edits += 1,
                _ => other += 1,
            }
        }
        if step.has_thinking() {
            thoughts += 1;
        }
    }
    let unit = |count: usize, one: &str, other: &str| {
        if count == 1 {
            tr!(one, count = count)
        } else {
            tr!(other, count = count)
        }
    };
    if delegations > 0 {
        parts.insert(
            0,
            unit(
                delegations,
                "transcript_view.delegated_to_agents_one",
                "transcript_view.delegated_to_agents_other",
            ),
        );
    }
    if commands > 0 {
        parts.push(unit(
            commands,
            "transcript_view.ran_command_one",
            "transcript_view.ran_command_other",
        ));
    }
    if reads > 0 {
        parts.push(unit(
            reads,
            "transcript_view.ran_file_read_one",
            "transcript_view.ran_file_read_other",
        ));
    }
    if edits > 0 {
        parts.push(unit(
            edits,
            "transcript_view.ran_file_edit_one",
            "transcript_view.ran_file_edit_other",
        ));
    }
    if other > 0 {
        parts.push(unit(
            other,
            "transcript_view.ran_tool_one",
            "transcript_view.ran_tool_other",
        ));
    }
    if thoughts > 0 {
        parts.push(if live {
            tr!("transcript.thinking")
        } else {
            unit(
                thoughts,
                "transcript_view.thought_one",
                "transcript_view.thought_other",
            )
        });
    }
    // The group's failure mark is a glyph; the words say it too, and how many,
    // so the reader knows there is something to find before opening it.
    if failed > 0 {
        parts.push(tr!("transcript_view.failed_count", count = failed));
    }
    if parts.is_empty() {
        return if live {
            tr!("transcript.working")
        } else {
            tr!("transcript.worked")
        };
    }
    parts.join(" · ")
}

/// A turn's activity group: a single collapsed summary line ("Ran 2
/// commands · 3 file reads · 4 thoughts") that expands into every thought
/// and tool card in `range`. Pre-answer work is one group keyed `(ix, 0)`;
/// work after the answer gets its own group per step so it stays in
/// sequence with the text.
#[allow(clippy::too_many_arguments)]
fn render_activity_group(
    ix: usize,
    range: std::ops::Range<usize>,
    all_steps: &[Step],
    open: bool,
    live: bool,
    theme: Theme,
    nerd: Option<&SharedString>,
    agent_calls: AgentCallDisplay,
    expanded_activities: ExpandedActivities,
    expanded_tools: ExpandedTools,
    open_child_logs: OpenChildLogs,
    copied_sections: CopiedSections,
    hovered_sections: HoveredSections,
    expanded_sections: ExpandedSections,
    scroller: MessageScrollerState,
    thinking_scrolls: ThinkingScrolls,
    collapsed_thoughts: CollapsedThoughts,
    thinking_detached: ThinkingDetached,
    image_opener: Option<ImageOpener>,
    dock_opener: Option<DockOpener>,
    workspace: Option<&Path>,
) -> impl IntoElement {
    let steps = &all_steps[range.clone()];
    let title = activity_title(steps, live);
    let any_failed = steps
        .iter()
        .any(|step| step.tools.iter().any(|tool| tool.failed));
    let tool_base = all_steps[..range.start]
        .iter()
        .map(|step| step.tools.len())
        .sum::<usize>();
    // The tool that may still be running is the turn's newest call — not
    // merely this group's newest (a live turn can carry several groups).
    let last_tool = all_steps
        .iter()
        .map(|step| step.tools.len())
        .sum::<usize>()
        .saturating_sub(1);
    let key = (ix, range.start);
    // One state glyph, and only when there is a state to say: a spinner
    // while the group works, the failure mark once a call in it failed.
    // Settled, successful work is the label alone — the counts already say
    // what ran, and an icon per work kind was a second, noisier index.
    let state_glyph: Option<AnyElement> =
        activity_group_state(live, any_failed).map(|state| match state {
            ActivityGroupState::Working => crate::ui::prelude::spinner(
                ElementId::NamedInteger(
                    "activity-group-spin".into(),
                    (ix as u64) << 16 | key.1 as u64,
                ),
                IconSize::XSmall.px(&theme),
                theme.accent_text,
                theme,
            )
            .into_any_element(),
            ActivityGroupState::Failed => {
                glyph("icons/stop.svg", IconSize::XSmall.px(&theme), theme.error)
                    .into_any_element()
            }
        });
    let mut group = div()
        .debug_selector(move || format!("activity-group-{ix}-{}", key.1))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base04.px(&theme))
        // Let the summary line hug its content so it reads as a control
        // instead of a full-width band across the answer column.
        .items_start()
        .child({
            // A quiet text control, not a framed chip: muted ink at rest, the
            // shared hover wash under the pointer, and the same `›` disclosure
            // the rows inside use. `open(false)` keeps an expanded group from
            // holding a filled pill — the turned chevron and the rail below
            // already say it is open.
            let chip = ChipButton::new(
                format!("activity-toggle-{}-{}", ix, key.1),
                ChipStyle::Quiet,
            )
            .shrink()
            .subdued()
            .caret(false)
            .label(title)
            .trailing(disclosure_chevron(
                format!("activity-toggle-caret-{}-{}", ix, key.1),
                open,
                IconSize::XSmall.px(&theme),
                theme.text_muted,
                &theme,
            ));
            let chip = match state_glyph {
                Some(state) => chip.leading(state),
                None => chip,
            };
            let toggle: ActivityToggleFn = Rc::new({
                let expanded_activities = expanded_activities.clone();
                let scroller = scroller.clone();
                move |cx| {
                    expanded_activities.borrow_mut().insert(key, !open);
                    scroller.remeasure_toggle(ix);
                    cx.refresh_windows();
                }
            });
            let chip = chip.on_click(&theme, {
                let toggle = toggle.clone();
                move |_, _, cx| toggle(cx)
            });
            ActivityToggleKeys {
                focus_id: format!("activity-toggle-focus-{ix}-{}", key.1).into(),
                row: div()
                    .id(ElementId::NamedInteger(
                        "activity-toggle-keys".into(),
                        (ix as u64) << 16 | key.1 as u64,
                    ))
                    .debug_selector(move || format!("activity-toggle-keys-{ix}-{}", key.1))
                    .min_w_0()
                    .max_w_full()
                    .child(chip),
                toggle,
            }
        });

    if open {
        let mut body = div()
            .w_full()
            .min_w_0()
            .ml(DynamicSpacing::Base06.px(&theme))
            .pl(DynamicSpacing::Base12.px(&theme))
            .pb(px(2.))
            .border_l_1()
            .border_color(theme.hairline())
            .flex()
            .flex_col()
            // Flat rows sit close; the rail is the group, not the gaps.
            .gap(DynamicSpacing::Base04.px(&theme));
        let mut tool_base = tool_base;
        for (step_ix, step) in steps.iter().enumerate() {
            if step.has_thinking() {
                let duration = step_thinking_duration(all_steps, range.start + step_ix);
                // Only the turn's last step can still be streaming; earlier
                // thoughts are settled and must not chase the live edge.
                // Measured against ALL steps, not this group: a live group
                // can end before the turn's last (still-streaming) step.
                // The card also settles the moment its step moves on to
                // answer text or a tool call — pi sends no `thinking_end`, so
                // the turn's own end is too late to close it.
                let thinking_live =
                    thinking_is_live(live, range.start + step_ix + 1 == all_steps.len(), step);
                body = body.child(render_thinking_body(
                    &step.thinking,
                    thinking_live,
                    thinking_live,
                    duration,
                    theme,
                    (ix, range.start + step_ix),
                    scroller.clone(),
                    thinking_scrolls.clone(),
                    collapsed_thoughts.clone(),
                    thinking_detached.clone(),
                ));
            }
            body = body.children(step.tools.iter().enumerate().map(|(tool_ix, tool)| {
                let flat = tool_base + tool_ix;
                // Only the turn's newest call can still be running; every
                // earlier call is done and shows its check even while a
                // later step streams.
                let pulse = live && flat == last_tool;
                // An explicit open wins; otherwise the reader's preference
                // decides (a tool card has no run state of its own, so
                // `follow_run` means closed — the pre-#80 behavior).
                let explicit_open = expanded_tools.borrow().contains(&(ix, flat));
                let tool_open = explicit_open || agent_calls.open_by_default(false);
                render_activity_card(
                    tool,
                    pulse,
                    theme,
                    nerd,
                    (ix, flat),
                    tool_open,
                    expanded_tools.clone(),
                    open_child_logs.clone(),
                    copied_sections.clone(),
                    hovered_sections.clone(),
                    expanded_sections.clone(),
                    scroller.clone(),
                    image_opener.clone(),
                    dock_opener.clone(),
                    workspace,
                )
            }));
            tool_base += step.tools.len();
        }
        group = group.child(body);
    }

    group
}

/// The one state an activity group's summary line marks with a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityGroupState {
    Working,
    Failed,
}

/// A live group shows it is working (its failed calls show inside it);
/// a settled group is marked only when a call in it failed. Settled,
/// successful work carries no glyph.
fn activity_group_state(live: bool, any_failed: bool) -> Option<ActivityGroupState> {
    if live {
        Some(ActivityGroupState::Working)
    } else if any_failed {
        Some(ActivityGroupState::Failed)
    } else {
        None
    }
}

/// How long a step's reasoning took. Live runs carry the measured value on
/// the step; reloaded sessions have no timing, so estimate it from pi's
/// per-step timestamps — the gap to the next step's message covers this
/// step's LLM call (reasoning + call generation) plus the tools it ran.
fn step_thinking_duration(steps: &[Step], step_ix: usize) -> Option<Duration> {
    let step = steps.get(step_ix)?;
    if let Some(duration) = step.thinking_duration {
        return Some(duration);
    }
    if !step.has_thinking() {
        return None;
    }
    let start = step.timestamp?;
    let end = steps.get(step_ix + 1).and_then(|next| next.timestamp)?;
    let millis = end.checked_sub(start)?;
    (millis > 0).then(|| Duration::from_millis(millis as u64))
}

/// Whether a thought row is folded: the reader's own choice wins; otherwise
/// a streaming thought stays open so its reasoning is visible, and a
/// settled one folds to its header so it never pushes the answer down.
fn thought_collapsed(choice: Option<bool>, live: bool) -> bool {
    choice.unwrap_or(!live)
}

/// Whether a step's reasoning card is still the active phase: the row is
/// live, this is the turn's last step, and it has not moved on to answer
/// text or a tool call yet. pi emits no `thinking_end`, so that transition —
/// not the turn's end — is what settles the card.
fn thinking_is_live(live: bool, is_last_step: bool, step: &Step) -> bool {
    live && is_last_step && step.text.trim().is_empty() && step.tools.is_empty()
}

/// Whether an activity group is the one still streaming: the row must be
/// live, the group must include the turn's newest step, and that step must
/// not have moved on to answer text. Older groups settle as soon as a newer
/// step starts, instead of waiting for the whole turn to end.
fn activity_group_is_live(row_live: bool, group_end: usize, all_steps: &[Step]) -> bool {
    row_live
        && group_end == all_steps.len()
        && all_steps
            .last()
            .is_some_and(|step| step.text.trim().is_empty())
}

/// The reasoning card body inside a turn's activity group ("Thinking" live,
/// "Thought" settled). The header collapses/expands the reasoning; tall
/// reasoning scrolls inside a height-capped card so a long chain of thought
/// never pushes the answer off-screen.
#[allow(clippy::too_many_arguments)]
fn render_thinking_body(
    thinking: &str,
    live: bool,
    streaming: bool,
    duration: Option<Duration>,
    theme: Theme,
    key: (usize, usize),
    scroller: MessageScrollerState,
    thinking_scrolls: ThinkingScrolls,
    collapsed_thoughts: CollapsedThoughts,
    thinking_detached: ThinkingDetached,
) -> impl IntoElement {
    let label = if live {
        tr!("transcript.thinking")
    } else {
        tr!("transcript.thought")
    };
    // The label stays the bold accent anchor; the timing is secondary —
    // normal weight and muted, like the other metric text in the row.
    // Only a live thought counts its time: "for 2 seconds" on every settled
    // row repeated a fact nobody acts on, and pushed the preview aside.
    let timing = duration.filter(|_| live).map(|duration| {
        let elapsed = if live {
            format_working_elapsed(duration)
        } else {
            format_duration(duration)
        };
        tr!("transcript.for_duration", duration = elapsed)
    });
    let paragraphs = normalize_thinking_paragraphs(&cap_chars(thinking.trim(), THINKING_TEXT_CAP));
    let collapsed = thought_collapsed(collapsed_thoughts.borrow().get(&key).copied(), live);
    // Folded, the header carries a glimpse of the reasoning so a closed row
    // still says what it was about.
    let preview = collapsed.then(|| thought_preview(thinking)).flatten();
    let handle = thinking_scrolls
        .borrow_mut()
        .entry(key)
        .or_default()
        .clone();
    // While reasoning streams, keep the newest line in view: the card is
    // height-capped and would otherwise stay parked at the top while text
    // keeps growing below the fold. The reader's own scroll away from the
    // bottom detaches the card until they return (see
    // `chain_thinking_scroll`).
    if streaming && !thinking_detached.borrow().contains(&key) {
        handle.scroll_to_bottom();
    }
    let id = (key.0 as u64) << 16 | key.1 as u64;
    let toggle: ActivityToggleFn = Rc::new({
        let collapsed_thoughts = collapsed_thoughts.clone();
        let scroller = scroller.clone();
        move |cx| {
            collapsed_thoughts.borrow_mut().insert(key, !collapsed);
            scroller.remeasure_toggle(key.0);
            cx.refresh_windows();
        }
    });
    // The reasoning glyph sits in the same slot as a tool row's glyph, so
    // "Thought" and "Run"/"Edit" start on one column: brand accent while the
    // row streams (with a slow opacity pulse, reduce-motion aware), the
    // settled tool ink once it is done.
    let badge = activity_glyph(
        "icons/tools/thinking.svg",
        if live {
            theme.accent_text
        } else {
            theme.text_muted
        },
        &theme,
    );
    let thought_icon: AnyElement = if live && !theme.reduce_motion() {
        div()
            .flex_none()
            .child(badge)
            .with_animation(
                ElementId::NamedInteger("thought-icon".into(), id),
                Animation::new(looping::PULSE).repeat(),
                |el, delta| el.opacity(0.4 + 0.6 * (delta * std::f32::consts::TAU).sin().abs()),
            )
            .into_any_element()
    } else {
        badge.into_any_element()
    };
    // A flat row on the group's rail, like a settled tool call beside it:
    // reasoning is secondary prose, not a card to open — the expanded text
    // simply hangs under its label.
    let mut card = flat_activity_row(div(), &theme)
        .debug_selector(move || format!("thought-card-{}-{}", key.0, key.1))
        // Header geometry matches `render_activity_card`: Base08 inset and
        // the shared row height, so glyph, title and caret line up with the
        // tool rows.
        .px(DynamicSpacing::Base08.px(&theme))
        .when(!collapsed && !paragraphs.is_empty(), |card| {
            card.pb(DynamicSpacing::Base02.px(&theme))
        })
        .flex()
        .flex_col()
        .child(activity_keys(
            div()
                .id(ElementId::NamedInteger("thought-toggle".into(), id))
                .group(BUTTON_GROUP)
                .w_full()
                .min_w_0()
                .h(activity_row_height(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .cursor_pointer()
                .text_size(TextSize::Default.px(&theme))
                .line_height(theme.ui_px(17.))
                .hover_ink(&theme)
                .child(thought_icon)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                // Accent is a state: only the live thought.
                                .text_color(if live {
                                    theme.accent_text
                                } else {
                                    theme.text_secondary
                                })
                                .child(label),
                        )
                        .when_some(timing, |row, timing| {
                            row.child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(theme.text_muted)
                                    .child(timing),
                            )
                        })
                        .when_some(preview, |row, preview| {
                            row.child(
                                div()
                                    .debug_selector(move || {
                                        format!("thought-preview-{}-{}", key.0, key.1)
                                    })
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(theme.text_muted)
                                    .child(format!("· {preview}")),
                            )
                        }),
                )
                .child(disclosure_chevron(
                    format!("thought-caret-{}-{}", key.0, key.1),
                    !collapsed,
                    IconSize::XSmall.px(&theme),
                    theme.text_muted,
                    &theme,
                ))
                .on_click({
                    let toggle = toggle.clone();
                    move |_, _, cx| toggle(cx)
                }),
            Some((
                SharedString::from(format!("thought-toggle-focus-{}-{}", key.0, key.1)),
                toggle,
            )),
        ));
    if !collapsed && !paragraphs.is_empty() {
        card = card.child(
            div()
                // A stable id lets GPUI remember the scroll offset across
                // re-renders (element-state keyed scrolling).
                .id(ElementId::NamedInteger("thinking-scroll".into(), id))
                .w_full()
                .min_w_0()
                .max_h(px(THINKING_MAX_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&handle)
                .occlude()
                .on_scroll_wheel({
                    let handle = handle.clone();
                    let scroller = scroller.clone();
                    let thinking_detached = thinking_detached.clone();
                    move |event, window, cx| {
                        chain_thinking_scroll(
                            &handle,
                            &scroller,
                            &thinking_detached,
                            key,
                            event,
                            window.line_height(),
                            cx,
                        );
                    }
                })
                .pl(activity_glyph_size(&theme) + DynamicSpacing::Base08.px(&theme))
                .pr(DynamicSpacing::Base04.px(&theme))
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(THINKING_LINE_HEIGHT))
                .text_color(theme.text_secondary)
                .whitespace_normal()
                .flex()
                .flex_col()
                .gap(DynamicSpacing::Base04.px(&theme))
                .children(paragraphs.into_iter().enumerate().map(|(para_ix, paragraph)| {
                    let body_key = ElementId::NamedInteger(
                        "thinking-body".into(),
                        ((key.0 as u64) << 32) | (((key.1 as u64) & 0xFFFF) << 16) | (para_ix as u64),
                    );
                    let (text, base_runs, _, _) = inline_runs(
                        &parse_inline(&paragraph),
                        FontWeight::NORMAL,
                        theme.text_secondary,
                        theme,
                    );
                    let scope = text_scope();
                    let range = scope
                        .as_ref()
                        .and_then(|scope| scope.state.borrow().range_for(&body_key, &text));
                    let runs = highlight_runs(base_runs, range, selection_color(theme));
                    SelectableText::new(
                        body_key,
                        StyledText::new(text.clone())
                            .with_runs(runs)
                            .with_background_chips(inline_code_chip(&theme)),
                        text,
                        Vec::new(),
                        scope,
                    )
                })),
        );
    }
    card
}

/// Chain a wheel event from a "Thought" card to the transcript once the card
/// has scrolled as far as it can. The card's own `overflow_y_scroll` listener
/// is registered *after* this one and GPUI dispatches bubble listeners in
/// reverse, so it runs first and adds the raw delta to the handle
/// *unclamped* — the offset read here is therefore the pre-clamp value. The
/// part a clamp would discard is exactly what the transcript should consume.
fn chain_thinking_scroll(
    handle: &ScrollHandle,
    scroller: &MessageScrollerState,
    thinking_detached: &ThinkingDetached,
    key: (usize, usize),
    event: &ScrollWheelEvent,
    line_height: Pixels,
    cx: &mut App,
) {
    let raw = event.delta.pixel_delta(line_height);
    // The card only scrolls on Y; mirror the built-in listener's fallback (a
    // purely horizontal delta over a vertical scroller is applied to Y).
    let delta_y = if raw.y != px(0.) { raw.y } else { raw.x };
    if delta_y == px(0.) {
        return;
    }
    let offset = handle.offset();
    let max = handle.max_offset().height;
    // The built-in listener already added `delta_y` without clamping, so the
    // pre-event offset is this event's offset minus the delta it applied.
    let previous = offset.y - delta_y;
    let (clamped, residual) = split_thinking_scroll(previous, max, delta_y);
    // Track whether the reader is following the stream or has scrolled away
    // from the newest line: reaching the bottom re-arms following, an upward
    // wheel detaches, and a downward wheel short of the bottom leaves the
    // current choice alone.
    match thinking_follow_after(clamped, max, delta_y) {
        Some(true) => {
            thinking_detached.borrow_mut().remove(&key);
        }
        Some(false) => {
            thinking_detached.borrow_mut().insert(key);
        }
        None => {}
    }
    if clamped != offset.y {
        handle.set_offset(point(offset.x, clamped));
        cx.refresh_windows();
    }
    if residual != px(0.) {
        // `ListState::scroll_by` is positive towards the live edge; the wheel
        // delta is negative in that direction.
        scroller.scroll_by(-residual);
        cx.refresh_windows();
    }
}

/// Split a wheel delta between a "Thought" card and the transcript: clamp the
/// card to its scrollable range and return `(card_offset, residual)`, where
/// `residual` is the part the card could not consume and the transcript
/// should. `previous` is the card's offset before this event; `max` is its
/// scrollable extent (positive pixels).
fn split_thinking_scroll(previous: Pixels, max: Pixels, delta: Pixels) -> (Pixels, Pixels) {
    let unclamped = previous + delta;
    let clamped = unclamped.clamp(-max, px(0.));
    (clamped, unclamped - clamped)
}

/// The follow state a live "Thought" card should carry after a wheel event:
/// `Some(true)` to follow the newest line (the card reached its bottom, or is
/// too short to scroll), `Some(false)` to detach (the reader wheeled up), and
/// `None` to leave the current state alone (a downward wheel still short of
/// the bottom). `clamped` is the card's offset after the event, `max` its
/// scrollable extent, and `delta_y` the wheel delta (positive scrolls up).
fn thinking_follow_after(clamped: Pixels, max: Pixels, delta_y: Pixels) -> Option<bool> {
    // Offsets run from `0` (top) to `-max` (bottom), so hitting the floor is
    // `clamped <= -max`, not `>=`.
    if max <= px(0.) || clamped <= -max {
        Some(true)
    } else if delta_y > px(0.) {
        Some(false)
    } else {
        None
    }
}

/// The `ask_user_question` card: a compact question record for the transcript.
/// While the tool waits the options read as a plain numbered list; once it
/// answers, the chosen option is marked (or the typed custom answer shown).
/// The live, answerable version is the inline panel above the composer.
fn render_ask_card(tool: &ToolCall, theme: Theme, key: (usize, usize)) -> AnyElement {
    use crate::ask;

    let questions = ask::questions_from_args(tool.args.as_ref());
    let answered = ask::answer_envelope(tool.output.as_ref());
    let declined = ask::is_declined(tool.output.as_ref());
    let waiting = tool.output.is_none() && !tool.failed;

    let mut card = div()
        .id(ElementId::NamedInteger(
            "ask-card".into(),
            (key.0 as u64) << 16 | key.1 as u64,
        ))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .inspector_card(&theme, frosted_transcript_fill(theme))
        .flex()
        .flex_col();

    // ── header ──
    let mut header = div()
        .h(DynamicSpacing::Base32.px(&theme))
        .px(DynamicSpacing::Base08.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .text_size(TextSize::Default.px(&theme))
        .line_height(BufferLineHeight::Standard.relative())
        .child(glyph(
            "icons/task.svg",
            IconSize::Small.px(&theme),
            theme.text_muted,
        ))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.accent_text)
                .child(tr!("transcript_view.question")),
        );
    if questions.len() > 1 {
        header = header.child(
            div()
                .flex_none()
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .child(tr!("transcript.asked", count = questions.len())),
        );
    }
    if declined {
        header = header.child(
            div()
                .flex_1()
                .flex()
                .justify_end()
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .child(tr!("transcript_view.no_answer")),
        );
    } else if tool.failed {
        header = header.child(div().flex_1().flex().justify_end().child(glyph(
            "icons/stop.svg",
            IconSize::XSmall.px(&theme),
            theme.error,
        )));
    }
    card = card.child(header);

    // ── body: one block per question ──
    let mut body = div().px(px(10.)).pb(px(10.)).flex().flex_col().gap(px(10.));
    for question in &questions {
        let mut block = div()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base04.px(&theme));
        let mut head = div()
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base06.px(&theme));
        if !question.header.trim().is_empty() {
            head = head.child(
                div()
                    .flex_none()
                    .px(DynamicSpacing::Base06.px(&theme))
                    .py(px(1.))
                    .rounded(Radius::Small.px(&theme))
                    .bg(theme.overlay_strong)
                    .text_size(TextSize::XSmall.px(&theme))
                    .line_height(theme.ui_px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_muted)
                    .child(SharedString::from(question.header.clone())),
            );
        }
        head = head.child(
            div()
                .min_w_0()
                .flex_1()
                .whitespace_normal()
                .text_size(TextSize::Default.px(&theme))
                .line_height(theme.ui_px(18.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary)
                .child(SharedString::from(question.question.clone())),
        );
        block = block.child(head);

        // The answer, when the tool completed with one. A selection is marked
        // in the list below; a typed custom answer gets its own row.
        let answer =
            answered.and_then(|envelope| ask::envelope_answer(envelope, &question.question));
        let custom = answer.filter(|answer| !ask::answer_is_option_selection(question, answer));

        let mut list = div().flex().flex_col().gap(px(1.));
        for (ix, option) in question.options.iter().enumerate() {
            let chosen =
                answer.is_some_and(|answer| ask::answer_includes_label(answer, &option.label));
            let mut row = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .px(DynamicSpacing::Base08.px(&theme))
                .py(DynamicSpacing::Base04.px(&theme))
                .rounded(Radius::Medium.px(&theme))
                .when(chosen, |row| row.bg(theme.selected_wash()));
            // A plain number keeps the list readable at a glance.
            row = row.child(
                div()
                    .flex_none()
                    .text_size(TextSize::Small.px(&theme))
                    .line_height(theme.ui_px(17.))
                    .text_color(if chosen {
                        theme.accent_text
                    } else {
                        theme.text_muted
                    })
                    .child(format!("{}.", ix + 1)),
            );
            row = row.child(
                div()
                    .min_w_0()
                    .flex_1()
                    .whitespace_normal()
                    .text_size(TextSize::Small.px(&theme))
                    .line_height(theme.ui_px(17.))
                    .text_color(if chosen {
                        theme.text_primary
                    } else {
                        theme.text_secondary
                    })
                    .child(SharedString::from(option.label.clone())),
            );
            if chosen {
                row = row.child(glyph(
                    "icons/check.svg",
                    IconSize::XSmall.px(&theme),
                    theme.accent_text,
                ));
            }
            list = list.child(row);
        }
        if let Some(answer) = custom {
            list = list.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(DynamicSpacing::Base08.px(&theme))
                    .px(DynamicSpacing::Base08.px(&theme))
                    .py(DynamicSpacing::Base04.px(&theme))
                    .rounded(Radius::Medium.px(&theme))
                    .bg(theme.accent.opacity(0.10))
                    .child(
                        div()
                            .flex_none()
                            .text_size(TextSize::Small.px(&theme))
                            .line_height(theme.ui_px(17.))
                            .text_color(theme.accent_text)
                            .child("A."),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .whitespace_normal()
                            .text_size(TextSize::Small.px(&theme))
                            .line_height(theme.ui_px(17.))
                            .text_color(theme.text_primary)
                            .child(SharedString::from(answer.to_string())),
                    ),
            );
        }
        block = block.child(list);

        if waiting {
            block = block.child(
                div()
                    .px(DynamicSpacing::Base08.px(&theme))
                    .text_size(TextSize::Small.px(&theme))
                    .line_height(theme.ui_px(15.))
                    .text_color(theme.text_muted)
                    .child(tr!("transcript_view.waiting_for_an_answer")),
            );
        }
        body = body.child(block);
    }
    card = card.child(body);
    card.into_any_element()
}

/// What a subagent row runs when it is activated, by click or by key.
type SubagentRowToggleFn = Rc<dyn Fn(&mut App)>;
/// What Escape runs on a focused row; `false` when it had nothing to close.
type SubagentRowCloseFn = Rc<dyn Fn(&mut App) -> bool>;

/// A delegation card's child row as a keyboard stop (§9.8): Tab reaches it,
/// Enter or Space opens that child's log, and Escape closes it. Orbit paints no
/// focus ring, so a focused row looks like any other.
///
/// A pointer click opens the log but leaves keyboard focus where it was, so
/// clicking a card mid-turn never pulls the caret out of the composer. The
/// handle lives in keyed state, so focus survives the card's repaints while a
/// child streams; nothing here ever moves focus on its own.
#[derive(IntoElement)]
struct SubagentRowKeys {
    focus_id: SharedString,
    row: gpui::Stateful<gpui::Div>,
    toggle: SubagentRowToggleFn,
    close: SubagentRowCloseFn,
}

impl RenderOnce for SubagentRowKeys {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let SubagentRowKeys {
            focus_id,
            row,
            toggle,
            close,
        } = self;
        let focus = window
            .use_keyed_state(ElementId::Name(focus_id), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        row.track_focus(&focus)
            .key_context("SubagentRow")
            // A click is pointer work: keep focus where the reader left it.
            // Registered after `track_focus`, so it runs first in the bubble
            // phase and the focus transfer sees the default prevented.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_action(move |_: &crate::SubagentRowToggle, _, cx| toggle(cx))
            .on_action(move |_: &crate::SubagentRowClose, _, cx| {
                if !close(cx) {
                    cx.propagate();
                }
            })
            .relative()
    }
}

/// What an activity disclosure runs when it is activated, by click or by key.
type ActivityToggleFn = Rc<dyn Fn(&mut App)>;

/// A transcript activity disclosure as a keyboard stop — an activity group's
/// summary line, a tool row with detail, a thought row: Tab reaches it, Enter
/// or Space folds or unfolds it through the same `toggle` a click runs. No
/// focus ring is painted.
///
/// Same contract as [`SubagentRowKeys`]: a pointer click toggles but leaves
/// keyboard focus where it was (the composer keeps its caret), and the handle
/// lives in keyed state so focus survives a streaming repaint. A native
/// accessible name and expanded state are still a GPUI gap.
#[derive(IntoElement)]
struct ActivityToggleKeys {
    focus_id: SharedString,
    row: gpui::Stateful<gpui::Div>,
    toggle: ActivityToggleFn,
}

impl RenderOnce for ActivityToggleKeys {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ActivityToggleKeys {
            focus_id,
            row,
            toggle,
        } = self;
        let focus = window
            .use_keyed_state(ElementId::Name(focus_id.clone()), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        row.track_focus(&focus)
            .key_context("ActivityToggle")
            // A click is pointer work: keep focus where the reader left it.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_action(move |_: &crate::ActivityToggle, _, cx| toggle(cx))
            .relative()
    }
}

/// `row` as an [`ActivityToggleKeys`] stop when it has something to fold;
/// otherwise the plain row, which is no tab stop (nothing to activate).
fn activity_keys(
    row: gpui::Stateful<gpui::Div>,
    keys: Option<(SharedString, ActivityToggleFn)>,
) -> AnyElement {
    match keys {
        Some((focus_id, toggle)) => ActivityToggleKeys {
            focus_id,
            row,
            toggle,
        }
        .into_any_element(),
        None => row.into_any_element(),
    }
}

/// The collapsed header's middle slot for one child: what it is doing now, or
/// the terminal state. Data (a tool preview) passes through untranslated; the
/// status words are keys.
/// A child's state as one leading mark, in the parent's own activity
/// language: a working child turns the shared spinner (static under Reduce
/// Motion), a queued one waits in muted ink, and a settled one shows its
/// outcome. Shape differs per state, so tone is never the only signal. The
/// delegation card's rows and the side pane's tabs both wear it, so the two
/// never disagree about one child.
pub(crate) fn subagent_status_mark(
    child: &crate::subagent::SubagentChild,
    pulse: bool,
    spinner_id: ElementId,
    size: Pixels,
    theme: Theme,
) -> AnyElement {
    use crate::subagent::{Phase, Status};
    let queued = matches!(child.phase, Phase::Queued);
    match child.status {
        Status::Running if pulse && !queued => {
            crate::ui::prelude::spinner(spinner_id, size, theme.accent_text, theme)
        }
        Status::Running => glyph(
            "icons/task.svg",
            size,
            if queued {
                theme.text_muted
            } else {
                theme.text_secondary
            },
        )
        .into_any_element(),
        Status::Done => glyph("icons/check.svg", size, theme.success).into_any_element(),
        Status::Failed => glyph("icons/stop.svg", size, theme.error).into_any_element(),
        Status::Aborted => glyph("icons/circle-x.svg", size, theme.text_muted).into_any_element(),
    }
}

pub(crate) fn subagent_status_label(child: &crate::subagent::SubagentChild) -> String {
    use crate::subagent::{Phase, Status};
    match child.phase {
        Phase::Queued => tr!("transcript_view.subagent_waiting_slot"),
        Phase::Spawning => tr!("transcript_view.subagent_starting"),
        Phase::Refused => tr!("transcript_view.subagent_refused"),
        Phase::Killed if child.timed_out => tr!("transcript_view.subagent_timed_out"),
        Phase::Tool if matches!(child.status, Status::Running) => {
            tr!("transcript_view.subagent_running_tool")
        }
        Phase::Blocked if matches!(child.status, Status::Running) => {
            tr!("transcript_view.subagent_blocked")
        }
        _ => match child.status {
            Status::Running => tr!("transcript_view.subagent_thinking"),
            Status::Done => tr!("transcript_view.subagent_done"),
            Status::Failed => tr!("transcript_view.subagent_failed"),
            Status::Aborted => tr!("transcript_view.subagent_aborted"),
        },
    }
}

/// The delegation card: one row per child, the run's cost, the reason a run was
/// refused or blocked, and — expanded — the steps a child actually took and the
/// report it returned.
///
/// Nothing here is computed from the child's prose: the phase, counts and cost
/// are the extension's `details` and pi's own usage (§9.4, D-V).
#[allow(clippy::too_many_arguments)]
fn render_subagent_card(
    run: &crate::subagent::SubagentRun,
    pulse: bool,
    theme: Theme,
    key: (usize, usize),
    tool_open: bool,
    expanded_tools: ExpandedTools,
    open_child_logs: OpenChildLogs,
    copied_sections: CopiedSections,
    scroller: MessageScrollerState,
    dock_opener: Option<DockOpener>,
) -> AnyElement {
    use crate::subagent::Status;

    // A closed card is a set of rows; an open one adds the log of exactly one
    // child (§9.3). The click that opens the card picks the child, so `open`
    // stays the card's own state and the selection only decides whose log it
    // is. A single-child run has nothing to choose between: its log is the
    // body the moment the card opens.
    let open_child = subagent_open_child(
        open_child_logs.borrow().get(&key).copied(),
        run.children.len(),
    );
    let open = tool_open;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let id = (key.0 as u64) << 16 | key.1 as u64;

    let mut card = div()
        .id(ElementId::NamedInteger("subagent-card".into(), id))
        .debug_selector(move || format!("subagent-card-{}-{}", key.0, key.1))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        // The same outline-free inspector card as every activity card: a
        // failure is said by the child's glyph and the error line under the
        // rows, so the frame does not shout it a third time.
        .inspector_card(&theme, frosted_transcript_fill(theme))
        .inspector_lift(&theme, open)
        .flex()
        .flex_col();

    let children_len = run.children.len();
    // With one child the row already carries its count and clock, so the
    // footer keeps only what the row cannot say — the cost — and is left out
    // when there is none. Whatever ends the card owns its rounded bottom:
    // GPUI clips to a rectangle, so a fill on the last element would
    // otherwise square off the card's corners.
    let several = children_len > 1;
    let has_footer = several;
    let usage_label = run.usage().map(|usage| {
        let mut label = format!(
            "↑{} ↓{}",
            crate::context_meter::format_tokens(usage.input),
            crate::context_meter::format_tokens(usage.output)
        );
        if let Some(cost) = usage.cost.filter(|cost| *cost > 0.0) {
            label.push_str(" · ");
            label.push_str(&crate::context_meter::format_cost(cost));
        }
        SharedString::from(label)
    });
    let strips = subagent_reason_lines(run);
    let rows_end_card = !open && !has_footer && strips.is_empty();
    for (ix, child) in run.children.iter().enumerate() {
        let mut row = div()
            .id(ElementId::NamedInteger(
                "subagent-row".into(),
                id << 8 | ix as u64,
            ))
            .debug_selector(move || format!("subagent-row-{}-{}-{}", key.0, key.1, ix))
            .when(ix == 0, |row| row.rounded_t(inspector_inner_radius(&theme)))
            .when(rows_end_card && ix + 1 == children_len, |row| {
                row.rounded_b(inspector_inner_radius(&theme))
            })
            .h(DynamicSpacing::Base32.px(&theme))
            .px(DynamicSpacing::Base08.px(&theme))
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base08.px(&theme))
            .text_size(TextSize::Default.px(&theme))
            .line_height(BufferLineHeight::Standard.relative())
            .cursor_pointer()
            // The open child's row is the index to the log below it, so it
            // carries the selected fill (DESIGN.md §The State Contract).
            .when(open_child == Some(ix), |row| row.bg(theme.selected_wash()))
            .hover_on_glass(&theme);
        // One activation, two consequences: open that child's log, and open
        // the card that holds it. Activating the open child closes both. The
        // pointer and the keyboard share this one path (§9.8).
        let toggle: SubagentRowToggleFn = {
            let expanded = expanded_tools.clone();
            let open_children = open_child_logs.clone();
            let scroller = scroller.clone();
            Rc::new(move |cx: &mut App| {
                let selected = open_children.borrow().get(&key).copied();
                let mut children = open_children.borrow_mut();
                let mut open = expanded.borrow_mut();
                if selected == Some(ix) {
                    children.remove(&key);
                    open.remove(&key);
                } else {
                    children.insert(key, ix);
                    open.insert(key);
                }
                drop(open);
                drop(children);
                scroller.remeasure_toggle(key.0);
                cx.refresh_windows();
            })
        };
        // Escape closes this child's log when it is the open one; otherwise it
        // is not this row's key, and the reply is `false` so the global
        // Escape (abort the run) still fires.
        let close: SubagentRowCloseFn = {
            let expanded = expanded_tools.clone();
            let open_children = open_child_logs.clone();
            let scroller = scroller.clone();
            Rc::new(move |cx: &mut App| {
                let selected = open_children.borrow().get(&key).copied();
                let card_open = expanded.borrow().contains(&key);
                let this_open =
                    card_open && subagent_open_child(selected, children_len) == Some(ix);
                if !this_open {
                    return false;
                }
                open_children.borrow_mut().remove(&key);
                expanded.borrow_mut().remove(&key);
                scroller.remeasure_toggle(key.0);
                cx.refresh_windows();
                true
            })
        };
        row = row.on_click({
            let toggle = toggle.clone();
            move |_, _, cx| toggle(cx)
        });

        let status_mark = subagent_status_mark(
            child,
            pulse,
            ElementId::NamedInteger("subagent-spin".into(), id << 8 | ix as u64),
            IconSize::Small.px(&theme),
            theme,
        );
        // A chain runs in order, so its rows carry their step number: the
        // footer's `step 2 of 3` then points at a row the eye can find.
        let chain = matches!(run.mode, crate::subagent::Mode::Chain) && children_len > 1;
        row = row
            .child(status_mark)
            .when(chain, |row| {
                row.child(
                    div()
                        .debug_selector(move || {
                            format!("subagent-row-step-{}-{}-{ix}", key.0, key.1)
                        })
                        .flex_none()
                        .font(crate::ui::style::text::num_font())
                        .text_size(TextSize::Small.px(&theme))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(format!("{}", ix + 1))),
                )
            })
            .child(
                // The name gives way before the counts and the disclosure
                // chevron do: at most 40% of the row, truncated, with the full
                // name in the child's log one click down.
                div()
                    .flex_shrink()
                    .min_w_0()
                    .max_w(relative(0.4))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_primary)
                    .child(SharedString::from(child.label().to_string())),
            );
        // The row is the claim — who, doing what, for how long. What the child
        // ran under (capability, model, thinking) is in its log, one click
        // down, so a parallel run reads as a column of activities.
        // Silence is reported as silence (D-V): a child that has sent nothing
        // for a while says so rather than repeating "thinking".
        let middle = match child.silent_for_ms(now_ms) {
            Some(quiet) => tr!(
                "transcript_view.subagent_silent",
                elapsed = format_working_elapsed(Duration::from_millis(quiet.max(0) as u64))
            ),
            None => child
                .current
                .clone()
                .filter(|current| !current.trim().is_empty())
                .unwrap_or_else(|| subagent_status_label(child)),
        };
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text_secondary)
                        .child(SharedString::from(middle)),
                )
                .when_some(usage_label.as_ref().filter(|_| !several), |state, usage| {
                    state.child(
                        div()
                            .debug_selector(|| "subagent-row-usage".to_string())
                            .min_w_0()
                            .truncate()
                            .font(crate::ui::style::text::num_font())
                            .text_size(TextSize::Small.px(&theme))
                            .text_color(theme.text_muted)
                            .child(usage.clone()),
                    )
                }),
        );
        // The counts are columns, not trailing words: each cell is always
        // drawn at a fixed minimum and right-aligned in tabular figures, so a
        // parallel run's rows line up and a ticking clock never nudges its
        // neighbours.
        let metric = |min_w: f32, text: Option<String>| {
            div()
                .flex_none()
                .min_w(theme.ui_px(min_w))
                .flex()
                .justify_end()
                .font(crate::ui::style::text::num_font())
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .when_some(text, |cell, text| cell.child(text))
        };
        let tools = (child.tools > 0).then(|| {
            if child.tools == 1 {
                tr!("transcript_view.subagent_tools_one", count = 1)
            } else {
                tr!("transcript_view.subagent_tools_other", count = child.tools)
            }
        });
        row = row
            .child(metric(56., tools))
            .child(
                metric(
                    36.,
                    crate::subagent::format_elapsed(child.started_at, child.ended_at, now_ms),
                )
                .debug_selector(move || format!("subagent-row-clock-{}-{}-{ix}", key.0, key.1)),
            )
            // The row opens a log, so it says so the way every other
            // expandable activity row does.
            .child(disclosure_chevron(
                format!("subagent-row-caret-{}-{}-{ix}", key.0, key.1),
                open && open_child == Some(ix),
                IconSize::XSmall.px(&theme),
                theme.text_muted,
                &theme,
            ));
        card = card.child(SubagentRowKeys {
            focus_id: SharedString::from(format!("subagent-row-focus-{}-{}-{ix}", key.0, key.1)),
            row,
            toggle,
            close,
        });
    }

    let strip_count = strips.len();
    for (ix, (message, evidence, tone)) in strips.into_iter().enumerate() {
        let round_bottom = !open && !has_footer && ix + 1 == strip_count;
        card = card.child(render_subagent_strip(
            &message,
            evidence.as_deref(),
            tone,
            round_bottom,
            theme,
        ));
    }

    // Footer: the run's state and what it cost.
    let mut footer = div()
        .debug_selector(|| "subagent-footer".to_string())
        .w_full()
        .border_t_1()
        .border_color(theme.hairline())
        .when(!open, |footer| footer.rounded_b(inspector_inner_radius(&theme)))
        .h(DynamicSpacing::Base32.px(&theme))
        .px(DynamicSpacing::Base08.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .text_size(TextSize::Small.px(&theme))
        .line_height(theme.ui_px(15.))
        .text_color(theme.text_muted);
    // A single child's row already says whether it runs or finished, so the
    // footer only counts children when there is more than one to count.
    if several {
        let state = if run.is_live() {
            tr!(
                "transcript_view.subagent_running_of",
                running = run.running(),
                total = run.children.len()
            )
        } else {
            let done = run
                .children
                .iter()
                .filter(|child| matches!(child.status, Status::Done))
                .count();
            if done == 1 {
                tr!("transcript_view.subagent_done_one", count = 1)
            } else {
                tr!("transcript_view.subagent_done_other", count = done)
            }
        };
        footer = footer.child(
            div()
                .debug_selector(|| "subagent-footer-state".to_string())
                .child(state),
        );
    }
    if several && run.total_tools() > 0 {
        footer = footer.child(
            div()
                .flex_none()
                .font(crate::ui::style::text::num_font())
                .child(if run.total_tools() == 1 {
                    tr!("transcript_view.subagent_tools_one", count = 1)
                } else {
                    tr!(
                        "transcript_view.subagent_tools_other",
                        count = run.total_tools()
                    )
                }),
        );
    }
    if let Some(elapsed) = run.elapsed(now_ms).filter(|_| several) {
        footer = footer.child(
            div()
                .flex_none()
                .font(crate::ui::style::text::num_font())
                .child(elapsed),
        );
    }
    if matches!(run.mode, crate::subagent::Mode::Chain) && !run.children.is_empty() {
        let step = run
            .children
            .iter()
            .position(|child| child.is_live())
            .map(|ix| ix + 1)
            .unwrap_or(run.children.len());
        footer = footer.child(tr!(
            "transcript_view.subagent_step_of",
            step = step,
            total = run.children.len()
        ));
    }
    footer = footer.child(div().flex_1());
    if let Some(label) = usage_label.filter(|_| several) {
        footer = footer.child(
            div()
                .flex_none()
                .font(crate::ui::style::text::num_font())
                .child(label),
        );
    }
    if has_footer {
        card = card.child(footer);
    }

    if open {
        if let Some(ix) = open_child {
            card = card.child(render_subagent_detail(
                run,
                ix,
                key,
                copied_sections,
                theme,
                dock_opener,
            ));
        }
    }

    card.into_any_element()
}

/// The step log's verb column width, before UI scaling: the compact 68px fits
/// every short verb; a log holding a longer one (`Web search`, `List
/// resources`) widens the whole column so no verb is truncated and the
/// arguments still align.
fn subagent_verb_column(labels: impl IntoIterator<Item = String>) -> f32 {
    const SHORT_VERB_CHARS: usize = 8;
    if labels
        .into_iter()
        .any(|label| label.chars().count() > SHORT_VERB_CHARS)
    {
        112.
    } else {
        68.
    }
}

/// The reason lines under a card's rows, in reading order: a run that never
/// started says why in the extension's own sentence; otherwise a failure is
/// the outcome, so it leads, and a guard's refusal is often why, so it
/// follows. Each is its own line with its own tone.
fn subagent_reason_lines(
    run: &crate::subagent::SubagentRun,
) -> Vec<(String, Option<String>, StripTone)> {
    use crate::subagent::{Phase, Status};
    let mut strips = Vec::new();
    if let Some(child) = run
        .children
        .iter()
        .find(|child| matches!(child.phase, Phase::Refused))
    {
        strips.push((
            child.error.clone().unwrap_or_default(),
            None,
            StripTone::Error,
        ));
        return strips;
    }
    if let Some(child) = run
        .children
        .iter()
        .find(|child| matches!(child.status, Status::Failed))
    {
        if let Some(error) = child.error.clone() {
            strips.push((error, child.stderr_tail.clone(), StripTone::Error));
        }
    }
    if let Some((child, call)) = run
        .children
        .iter()
        .find_map(|child| Some((child, child.blocked.last()?)))
    {
        // The guard's own sentence is the claim; which agent and which call
        // it refused is the evidence beneath it.
        let target = match &call.target {
            Some(target) if !target.is_empty() => format!("{} {target}", call.tool),
            _ => call.tool.clone(),
        };
        let mut evidence = format!("{} · {target}", child.label());
        let more = child.blocked.len().saturating_sub(1);
        if more > 0 {
            evidence.push_str(" · ");
            evidence.push_str(&tr!("transcript_view.subagent_more_blocked", count = more));
        }
        strips.push((call.reason.clone(), Some(evidence), StripTone::Warning));
    }
    strips
}

/// Which status a reason line reports; it decides the tone, not the shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StripTone {
    /// The run, or a child, did not finish.
    Error,
    /// A guard refused a call; the run may still have finished.
    Warning,
}

/// A washed reason line: refused before spawn or a failed child (`error`), or
/// a call a guard refused (`warning`). One sentence — then, when there is one,
/// the evidence in the mono face: the child's own stderr tail (the extension
/// already capped it at 2 KiB) or the agent and call that were refused, shown
/// verbatim rather than restated.
fn render_subagent_strip(
    message: &str,
    evidence: Option<&str>,
    kind: StripTone,
    round_bottom: bool,
    theme: Theme,
) -> impl IntoElement {
    let tone = match kind {
        StripTone::Error => theme.error,
        StripTone::Warning => theme.warning,
    };
    let sentence = div()
        .w_full()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .child(glyph(
            "icons/alert-circle.svg",
            IconSize::XSmall.px(&theme),
            tone,
        ))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .whitespace_normal()
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(16.))
                .text_color(tone)
                .child(SharedString::from(message.to_string())),
        );
    let mut strip = div()
        .debug_selector(move || match kind {
            StripTone::Error => "subagent-strip-error".to_string(),
            StripTone::Warning => "subagent-strip-warning".to_string(),
        })
        .w_full()
        .border_t_1()
        .border_color(theme.hairline())
        .bg(tone.opacity(0.07))
        .when(round_bottom, |strip| {
            strip.rounded_b(inspector_inner_radius(&theme))
        })
        .px(DynamicSpacing::Base08.px(&theme))
        .py(DynamicSpacing::Base04.px(&theme))
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base04.px(&theme))
        .flex_none()
        .child(sentence);
    if let Some(stderr) = evidence.map(str::trim).filter(|tail| !tail.is_empty()) {
        strip = strip.child(
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .font_family(theme::code_font_family())
                .debug_selector(|| "subagent-strip-stderr".to_string())
                .text_size(TextSize::XSmall.px(&theme))
                .line_height(theme.ui_px(15.))
                .text_color(theme.text_secondary)
                .child(SharedString::from(stderr.to_string())),
        );
    }
    strip
}

/// The capability tier a child ran under, in the words the Subagents page
/// uses for it. `all` reads as `runs commands` there too: it is the ceiling
/// above `edit`, the same sentence the delegation prompt gives the model.
fn subagent_capability_label(child: &crate::subagent::SubagentChild) -> Option<String> {
    match child.capability.as_deref()? {
        "read" => Some(tr!("subagents_ui.capability_read")),
        "edit" => Some(tr!("subagents_ui.capability_edit")),
        "exec" | "all" => Some(tr!("subagents_ui.capability_exec")),
        _ => None,
    }
}

/// The mark at the end of a child's step line: a refused call in `warning`,
/// a failed one in `error`; anything else has none.
fn subagent_step_mark(
    status: crate::subagent::StepStatus,
    theme: Theme,
) -> Option<(&'static str, Hsla)> {
    use crate::subagent::StepStatus;
    match status {
        StepStatus::Blocked => Some(("icons/alert-circle.svg", theme.warning)),
        StepStatus::Error => Some(("icons/circle-x.svg", theme.error)),
        StepStatus::Ok | StepStatus::Running | StepStatus::Unknown => None,
    }
}

/// Which child's log a card shows. An explicit selection wins; a run with a
/// single child has no choice to make; several children and no selection is an
/// empty body, so the rows stay the whole claim (§9.3).
fn subagent_open_child(selected: Option<usize>, children: usize) -> Option<usize> {
    if children == 0 {
        return None;
    }
    match selected {
        Some(ix) if ix < children => Some(ix),
        Some(_) => None,
        None if children == 1 => Some(0),
        None => None,
    }
}

/// How much of a child's task its log repeats. The full task is in the tool's
/// arguments; the log only has to remind the reader what was asked.
const SUBAGENT_TASK_PREVIEW_CHARS: usize = 280;

/// The expanded body for one child, top to bottom: what it was asked, what
/// it ran under, what it did, and what it returned (§9.3). Every line is a fact
/// from the payload; a fact the payload lacks is left out rather than guessed.
/// A delegated child as the right pane's body: who it is and how it is doing
/// up top, anything that went wrong next, then what it was asked, what it ran
/// under, what it did and what it returned — each in its own inset well.
///
/// Every line is a fact from the `subagent/1` payload; a fact the payload
/// lacks is left out, never guessed. The wells use the page's own fill, so
/// over a wallpaper or the Desktop background they sit on the dock's frosted
/// glass instead of punching opaque holes in it.
pub(crate) fn render_subagent_panel(
    run: &crate::subagent::SubagentRun,
    child_ix: usize,
    key: (usize, usize),
    copied_sections: CopiedSections,
    theme: Theme,
) -> AnyElement {
    use crate::subagent::{Phase, Status};
    let Some(child) = run.children.get(child_ix) else {
        return div().into_any_element();
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let gap = DynamicSpacing::Base16.px(&theme);
    let well = |child_el: AnyElement| {
        div()
            .w_full()
            .min_w_0()
            .rounded(panel::RADIUS.px(&theme))
            .border_1()
            .border_color(theme.hairline())
            .bg(theme.page_fill(theme.surface_secondary))
            .px(DynamicSpacing::Base12.px(&theme))
            .py(DynamicSpacing::Base08.px(&theme))
            .child(child_el)
    };
    let section = |label: String, content: AnyElement| {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base06.px(&theme))
            .child(subagent_section_label(label, theme))
            .child(content)
    };
    let tag = |label: String| {
        Badge::new(
            label,
            theme.text_secondary,
            BadgeFill::Framed {
                face: theme.page_fill(theme.surface_secondary),
                edge: theme.hairline(),
            },
        )
        .render(&theme)
    };

    // ── Header: the state mark, the name, the state in words. ──
    let live = child.is_live() && !matches!(child.phase, Phase::Queued);
    let (mark, tone): (AnyElement, Hsla) = match child.status {
        Status::Running if live => (
            crate::ui::prelude::spinner(
                ElementId::NamedInteger(
                    "subagent-panel-spin".into(),
                    ((key.0 as u64) << 16 | key.1 as u64) << 8 | child_ix as u64,
                ),
                IconSize::Medium.px(&theme),
                theme.accent_text,
                theme,
            ),
            theme.accent_text,
        ),
        Status::Running => (
            glyph("icons/task.svg", IconSize::Medium.px(&theme), theme.text_muted)
                .into_any_element(),
            theme.text_secondary,
        ),
        Status::Done => (
            glyph("icons/check.svg", IconSize::Medium.px(&theme), theme.success)
                .into_any_element(),
            theme.success,
        ),
        Status::Failed => (
            glyph("icons/stop.svg", IconSize::Medium.px(&theme), theme.error).into_any_element(),
            theme.error,
        ),
        Status::Aborted => (
            glyph("icons/circle-x.svg", IconSize::Medium.px(&theme), theme.text_muted)
                .into_any_element(),
            theme.text_muted,
        ),
    };
    let mut facts: Vec<String> = Vec::new();
    if let Some(elapsed) =
        crate::subagent::format_elapsed(child.started_at, child.ended_at, now_ms)
    {
        facts.push(elapsed);
    }
    if child.tools > 0 {
        facts.push(if child.tools == 1 {
            tr!("transcript_view.subagent_tools_one", count = child.tools)
        } else {
            tr!("transcript_view.subagent_tools_other", count = child.tools)
        });
    }
    let usage = &child.usage;
    if usage.input > 0 || usage.output > 0 {
        facts.push(format!(
            "↑{} ↓{}",
            crate::context_meter::format_tokens(usage.input),
            crate::context_meter::format_tokens(usage.output)
        ));
    }
    if let Some(cost) = usage.cost.filter(|cost| *cost > 0.0) {
        facts.push(crate::context_meter::format_cost(cost));
    }
    // The fact lines start under the name, not under the mark.
    let indent = IconSize::Medium.px(&theme) + DynamicSpacing::Base08.px(&theme);
    let mut header = div()
        .debug_selector(|| "subagent-panel-header".to_string())
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base04.px(&theme))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(div().flex_none().child(mark))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(TextSize::Large.px(&theme))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(SharedString::from(child.label().to_string())),
                )
                .child(
                    div().flex_none().child(
                        Badge::new(
                            subagent_status_label(child),
                            tone,
                            BadgeFill::Outline(tone),
                        )
                        .render(&theme),
                    ),
                ),
        );
    if !facts.is_empty() {
        // One cell per fact, wrapping onto a second line in a narrow pane
        // rather than clipping: the child's own cost is said nowhere else, so
        // it must never fall off the edge. (`truncate()` is not an option
        // here; see the step output lines.)
        header = header.child(
            div()
                .debug_selector(|| "subagent-panel-facts".to_string())
                .w_full()
                .min_w_0()
                .pl(indent)
                .flex()
                .flex_wrap()
                .gap_x(DynamicSpacing::Base12.px(&theme))
                .gap_y(DynamicSpacing::Base02.px(&theme))
                .text_size(TextSize::Small.px(&theme))
                .font(crate::ui::style::text::num_font())
                .text_color(theme.text_muted)
                .children(facts.into_iter().map(|fact| {
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .child(SharedString::from(fact))
                })),
        );
    }
    // What it is doing this moment, while it is doing it.
    if live {
        if let Some(current) = child.current.as_deref().filter(|now| !now.trim().is_empty()) {
            header = header.child(
                div()
                    .debug_selector(|| "subagent-panel-now".to_string())
                    .pl(indent)
                    .flex()
                    .items_start()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            // On the first line's centre, now that it wraps.
                            .mt(theme.ui_px(5.5))
                            .size(px(6.))
                            .rounded_full()
                            .bg(theme.accent_text),
                    )
                    .child(
                        // Wraps rather than clipping at the pane's edge, so a
                        // long command reads in full; capped so one runaway
                        // line cannot push the log below the fold.
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .font_family(theme::code_font_family())
                            .text_size(theme.code_px(12.))
                            .line_height(theme.ui_px(17.))
                            .text_color(theme.text_secondary)
                            .child(SharedString::from(cap_chars(current, SUBAGENT_NOW_CHARS))),
                    ),
            );
        }
    }

    let mut panel_body = div()
        .debug_selector(|| "subagent-panel".to_string())
        .w_full()
        .min_w_0()
        .p(gap)
        .flex()
        .flex_col()
        .gap(gap)
        .child(header);

    // ── What went wrong, said before anything else. ──
    if let Some(error) = child.error.as_deref().filter(|error| !error.trim().is_empty()) {
        let mut banner = Banner::new(BannerTone::Error)
            .id(format!("subagent-panel-error-{}-{}-{child_ix}", key.0, key.1))
            .title(error.to_string());
        if let Some(stderr) = child.stderr_tail.as_deref().filter(|tail| !tail.trim().is_empty()) {
            banner = banner.line(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .font_family(theme::code_font_family())
                    .text_size(theme.code_px(11.))
                    .text_color(theme.text_secondary)
                    .child(SharedString::from(cap_chars(stderr, DETAIL_TEXT_CAP))),
            );
        }
        panel_body = panel_body.child(banner.render(&theme));
    }
    if let Some(call) = child.blocked.last() {
        let target = match &call.target {
            Some(target) if !target.is_empty() => format!("{} {target}", call.tool),
            _ => call.tool.clone(),
        };
        let more = child.blocked.len().saturating_sub(1);
        let mut banner = Banner::new(BannerTone::Warning)
            .id(format!("subagent-panel-blocked-{}-{}-{child_ix}", key.0, key.1))
            .title(call.reason.clone())
            .detail(target);
        if more > 0 {
            banner = banner.hint(tr!("transcript_view.subagent_more_blocked", count = more));
        }
        panel_body = panel_body.child(banner.render(&theme));
    }

    // ── What it was asked. ──
    let task = child.task.trim();
    if !task.is_empty() {
        panel_body = panel_body.child(section(
            tr!("right_dock.task"),
            well(
                div()
                    .debug_selector(|| "subagent-panel-task".to_string())
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(TextSize::Default.px(&theme))
                    .line_height(theme.ui_px(20.))
                    .text_color(theme.text_primary)
                    .child(SharedString::from(cap_chars(task, DETAIL_TEXT_CAP)))
                    .into_any_element(),
            )
            .into_any_element(),
        ));
    }

    // ── What it ran under. ──
    let setup: Vec<String> = [
        subagent_capability_label(child),
        child.workflow_mode.clone(),
        child.model_label(),
        child
            .thinking
            .as_deref()
            .map(|level| tr!("transcript_view.subagent_thinking_level", level = level)),
    ]
    .into_iter()
    .flatten()
    .filter(|fact| !fact.trim().is_empty())
    .collect();
    if !setup.is_empty() {
        panel_body = panel_body.child(section(
            tr!("right_dock.setup"),
            div()
                .debug_selector(|| "subagent-panel-setup".to_string())
                .flex()
                .flex_wrap()
                .gap(DynamicSpacing::Base04.px(&theme))
                .children(setup.into_iter().map(tag))
                .into_any_element(),
        ));
    }

    // ── Which tools, how often. ──
    if !child.tool_counts.is_empty() {
        panel_body = panel_body.child(section(
            tr!("right_dock.tools"),
            div()
                .debug_selector(|| "subagent-panel-tools".to_string())
                .flex()
                .flex_wrap()
                .gap(DynamicSpacing::Base04.px(&theme))
                .children(
                    child
                        .tool_counts
                        .iter()
                        .map(|(tool, count)| tag(format!("{tool} {count}"))),
                )
                .into_any_element(),
        ));
    }

    // ── What it is thinking (live while it thinks). ──
    if let Some(reasoning) = child.reasoning.as_deref() {
        let thinking_now = live && matches!(child.phase, Phase::Thinking);
        let label = div()
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base06.px(&theme))
            .child(subagent_section_label(tr!("transcript.thinking"), theme))
            .when(thinking_now, |label| {
                label.child(
                    Badge::new(
                        tr!("right_dock.live"),
                        theme.accent_text,
                        BadgeFill::Outline(theme.accent_text),
                    )
                    .render(&theme),
                )
            });
        panel_body = panel_body.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(DynamicSpacing::Base06.px(&theme))
                .child(label)
                .child(well(
                    div()
                        .debug_selector(|| "subagent-panel-thinking".to_string())
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(TextSize::Small.px(&theme))
                        .line_height(theme.ui_px(18.))
                        .text_color(theme.text_secondary)
                        .child(SharedString::from(subagent_reasoning_tail(
                            reasoning,
                            SUBAGENT_REASONING_CHARS,
                        )))
                        .into_any_element(),
                )),
        );
    }

    // ── What it did, then what it returned. ──
    if let Some(steps) = subagent_steps_section(child, theme, true) {
        panel_body = panel_body.child(well(steps.into_any_element()));
    }
    if let Some(report) = subagent_report_section(child, child_ix, key, copied_sections, theme) {
        panel_body = panel_body.child(well(report.into_any_element()));
    } else if !child.is_live() && !matches!(child.phase, Phase::Refused) {
        panel_body = panel_body.child(subagent_quiet_line(
            tr!("transcript_view.subagent_no_closing_message"),
            theme,
        ));
    }
    panel_body.into_any_element()
}

/// A small muted section heading inside a child's log.
fn subagent_section_label(label: String, theme: Theme) -> gpui::Div {
    div()
        .flex_none()
        .text_size(TextSize::XSmall.px(&theme))
        .line_height(theme.ui_px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_muted)
        .child(label)
}

/// One muted, truncating fact line inside a child's log.
fn subagent_quiet_line(text: String, theme: Theme) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .truncate()
        .text_size(TextSize::XSmall.px(&theme))
        .line_height(theme.ui_px(15.))
        .text_color(theme.text_muted)
        .child(SharedString::from(text))
}

fn render_subagent_detail(
    run: &crate::subagent::SubagentRun,
    child_ix: usize,
    key: (usize, usize),
    copied_sections: CopiedSections,
    theme: Theme,
    dock_opener: Option<DockOpener>,
) -> impl IntoElement {
    let mut body = div()
        .w_full()
        .min_w_0()
        .border_t_1()
        .border_color(theme.hairline())
        .rounded_b(inspector_inner_radius(&theme))
        .px(DynamicSpacing::Base08.px(&theme))
        .py(DynamicSpacing::Base08.px(&theme))
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base08.px(&theme));
    let Some(child) = run.children.get(child_ix) else {
        return body;
    };
    // On the card, the log can move to the right pane: roomier to read
    // while the conversation keeps going on the left.
    if let Some(opener) = dock_opener {
        let tab = crate::right_dock::SubagentTab {
            message_ix: key.0,
            tool_ix: key.1,
            child_ix,
        };
        body = body.child(
            div().w_full().flex().justify_end().child(
                Button::keyed(
                    ElementId::NamedInteger(
                        "subagent-open-in-pane".into(),
                        ((key.0 as u64) << 32) | ((key.1 as u64) << 16) | child_ix as u64,
                    ),
                    ButtonVariant::Ghost,
                )
                .size(ButtonSize::Compact)
                .icon("icons/sidebar-toggle-right.svg")
                .label(tr!("transcript_view.subagent_open_in_pane"))
                .on_click(&theme, move |_, window, cx| opener(tab, window, cx))
                .debug_selector(move || format!("subagent-open-in-pane-{}", child_ix)),
            ),
        );
    }
    let quiet_line = |text: String| {
        div()
            .w_full()
            .min_w_0()
            .truncate()
            .text_size(TextSize::XSmall.px(&theme))
            .line_height(theme.ui_px(15.))
            .text_color(theme.text_muted)
            .child(SharedString::from(text))
    };

    // What it was asked, and what it ran under.
    let task = child.task.trim();
    let mut about = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base02.px(&theme));
    if !task.is_empty() {
        about = about.child(
            div()
                .debug_selector(|| "subagent-detail-task".to_string())
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(17.))
                .text_color(theme.text_secondary)
                .child(SharedString::from(cap_chars(
                    task,
                    SUBAGENT_TASK_PREVIEW_CHARS,
                ))),
        );
    }
    let ran_under: Vec<String> = [
        subagent_capability_label(child),
        child.model_label(),
        child
            .thinking
            .as_deref()
            .map(|level| tr!("transcript_view.subagent_thinking_level", level = level)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !ran_under.is_empty() {
        about = about.child(quiet_line(ran_under.join(" · ")));
    }
    // Which tools, how often: the shape of the work at a glance, most used
    // first (the extension already sorted and capped it).
    if !child.tool_counts.is_empty() {
        let tally = child
            .tool_counts
            .iter()
            .map(|(tool, count)| format!("{tool} ×{count}"))
            .collect::<Vec<_>>()
            .join(" · ");
        about = about.child(
            quiet_line(tally)
                .font(crate::ui::style::text::num_font())
                .debug_selector(|| "subagent-detail-tally".to_string()),
        );
    }
    if !task.is_empty() || !ran_under.is_empty() || !child.tool_counts.is_empty() {
        body = body.child(about);
    }

    // What it did: the parent's own activity language, so a child reads the
    // way the parent reads — glyph, verb, argument, and a mark when a call
    // did not go through.
    if let Some(steps) = subagent_steps_section(child, theme, false) {
        body = body.child(steps);
    }

    // What it returned.
    if let Some(section_el) =
        subagent_report_section(child, child_ix, key, copied_sections.clone(), theme)
    {
        body = body.child(section_el);
    } else if !child.is_live() && !matches!(child.phase, crate::subagent::Phase::Refused) {
        body = body.child(quiet_line(tr!(
            "transcript_view.subagent_no_closing_message"
        )));
    }
    body
}

/// A child's step log: the label, an "+N earlier" note when the log was
/// trimmed, and one row per step in the parent's activity language. Shared by
/// the card's log and the right pane, so the two never read differently.
fn subagent_steps_section(
    child: &crate::subagent::SubagentChild,
    theme: Theme,
    with_output: bool,
) -> Option<gpui::Div> {
    if child.steps.is_empty() {
        return None;
    }
    let section_label = |label: String| subagent_section_label(label, theme);
    let quiet_line = |text: String| subagent_quiet_line(text, theme);
        let mut steps = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base04.px(&theme))
            .child(section_label(tr!("transcript_view.subagent_steps")));
        // The log keeps the latest steps, so the ones it dropped came first.
        if child.steps_total > child.steps.len() as u64 {
            steps = steps.child(quiet_line(tr!(
                "transcript_view.subagent_earlier",
                count = child.steps_total - child.steps.len() as u64
            )));
        }
        // One verb column per log, so the arguments line up; it widens for
        // the whole log when a verb would not fit (`List resources`), rather
        // than cutting that one verb short.
        let verb_w = theme.ui_px(subagent_verb_column(
            child
                .steps
                .iter()
                .map(|step| activity_action_label(&step.name)),
        ));
        for step in &child.steps {
            let mut line = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base06.px(&theme))
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(16.))
                .child(glyph(
                    activity_icon(&step.name),
                    IconSize::XSmall.px(&theme),
                    theme.text_muted,
                ))
                .child(
                    div()
                        .flex_none()
                        .w(verb_w)
                        .truncate()
                        .text_color(theme.text_muted)
                        .child(SharedString::from(activity_action_label(&step.name))),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font_family(theme::code_font_family())
                        .text_size(theme.code_px(12.))
                        .text_color(theme.text_secondary)
                        .child(SharedString::from(step.preview.clone())),
                );
            // Only an outcome worth a look gets a mark; a call that went fine
            // stays quiet, so the marks are what the eye finds. The shape
            // differs as well as the tone, so colour is not the only signal.
            if let Some((icon, tone)) = subagent_step_mark(step.status, theme) {
                line = line.child(glyph(icon, IconSize::XSmall.px(&theme), tone));
            }
            steps = steps.child(line);
            // In the right pane, what the call returned sits under its row,
            // lined up with the arguments: a few lines, enough to see what it
            // found without turning the log into a terminal.
            if let Some(output) = step.output.as_deref().filter(|_| with_output) {
                let gap = DynamicSpacing::Base06.px(&theme);
                steps = steps.child(
                    div()
                        .debug_selector(|| "subagent-step-output".to_string())
                        .w_full()
                        .min_w_0()
                        .pl(IconSize::XSmall.px(&theme) + gap + verb_w + gap)
                        .flex()
                        .flex_col()
                        .font_family(theme::code_font_family())
                        .text_size(theme.code_px(11.))
                        .line_height(theme.ui_px(15.))
                        .text_color(theme.text_muted)
                        .children(
                            subagent_output_lines(output)
                                .into_iter()
                                .map(|line| {
                                    // Clipped at the pane's edge, never
                                    // `truncate()`d: GPUI 0.2.2 bakes the
                                    // ellipsis into a nowrap line on its first
                                    // measure and its cache ignores the width,
                                    // so inside the pane's scroller (measured
                                    // at min-content first) every line painted
                                    // as a lone "…".
                                    div()
                                        .debug_selector(|| "subagent-step-output-line".to_string())
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(SharedString::from(line))
                                }),
                        ),
                );
            }
        }
    Some(steps)
}

/// How much of a child's reasoning the right pane shows: the newest part,
/// enough to follow a live think without a wall of text.
const SUBAGENT_REASONING_CHARS: usize = 1200;
/// The longest "what it is doing now" line the side pane shows in full.
const SUBAGENT_NOW_CHARS: usize = 240;

/// How many lines of a step's output the right pane shows under its row.
const SUBAGENT_OUTPUT_LINES: usize = 6;

/// A step's output as display lines: the first [`SUBAGENT_OUTPUT_LINES`]
/// non-blank lines, with a final `…` line when there is more.
fn subagent_output_lines(output: &str) -> Vec<String> {
    let mut lines: Vec<String> = output
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect();
    if lines.len() > SUBAGENT_OUTPUT_LINES {
        lines.truncate(SUBAGENT_OUTPUT_LINES);
        lines.push("…".to_string());
    }
    lines
}

/// The newest part of a child's reasoning the right pane shows: at most
/// `max` characters, cut at a line or word boundary so it never opens
/// mid-word, with a leading `…` when anything was dropped.
fn subagent_reasoning_tail(text: &str, max: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let start = text
        .char_indices()
        .nth(count - max)
        .map(|(ix, _)| ix)
        .unwrap_or(0);
    let cut = &text[start..];
    let cut = match cut.find(['\n', ' ']) {
        Some(ix) => cut[ix..].trim_start(),
        None => cut,
    };
    format!("…{cut}")
}

/// A child's report with its Copy control and, when the parent only got a
/// prefix, the note that says so. Shared by the card's log and the right pane.
fn subagent_report_section(
    child: &crate::subagent::SubagentChild,
    child_ix: usize,
    key: (usize, usize),
    copied_sections: CopiedSections,
    theme: Theme,
) -> Option<gpui::Div> {
    let report = child.report.as_deref()?;
    let section_label = |label: String| subagent_section_label(label, theme);
    let quiet_line = |text: String| subagent_quiet_line(text, theme);
        let section = SUBAGENT_REPORT_COPY_SECTION.saturating_add(child_ix.min(200) as u8);
        let copy_key = (key.0, key.1, section);
        let copied = copied_sections
            .borrow()
            .get(&copy_key)
            .is_some_and(|at| at.elapsed() < COPY_FEEDBACK);
        let full = report.to_string();
        // Bespoke: the copied acknowledgement owns this button's hover (the
        // success tint holds through it), which `IconButton` does not model.
        let copy = icon_button_frame(
            div().id(ElementId::NamedInteger(
                "copy-subagent-report".into(),
                ((key.0 as u64) << 16 | key.1 as u64) << 8 | section as u64,
            )),
            &theme,
            ButtonSize::Compact,
        )
        .debug_selector(|| "subagent-copy-report".to_string())
        .tip(if copied {
            tr!("common.copied")
        } else {
            tr!("transcript_view.subagent_copy_report")
        })
        .cursor_pointer()
        .when(copied, |button| button.bg(theme.success.opacity(0.10)))
        .child(glyph(
            if copied {
                "icons/check.svg"
            } else {
                "icons/copy.svg"
            },
            ButtonSize::Compact.icon_size().px(&theme),
            if copied {
                theme.success
            } else {
                theme.text_muted
            },
        ))
        .on_click(move |_, _, cx| {
            // The whole report the card holds, not the display-capped copy.
            cx.write_to_clipboard(ClipboardItem::new_string(full.clone()));
            copied_sections
                .borrow_mut()
                .insert(copy_key, Instant::now());
            cx.stop_propagation();
            cx.refresh_windows();
        });
        // The same hover and acknowledgement as a detail section's copy: the
        // wash fades in under the pointer, and once copied the success tint
        // holds through the hover instead of fighting it.
        let copied_wash = theme.success.opacity(0.10);
        let copy = crate::motion::hover(
            press(copy),
            format!("copy-subagent-report-{}-{}-{section}", key.0, key.1),
            &theme,
            if copied {
                Hover::fill(copied_wash, copied_wash)
            } else {
                Hover::wash_in(theme.overlay_strong)
            },
        );
        let mut section_el = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base04.px(&theme))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(section_label(tr!("transcript_view.subagent_report")))
                    .child(copy),
            )
            .child(div().w_full().min_w_0().child(render_markdown_document(
                &cap_chars(report, DETAIL_TEXT_CAP),
                theme,
            )));
        // The card keeps the whole report; the parent model got a prefix.
        // Saying so is what keeps "the agent ignored half of it" explainable.
        if report.len() > SUBAGENT_PARENT_REPORT_BYTES {
            section_el = section_el.child(
                quiet_line(tr!(
                    "transcript_view.subagent_parent_got_prefix",
                    size = format_kib(SUBAGENT_PARENT_REPORT_BYTES),
                    total = format_kib(report.len())
                ))
                .debug_selector(|| "subagent-report-capped".to_string()),
            );
        }
    Some(section_el)
}

/// `4 KiB`, rounded up so a report a byte over the cap never reads as equal.
fn format_kib(bytes: usize) -> String {
    format!("{} KiB", bytes.div_ceil(1024))
}

#[allow(clippy::too_many_arguments)]
fn render_activity_card(
    tool: &ToolCall,
    pulse: bool,
    theme: Theme,
    nerd: Option<&SharedString>,
    key: (usize, usize),
    tool_open: bool,
    expanded_tools: ExpandedTools,
    open_child_logs: OpenChildLogs,
    copied_sections: CopiedSections,
    hovered_sections: HoveredSections,
    expanded_sections: ExpandedSections,
    scroller: MessageScrollerState,
    image_opener: Option<ImageOpener>,
    dock_opener: Option<DockOpener>,
    workspace: Option<&Path>,
) -> AnyElement {
    // A structured questionnaire gets its own card — the raw arguments JSON
    // and the generic "Command/Arguments" detail would bury the question.
    if crate::ask::is_ask_tool(&tool.name)
        && !crate::ask::questions_from_args(tool.args.as_ref()).is_empty()
    {
        return render_ask_card(tool, theme, key);
    }
    // A delegation gets its own card: the agent, its current step and the run's
    // cost are the claims a "Task" row cannot make (§9).
    if let Some(run) = crate::subagent::SubagentRun::from_tool(tool) {
        return render_subagent_card(
            &run,
            pulse,
            theme,
            key,
            tool_open,
            expanded_tools.clone(),
            open_child_logs.clone(),
            copied_sections.clone(),
            scroller.clone(),
            dock_opener,
        );
    }
    let mcp = mcp_tool_parts(&tool.name);
    let action = match mcp {
        Some((server, _)) => tr!("mcp.card_action", server = server),
        None => activity_action_label(&tool.name),
    };
    let detail = match mcp {
        Some((_, tool_name)) => tool_name.to_string(),
        // A command drops a `cd <workspace> &&` / `export …` prelude in the
        // header so rows differ by what they ran; the detail keeps it all.
        None if tool_command(tool).is_some() => {
            command_preview(&activity_preview(tool), workspace)
        }
        // A path inside the workspace reads from its root, as a command's
        // `cd <workspace>` prelude is dropped: the home prefix is the same on
        // every row and pushed the file name into the ellipsis.
        None => workspace_relative_path(&activity_preview(tool), workspace),
    };
    let icon = activity_icon(&tool.name);
    // The glyph tone: state color while the call runs or once it failed;
    // settled work is monochrome ink. The glyph shape names the kind, so a
    // per-kind hue was decoration that spent the accent budget and turned a
    // long transcript into a field of tinted badges.
    let tone = if tool.failed {
        theme.error
    } else if pulse {
        theme.accent_text
    } else {
        theme.text_muted
    };
    let is_command = tool_command(tool).is_some();
    let has_diff = tool.added > 0 || tool.removed > 0;
    let added = tool.added;
    let removed = tool.removed;
    // Expandable activity rows: full arguments and, when captured
    // live, the tool result.
    let has_detail =
        tool.args.as_ref().is_some_and(|args| !args.is_null()) || tool.output.is_some();
    // An edit/write tool carries its own change; the header copy button and
    // the expanded body both read from it.
    let diff = edit_diff(tool);
    // File-content tools get their file's devicon in the header; the
    // devicons palette follows the theme.
    let file_path = file_preview_path(tool);
    let dark = theme.mode == ThemeMode::Dark;
    // A partial read names its slice beside the path ("lines 900–1029 of
    // 1412") — the only facts its arguments add — so the open detail can be
    // the code alone.
    let read_range = read_listing(tool)
        .filter(|listing| listing.is_partial())
        .map(|listing| read_range_label(&listing));

    // gpui 0.2.2's `overflow_hidden` clips a rectangle, not the border radius
    // (`Style::overflow_mask` builds the `ContentMask` from `bounds` alone), so
    // a child background reaching the card's edge paints square corners over
    // the rounded border. The first and last children carry the card's own
    // radius instead.
    let detail_shown = tool_open && has_detail;
    // An open command card reads its full command in the detail, so the
    // header leaves its truncated preview out.
    let command_in_detail = is_command && detail_shown;
    let header_is_only_child = !detail_shown && !tool.failed;
    let toggle: ActivityToggleFn = Rc::new({
        let scroller = scroller.clone();
        move |cx| {
            let mut open = expanded_tools.borrow_mut();
            if !open.remove(&key) {
                open.insert(key);
            }
            drop(open);
            scroller.remeasure_toggle(key.0);
            cx.refresh_windows();
        }
    });
    // A settled call is a flat row on the group's rail; it becomes an
    // inspector card only when it has something to hold — its open detail or
    // its error strip. One container per row was the noise.
    let carded = !header_is_only_child;
    let mut card = div()
        .id(ElementId::NamedInteger(
            "activity-card".into(),
            (key.0 as u64) << 16 | key.1 as u64,
        ))
        .debug_selector(move || format!("tool-card-{}-{}", key.0, key.1))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .map(|card| {
            if carded {
                card.inspector_card(&theme, frosted_transcript_fill(theme))
            } else {
                flat_activity_row(card, &theme)
            }
        })
        .inspector_lift(&theme, detail_shown)
        .child(activity_keys(
            div()
                .id(ElementId::NamedInteger(
                    "activity-header".into(),
                    (key.0 as u64) << 16 | key.1 as u64,
                ))
                .debug_selector(move || format!("tool-header-{}-{}", key.0, key.1))
                .when(has_detail, |header| {
                    let toggle = toggle.clone();
                    header.on_click(move |_, _, cx| toggle(cx))
                })
                .h(activity_row_height(&theme))
                .px(DynamicSpacing::Base08.px(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .text_size(TextSize::Default.px(&theme))
                .line_height(BufferLineHeight::Standard.relative())
                .rounded_t(inspector_inner_radius(&theme))
                .when(header_is_only_child, |row| {
                    row.rounded_b(inspector_inner_radius(&theme))
                })
                .when(has_detail, |row| row.cursor_pointer())
                .hover_on_glass(&theme)
                .child(activity_glyph(icon, tone, &theme))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_secondary)
                        .child(action),
                )
                // Open, a command card shows the full command as the first
                // line of its detail; repeating a truncated copy in the
                // header only doubled it. The spacer keeps the chevron put.
                .when(command_in_detail, |row| row.child(div().flex_1().min_w_0()))
                .when(!detail.is_empty() && !command_in_detail, |row| {
                    if is_command {
                        // Terminal preview: a muted prompt sigil then the
                        // command in the code face, in one settled ink. A
                        // folded row is an index line; syntax color belongs
                        // to the open detail, where the command is read —
                        // across a long turn it outshouted the answer.
                        row.child(
                            div()
                                .debug_selector(move || {
                                    format!("tool-command-preview-{}-{}", key.0, key.1)
                                })
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .gap(DynamicSpacing::Base06.px(&theme))
                                .font_family(theme::code_font_family())
                                .text_size(theme.code_px(12.))
                                .child(div().flex_none().text_color(theme.text_muted).child("$"))
                                .child(
                                    // `truncate` ellipsizes at the painted
                                    // width; gpui shapes styled runs through
                                    // the same `truncate_line`.
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.text_secondary)
                                        .child(detail),
                                ),
                        )
                    } else if let Some(url) = tool_url(tool) {
                        // A fetch tool's preview is the URL itself: a link
                        // that opens the browser without toggling the card
                        // (the row's own click expands the detail).
                        row.child(
                            crate::ui::button::LinkButton::new(
                                ElementId::NamedInteger(
                                    "tool-link".into(),
                                    (key.0 as u64) << 16 | key.1 as u64,
                                ),
                                display_url(&url).to_string(),
                            )
                            .external()
                            .underline()
                            .grow()
                            .on_click(&theme, move |_, _, cx| {
                                cx.open_url(&url);
                                cx.stop_propagation();
                            }),
                        )
                    } else {
                        let mut preview = div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(DynamicSpacing::Base06.px(&theme));
                        if let Some(path) = file_path {
                            preview = preview.child(file_glyph(
                                path,
                                dark,
                                nerd,
                                IconSize::Small.px(&theme),
                                file_badge(path, theme),
                            ));
                        }
                        row.child(
                            preview
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.text_secondary)
                                        .child(detail),
                                )
                                .when_some(read_range.clone(), |preview, range| {
                                    // The path truncates first; the range is
                                    // short and always whole.
                                    preview.child(
                                        div()
                                            .flex_none()
                                            .font(crate::ui::style::text::num_font())
                                            .text_color(theme.text_muted)
                                            .child(range),
                                    )
                                }),
                        )
                    }
                })
                .when_some(truncation_chip(&tool.facts, theme), |row, chip| {
                    row.child(chip)
                })
                .when(has_diff, |row| {
                    row.child(render_line_delta(added, removed, theme, 12.5))
                })
                // Optional controls sit left of the status mark and the
                // caret, so ✓ and › hold one column down the whole turn.
                .when_some(diff.clone(), |row, rows| {
                    let copied = copied_sections
                        .borrow()
                        .get(&(key.0, key.1, EDIT_DIFF_COPY_SECTION))
                        .is_some_and(|at| at.elapsed() < COPY_FEEDBACK);
                    let patch = edit_patch_text(&rows);
                    let copied_sections = copied_sections.clone();
                    row.child(
                        IconButton::glyph(
                            ElementId::NamedInteger(
                                "copy-edit-diff".into(),
                                (key.0 as u64) << 16 | key.1 as u64,
                            ),
                            glyph(
                                if copied {
                                    "icons/check.svg"
                                } else {
                                    "icons/copy.svg"
                                },
                                ButtonSize::Compact.icon_size().px(&theme),
                                if copied {
                                    theme.success
                                } else {
                                    theme.text_muted
                                },
                            ),
                        )
                        .size(ButtonSize::Compact)
                        .variant(IconButtonVariant::Glass)
                        .tip(tr!("transcript.copy_diff"))
                        .on_click(&theme, move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(patch.clone()));
                            copied_sections
                                .borrow_mut()
                                .insert((key.0, key.1, EDIT_DIFF_COPY_SECTION), Instant::now());
                            cx.stop_propagation();
                            cx.refresh_windows();
                        }),
                    )
                })
                .when(pulse, |row| {
                    row.child(crate::ui::prelude::spinner(
                        ElementId::NamedInteger(
                            "activity-spin".into(),
                            (key.0 as u64) << 16 | key.1 as u64,
                        ),
                        IconSize::XSmall.px(&theme),
                        theme.accent_text,
                        theme,
                    ))
                })
                // Only the exception is marked: a running spinner or a failure.
                // A check on every settled call said nothing ten times a turn.
                .when(tool.failed, |row| {
                    row.child(glyph(
                        "icons/stop.svg",
                        IconSize::XSmall.px(&theme),
                        theme.error,
                    ))
                })
                // Always drawn, so the row height is stable either way; with no
                // detail it is simply invisible.
                .child(disclosure_chevron(
                    format!("activity-card-caret-{}-{}", key.0, key.1),
                    has_detail && tool_open,
                    IconSize::XSmall.px(&theme),
                    if has_detail {
                        theme.text_muted
                    } else {
                        theme.text_muted.opacity(0.)
                    },
                    &theme,
                )),
            has_detail.then(|| {
                (
                    SharedString::from(format!("tool-toggle-focus-{}-{}", key.0, key.1)),
                    toggle.clone(),
                )
            }),
        ));
    // A failed run carries its first error line right on the card — the
    // fact a user scanning the turn needs, without opening the detail.
    if tool.failed {
        card = card.child(render_tool_error_strip(tool, !detail_shown, theme));
    }
    if tool_open && has_detail {
        card = card.child(render_tool_detail(
            tool,
            key,
            copied_sections,
            hovered_sections,
            expanded_sections,
            scroller.clone(),
            theme,
            image_opener,
        ));
    }
    card.into_any_element()
}

/// The header label for a capped result: "truncated" alone, or
/// "truncated · 1,172/1,303" when pi reported the line budget. `None` for an
/// uncapped tool.
fn truncation_label(facts: &ToolFacts) -> Option<String> {
    if !facts.truncated {
        return None;
    }
    Some(match (facts.output_lines, facts.total_lines) {
        (Some(shown), Some(total)) if total > shown => {
            format!("{} · {shown}/{total}", tr!("transcript.truncated"))
        }
        _ => tr!("transcript.truncated"),
    })
}

/// A compact header chip for a tool whose result pi capped. Warn-colored —
/// the agent saw only part of the data — so the reader learns it without
/// expanding the output.
fn truncation_chip(facts: &ToolFacts, theme: Theme) -> Option<AnyElement> {
    let label = truncation_label(facts)?;
    Some(
        Pill::new(label, theme.warning)
            .leading(glyph(
                "icons/tools/truncated.svg",
                IconSize::XSmall.px(&theme),
                theme.warning,
            ))
            .render(&theme)
            .flex_none()
            .into_any_element(),
    )
}

/// First human-readable error line from a failed tool's captured output.
fn first_error_line(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| cap_chars(line, 200)),
        Value::Array(items) => items.iter().find_map(first_error_line),
        Value::Object(map) => map.values().find_map(first_error_line),
        _ => None,
    }
}

/// One-line error strip on a failed tool card: red-washed, drawn stop
/// glyph, and the actual error text (never invented — the fallback says
/// when nothing was captured).
fn render_tool_error_strip(tool: &ToolCall, round_bottom: bool, theme: Theme) -> impl IntoElement {
    let snippet = tool
        .output
        .as_ref()
        .and_then(first_error_line)
        .unwrap_or_else(|| tr!("transcript.run_failed"));
    div()
        .w_full()
        .border_t_1()
        .border_color(theme.hairline())
        .bg(theme.error.opacity(0.07))
        .when(round_bottom, |s| s.rounded_b(inspector_inner_radius(&theme)))
        .px(DynamicSpacing::Base08.px(&theme))
        .py(DynamicSpacing::Base04.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .flex_none()
        .child(glyph(
            "icons/stop.svg",
            IconSize::XSmall.px(&theme),
            theme.error,
        ))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(TextSize::Small.px(&theme))
                .line_height(BufferLineHeight::Standard.relative())
                .text_color(theme.error)
                .child(snippet),
        )
}

/// The expandable detail card: a Command (terminal-highlighted shell), or
/// Arguments (JSON) when the tool is not a shell command, then the Output.
/// Each section carries its own copy button; tall sections collapse to a
/// preview so a long log never buries the answer that follows it.
#[allow(clippy::too_many_arguments)]
fn render_tool_detail(
    tool: &ToolCall,
    key: (usize, usize),
    copied_sections: CopiedSections,
    hovered_sections: HoveredSections,
    expanded_sections: ExpandedSections,
    scroller: MessageScrollerState,
    theme: Theme,
    image_opener: Option<ImageOpener>,
) -> impl IntoElement {
    // An edit/write tool shows its change as an inline diff — the arguments
    // JSON would just be the same text, unread. Everything else: a command
    // tool shows its shell command as terminal input, and the rest show the
    // JSON arguments. The result is JSON-highlighted when the tool returned
    // structured data, plain otherwise.
    let diff = edit_diff(tool);
    // A text read is its file's lines: the path and range already sit in the
    // header, so the arguments JSON would only repeat them.
    let listing = read_listing(tool);
    // A shell command's output is terminal text: one row per line, scrolled
    // sideways rather than wrapped, with grep-style locations dimmed.
    let command_output = tool_command(tool).is_some();
    let first = match tool_command(tool) {
        Some(command) => Some((
            tr!("transcript.command"),
            command,
            Some(highlight::Lang::Shell),
            true,
        )),
        None if diff.is_some() || listing.is_some() => None,
        None => tool.args.as_ref().map(|args| {
            (
                tr!("transcript.arguments"),
                display_value_capped(args, DETAIL_TEXT_CAP),
                section_lang(Some(args)),
                false,
            )
        }),
    };
    let images = tool
        .output
        .as_ref()
        .map(tool_result_images)
        .unwrap_or_default();
    let output = tool.output.as_ref().and_then(|output| {
        if output.get("content").and_then(Value::as_array).is_some() {
            crate::transcript::tool_result_output(output)
        } else {
            Some(output.clone())
        }
    });
    let second = match listing.as_ref() {
        Some(listing) => Some((
            tr!("transcript.output"),
            cap_chars(&listing.display, OUTPUT_TEXT_CAP),
            tool.path.as_deref().and_then(path_lang),
            false,
        )),
        None => output.as_ref().map(|output| {
            (
                tr!("transcript.output"),
                display_value_capped(output, OUTPUT_TEXT_CAP),
                section_lang(Some(output)),
                false,
            )
        }),
    };
    let sections: Vec<_> = [
        first.map(|(label, content, lang, prompt)| (0u8, label, content, lang, prompt)),
        second.map(|(label, content, lang, prompt)| (1u8, label, content, lang, prompt)),
    ]
    .into_iter()
    .flatten()
    .filter(|(_, _, content, _, _)| !content.trim().is_empty())
    .collect();
    let has_sections = !sections.is_empty();

    let mut container = div().w_full().min_w_0().flex().flex_col();
    if let Some(rows) = diff.as_ref() {
        container = container.child(
            div()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(theme.hairline())
                // With no sections below it, the diff is the card's last
                // child and carries its bottom radius.
                .when(!has_sections && images.is_empty(), |d| {
                    d.rounded_b(inspector_inner_radius(&theme))
                })
                .child(render_edit_diff(
                    rows,
                    key,
                    expanded_sections.clone(),
                    scroller.clone(),
                    theme,
                )),
        );
    }
    if has_sections {
        // One recessed terminal surface holds every section, divided by a
        // hairline: a command reads top-to-bottom — input, then output — the
        // way a shell transcript does, instead of two blocks whose only
        // boundary is a gap. The surface is a code plane (`code_bg`), the
        // same treatment a markdown code block takes.
        // On glass the plane takes the card tint instead of covering the
        // card's frost with an opaque slab; the card already blurs the
        // backdrop, so it adds no second blur.
        let mut surface = div()
            .w_full()
            .min_w_0()
            // A recessed well, not a second faint layer of glass: the code
            // face holds its contrast over any wallpaper or workbench. On the
            // page glass the column and the card already carry most of that
            // coverage, so the well tops it up instead of stacking a slab.
            .bg(transcript_well_fill(theme))
            .flex()
            .flex_col()
            // The surface is always the card's last child, so it carries the
            // card's bottom radius (gpui clips children to a rectangle).
            .when(images.is_empty(), |s| s.rounded_b(inspector_inner_radius(&theme)))
            // Without a diff above it, the surface owns the rule that
            // separates it from the card header.
            .when(diff.is_none(), |s| {
                s.border_t_1().border_color(theme.hairline())
            });
        for (section_ix, (section, label, content, lang, prompt)) in
            sections.into_iter().enumerate()
        {
            if section_ix > 0 {
                surface =
                    surface.child(div().w_full().h(BORDER_WIDTH).flex_none().bg(theme.hairline()));
            }
            surface = surface.child(render_detail_section(
                key,
                section,
                &label,
                content,
                lang,
                prompt,
                command_output && section == 1,
                listing.clone().filter(|_| section == 1),
                copied_sections.clone(),
                hovered_sections.clone(),
                expanded_sections.clone(),
                scroller.clone(),
                theme,
            ));
        }
        container = container.child(surface);
    }
    if !images.is_empty() {
        container = container.child(
            div()
                .w_full()
                .border_t_1()
                .border_color(theme.hairline())
                .rounded_b(inspector_inner_radius(&theme))
                // The code sections' inline inset, so images and text share
                // one edge inside the card.
                .px(DynamicSpacing::Base12.px(&theme))
                .py(DynamicSpacing::Base08.px(&theme))
                .flex()
                .flex_wrap()
                .gap(DynamicSpacing::Base06.px(&theme))
                .children(images.into_iter().enumerate().map(|(image_ix, image)| {
                    let opener = image_opener.clone();
                    div()
                        .id(ElementId::NamedInteger(
                            "tool-image".into(),
                            (key.0 as u64) << 32 | (key.1 as u64) << 16 | image_ix as u64,
                        ))
                        .debug_selector(move || {
                            format!("tool-image-{}-{}-{image_ix}", key.0, key.1)
                        })
                        .size(px(180.))
                        .when(opener.is_some(), |tile| tile.cursor_pointer())
                        .child(
                            img(ImageSource::Image(image.clone()))
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        )
                        .on_click(move |_, window, cx| {
                            if let Some(opener) = &opener {
                                opener(image.clone(), window, cx);
                                cx.stop_propagation();
                            }
                        })
                })),
        );
    }
    container
}

/// Decoded tool images, keyed by a hash of their content block. Bounded, and
/// the oldest entry is dropped one at a time: one long session holds far more
/// images than any single card shows, so clearing the whole map (as this once
/// did) threw away images still on screen and re-decoded them every frame.
#[derive(Default)]
struct ToolImageCache {
    images: HashMap<u64, Arc<Image>>,
    order: VecDeque<u64>,
}

impl ToolImageCache {
    const CAP: usize = 32;

    fn get(&self, key: u64) -> Option<Arc<Image>> {
        self.images.get(&key).cloned()
    }

    fn insert(&mut self, key: u64, image: Arc<Image>) {
        if self.images.insert(key, image).is_some() {
            return;
        }
        self.order.push_back(key);
        if self.order.len() > Self::CAP {
            if let Some(oldest) = self.order.pop_front() {
                self.images.remove(&oldest);
            }
        }
    }
}

thread_local! {
    static TOOL_IMAGE_CACHE: RefCell<ToolImageCache> = RefCell::new(ToolImageCache::default());
}

fn tool_result_images(output: &Value) -> Vec<Arc<Image>> {
    let Some(blocks) = output.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| {
            if block.get("type").and_then(Value::as_str) != Some("image") {
                return None;
            }
            let mut hasher = DefaultHasher::new();
            block.get("data")?.as_str()?.hash(&mut hasher);
            block
                .get("mimeType")
                .or_else(|| block.get("mime_type"))?
                .as_str()?
                .hash(&mut hasher);
            let key = hasher.finish();
            TOOL_IMAGE_CACHE.with(|cache| {
                if let Some(image) = cache.borrow().get(key) {
                    return Some(image);
                }
                let image = crate::transcript::image_from_block(block)?;
                cache.borrow_mut().insert(key, image.clone());
                Some(image)
            })
        })
        .collect()
}

/// A structured (non-string) value highlights as JSON; strings and scalars
/// stay plain so raw command output is not mislabeled as a document.
fn section_lang(value: Option<&Value>) -> Option<highlight::Lang> {
    match value {
        Some(Value::String(_)) | None => None,
        Some(_) => Some(highlight::Lang::Json),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_detail_section(
    key: (usize, usize),
    section: u8,
    label: &str,
    content: String,
    lang: Option<highlight::Lang>,
    prompt: bool,
    command_output: bool,
    listing: Option<Rc<ReadListing>>,
    copied_sections: CopiedSections,
    hovered_sections: HoveredSections,
    expanded_sections: ExpandedSections,
    scroller: MessageScrollerState,
    theme: Theme,
) -> impl IntoElement {
    let hover_key = (key.0, key.1, section);
    // A file listing is bare code: no label row (the header names the file
    // and its range), a line-number gutter, and the copy control floated in
    // the corner. Copy carries the lines as read, indentation included.
    let first_line = listing.as_ref().map(|listing| listing.first_line);
    // The command is bare as well: its `$` prompt already says what it is,
    // so a "Command" label row only spent a line above it.
    let bare = listing.is_some() || prompt;
    let hover = hovered_sections
        .borrow()
        .get(&hover_key)
        .copied()
        .unwrap_or_default();
    let copied = copied_sections
        .borrow()
        .get(&hover_key)
        .is_some_and(|at| at.elapsed() < COPY_FEEDBACK);
    let copy_content = listing
        .as_ref()
        .map_or_else(|| content.clone(), |listing| listing.code.clone());
    // Tall sections (a test run's log, a big edit's arguments) collapse to a
    // prefix preview; the toggle remeasures the row. Copy always carries the
    // full captured text, folded or not.
    let lines: Vec<&str> = content.split('\n').collect();
    let line_count = lines.len();
    let foldable = lines.len() > OUTPUT_COLLAPSE_LINES;
    let expanded = foldable
        && expanded_sections
            .borrow()
            .contains(&(key.0, key.1, section));
    let visible: &[&str] = if foldable && !expanded {
        &lines[..OUTPUT_PREVIEW_LINES]
    } else if lines.len() > OUTPUT_EXPANDED_PAINT_LINES {
        &lines[..OUTPUT_EXPANDED_PAINT_LINES]
    } else {
        &lines
    };
    let paint_clipped = expanded && lines.len() > OUTPUT_EXPANDED_PAINT_LINES;

    // The copy affordance is quiet at rest and brightens while the pointer is
    // over this section. Copy/Copied share a stable seed: a hover generation
    // restarts the animation from the current painted opacity, and the
    // confirmation swap forces both the icon and the floating label to full
    // ink without moving the section label or the code.
    let mut copy_hasher = DefaultHasher::new();
    (hover_key, hover.generation, copied).hash(&mut copy_hasher);
    let copy_seed = copy_hasher.finish() as usize;
    // The role is named at the animation site rather than smuggled in as a
    // duration: entering is an interaction, and leaving settles on the layout
    // band. `scripts/check_motion.py` reads this as the role it is.
    let copy_role = if hover.to > COPY_REST_OPACITY {
        Motion::Interaction
    } else {
        Motion::Layout
    };
    let (icon_from, icon_to) = if copied {
        (1.0, 1.0)
    } else {
        (hover.from, hover.to)
    };
    let label_range = |opacity: f32| {
        if copied {
            1.0
        } else {
            ((opacity - COPY_REST_OPACITY) / (1.0 - COPY_REST_OPACITY)).clamp(0.0, 1.0)
        }
    };
    let (label_from, label_to) = (label_range(hover.from), label_range(hover.to));
    // A role that resolves to zero is Reduce Motion's answer: paint the end
    // state. `Animation::new(Duration::ZERO)` would divide 0 by 0 inside gpui
    // and trip its delta assertion, so the animation element is never mounted.
    // The copied confirmation is a swap, not a fade, so it never animates.
    let animate_copy = !copied && !copy_role.duration(&theme).is_zero();
    let copy_icon = div().flex_none().child(glyph(
        if copied {
            "icons/check.svg"
        } else {
            "icons/copy.svg"
        },
        ButtonSize::Default.icon_size().px(&theme),
        if copied {
            theme.success
        } else {
            theme.text_muted
        },
    ));
    let copy_icon: AnyElement = if animate_copy {
        copy_icon
            .with_animation(
                ElementId::NamedInteger("copy-section-icon".into(), copy_seed as u64),
                Animation::new(copy_role.duration(&theme)),
                move |icon, delta| icon.opacity(icon_from + (icon_to - icon_from) * delta),
            )
            .into_any_element()
    } else {
        copy_icon.opacity(icon_to).into_any_element()
    };
    let copy_label = div()
        .debug_selector(move || format!("tool-section-copy-label-{}-{}-{section}", key.0, key.1))
        .flex_none()
        .text_size(TextSize::XSmall.px(&theme))
        .line_height(theme.ui_px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if copied {
            theme.success
        } else {
            theme.text_muted
        })
        .child(if copied {
            tr!("common.copied")
        } else {
            tr!("common.copy")
        });
    let copy_label: AnyElement = if animate_copy {
        copy_label
            .with_animation(
                ElementId::NamedInteger("copy-section-label".into(), copy_seed as u64),
                Animation::new(copy_role.duration(&theme)),
                move |label, delta| label.opacity(label_from + (label_to - label_from) * delta),
            )
            .into_any_element()
    } else {
        copy_label.opacity(label_to).into_any_element()
    };
    let copied_wash = theme.success.opacity(0.10);
    // Bespoke: the copied acknowledgement owns this button's hover (the
    // success tint holds through it), which `IconButton` does not model.
    let copy_button = icon_button_frame(
        div().id(ElementId::NamedInteger(
            "copy-activity-section".into(),
            ((key.0 as u64) << 16 | key.1 as u64) << 8 | section as u64,
        )),
        &theme,
        ButtonSize::Default,
    )
    .tip(if copied {
        tr!("common.copied")
    } else {
        tr!("transcript.copy_section")
    })
    .cursor_pointer()
    .when(copied, |button| button.bg(copied_wash))
    .child(copy_icon)
    .on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(copy_content.clone()));
        copied_sections
            .borrow_mut()
            .insert((key.0, key.1, section), Instant::now());
        cx.refresh_windows();
    });
    // The acknowledgement wash is the button's own state, so the hover fades
    // the glass in at rest and holds the tint once copied; the press is the
    // shared dim rather than a second fill that would fight the fade.
    let hover = if copied {
        Hover::fill(copied_wash, copied_wash)
    } else {
        Hover::wash_in(theme.overlay_strong)
    };
    let copy_button = crate::motion::hover(
        press(copy_button),
        format!("copy-section-{}-{}-{section}", key.0, key.1),
        &theme,
        hover,
    );
    // The label sits in the row's flow, not floated over it: a long
    // (translated) section label truncates before it instead of running
    // underneath. Its slot is reserved at rest, so the fade never shifts
    // the row.
    let copy_control = div()
        .debug_selector(move || format!("tool-section-copy-{}-{}-{section}", key.0, key.1))
        .flex_none()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .child(copy_label)
        .child(copy_button);
    let hovered_sections_for_event = hovered_sections.clone();
    let mut section_hasher = DefaultHasher::new();
    hover_key.hash(&mut section_hasher);
    let section_seed = section_hasher.finish();
    let card = div()
        .id(ElementId::NamedInteger(
            "tool-code-section".into(),
            section_seed,
        ))
        // `theme` is captured rather than read from the app: the hover fires on
        // a bare test context too, and a repaint after a theme change rebuilds
        // this closure with the new value.
        .on_hover(move |hovering, _, cx| {
            let mut states = hovered_sections_for_event.borrow_mut();
            let state = states.entry(hover_key).or_default();
            if state.retarget(*hovering, &theme) {
                drop(states);
                cx.refresh_windows();
            }
        })
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .map(|card| {
            if bare {
                // Floated over the code's top-right corner; the body keeps
                // that corner clear so no line runs underneath it.
                card.relative().child(
                    div()
                        .absolute()
                        .top(DynamicSpacing::Base04.px(&theme))
                        .right(DynamicSpacing::Base08.px(&theme))
                        .child(copy_control),
                )
            } else {
                // The label row: a quiet heading on the terminal surface,
                // with the copy control pinned right so every section's
                // action shares one axis.
                card.child(
            div()
                .w_full()
                .min_w_0()
                .h(ButtonSize::Default.height(&theme))
                .px(DynamicSpacing::Base12.px(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(
                    div()
                        .debug_selector(move || {
                            format!("tool-section-label-{}-{}-{section}", key.0, key.1)
                        })
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(TextSize::Small.px(&theme))
                        .line_height(theme.ui_px(15.))
                        .text_color(theme.text_muted)
                        .child(label.to_string()),
                )
                // How much the section holds, before anyone expands it: the
                // payload's own line count, in tabular figures.
                .when(line_count > 1, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .font(crate::ui::style::text::num_font())
                            .text_size(TextSize::XSmall.px(&theme))
                            .line_height(theme.ui_px(15.))
                            .text_color(theme.text_muted)
                            .child(tr!("transcript.line_count", count = line_count)),
                    )
                })
                .child(div().flex_1().min_w_0())
                .child(copy_control),
                        )
            }
        })
        .child(
            div()
                .w_full()
                .min_w_0()
                .px(DynamicSpacing::Base12.px(&theme))
                .pb(DynamicSpacing::Base08.px(&theme))
                .when(bare, |row| {
                    row.pt(DynamicSpacing::Base08.px(&theme)).pr(
                        ButtonSize::Default.height(&theme) + DynamicSpacing::Base12.px(&theme),
                    )
                })
                .flex()
                .items_start()
                .gap(DynamicSpacing::Base08.px(&theme))
                .when(prompt, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .font_family(theme::code_font_family())
                            .text_size(theme.term_px(13.))
                            .line_height(theme.term_px(20.))
                            .text_color(theme.text_muted)
                            .child("$"),
                    )
                })
                .child(render_detail_body(
                    &content,
                    visible,
                    lang,
                    first_line,
                    command_output,
                    key,
                    section,
                    theme,
                )),
        );
    if foldable {
        let total = lines.len();
        let toggle_label = if expanded {
            tr!("transcript.show_less")
        } else {
            // The key's placeholder is `%{count}` — binding `total` left the
            // literal `%{count}` printed in the fold label.
            tr!("transcript.show_all_lines", count = total)
        };
        card.child(
            disclosure_toggle(
                ElementId::NamedInteger(
                    "section-fold".into(),
                    ((key.0 as u64) << 16 | key.1 as u64) << 8 | section as u64,
                ),
                &theme,
                ButtonSize::Default,
            )
            .debug_selector(move || format!("tool-section-fold-{}-{}-{section}", key.0, key.1))
            // Full width with its label at the start, so the paint-cap note
            // can fill the rest of the row.
            .w_full()
            .justify_start()
            .child(disclosure_chevron(
                format!("section-fold-caret-{}-{}-{section}", key.0, key.1),
                expanded,
                IconSize::XSmall.px(&theme),
                theme.text_muted,
                &theme,
            ))
            .child(toggle_label)
            .when(paint_clipped, |toggle| {
                toggle.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.text_muted)
                        .child(tr!(
                            "transcript.showing_first_output",
                            count = OUTPUT_EXPANDED_PAINT_LINES
                        )),
                )
            })
            .on_click(move |_, _, cx| {
                let fold_key = (key.0, key.1, section);
                let mut open = expanded_sections.borrow_mut();
                if !open.remove(&fold_key) {
                    open.insert(fold_key);
                }
                drop(open);
                scroller.remeasure_toggle(key.0);
                cx.refresh_windows();
            }),
        )
    } else {
        card
    }
}

/// Highlighted, wrapping tool text: one line per row so a long command or
/// blob wraps inside the card rather than forcing it wide. `visible` is the
/// prefix slice actually painted (collapse preview / paint cap); token
/// ranges index lines absolutely, and a prefix slice keeps them aligned.
#[allow(clippy::too_many_arguments)]
fn render_detail_body(
    content: &str,
    visible: &[&str],
    lang: Option<highlight::Lang>,
    first_line: Option<usize>,
    command_output: bool,
    key: (usize, usize),
    section: u8,
    theme: Theme,
) -> AnyElement {
    let tokens = match lang {
        Some(lang) => Some(highlight::tokenize_cached(lang, content)),
        // Plain command output: a `path:line:` location (grep, rg, compiler
        // diagnostics) takes the comment ink, so the matched text leads.
        None if command_output => Some(Rc::new(
            visible
                .iter()
                .map(|line| {
                    location_prefix_len(line)
                        .map(|len| {
                            vec![Token {
                                range: 0..len,
                                class: TokenClass::Comment,
                            }]
                        })
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>(),
        )),
        None => None,
    };
    // A file listing numbers its lines from where the read started. The
    // gutter is as wide as the largest number painted, in the code face so
    // every digit is one width and the numbers right-align.
    let gutter_width = first_line.map(|first| {
        let last = first + visible.len().saturating_sub(1);
        theme.term_px(8. * last.to_string().len() as f32)
    });
    let column = div()
        .font_family(theme::code_font_family())
        .text_size(theme.term_px(13.))
        .line_height(theme.term_px(20.))
        .text_color(theme.code_text)
        .flex()
        .flex_col()
        .children(visible.iter().enumerate().map(move |(line_ix, line)| {
            let line_id = ElementId::NamedInteger(
                "detail-line".into(),
                ((key.0 as u64) << 34)
                    | ((key.1 as u64) << 18)
                    | ((section as u64) << 12)
                    | line_ix as u64,
            );
            let code = syntax_line(
                line,
                tokens
                    .as_deref()
                    .and_then(|lines| lines.get(line_ix))
                    .map(Vec::as_slice),
                line_id,
                theme.code_text,
                theme,
            );
            match (first_line, gutter_width) {
                (Some(first), Some(width)) => div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(DynamicSpacing::Base12.px(&theme))
                    .child(
                        div()
                            .flex_none()
                            .w(width)
                            .flex()
                            .justify_end()
                            .text_color(theme.text_muted)
                            .child((first + line_ix).to_string()),
                    )
                    .child(div().flex_1().min_w_0().child(code)),
                _ => div().w_full().min_w_0().child(code),
            }
        }));
    if command_output {
        // One row per output line, as a terminal prints it: a long line
        // scrolls sideways instead of wrapping into a ragged block where its
        // continuation lost the line's indentation.
        let mut scroll = div()
            .id(ElementId::NamedInteger(
                "detail-output-scroll".into(),
                ((key.0 as u64) << 34) | ((key.1 as u64) << 18) | ((section as u64) << 12),
            ))
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .child(column.flex_none().whitespace_nowrap());
        // Only a sideways gesture scrolls the output; a plain wheel keeps
        // scrolling the transcript instead of being turned into a sideways
        // move (gpui maps a vertical wheel onto the only scrolling axis).
        scroll.style().restrict_scroll_to_axis = Some(true);
        scroll.into_any_element()
    } else {
        column
            .flex_1()
            .min_w_0()
            .whitespace_normal()
            .into_any_element()
    }
}

// ── inline edit diff ───────────────────────────────────────────────────────

/// Kind of one row in an inline edit diff. `Break` separates two edits that
/// arrived in the same tool call so their hunks don't run together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffRowKind {
    Context,
    Addition,
    Deletion,
    Break,
}

/// One painted row: the text plus the syntax tokens resolved for its line.
#[derive(Clone)]
struct EditDiffLine {
    kind: DiffRowKind,
    text: String,
    tokens: Option<Vec<Token>>,
}

type EditDiffCache = HashMap<u64, Rc<Vec<EditDiffLine>>>;

thread_local! {
    /// Bounded per-tool edit-diff memo. A card repaints every frame (and on
    /// every streaming tick); the line diff and token pass run only when the
    /// tool's text actually changes.
    static EDIT_DIFF_CACHE: RefCell<EditDiffCache> = RefCell::new(HashMap::new());
}

/// The inline diff for an `edit` / `write` tool, or `None` when its arguments
/// carry no text to diff. Content comes only from the tool itself.
fn edit_diff(tool: &ToolCall) -> Option<Rc<Vec<EditDiffLine>>> {
    let key = {
        let mut hasher = DefaultHasher::new();
        tool.name.hash(&mut hasher);
        tool.path.hash(&mut hasher);
        if let Some(args) = tool.args.as_ref() {
            if let Some(edits) = args.get("edits").and_then(Value::as_array) {
                for edit in edits {
                    edit.get("oldText")
                        .and_then(Value::as_str)
                        .hash(&mut hasher);
                    edit.get("newText")
                        .and_then(Value::as_str)
                        .hash(&mut hasher);
                }
            }
            if let Some(content) = args.get("content").and_then(Value::as_str) {
                content.hash(&mut hasher);
            }
        }
        hasher.finish()
    };
    EDIT_DIFF_CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&key) {
            return Some(hit.clone());
        }
        let rows = Rc::new(build_edit_diff(tool)?);
        let mut cache = cache.borrow_mut();
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, rows.clone());
        Some(rows)
    })
}

fn build_edit_diff(tool: &ToolCall) -> Option<Vec<EditDiffLine>> {
    let lang = tool.path.as_deref().and_then(path_language);
    match tool.name.as_str() {
        "edit" => {
            let edits = tool.args.as_ref()?.get("edits")?.as_array()?;
            let mut rows: Vec<EditDiffLine> = Vec::new();
            for edit in edits {
                let (Some(old), Some(new)) = (
                    edit.get("oldText").and_then(Value::as_str),
                    edit.get("newText").and_then(Value::as_str),
                ) else {
                    continue;
                };
                if !rows.is_empty() {
                    rows.push(EditDiffLine {
                        kind: DiffRowKind::Break,
                        text: String::new(),
                        tokens: None,
                    });
                }
                rows.extend(line_diff(old, new, lang));
            }
            (!rows.is_empty()).then_some(rows)
        }
        "write" => {
            let content = tool.args.as_ref()?.get("content")?.as_str()?;
            let lines = split_diff_lines(content);
            let tokens = lang.map(|lang| highlight::tokenize(lang, content));
            Some(
                lines
                    .iter()
                    .enumerate()
                    .map(|(ix, text)| EditDiffLine {
                        kind: DiffRowKind::Addition,
                        text: (*text).to_string(),
                        tokens: tokens.as_ref().and_then(|t| t.get(ix)).cloned(),
                    })
                    .collect(),
            )
        }
        _ => None,
    }
}

/// Language for a file path's extension, when the lexer knows it.
fn path_language(path: &str) -> Option<highlight::Lang> {
    let ext = Path::new(path).extension()?.to_str()?;
    highlight::lang_for_tag(ext)
}

/// Split a code block into lines, dropping a single trailing newline so a
/// file that ends `\n` doesn't paint a phantom empty row.
fn split_diff_lines(text: &str) -> Vec<&str> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}

/// Longest-common-subsequence line diff: unchanged lines become context, the
/// rest are deletions (old only) and additions (new only). Oversized edits
/// fall back to a whole-block replacement so the paint stays bounded.
fn line_diff(old: &str, new: &str, lang: Option<highlight::Lang>) -> Vec<EditDiffLine> {
    let old_lines = split_diff_lines(old);
    let new_lines = split_diff_lines(new);
    let old_tokens = lang.map(|lang| highlight::tokenize(lang, old));
    let new_tokens = lang.map(|lang| highlight::tokenize(lang, new));
    let ops = crate::turn_review::diff_line_ops(&old_lines, &new_lines);
    ops.into_iter()
        .map(|(kind, old_ix, new_ix)| {
            let kind = match kind {
                crate::turn_review::DiffLineKind::Context => DiffRowKind::Context,
                crate::turn_review::DiffLineKind::Addition => DiffRowKind::Addition,
                crate::turn_review::DiffLineKind::Deletion => DiffRowKind::Deletion,
            };
            (kind, old_ix, new_ix)
        })
        .map(|(kind, old_ix, new_ix)| {
            let (text, tokens) = match kind {
                DiffRowKind::Deletion => (
                    old_ix.and_then(|ix| old_lines.get(ix)).copied(),
                    old_tokens
                        .as_ref()
                        .and_then(|t| old_ix.and_then(|ix| t.get(ix))),
                ),
                _ => (
                    new_ix.and_then(|ix| new_lines.get(ix)).copied(),
                    new_tokens
                        .as_ref()
                        .and_then(|t| new_ix.and_then(|ix| t.get(ix))),
                ),
            };
            EditDiffLine {
                kind,
                text: text.unwrap_or("").to_string(),
                tokens: tokens.cloned(),
            }
        })
        .collect()
}

/// Unified-patch text for the copy button — `+`/`-`/space prefixes, minus the
/// cosmetic break rows.
fn edit_patch_text(rows: &[EditDiffLine]) -> String {
    let mut out = String::new();
    for row in rows {
        let marker = match row.kind {
            DiffRowKind::Addition => Some('+'),
            DiffRowKind::Deletion => Some('-'),
            DiffRowKind::Context => Some(' '),
            DiffRowKind::Break => None,
        };
        if let Some(marker) = marker {
            out.push(marker);
            out.push_str(&row.text);
            out.push('\n');
        }
    }
    out
}

/// The diff body inside an expanded edit card, full-bleed like the Review
/// pane's rows. Long diffs fold to a preview; copy always carries the whole
/// patch.
fn render_edit_diff(
    rows: &[EditDiffLine],
    key: (usize, usize),
    expanded_sections: ExpandedSections,
    scroller: MessageScrollerState,
    theme: Theme,
) -> AnyElement {
    let total = rows.len();
    let foldable = total > EDIT_DIFF_COLLAPSE_LINES;
    let expanded = foldable
        && expanded_sections
            .borrow()
            .contains(&(key.0, key.1, EDIT_DIFF_COPY_SECTION));
    let visible = if foldable && !expanded {
        EDIT_DIFF_PREVIEW_LINES.min(total)
    } else {
        EDIT_DIFF_PAINT_LINES.min(total)
    };
    let clipped = expanded && total > EDIT_DIFF_PAINT_LINES;
    let mut body = div()
        .w_full()
        .min_w_0()
        .py(DynamicSpacing::Base04.px(&theme))
        .flex()
        .flex_col()
        .children(
            rows.iter()
                .take(visible)
                .enumerate()
                .map(|(line_ix, row)| render_edit_diff_row(row, line_ix, key, theme)),
        );
    if foldable {
        let label = if expanded {
            tr!("transcript.show_less")
        } else {
            tr!("transcript.show_all_lines", count = total)
        };
        body = body.child(
            disclosure_toggle(ElementId::NamedInteger(
                    "edit-diff-fold".into(),
                    ((key.0 as u64) << 16 | key.1 as u64) << 8 | EDIT_DIFF_COPY_SECTION as u64,
                ), &theme, ButtonSize::Default)
            // Full width with its label at the start, so the paint-cap note
            // can fill the rest of the row.
            .w_full()
            .justify_start()
            .child(disclosure_chevron(
                format!("edit-diff-caret-{}-{}", key.0, key.1),
                expanded,
                IconSize::XSmall.px(&theme),
                theme.text_muted,
                &theme,
            ))
            .child(label)
            .when(clipped, |toggle| {
                toggle.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.text_muted)
                        .child(tr!(
                            "transcript.showing_first_diff",
                            count = EDIT_DIFF_PAINT_LINES
                        )),
                )
            })
            .on_click(move |_, _, cx| {
                let fold_key = (key.0, key.1, EDIT_DIFF_COPY_SECTION);
                let mut open = expanded_sections.borrow_mut();
                if !open.remove(&fold_key) {
                    open.insert(fold_key);
                }
                drop(open);
                scroller.remeasure_toggle(key.0);
                // The fold is not a card toggle — don't collapse the card
                // out from under the click.
                cx.stop_propagation();
                cx.refresh_windows();
            }),
        );
    }
    body.into_any_element()
}

fn render_edit_diff_row(
    row: &EditDiffLine,
    line_ix: usize,
    key: (usize, usize),
    theme: Theme,
) -> AnyElement {
    if row.kind == DiffRowKind::Break {
        return div()
            .w_full()
            .flex_none()
            .h(px(9.))
            .border_t_1()
            .border_color(theme.hairline())
            .into_any_element();
    }
    let line_id = ElementId::NamedInteger(
        "diff-line".into(),
        ((key.0 as u64) << 34) | ((key.1 as u64) << 18) | line_ix as u64,
    );
    let (tone, marker) = match row.kind {
        DiffRowKind::Addition => (crate::ui::diff::DiffTone::Addition, "+"),
        DiffRowKind::Deletion => (crate::ui::diff::DiffTone::Deletion, "-"),
        _ => (crate::ui::diff::DiffTone::Context, ""),
    };
    crate::ui::diff::DiffRow::new(tone, marker, diff_row_text(row, line_id, theme))
        .gutter(crate::ui::diff::DiffGutter::Marker { width: px(24.) })
        .min_h(px(EDIT_DIFF_ROW_HEIGHT))
        .render(&theme)
        .w_full()
        .font_family(theme::code_font_family())
        .text_size(theme.code_px(EDIT_DIFF_TEXT_SIZE))
        .line_height(theme.code_px(18.))
        .text_color(theme.code_text)
        .into_any_element()
}

/// Syntax-colored text for one diff row (tokens are already per-line); the
/// row's text (with its `+`/`-` marker) is what a selection copies.
fn diff_row_text(row: &EditDiffLine, key: ElementId, theme: Theme) -> SelectableText {
    let (display, runs) = syntax_runs(&row.text, row.tokens.as_deref(), theme.code_text, theme);
    let scope = text_scope();
    let range = scope
        .as_ref()
        .and_then(|scope| scope.state.borrow().range_for(&key, &display));
    let runs = highlight_runs(runs, range, selection_color(theme));
    SelectableText::new(
        key,
        StyledText::new(display).with_runs(runs),
        row.text.clone().into(),
        Vec::new(),
        scope,
    )
}

/// Arguments / result text: strings as-is, everything else pretty-printed.
fn display_value_capped(value: &Value, cap: usize) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    cap_chars(&text, cap)
}

fn cap_chars(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    } else {
        text.to_string()
    }
}

/// The quiet timestamp chip in a message/run footer.
fn footer_time_stamp(text: String, theme: Theme) -> AnyElement {
    div()
        .flex_none()
        .h(FOOTER_BUTTON.height(&theme))
        .px(DynamicSpacing::Base04.px(&theme))
        .flex()
        .items_center()
        .text_size(TextSize::Small.px(&theme))
        .line_height(BufferLineHeight::Standard.relative())
        .text_color(theme.text_muted)
        .child(text)
        .into_any_element()
}

/// Message footer: persistent quiet copy button + timestamp stamp and, when
/// pi reports usage, a compact `↑in ↓out · $cost` metric. Hovering the metric
/// opens the full token/cache/cost breakdown.
#[allow(clippy::too_many_arguments)]
fn render_message_footer(
    copy_text: String,
    ix: usize,
    stamp: Option<AnyElement>,
    usage: Option<MessageUsage>,
    generation: Option<Duration>,
    copied: bool,
    align_right: bool,
    theme: Theme,
    copied_at: Rc<RefCell<HashMap<usize, Instant>>>,
    hovered_usage: Rc<Cell<Option<usize>>>,
    rewind: Option<RewindOpener>,
    regenerate: Option<RegenerateOpener>,
    export_response: Option<ResponseExporter>,
) -> impl IntoElement {
    let response_text = copy_text.clone();
    let button = IconButton::glyph(
        ElementId::NamedInteger("copy-response".into(), ix as u64),
        glyph(
            if copied {
                "icons/check.svg"
            } else {
                "icons/copy.svg"
            },
            FOOTER_BUTTON.icon_size().px(&theme),
            if copied {
                theme.success
            } else {
                theme.text_muted
            },
        ),
    )
    .size(FOOTER_BUTTON)
    .variant(IconButtonVariant::Glass)
    .tip(tr!("transcript.copy_message"))
    .on_click(&theme, move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
        copied_at.borrow_mut().insert(ix, Instant::now());
        cx.refresh_windows();
    });
    let mut footer = div()
        .h(FOOTER_BUTTON.height(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base01.px(&theme))
        .when(align_right, |row| row.justify_end());
    // Rewind sits before the copy action: both are quiet footer affordances,
    // and the pointer path to rewind belongs where the message ends rather
    // than behind a hover-only rail (DESIGN.md: never hide a state-changing
    // action behind hover).
    let rewind_button = rewind.map(|opener| {
        IconButton::glyph(
            ElementId::NamedInteger("rewind-turn".into(), ix as u64),
            glyph(
                if align_right {
                    "icons/rotate-ccw.svg"
                } else {
                    "icons/git-fork.svg"
                },
                FOOTER_BUTTON.icon_size().px(&theme),
                theme.text_muted,
            ),
        )
        .size(FOOTER_BUTTON)
        .variant(IconButtonVariant::Glass)
        .tip(if align_right {
            tr!("transcript.rewind_to_here")
        } else {
            tr!("transcript.fork_conversation")
        })
        .on_click(&theme, move |_, window, cx| opener(ix, window, cx))
        .debug_selector(move || format!("rewind-turn-{ix}"))
    });
    // Regenerate is a response action and always says what it does: pi forks
    // the conversation into a new session and sends the prompt again there.
    let regenerate_button = regenerate.map(|opener| {
        IconButton::glyph(
            ElementId::NamedInteger("regenerate-response".into(), ix as u64),
            glyph(
                "icons/refresh.svg",
                FOOTER_BUTTON.icon_size().px(&theme),
                theme.text_muted,
            ),
        )
        .size(FOOTER_BUTTON)
        .variant(IconButtonVariant::Glass)
        .tip(tr!("transcript.regenerate"))
        .on_click(&theme, move |_, window, cx| opener(ix, window, cx))
        .debug_selector(move || format!("regenerate-response-{ix}"))
    });
    let pdf_text = response_text.clone();
    let pdf_button = export_response.clone().map(|export| {
        IconButton::glyph(
            ElementId::NamedInteger("export-response-pdf".into(), ix as u64),
            glyph(
                "icons/file.svg",
                FOOTER_BUTTON.icon_size().px(&theme),
                theme.text_muted,
            ),
        )
        .size(FOOTER_BUTTON)
        .variant(IconButtonVariant::Glass)
        .tip(tr!("transcript.export_response_pdf"))
        .on_click(&theme, move |_, window, cx| {
            export(pdf_text.clone(), true, ix, window, cx)
        })
        .debug_selector(move || format!("export-response-pdf-{ix}"))
    });
    let export_button = export_response.map(|export| {
        IconButton::glyph(
            ElementId::NamedInteger("export-response".into(), ix as u64),
            glyph(
                "icons/arrow-down.svg",
                FOOTER_BUTTON.icon_size().px(&theme),
                theme.text_muted,
            ),
        )
        .size(FOOTER_BUTTON)
        .variant(IconButtonVariant::Glass)
        .tip(tr!("transcript.export_response_markdown"))
        .on_click(&theme, move |_, window, cx| {
            export(response_text.clone(), false, ix, window, cx)
        })
        .debug_selector(move || format!("export-response-{ix}"))
    });
    if align_right {
        // Right-aligned footer: timestamp first, then actions.
        if let Some(stamp) = stamp {
            footer = footer.child(stamp);
        }
        footer = footer.children(rewind_button).child(button);
    } else {
        footer = footer
            .child(button)
            .children(regenerate_button)
            .children(export_button)
            .children(pdf_button)
            .children(rewind_button);
        if let Some(stamp) = stamp {
            footer = footer.child(stamp);
        }
    }
    if let Some(metric) = usage_metric(usage, generation, ix, theme, hovered_usage) {
        footer = footer.child(metric);
    }
    footer
}

/// The footer metric's resting text: tokens in and out, nothing else. Cache
/// share, cost and output rate are the hover card's ([`usage_breakdown_card`]
/// lists each), so a settled answer ends in one short quiet readout instead
/// of a line of statistics under every response.
fn footer_metric_label(usage: &MessageUsage) -> String {
    format!(
        "↑{} ↓{}",
        format_tokens(usage.input),
        format_tokens(usage.output)
    )
}

/// Compact `↑in ↓out` footer metric with a hover breakdown card (input,
/// output, cache, total, rate and cost). `None` when the turn has no reported
/// usage, so the footer stays clean.
fn usage_metric(
    usage: Option<MessageUsage>,
    generation: Option<Duration>,
    ix: usize,
    theme: Theme,
    hovered_usage: Rc<Cell<Option<usize>>>,
) -> Option<AnyElement> {
    let usage = usage?;
    let hovered = hovered_usage.get() == Some(ix);
    let label = footer_metric_label(&usage);
    let mut metric = div()
        .id(ElementId::NamedInteger("usage-metric".into(), ix as u64))
        .relative()
        .ml(DynamicSpacing::Base06.px(&theme))
        .h(FOOTER_BUTTON.height(&theme))
        .flex()
        .items_center()
        .text_size(TextSize::Small.px(&theme))
        .line_height(BufferLineHeight::Standard.relative())
        .text_color(theme.text_muted)
        .child(label)
        .on_hover(move |is_hovered, _, cx| {
            let next = if *is_hovered { Some(ix) } else { None };
            if hovered_usage.get() != next {
                hovered_usage.set(next);
                cx.refresh_windows();
            }
        });
    if hovered {
        metric = metric.child(
            div()
                .absolute()
                .bottom_full()
                .left_0()
                .mb(popover::MENU_OFFSET)
                .child(deferred(usage_breakdown_card(&usage, generation, theme))),
        );
    }
    Some(metric.into_any_element())
}

/// Hover card: the full per-turn token/cache/cost breakdown behind the
/// compact footer metric.
fn usage_breakdown_card(
    usage: &MessageUsage,
    generation: Option<Duration>,
    theme: Theme,
) -> AnyElement {
    let theme = theme.for_floating();
    let cost = usage
        .cost
        .map(format_message_cost)
        .unwrap_or_else(|| "—".into());
    div()
        .w(px(224.))
        .elevation_2(&theme)
        .px(DynamicSpacing::Base12.px(&theme))
        .py(DynamicSpacing::Base08.px(&theme))
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base06.px(&theme))
        .child(
            div()
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .child(tr!("transcript_view.message_usage")),
        )
        .child(usage_metric_row(
            "icons/usage-input.svg",
            tr!("transcript.input"),
            format_tokens(usage.input),
            theme,
        ))
        .child(usage_metric_row(
            "icons/usage-output.svg",
            tr!("transcript.output"),
            format_tokens(usage.output),
            theme,
        ))
        .child(usage_metric_row(
            "icons/cache-read.svg",
            tr!("transcript.cache_read"),
            cache_read_label(usage),
            theme,
        ))
        .child(usage_metric_row(
            "icons/cache-write.svg",
            tr!("transcript.cache_write"),
            format_tokens(usage.cache_write),
            theme,
        ))
        .child(div().w_full().h(px(1.)).bg(theme.hairline()))
        .child(usage_metric_row(
            "icons/usage-total.svg",
            tr!("transcript.total"),
            format_tokens(usage.total),
            theme,
        ))
        .children(generation_tps(usage, generation).map(|tps| {
            usage_metric_row(
                "icons/usage-output.svg",
                tr!("transcript_view.rate"),
                tr!("transcript_view.tps_value", rate = format_tps(tps)),
                theme,
            )
        }))
        .child(usage_metric_row(
            "icons/usage-cost.svg",
            "Cost",
            cost,
            theme,
        ))
        .into_any_element()
}

fn usage_metric_row(
    icon_path: &'static str,
    label: impl Into<SharedString>,
    value: String,
    theme: Theme,
) -> impl IntoElement {
    let label = label.into();
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .child(glyph(
            icon_path,
            IconSize::Small.px(&theme),
            theme.text_muted,
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_primary)
                .whitespace_nowrap()
                .child(value),
        )
}

/// `40.0K · 89% hit` for the cache-read row: the token count plus the
/// provider cache hit rate over prompt tokens (`None` when the prompt was
/// empty, so no meaningless `0%`).
fn cache_read_label(usage: &MessageUsage) -> String {
    let tokens = format_tokens(usage.cache_read);
    match usage.cache_read_percent() {
        Some(percent) => tr!(
            "transcript_view.hit_share",
            tokens = tokens,
            percent = hit_percent_label(percent)
        ),
        None => tokens,
    }
}

/// Per-message costs are usually fractions of a cent, so show four decimals
/// below one cent rather than collapsing every row to `<$0.01`.
fn format_message_cost(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        "$0.00".into()
    } else if cost < 0.01 {
        format!("${cost:.4}")
    } else if cost < 100.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.0}")
    }
}

/// Local `HH:MM` for an epoch-millis stamp; `None` when it cannot be resolved.
fn format_time(millis: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

fn glyph(path: &'static str, size: impl Into<Pixels>, color: Hsla) -> impl IntoElement {
    // The shared icon carries the button hover ink-lift, so every control in
    // the transcript that opts into `BUTTON_GROUP` brightens its glyph.
    crate::ui::prelude::icon(path, size, color)
}

fn fold_label(elapsed: Option<Duration>) -> String {
    match elapsed {
        Some(duration) => tr!(
            "transcript_view.worked_for",
            duration = format_duration(duration)
        ),
        None => tr!("transcript.worked"),
    }
}

/// Spoken duration units: `5 minutes 41 seconds`.
fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs().max(1);
    if secs < 60 {
        return spoken_unit(secs, "s");
    }
    if secs < 3_600 {
        let minutes = secs / 60;
        let remaining = secs % 60;
        let first = spoken_unit(minutes, "m");
        return if remaining > 0 {
            format!("{} {}", first, spoken_unit(remaining, "s"))
        } else {
            first
        };
    }
    let hours = secs / 3_600;
    let minutes = (secs % 3_600) / 60;
    let first = spoken_unit(hours, "h");
    if minutes > 0 {
        format!("{} {}", first, spoken_unit(minutes, "m"))
    } else {
        first
    }
}

/// One spoken duration unit in the active locale: "1 second" / "7 minutes".
fn spoken_unit(count: u64, kind: &str) -> String {
    let word = if count == 1 {
        match kind {
            "s" => tr!("transcript_view.second"),
            "m" => tr!("transcript_view.minute"),
            _ => tr!("transcript_view.hour"),
        }
    } else {
        match kind {
            "s" => tr!("transcript_view.seconds"),
            "m" => tr!("transcript_view.minutes"),
            _ => tr!("transcript_view.hours"),
        }
    };
    format!("{} {}", count, word)
}

fn render_turn_fold(
    ix: usize,
    expanded: bool,
    elapsed: Option<Duration>,
    theme: Theme,
    expanded_turns: Rc<RefCell<HashSet<usize>>>,
    scroller: MessageScrollerState,
) -> impl IntoElement {
    let label = fold_label(elapsed);
    // A quiet, left-aligned disclosure at the head of the turn — the same
    // reading line as the activity group's summary row, not a centred divider
    // ruled across the column. The answer below stays the first thing read.
    div()
        .w_full()
        .h(px(24.))
        .flex()
        .items_center()
        .debug_selector(move || format!("turn-fold-{ix}"))
        .child(
            disclosure_toggle(ElementId::NamedInteger("turn-fold".into(), ix as u64), &theme, ButtonSize::Default)
            .child(label)
            .child(disclosure_chevron(
                format!("turn-fold-caret-{ix}"),
                expanded,
                IconSize::XSmall.px(&theme),
                theme.text_muted,
                &theme,
            ))
            .on_click(move |_, _, cx| {
                toggle_index(&expanded_turns, ix);
                scroller.remeasure_toggle(ix);
                cx.refresh_windows();
            }),
        )
}

fn working_wave_dots(theme: Theme, elapsed_ms: u128) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base03.px(&theme))
        .children((0..3).map(move |i| {
            let phase = ((elapsed_ms / 180) + i as u128 * 2) % 6;
            let on = phase < 3;
            div()
                .size(px(4.))
                .rounded_full()
                .bg(if on { theme.accent } else { theme.border })
        }))
}

/// Reasoning is named in the live indicator; tool details already appear in
/// the activity group above and should not be repeated here.
fn working_activity_label(step: &Step) -> Option<String> {
    if let Some(tool) = step.tools.last() {
        // While a child runs, the parent's own turn is blocked, so this line is
        // the user's main signal: say what the child is doing (§9.5).
        if let Some(run) = crate::subagent::SubagentRun::from_tool(tool) {
            return match run.live_activity()? {
                crate::subagent::Activity::Agent { agent, action } => Some(tr!(
                    "transcript_view.subagent_working_one",
                    agent = agent,
                    action = action
                        .map(str::to_string)
                        .unwrap_or_else(|| tr!("transcript_view.subagent_thinking"))
                )),
                crate::subagent::Activity::Agents(count) => Some(tr!(
                    "transcript_view.subagent_working_agents",
                    count = count
                )),
            };
        }
        return None;
    }
    // Reasoning is only the current activity while the step has no answer
    // text yet; once the model is writing, the thinking phase is over.
    if step.has_thinking() && step.text.trim().is_empty() {
        return Some(tr!("transcript_view.thinking_ellipsis"));
    }
    None
}

/// Quiet end-of-turn marker for a cancelled generation: a stop glyph and
/// "Stopped" in the meta color. Sits where the working indicator was.
fn render_stopped_marker(theme: Theme) -> impl IntoElement {
    div()
        .h(px(22.))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .child(glyph(
            "icons/stop.svg",
            IconSize::XSmall.px(&theme),
            theme.text_muted,
        ))
        .child(
            div()
                .text_size(TextSize::Default.px(&theme))
                .line_height(theme.ui_px(18.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted)
                .child(tr!("transcript_view.stopped")),
        )
}

fn render_working_indicator(
    elapsed: Duration,
    activity: Option<String>,
    tps: Option<f64>,
    theme: Theme,
) -> impl IntoElement {
    // Keep elapsed time visible during long-running work; the tool group
    // above carries its details. Output rate rides alongside as `· 42 tok/s`.
    let timing = match tps {
        Some(tps) => tr!(
            "transcript_view.working_for_with_rate",
            duration = format_working_elapsed(elapsed),
            rate = format_tps(tps)
        ),
        None => tr!(
            "transcript_view.working_for",
            duration = format_working_elapsed(elapsed)
        ),
    };
    let label = match activity {
        Some(activity) => format!("{activity} · {timing}"),
        None => timing,
    };
    let label_size = theme.ui_px(13.5);
    let label_line = theme.ui_px(18.);
    // The live label carries the sidebar's running-session shimmer — the same
    // accent band sweeping across the ink. Reduce-motion keeps the accent
    // signal without the perpetual sweep.
    let label_el: AnyElement = if theme.reduce_motion() {
        div()
            .min_w_0()
            .truncate()
            .text_size(label_size)
            .line_height(label_line)
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.accent_text)
            .child(label)
            .into_any_element()
    } else {
        ShimmerText::new(label, theme.text_muted, theme.accent)
            .with_animation(
                ElementId::NamedInteger("working-shimmer".into(), 0),
                Animation::new(looping::SHIMMER).repeat(),
                |mut text, delta| {
                    text.phase = delta;
                    text
                },
            )
            .into_any_element()
    };
    div()
        // The row needs a definite width: the shimmer paints at `width: 100%`
        // of its wrapper, so an indefinite (shrink-to-fit) row would collapse
        // the label — timer and all — to nothing.
        .debug_selector(|| "working-indicator".to_string())
        .w_full()
        .h(px(22.))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .child(working_wave_dots(theme, elapsed.as_millis()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(label_size)
                .line_height(label_line)
                .font_weight(FontWeight::MEDIUM)
                .child(label_el),
        )
}

/// Compact working-elapsed form: `12s` / `5m 41s` / `1h 2m`.
fn format_working_elapsed(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs < 3_600 {
        let minutes = secs / 60;
        let remaining = secs % 60;
        return if remaining > 0 {
            format!("{minutes}m {remaining}s")
        } else {
            format!("{minutes}m")
        };
    }
    let hours = secs / 3_600;
    let minutes = (secs % 3_600) / 60;
    if minutes > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{hours}h")
    }
}

/// Output tokens a streaming row has produced so far: the provider's latest
/// cumulative `usage.output` when it reports one, else a `chars/4` estimate
/// over the live text (reasoning included — reasoning is a subset of the
/// provider's output).
fn streamed_output_tokens(message: &ChatMessage) -> u64 {
    if let Some(usage) = message.usage() {
        if usage.output > 0 {
            return usage.output;
        }
    }
    let chars: usize = message
        .steps
        .iter()
        .map(|step| step.text.chars().count() + step.thinking.chars().count())
        .sum();
    (chars / 4) as u64
}

/// The denominator for a streaming turn's rate. Settled steps contribute
/// pi's `durationMs` (or their client fallback); the step still streaming
/// contributes the time since its own request began. The numerator
/// ([`streamed_output_tokens`]) is turn-cumulative, so the clock must be too
/// — otherwise a step after a tool call would divide the whole run's tokens
/// by only its own elapsed time.
fn live_generation_clock(
    message: &ChatMessage,
    streaming_elapsed: Option<Duration>,
) -> Option<Duration> {
    let last = message.steps.len().checked_sub(1)?;
    let mut total = Duration::ZERO;
    let mut any = false;
    for (ix, step) in message.steps.iter().enumerate() {
        let clock = if ix == last {
            streaming_elapsed.or(step.generation_time)
        } else {
            step.duration.or(step.generation_time)
        };
        if let Some(clock) = clock {
            total += clock;
            any = true;
        }
    }
    any.then_some(total)
}

/// Tokens per second for a streaming row, or `None` before a rate is
/// meaningful (under a second of the turn elapsed, or no output yet). The
/// caller passes the turn's request clock (`turn_start`) — the same basis as
/// pi's settled `durationMs` — so the two figures agree.
fn streaming_tps(message: &ChatMessage, elapsed: Option<Duration>) -> Option<f64> {
    let elapsed = elapsed?;
    let secs = elapsed.as_secs_f64();
    if secs < 1.0 {
        return None;
    }
    let tokens = streamed_output_tokens(message);
    (tokens > 0).then(|| tokens as f64 / secs)
}

/// Settled output rate: output tokens over pi's measured call duration
/// (its `durationMs`, or the client-measured fallback) — prefill plus
/// decode. `None` when there is no measurable rate.
fn generation_tps(usage: &MessageUsage, generation: Option<Duration>) -> Option<f64> {
    let secs = generation?.as_secs_f64();
    if secs < 1.0 || usage.output == 0 {
        return None;
    }
    Some(usage.output as f64 / secs)
}

/// Compact rate label: whole numbers at 10+ (`42`), one decimal below
/// (`7.4`).
fn format_tps(tps: f64) -> String {
    if !tps.is_finite() || tps <= 0.0 {
        return "0".into();
    }
    if tps >= 10.0 {
        format!("{tps:.0}")
    } else {
        format!("{tps:.1}")
    }
}

/// The URL a fetch-style tool was invoked with. `None` for other tools.
fn tool_url(tool: &ToolCall) -> Option<String> {
    if !matches!(
        tool.name.as_str(),
        "web_fetch" | "webfetch" | "fetch" | "open_url" | "browse"
    ) {
        return None;
    }
    tool.args
        .as_ref()?
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The query a web-search tool was invoked with. `None` for other tools.
fn tool_search_query(tool: &ToolCall) -> Option<String> {
    if !matches!(
        tool.name.as_str(),
        "web_search" | "websearch" | "search_web" | "browse"
    ) {
        return None;
    }
    tool.args
        .as_ref()?
        .get("query")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A URL as it reads in a card header: scheme and a leading `www.` dropped.
fn display_url(url: &str) -> &str {
    let url = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    url.strip_prefix("www.").unwrap_or(url)
}

/// A text `read` result taken apart for display: the lines pi returned
/// (without its model-facing continuation note), where they start, and how
/// long the file is when the note says so.
#[derive(Debug, Clone, PartialEq)]
struct ReadListing {
    /// The file's lines exactly as read — what Copy puts on the clipboard.
    code: String,
    /// `code` with the indentation every non-blank line shares removed, so a
    /// slice from deep inside a block starts at the left edge.
    display: String,
    /// 1-based number of the first line shown.
    first_line: usize,
    /// 1-based number of the last line shown.
    last_line: usize,
    /// The file's line count, when pi's note reports it (a partial read).
    total: Option<usize>,
}

impl ReadListing {
    /// Whether the header should name the range: only a slice of the file is
    /// news — a whole-file read is just the file.
    fn is_partial(&self) -> bool {
        self.first_line > 1 || self.total.is_some_and(|total| total > self.last_line)
    }
}

thread_local! {
    /// Bounded per-call memo: a card repaints every frame, and the header and
    /// the open detail both ask, so the split and dedent run once per result.
    static READ_LISTING_CACHE: RefCell<HashMap<u64, Option<Rc<ReadListing>>>> =
        RefCell::new(HashMap::new());
}

/// The listing for a finished text `read`, or `None` for anything else (an
/// image read, an error, a tool still running, another tool).
fn read_listing(tool: &ToolCall) -> Option<Rc<ReadListing>> {
    if tool.name != "read" || tool.failed || tool.output.is_none() {
        return None;
    }
    // A call's result is final once it lands, so its id names it; without
    // an id there is nothing stable to key on and the listing is rebuilt.
    let Some(id) = tool.id.as_deref() else {
        return build_read_listing(tool).map(Rc::new);
    };
    let key = {
        let mut hasher = DefaultHasher::new();
        id.hash(&mut hasher);
        tool.path.hash(&mut hasher);
        hasher.finish()
    };
    READ_LISTING_CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&key) {
            return hit.clone();
        }
        let listing = build_read_listing(tool).map(Rc::new);
        let mut cache = cache.borrow_mut();
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, listing.clone());
        listing
    })
}

fn build_read_listing(tool: &ToolCall) -> Option<ReadListing> {
    if tool.name != "read" || tool.failed {
        return None;
    }
    let output = tool.output.as_ref()?;
    let text = match output.get("content").and_then(Value::as_array) {
        Some(_) => crate::transcript::tool_result_output(output)?,
        None => output.clone(),
    };
    let text = text.as_str()?;
    // pi appends `\n\n[Showing lines A-B of T. Use offset=N to continue.]` or
    // `\n\n[R more lines in file. Use offset=N to continue.]`: an
    // instruction to the model, not file content.
    let (code, note) = match text.rfind("\n\n[") {
        Some(at) if text.ends_with(']') && text[at..].contains("offset=") => {
            (&text[..at], Some(&text[at + 3..text.len() - 1]))
        }
        _ => (text, None),
    };
    // A single bracketed line is pi's own notice (a line too long to read).
    if code.trim().is_empty() || (code.starts_with('[') && code.ends_with(']') && !code.contains('\n')) {
        return None;
    }
    let first_line = tool
        .args
        .as_ref()
        .and_then(|args| args.get("offset"))
        .and_then(Value::as_u64)
        .map_or(1, |offset| offset.max(1) as usize);
    let count = code.split('\n').count();
    let last_line = first_line + count - 1;
    let leading_number = |text: &str| -> Option<usize> {
        let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let total = note.and_then(|note| {
        if let Some(rest) = note.strip_prefix("Showing lines ") {
            rest.split_once(" of ").and_then(|(_, tail)| leading_number(tail))
        } else {
            leading_number(note).map(|remaining| last_line + remaining)
        }
    });
    Some(ReadListing {
        code: code.to_string(),
        display: dedent(code),
        first_line,
        last_line,
        total,
    })
}

/// "lines 900–1029", or "lines 900–1029 of 1412" when the file length is known.
fn read_range_label(listing: &ReadListing) -> String {
    match listing.total {
        Some(total) => tr!(
            "transcript_view.read_range_of",
            start = listing.first_line,
            end = listing.last_line,
            total = total
        ),
        None => tr!(
            "transcript_view.read_range",
            start = listing.first_line,
            end = listing.last_line
        ),
    }
}

/// `text` without the leading whitespace every non-blank line shares.
fn dedent(text: &str) -> String {
    let indent = text
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    if indent == 0 {
        return text.to_string();
    }
    text.split('\n')
        .map(|line| line.get(indent..).unwrap_or_else(|| line.trim_start_matches([' ', '\t'])))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Syntax for a read file, from its extension (or a bare `Dockerfile` /
/// `Makefile` name).
fn path_lang(path: &str) -> Option<highlight::Lang> {
    let path = Path::new(path);
    path.extension()
        .or_else(|| path.file_name())
        .and_then(|tag| tag.to_str())
        .and_then(highlight::lang_for_tag)
}

/// File-content tools whose header preview is one file path — the tools
/// that get the file's devicon.
fn file_preview_path(tool: &ToolCall) -> Option<&str> {
    match tool.name.as_str() {
        "read" | "view" | "edit" | "write" => tool.path.as_deref(),
        _ => None,
    }
}

fn activity_preview(tool: &ToolCall) -> String {
    if let Some(path) = &tool.path {
        return path.clone();
    }
    // A fetch tool's arguments JSON would show `{"url":"…"}` and a search
    // tool's `{"query":"…"}`; the URL/query itself is the fact to show.
    if let Some(url) = tool_url(tool) {
        return display_url(&url).to_string();
    }
    if let Some(query) = tool_search_query(tool) {
        return query;
    }
    // The codemode tool takes a JavaScript source string; show its first
    // non-empty line like a command preview instead of the raw JSON args.
    if tool.name == "codemode" {
        if let Some(code) = tool
            .args
            .as_ref()
            .and_then(|args| args.get("code"))
            .and_then(Value::as_str)
        {
            let first = code
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("");
            return snippet(first.trim(), HEADER_PREVIEW_CAP);
        }
    }
    // A command tool's pi summary is the raw JSON arguments; show the shell
    // command itself in the header instead of `{"command":"…"}`.
    let summary = tool_command(tool).unwrap_or_else(|| tool.summary.clone());
    // Headers are single-line. A literal newline in a heredoc would make
    // the fixed-height preview paint several clipped lines; full arguments
    // and copy still use the original command.
    snippet(&summary, HEADER_PREVIEW_CAP)
}

/// Upper bound on a tool header's preview, in graphemes. It only bounds the
/// text handed to the shaper; the visible cut is the row's own ellipsis at
/// its painted width, so a wide window shows the whole command.
const HEADER_PREVIEW_CAP: usize = 400;

/// The shell command a command-running tool was invoked with, when the tool
/// carries one in its arguments. `None` for edit/read/other tools.
fn tool_command(tool: &ToolCall) -> Option<String> {
    if !matches!(
        tool.name.as_str(),
        "bash" | "shell" | "terminal" | "exec" | "run"
    ) {
        return None;
    }
    tool.args
        .as_ref()?
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A command's header preview without its boilerplate prelude: a leading
/// `cd <dir> &&` (or `;`) whose `<dir>` is the session workspace, and leading
/// `export NAME=value` clauses. Agents repeat both on every call, so they
/// filled the truncated header and every row looked the same. A `cd`
/// anywhere else is kept — where a command ran is a fact. Never strips the
/// command to nothing, and stops at the first clause it cannot read safely.
/// The byte length of a leading `path:line:` (or `path:line:col:`) location,
/// as grep, rg and compilers print it, so the location can be dimmed and the
/// matched text lead. The path must look like one (it has a `/` or a `.`),
/// so a prose line such as `error:12: …` is left alone.
fn location_prefix_len(line: &str) -> Option<usize> {
    let path_end = line.find(':')?;
    let path = &line[..path_end];
    if path.is_empty()
        || path.contains(char::is_whitespace)
        || !(path.contains('/') || path.contains('.'))
    {
        return None;
    }
    let mut end = path_end + 1;
    let mut numbers = 0;
    while numbers < 2 {
        let digits = line[end..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || line.as_bytes().get(end + digits) != Some(&b':') {
            break;
        }
        end += digits + 1;
        numbers += 1;
    }
    (numbers > 0).then_some(end)
}

fn command_preview(command: &str, workspace: Option<&Path>) -> String {
    let workspace = workspace
        .map(|root| root.to_string_lossy().trim_end_matches('/').to_string())
        .filter(|root| !root.is_empty());
    let mut rest = command.trim_start();
    loop {
        // The clause ends at the first `&&` or `;`.
        let cut = [rest.find("&&").map(|at| (at, 2)), rest.find(';').map(|at| (at, 1))]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| *at);
        let Some((at, sep)) = cut else { break };
        let clause = rest[..at].trim();
        let after = rest[at + sep..].trim_start();
        // A quote that the clause does not close may hide the separator.
        let balanced = clause.matches('"').count().is_multiple_of(2)
            && clause.matches('\'').count().is_multiple_of(2);
        if after.is_empty() || !balanced {
            break;
        }
        let strip = if let Some(dir) = clause.strip_prefix("cd ") {
            let dir = dir.trim().trim_matches(|c| c == '"' || c == '\'');
            let dir = dir.trim_end_matches('/');
            workspace.as_deref().is_some_and(|root| dir == root)
        } else if let Some(assign) = clause.strip_prefix("export ") {
            assign
                .split_once('=')
                .is_some_and(|(name, _)| is_env_name(name.trim()))
        } else {
            false
        };
        if !strip {
            break;
        }
        rest = after;
    }
    rest.to_string()
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// The collapsed header's glimpse of a thought: its first non-empty line,
/// stripped of Markdown heading/emphasis marks and cut at the first sentence
/// end. `None` for empty reasoning.
/// Split reasoning text into trimmed paragraphs, dropping leading/trailing
/// whitespace and collapsing consecutive blank lines so expanded thoughts do
/// not paint blank vertical gaps.
fn normalize_thinking_paragraphs(thinking: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = Vec::new();
    for line in thinking.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.trim().is_empty() {
            if !current.is_empty() {
                paragraphs.push(current.join("\n"));
                current.clear();
            }
        } else {
            current.push(trimmed_end);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current.join("\n"));
    }
    paragraphs
}

fn thought_preview(thinking: &str) -> Option<String> {
    let line = thinking
        .lines()
        .map(|line| line.trim().trim_start_matches('#').trim())
        .find(|line| !line.is_empty())?;
    let plain = line.replace("**", "").replace('`', "");
    let plain = plain.trim();
    let sentence = plain
        .match_indices(". ")
        .next()
        .map_or(plain, |(at, _)| &plain[..=at]);
    (!sentence.is_empty()).then(|| snippet(sentence, HEADER_PREVIEW_CAP))
}

fn render_line_delta(added: u64, removed: u64, theme: Theme, size: f32) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .text_size(theme.ui_px(size))
        .line_height(theme.ui_px(size + 3.))
        .child(
            div()
                .flex_none()
                .text_color(theme.success)
                .child(format!("+{added}")),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme.error)
                .child(format!("-{removed}")),
        )
}

// ── Markdown ────────────────────────────────────────────────────────────────
// Markdown styling: 14px/22px body, 0.9rem rhythm between blocks,
// h1/h2/h3 at 20/18/16px semibold, `ml-5` lists with hanging indents,
// `border-l-2` blockquotes, mono inline-code chips, rounded pre blocks,
// and clickable underlined links.

/// Flattened inline runs: `(text, runs, links, autolink marks)`. Each link
/// is a `(byte range, url)` pair into the body; each mark is the byte range
/// of an autolink's arrow glyph.
type InlineRuns = (
    SharedString,
    Vec<TextRun>,
    Vec<(Range<usize>, String)>,
    Vec<Range<usize>>,
);

/// One styled inline span produced by [`parse_inline`].
#[derive(Clone, Default)]
struct InlineSpan {
    text: String,
    bold: bool,
    italic: bool,
    strikethrough: bool,
    code: bool,
    link: Option<String>,
    /// A bare URL the parser recognized, as opposed to a `[label](url)`
    /// link. Autolinks get an external-link mark in the rendered text.
    autolink: bool,
}

fn flush_span(spans: &mut Vec<InlineSpan>, current: &mut InlineSpan) {
    if !current.text.is_empty() {
        spans.push(std::mem::take(current));
    }
}

/// The end index (exclusive) of a bare `http://` or `https://` URL starting
/// at `start`, or `None` when the text there is not a URL. The scan stops at
/// whitespace, `<`, and `>`; trailing sentence punctuation, emphasis markers,
/// and closing brackets with no opener inside the URL are left for the prose.
fn autolink_end(chars: &[char], start: usize) -> Option<usize> {
    let tail = &chars[start..];
    if !tail.starts_with(&['h', 't', 't', 'p', 's', ':', '/', '/'])
        && !tail.starts_with(&['h', 't', 't', 'p', ':', '/', '/'])
    {
        return None;
    }
    let mut end = start;
    while end < chars.len() && !chars[end].is_whitespace() && chars[end] != '<' && chars[end] != '>'
    {
        end += 1;
    }
    while end > start {
        let last = chars[end - 1];
        let trim = matches!(
            last,
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '*' | '_' | '~'
        ) || (matches!(last, ')' | ']' | '}') && {
            let opener = match last {
                ')' => '(',
                ']' => '[',
                _ => '{',
            };
            let opens = chars[start..end].iter().filter(|&&c| c == opener).count();
            let closes = chars[start..end].iter().filter(|&&c| c == last).count();
            closes > opens
        });
        if !trim {
            break;
        }
        end -= 1;
    }
    (end > start).then_some(end)
}

pub(crate) type FileLinkHandler = Rc<dyn Fn(String, FileLinkAction, &mut App)>;

thread_local! {
    static FILE_LINK_HANDLER: RefCell<Option<FileLinkHandler>> = const { RefCell::new(None) };
}

/// Bind the origin for this render. The transcript captures the handler before
/// its virtual rows paint, and link events can use it after a session switch.
pub(crate) fn with_file_link_handler<T>(handler: FileLinkHandler, render: impl FnOnce() -> T) -> T {
    struct Restore(Option<FileLinkHandler>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FILE_LINK_HANDLER.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(FILE_LINK_HANDLER.with(|slot| slot.replace(Some(handler))));
    render()
}

fn open_markdown_text_link(target: &str, handler: Option<&FileLinkHandler>, cx: &mut App) {
    match markdown_links::classify(target) {
        MarkdownLink::External(url) if url.starts_with("//") => cx.open_url(&format!("https:{url}")),
        MarkdownLink::External(url) => cx.open_url(url),
        MarkdownLink::File(path) => {
            if let Some(handler) = handler {
                handler(path.to_owned(), FileLinkAction::Open, cx);
                return;
            }
            let app = cx.try_global::<crate::main_window::Shell>()
                .and_then(|shell| shell.0.borrow().clone());
            if let Some(app) = app {
                app.update(cx, |app, cx| {
                    app.open_document_file_link(path.to_owned(), FileLinkAction::Open, None, cx);
                });
            }
        }
        MarkdownLink::Inert => {}
    }
}

/// Allow spaces and balanced parentheses in paths. Angle brackets delimit
/// a destination whose literal parentheses need not balance.
fn markdown_destination(chars: &[char], start: usize) -> Option<(String, usize)> {
    let angled = chars.get(start) == Some(&'<');
    let mut cursor = start + usize::from(angled);
    let mut nesting = 0;
    let mut target = String::new();
    while let Some(&ch) = chars.get(cursor) {
        match ch {
            '\n' => return None,
            '>' if angled && chars.get(cursor + 1) == Some(&')') => {
                return Some((format!("<{target}>"), cursor + 1));
            }
            ')' if !angled && nesting == 0 => return Some((target, cursor)),
            '(' if !angled => nesting += 1,
            ')' if !angled => nesting -= 1,
            '\\' if chars.get(cursor + 1).is_some_and(|ch| matches!(ch, '(' | ')' | '<' | '>')) => {
                cursor += 1;
                target.push(chars[cursor]);
                cursor += 1;
                continue;
            }
            _ => {}
        }
        target.push(ch);
        cursor += 1;
    }
    None
}

/// Parse GFM inline syntax, including links and bare HTTP(S) URLs.
fn parse_inline(text: &str) -> Vec<InlineSpan> {
    let mut spans: Vec<InlineSpan> = Vec::new();
    let mut current = InlineSpan::default();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '\\' if i + 1 < chars.len() && "*_`~[]".contains(chars[i + 1]) => {
                current.text.push(chars[i + 1]);
                i += 2;
            }
            '`' => match (i + 1..chars.len()).find(|&j| chars[j] == '`') {
                Some(close) => {
                    flush_span(&mut spans, &mut current);
                    spans.push(InlineSpan {
                        text: chars[i + 1..close].iter().collect(),
                        code: true,
                        bold: current.bold,
                        ..InlineSpan::default()
                    });
                    i = close + 1;
                }
                None => {
                    current.text.push('`');
                    i += 1;
                }
            },
            '*' if i + 1 < chars.len() && chars[i + 1] == '*' => {
                flush_span(&mut spans, &mut current);
                current.bold = !current.bold;
                i += 2;
            }
            '_' if i + 1 < chars.len()
                && chars[i + 1] == '_'
                && (i == 0 || !chars[i - 1].is_alphanumeric()) =>
            {
                flush_span(&mut spans, &mut current);
                current.bold = !current.bold;
                i += 2;
            }
            '~' if i + 1 < chars.len() && chars[i + 1] == '~' => {
                flush_span(&mut spans, &mut current);
                current.strikethrough = !current.strikethrough;
                i += 2;
            }
            '*' => {
                // Italic: an opening `*` needs a non-space next char, a
                // closing one a non-space previous char.
                let opens = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
                let closes = i > 0 && !chars[i - 1].is_whitespace();
                if (current.italic && closes) || (!current.italic && opens) {
                    flush_span(&mut spans, &mut current);
                    current.italic = !current.italic;
                } else {
                    current.text.push('*');
                }
                i += 1;
            }
            '_' if i == 0 || !chars[i - 1].is_alphanumeric() => {
                let opens = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
                let closes = i > 0 && !chars[i - 1].is_whitespace();
                if (current.italic && closes) || (!current.italic && opens) {
                    flush_span(&mut spans, &mut current);
                    current.italic = !current.italic;
                } else {
                    current.text.push('_');
                }
                i += 1;
            }
            '[' => {
                // Try `[label](url)` — fall back to a literal `[`.
                let mut label_end = None;
                let mut j = i + 1;
                while j < chars.len() && chars[j] != '\n' {
                    if chars[j] == ']' && j + 1 < chars.len() && chars[j + 1] == '(' {
                        label_end = Some(j);
                        break;
                    }
                    j += 1;
                }
                let mut matched = false;
                if let Some(label_end) = label_end {
                    let start = label_end + 2;
                    if let Some((target, close)) = markdown_destination(&chars, start) {
                        flush_span(&mut spans, &mut current);
                        let mut span = current.clone();
                        span.text = chars[i + 1..label_end].iter().collect();
                        span.link = Some(target);
                        spans.push(span);
                        i = close + 1;
                        matched = true;
                    }
                }
                if !matched {
                    current.text.push('[');
                    i += 1;
                }
            }
            'h' => {
                // A bare URL is a link even without `[label](url)` syntax.
                if let Some(end) = autolink_end(&chars, i) {
                    // Capture the surrounding style before the flush resets
                    // it, so a URL inside `**bold**` stays bold.
                    let mut span = current.clone();
                    flush_span(&mut spans, &mut current);
                    span.text = chars[i..end].iter().collect();
                    span.link = Some(span.text.clone());
                    span.autolink = true;
                    spans.push(span);
                    i = end;
                } else {
                    current.text.push(ch);
                    i += 1;
                }
            }
            other => {
                current.text.push(other);
                i += 1;
            }
        }
    }
    flush_span(&mut spans, &mut current);
    spans
}

/// Build `(text, runs, links)` for a [`StyledText`] from inline spans. Each
/// link is a `(byte range, url)` pair into the flattened body.
fn inline_runs(
    spans: &[InlineSpan],
    base_weight: FontWeight,
    base_color: Hsla,
    theme: Theme,
) -> InlineRuns {
    let mut body = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();
    let mut marks: Vec<Range<usize>> = Vec::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let start = body.len();
        body.push_str(&span.text);
        // A bare URL wears an external-link mark so it reads as a link at a
        // glance: a gap, then the arrow the mark run carries. The whole mark
        // rides the link run, so clicking it opens the URL too. The arrow
        // gets its own run so the transcript can blank the font glyph and
        // paint the hugeicon arrow over it.
        if span.autolink {
            body.push(' ');
        }
        let len = body.len() - start;
        let mut font = ui_font();
        if span.code {
            font.family = theme::code_font_family();
            font.weight = FontWeight::NORMAL;
            font.style = FontStyle::Normal;
        } else {
            font.weight = if span.bold {
                FontWeight::BOLD
            } else {
                base_weight
            };
            font.style = if span.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
        }
        // Only links take the accent — they are the interactive token. Inline
        // code keeps the body ink and is marked by the mono face and its wash
        // instead; tinting it too made a code-heavy answer a field of accent
        // (violating DESIGN.md's One Accent Rule) and blurred it into links.
        let color = if span.link.is_some() {
            theme.accent_text
        } else {
            base_color
        };
        let run = TextRun {
            len,
            font,
            color,
            background_color: span.code.then_some(theme.inline_code_bg),
            underline: span.link.is_some().then(|| UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            }),
            strikethrough: span.strikethrough.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: None,
            }),
        };
        if span.autolink {
            let mark_start = body.len();
            body.push_str(AUTOLINK_ARROW);
            marks.push(mark_start..body.len());
            runs.push(run.clone());
            runs.push(TextRun {
                len: body.len() - mark_start,
                ..run
            });
        } else {
            runs.push(run);
        }
        if let Some(url) = &span.link {
            links.push((start..body.len(), url.clone()));
        }
    }
    (body.into(), runs, links, marks)
}

/// Highlight colour literals in place. Text and byte offsets never change,
/// so wrapping, selection, streaming and links keep their original layout.
fn highlight_color_values(
    body: &str,
    runs: Vec<TextRun>,
    mut links: Vec<(Range<usize>, String)>,
    live: bool,
    theme: Theme,
) -> (Vec<TextRun>, Vec<(Range<usize>, String)>) {
    let found: Vec<_> = color_swatches::find(body, live)
        .into_iter()
        .filter(|m| {
            !links
                .iter()
                .any(|(r, _)| r.start < m.range.end && m.range.start < r.end)
        })
        .collect();
    for m in &found {
        links.push((
            m.range.clone(),
            format!("orbit-color-copy:{}", &body[m.range.clone()]),
        ));
    }
    let mut output = Vec::new();
    let mut offset = 0;
    for run in runs {
        let end = offset + run.len;
        let mut pos = offset;
        for m in &found {
            let start = m.range.start.max(offset);
            let stop = m.range.end.min(end);
            if start >= stop {
                continue;
            }
            if pos < start {
                output.push(TextRun {
                    len: start - pos,
                    ..run.clone()
                });
            }
            let surface: gpui::Rgba = run.background_color.unwrap_or(theme.background).into();
            let [r, g, b, a] = m.rgba;
            let alpha = f32::from(a) / 255.;
            let mix = |v: u8, base: f32| f32::from(v) / 255. * alpha + base * (1. - alpha);
            let color = gpui::Rgba {
                r: mix(r, surface.r),
                g: mix(g, surface.g),
                b: mix(b, surface.b),
                a: 1.,
            };
            let linear = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let luminance =
                0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b);
            let foreground = if luminance > 0.179 {
                gpui::rgb(0x000000)
            } else {
                gpui::rgb(0xffffff)
            };
            output.push(TextRun {
                len: stop - start,
                background_color: Some(color.into()),
                color: foreground.into(),
                ..run.clone()
            });
            pos = stop;
        }
        if pos < end {
            output.push(TextRun {
                len: end - pos,
                ..run
            });
        }
        offset = end;
    }
    (output, links)
}

/// Blank the font glyphs the autolink mark runs carry; [`paint_link_mark`]
/// draws the hugeicon arrow over that space instead. The run stays in the
/// text, so the click target and copied selection still cover the mark.
fn hide_autolink_marks(runs: Vec<TextRun>, marks: &[Range<usize>]) -> Vec<TextRun> {
    if marks.is_empty() {
        return runs;
    }
    let mut offset = 0usize;
    runs.into_iter()
        .map(|mut run| {
            let start = offset;
            offset += run.len;
            if marks
                .iter()
                .any(|mark| mark.start < offset && mark.end > start)
            {
                run.color = Hsla::transparent_black();
                run.underline = None;
            }
            run
        })
        .collect()
}

/// The north-east arrow a bare URL reserves after its gap. Kept as plain
/// Unicode in the text — the copied selection stays readable, unlike a
/// private-use glyph — while the transcript blanks the font's glyph and
/// paints the hugeicon arrow over it.
const AUTOLINK_ARROW: &str = "\u{2197}";

/// The window's default UI face (Zed's IBM Plex Sans), explicit for
/// [`TextRun`] construction.
fn ui_font() -> Font {
    Font {
        family: theme::ui_font_family(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// Paint only newly appended text with a short fade; the actual text and its
/// layout are never delayed. Existing text remains fully readable.
#[derive(Default)]
struct StreamFade {
    text: String,
    chunks: Vec<(Range<usize>, Instant)>,
    initialized: bool,
}

impl StreamFade {
    fn apply(&mut self, text: &str, runs: Vec<TextRun>, now: Instant) -> Vec<TextRun> {
        const FADE: Duration = Duration::from_millis(140);
        if self.text != text {
            let prefix = self
                .text
                .chars()
                .zip(text.chars())
                .take_while(|(a, b)| a == b)
                .map(|(ch, _)| ch.len_utf8())
                .sum::<usize>();
            self.chunks.retain_mut(|(range, _)| {
                range.end = range.end.min(prefix);
                range.start < range.end
            });
            if self.initialized && prefix < text.len() {
                self.chunks.push((prefix..text.len(), now));
            }
            self.text.clear();
            self.text.push_str(text);
            self.initialized = true;
        }
        self.chunks
            .retain(|(_, start)| now.saturating_duration_since(*start) < FADE);
        if self.chunks.is_empty() {
            return runs;
        }
        let mut output = Vec::new();
        let mut offset = 0;
        for run in runs {
            let end = offset + run.len;
            let mut pos = offset;
            while pos < end {
                let chunk = self.chunks.iter().find(|(range, _)| range.contains(&pos));
                let next = if let Some((range, _)) = chunk {
                    end.min(range.end)
                } else {
                    self.chunks
                        .iter()
                        .map(|(range, _)| range.start)
                        .filter(|start| *start > pos)
                        .min()
                        .unwrap_or(end)
                        .min(end)
                };
                let mut part = run.clone();
                part.len = next - pos;
                if let Some((_, start)) = chunk {
                    let t = (now.saturating_duration_since(*start).as_secs_f32()
                        / FADE.as_secs_f32())
                    .min(1.0);
                    part.color.a *= 0.55 + 0.45 * (1.0 - (1.0 - t).powi(2));
                }
                output.push(part);
                pos = next;
            }
            offset = end;
        }
        output
    }
}

/// A styled, word-wrapping paragraph. In the transcript the text is
/// selectable and links resolve through the panel's mouse handlers; outside
/// it (the skills viewer) the plain clickable [`InteractiveText`] is kept.
///
/// Line height must clear inline-code backgrounds: a tight 14/22 measure let
/// the next wrapped line (and the next block) paint through the previous one.
/// Inline code now paints as a chip fitted to the text ([`inline_code_chip`]),
/// so the wash no longer fills the whole line either way.
fn paragraph_text(
    text: &str,
    size: f32,
    line_height: f32,
    weight: FontWeight,
    color: Hsla,
    key: ElementId,
    theme: Theme,
) -> impl IntoElement {
    paragraph_text_live(text, size, line_height, weight, color, key, theme, false)
}

/// The shape inline code paints as (#168): the keycap's geometry — 4px
/// corners (`Radius::Small`) and a little side padding — over the existing
/// `inline_code_bg` wash, fitted to the text's height instead of filling the
/// line. Only runs with exactly that wash take it, so a text selection or a
/// colour swatch drawn as a run background keeps its plain rectangle.
pub(crate) fn inline_code_chip(theme: &Theme) -> gpui::TextBackgroundChip {
    gpui::TextBackgroundChip {
        color: theme.inline_code_bg,
        corner_radius: Radius::Small.px(theme),
        padding_x: DynamicSpacing::Base03.px(theme),
        padding_y: DynamicSpacing::Base01.px(theme),
    }
}

#[allow(clippy::too_many_arguments)]
fn paragraph_text_live(
    text: &str,
    size: f32,
    line_height: f32,
    weight: FontWeight,
    color: Hsla,
    key: ElementId,
    theme: Theme,
    live: bool,
) -> impl IntoElement {
    let spans = parse_inline(text);
    let (body, runs, links, marks) = inline_runs(&spans, weight, color, theme);
    let (runs, links) = if text_scope().is_some_and(|scope| scope.color_swatches) {
        highlight_color_values(body.as_ref(), runs, links, live, theme)
    } else {
        (runs, links)
    };
    let wrapper = div()
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .text_size(theme.ui_px(size))
        .line_height(theme.ui_px(line_height))
        .text_color(color);
    if let Some(scope) = text_scope() {
        // The font's arrow would pick a fallback/emoji face; the hugeicon
        // paints crisper and on-theme (see `paint_link_mark`).
        let mut runs = hide_autolink_marks(runs, &marks);
        if live && !theme.reduce_motion() {
            let mut state = scope.state.borrow_mut();
            let fade = state.stream_fades.entry(key.clone()).or_default();
            runs = fade.apply(body.as_ref(), runs, Instant::now());
        }
        let range = scope.state.borrow().range_for(&key, body.as_ref());
        let mut runs = highlight_runs(runs, range.clone(), theme.selection);
        // The colour literal may have black or white ink of its own. A text
        // selection must use the selection palette, not that literal's ink.
        if let Some(range) = range {
            let mut offset = 0;
            for run in &mut runs {
                let end = offset + run.len;
                if offset < range.end && end > range.start {
                    run.color = theme.selection_fg;
                }
                offset = end;
            }
        }
        let plain = body.clone();
        wrapper
            .child(
                SelectableText::new(
                    key,
                    StyledText::new(body)
                        .with_runs(runs)
                        .with_background_chips(inline_code_chip(&theme)),
                    plain,
                    links,
                    Some(scope),
                )
                .with_marks(marks, theme.accent_text, IconSize::Small.px(&theme)),
            )
            .into_any_element()
    } else {
        let file_links = FILE_LINK_HANDLER.with(|handler| handler.borrow().clone());
        let ranges: Vec<Range<usize>> = links.iter().map(|(range, _)| range.clone()).collect();
        wrapper
            .child(
                InteractiveText::new(
                    key,
                    StyledText::new(body)
                        .with_runs(runs)
                        .with_background_chips(inline_code_chip(&theme)),
                )
                .on_click(
                    ranges,
                    move |range_ix: usize, _, cx| {
                        if let Some((_, url)) = links.get(range_ix) {
                            open_markdown_text_link(url, file_links.as_ref(), cx);
                        }
                    },
                ),
            )
            .into_any_element()
    }
}

fn md_id(ix: usize, id_namespace: u64, block_ix: usize, sub: usize) -> ElementId {
    ElementId::NamedInteger(
        "md".into(),
        ((ix as u64) << 40)
            | ((id_namespace & 0xffff) << 24)
            | ((block_ix as u64) << 8)
            | sub as u64,
    )
}

// ── block model ─────────────────────────────────────────────────────────────

#[derive(Clone)]
enum Block {
    Paragraph(Vec<String>),
    Heading(u8, String),
    Code(Option<String>, Vec<String>),
    List(Vec<ListItem>),
    Quote(Vec<String>),
    /// GitHub-style alert (`> [!NOTE]` …): a labeled, tinted callout.
    Alert(AlertKind, Vec<String>),
    Rule,
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
        aligns: Vec<TableAlign>,
    },
    /// A standalone image: a Markdown `![alt](url)` line or an HTML
    /// `<img src="…">` tag. GitHub issue screenshots usually land on their
    /// own line, so the block model is enough to render them inline.
    Image {
        alt: String,
        url: String,
    },
}

/// GFM column alignment parsed from a table's delimiter row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TableAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TableAlign {
    fn text_align(self) -> TextAlign {
        match self {
            Self::Left => TextAlign::Left,
            Self::Center => TextAlign::Center,
            Self::Right => TextAlign::Right,
        }
    }
}

/// Kinds of GitHub alert blockquote (`> [!WARNING]` …). Each maps to one
/// semantic token color and one icon, so the family stays consistent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl AlertKind {
    fn label(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Note | Self::Important | Self::Warning => "icons/info.svg",
            Self::Tip => "icons/spark.svg",
            Self::Caution => "icons/stop.svg",
        }
    }

    fn color(self, theme: Theme) -> Hsla {
        match self {
            Self::Note | Self::Important => theme.accent_text,
            Self::Tip => theme.success,
            Self::Warning => theme.warning,
            Self::Caution => theme.error,
        }
    }
}

#[derive(Clone)]
struct ListItem {
    depth: usize,
    ordered: bool,
    number: u64,
    /// GFM task-list state: `Some(true)` checked, `Some(false)` open, `None`
    /// a plain item. Task items drop the bullet/number for a checkbox.
    checked: Option<bool>,
    text: String,
}

fn flush_paragraph(paragraph: &mut Vec<String>, blocks: &mut Vec<Block>) {
    if !paragraph.is_empty() {
        blocks.push(Block::Paragraph(std::mem::take(paragraph)));
    }
}

fn heading_line(trimmed: &str) -> Option<(u8, String)> {
    let level = trimmed.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&level) {
        if let Some(body) = trimmed[level..].strip_prefix(' ') {
            let body = body.trim();
            if !body.is_empty() {
                // Keep the real level; the renderer gives h4+ a smaller step
                // rather than flattening everything past h3 to one size.
                return Some((level as u8, body.to_string()));
            }
        }
    }
    None
}

fn is_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    match compact.chars().next() {
        Some(first @ ('-' | '*' | '_')) => {
            compact.len() >= 3 && compact.chars().all(|c| c == first)
        }
        _ => false,
    }
}

/// Parse a line that is solely an image into `(alt, url)`.
///
/// Handles Markdown `![alt](url "title")` (with optional `<…>` wrapping) and
/// the HTML `<img src="…">` form GitHub sometimes stores. Returns `None` for
/// a line that merely contains an image among other text, so prose is never
/// split mid-sentence.
fn image_line(trimmed: &str) -> Option<(String, String)> {
    let t = trimmed.trim();
    if let Some(rest) = t.strip_prefix("![") {
        let close = rest.find("](")?;
        let alt = rest[..close].to_string();
        let after = &rest[close + 2..];
        let end = after.find(')')?;
        // A title follows the URL after whitespace; the URL itself may be
        // wrapped in angle brackets (Markdown's escape for spaces).
        let raw = after[..end].trim();
        let url = raw
            .strip_prefix('<')
            .and_then(|rest| rest.split('>').next())
            .unwrap_or_else(|| raw.split_whitespace().next().unwrap_or(""));
        if !url.is_empty() {
            return Some((alt, normalize_image_url(url)));
        }
        return None;
    }
    if t.starts_with("<img") {
        let src = html_attr(t, "src")?;
        if !src.is_empty() {
            return Some((
                html_attr(t, "alt").unwrap_or_default(),
                normalize_image_url(&src),
            ));
        }
    }
    None
}

/// Rewrite GitHub's signed `private-user-images` CDN URL to the durable
/// `user-attachments` URL for the same asset.
///
/// A screenshot pasted into a comment is stored as
/// `private-user-images.githubusercontent.com/<user>/<asset>-<uuid>.<ext>?jwt=…`.
/// That JWT expires within minutes, and GitHub re-signs the URL only when it
/// renders the page itself — so the stored URL 404s for Orbit and the reply
/// shows the alt-text fallback. The durable URL is the same asset and never
/// expires: it is the form the issue/PR body itself uses.
fn normalize_image_url(url: &str) -> String {
    const SIGNED_HOST: &str = "https://private-user-images.githubusercontent.com/";
    let Some(rest) = url.strip_prefix(SIGNED_HOST) else {
        return url.to_string();
    };
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let file = path.rsplit('/').next().unwrap_or(path);
    // `<asset id>-<uuid>.<ext>`: the UUID half names the durable asset.
    let Some((_, stem)) = file.split_once('-') else {
        return url.to_string();
    };
    let uuid = stem.rsplit_once('.').map_or(stem, |(stem, _)| stem);
    if !is_uuid(uuid) {
        return url.to_string();
    }
    format!("https://github.com/user-attachments/assets/{uuid}")
}

/// `8-4-4-4-12` hex, the shape of GitHub's asset IDs.
fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(ix, byte)| match ix {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Read `name="value"` (single or double quoted) from a tag's source text.
fn html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let key = format!("{name}=");
    let start = lower.find(&key)? + key.len();
    let rest = &tag[start..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &rest[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

fn list_item_line(line: &str) -> Option<(usize, bool, u64, Option<bool>, String)> {
    let indent = line.len() - line.trim_start().len();
    let t = line.trim_start();
    let (ordered, number, body) = if let Some(rest) = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))
    {
        (false, 0u64, rest)
    } else {
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        let after = t[digits..]
            .strip_prefix(". ")
            .or_else(|| t[digits..].strip_prefix(") "))?;
        (true, t[..digits].parse().ok()?, after)
    };
    let (checked, body) = match task_status(body) {
        Some((checked, rest)) => (Some(checked), rest),
        None => (None, body),
    };
    Some((
        indent.div_ceil(2).min(2),
        ordered,
        number,
        checked,
        body.to_string(),
    ))
}

/// Strip a leading GFM task marker (`[ ] `, `[x] `, `[X] `) from an item's
/// body, returning its state and the remaining text.
fn task_status(body: &str) -> Option<(bool, &str)> {
    let rest = body.strip_prefix('[')?;
    let mut chars = rest.chars();
    let checked = match chars.next()? {
        ' ' => false,
        'x' | 'X' => true,
        _ => return None,
    };
    let after = &rest[1..];
    let after = after.strip_prefix(']')?;
    Some((checked, after.strip_prefix(' ').unwrap_or(after)))
}

fn split_table_row(line: &str) -> Vec<String> {
    let s = line.trim();
    let s = s.strip_prefix('|').unwrap_or(s);
    let s = s.strip_suffix('|').unwrap_or(s);
    s.split('|').map(|cell| cell.trim().to_string()).collect()
}

/// Parse a GFM delimiter row (`| --- | :--: | ---: |`) into per-column
/// alignment; `None` when the line is not a delimiter row.
fn table_aligns(trimmed: &str) -> Option<Vec<TableAlign>> {
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return None;
    }
    if !trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
        return None;
    }
    let cells = split_table_row(trimmed);
    if cells.is_empty() {
        return None;
    }
    Some(
        cells
            .iter()
            .map(|cell| {
                let left = cell.starts_with(':');
                let right = cell.ends_with(':');
                match (left, right) {
                    (true, true) => TableAlign::Center,
                    (false, true) => TableAlign::Right,
                    _ => TableAlign::Left,
                }
            })
            .collect(),
    )
}

/// GitHub alert marker on the first quoted line, e.g. `[!WARNING]`.
fn alert_marker(body: &[String]) -> Option<AlertKind> {
    let first = body.first()?.trim();
    let inner = first.strip_prefix("[!")?.strip_suffix(']')?;
    Some(match inner.trim().to_ascii_uppercase().as_str() {
        "NOTE" => AlertKind::Note,
        "TIP" => AlertKind::Tip,
        "IMPORTANT" => AlertKind::Important,
        "WARNING" => AlertKind::Warning,
        "CAUTION" => AlertKind::Caution,
        _ => return None,
    })
}

fn parse_blocks(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut paragraph: Vec<String> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            flush_paragraph(&mut paragraph, &mut blocks);
            let marker = &trimmed[..trimmed.len().min(3)];
            // The fence info string's first token is the language hint
            // (```rust, ```text, …) — it becomes the code block's chip.
            let language = trimmed[3..]
                .split_whitespace()
                .next()
                .filter(|lang| !lang.is_empty())
                .map(str::to_string);
            let mut body = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with(marker) {
                body.push(lines[i].to_string());
                i += 1;
            }
            i += 1; // closing fence (or EOF)
            blocks.push(Block::Code(language, body));
            continue;
        }

        if trimmed.is_empty() {
            flush_paragraph(&mut paragraph, &mut blocks);
            i += 1;
            continue;
        }

        if let Some((level, body)) = heading_line(trimmed) {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(level, body));
            i += 1;
            continue;
        }

        if is_rule(trimmed) {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        // A line that is only an image becomes its own block, so a screenshot
        // pasted under a heading actually paints instead of rendering as a
        // stray `!` and a link.
        if let Some((alt, url)) = image_line(trimmed) {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Image { alt, url });
            i += 1;
            continue;
        }

        if trimmed.contains('|') {
            if let Some(aligns) = lines
                .get(i + 1)
                .and_then(|separator| table_aligns(separator.trim()))
            {
                flush_paragraph(&mut paragraph, &mut blocks);
                let header = split_table_row(trimmed);
                i += 2;
                let mut rows = Vec::new();
                while i < lines.len() {
                    let row_line = lines[i].trim();
                    if row_line.is_empty() || !row_line.contains('|') {
                        break;
                    }
                    rows.push(split_table_row(row_line));
                    i += 1;
                }
                blocks.push(Block::Table {
                    header,
                    rows,
                    aligns,
                });
                continue;
            }
        }

        if trimmed.starts_with('>') {
            flush_paragraph(&mut paragraph, &mut blocks);
            let mut body = Vec::new();
            while i < lines.len() {
                match lines[i].trim_start().strip_prefix('>') {
                    Some(rest) => {
                        body.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                        i += 1;
                    }
                    None => break,
                }
            }
            match alert_marker(&body) {
                Some(kind) => {
                    body.remove(0);
                    // Drop the blank separator line GitHub allows after the
                    // marker so the callout body starts on real content.
                    while body.first().is_some_and(|line| line.trim().is_empty()) {
                        body.remove(0);
                    }
                    blocks.push(Block::Alert(kind, body));
                }
                None => blocks.push(Block::Quote(body)),
            }
            continue;
        }

        if let Some((depth, ordered, number, checked, body)) = list_item_line(line) {
            flush_paragraph(&mut paragraph, &mut blocks);
            let mut items = Vec::new();
            let mut pending = ListItem {
                depth,
                ordered,
                number,
                checked,
                text: body,
            };
            i += 1;
            while i < lines.len() {
                let l = lines[i];
                if l.trim().is_empty() {
                    // A blank line keeps the list open only when another
                    // item follows (loose list).
                    let mut look = i + 1;
                    while look < lines.len() && lines[look].trim().is_empty() {
                        look += 1;
                    }
                    if look < lines.len() && list_item_line(lines[look]).is_some() {
                        i = look;
                        continue;
                    }
                    break;
                }
                if let Some((depth, ordered, number, checked, body)) = list_item_line(l) {
                    // A marker-type change starts a new list.
                    if ordered != pending.ordered {
                        break;
                    }
                    items.push(std::mem::replace(
                        &mut pending,
                        ListItem {
                            depth,
                            ordered,
                            number,
                            checked,
                            text: body,
                        },
                    ));
                    i += 1;
                } else if l.starts_with("  ") || l.starts_with('\t') {
                    // Indented continuation of the pending item.
                    pending.text.push(' ');
                    pending.text.push_str(l.trim());
                    i += 1;
                } else {
                    break;
                }
            }
            items.push(pending);
            blocks.push(Block::List(items));
            continue;
        }

        paragraph.push(line.trim().to_string());
        i += 1;
    }
    flush_paragraph(&mut paragraph, &mut blocks);
    blocks
}

thread_local! {
    /// Memoized markdown block parses, keyed by content hash. Every visible
    /// row re-renders on each heartbeat while a run streams (the live clock
    /// alone repaints at ~11 Hz); parsing is pure over the source text, so
    /// each distinct text parses once and rows share the blocks.
    static BLOCK_PARSE_CACHE: RefCell<HashMap<u64, Rc<Vec<Block>>>> =
        RefCell::new(HashMap::new());
}

/// Parse markdown into blocks, memoized by content. The cache is small and
/// cleared when full — a stale-entry miss costs one reparse, never a wrong
/// render (keyed by the text's full 64-bit hash).
fn parse_blocks_cached(text: &str) -> Rc<Vec<Block>> {
    let key = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(text, &mut hasher);
        std::hash::Hasher::finish(&hasher)
    };
    BLOCK_PARSE_CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&key) {
            return hit.clone();
        }
        let blocks = Rc::new(parse_blocks(text));
        let mut cache = cache.borrow_mut();
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, blocks.clone());
        blocks
    })
}

/// A table-only breakout from the unchanged, centered message column.
/// Definite widths avoid remeasuring normal prose and activity cards against
/// a wider ancestor. Relative positioning centers the wider table without
/// negative layout margins affecting its siblings' intrinsic measurements.
#[derive(Clone, Copy)]
struct TableBreakout {
    max_width: Pixels,
    column_width: Pixels,
}

/// Markdown: 14px/22px body. Spacing is graded by block pair rather
/// than one uniform gap, so a heading reads as a section start, a list hugs
/// the paragraph that introduces it, and consecutive paragraphs breathe.
///
/// In the transcript, only tables escape the normal content column; the
/// other blocks keep their existing measure. `collapsible` is false for live
/// rows — streaming code blocks
/// never collapse out from under their own growing edge.
#[allow(clippy::too_many_arguments)]
fn render_prose(
    text: &str,
    ix: usize,
    id_namespace: u64,
    theme: Theme,
    copied_sections: CopiedSections,
    expanded_blocks: ExpandedBlocks,
    collapsible: bool,
    settled: bool,
    scroller: MessageScrollerState,
    table_breakout: Option<TableBreakout>,
) -> impl IntoElement + use<> {
    let blocks = parse_blocks_cached(text);
    let gaps: Vec<f32> = blocks
        .iter()
        .enumerate()
        .map(|(i, block)| {
            if i == 0 {
                0.0
            } else {
                block_gap(&blocks[i - 1], block)
            }
        })
        .collect();
    div().w_full().min_w_0().flex().flex_col().children(
        blocks
            .iter()
            .enumerate()
            .map(move |(block_ix, block)| {
                let gap = gaps[block_ix];
                div()
                    .w_full()
                    .min_w_0()
                    .when_some(table_breakout, |node, breakout| {
                        if let Block::Table { header, rows, .. } = block {
                            // Fit the capped column widths, not the strip or
                            // pane. Small tables align with prose; larger ones
                            // extend equally into its margins, up to the pane.
                            let natural_width =
                                px(table_column_widths(header, rows).iter().sum::<f32>() + 2.);
                            let width = natural_width.min(breakout.max_width);
                            let left = ((breakout.column_width - width) / 2.).min(px(0.));
                            node.flex_none().w(width).relative().left(left)
                        } else {
                            // Only tables override their width; ordinary prose
                            // inherits the assistant's reading column.
                            node
                        }
                    })
                    .when(gap > 0.0, |node| node.mt(px(gap)))
                    .child(render_block(
                        block,
                        ix,
                        id_namespace,
                        block_ix,
                        theme,
                        copied_sections.clone(),
                        expanded_blocks.clone(),
                        collapsible,
                        settled,
                        scroller.clone(),
                    ))
            })
            .collect::<Vec<_>>(),
    )
}

/// Render a standalone markdown document — a skill's `SKILL.md` body — with
/// the transcript's block renderer and no transcript-specific state, so the
/// two surfaces can never drift.
pub(crate) fn render_markdown_document(text: &str, theme: Theme) -> impl IntoElement + use<> {
    let copied: CopiedSections = Rc::new(RefCell::new(HashMap::new()));
    let expanded: ExpandedBlocks = Rc::new(RefCell::new(HashSet::new()));
    // Not collapsible: the page has no persistent fold state for a document
    // preview, and a fold control that could not remember its state would be
    // a broken affordance.
    render_prose(
        text,
        0,
        0,
        theme,
        copied,
        expanded,
        false,
        true,
        MessageScrollerState::new(1),
        None,
    )
}

/// Vertical space to place *above* `next`, given `prev`. More room above a
/// heading than below it, tight joins for lists and their introducer, and a
/// clear break around code and tables (the brief's rhythm table).
fn block_gap(prev: &Block, next: &Block) -> f32 {
    use Block::{Alert, Code, Heading, Image, List, Paragraph, Quote, Rule, Table};
    match (prev, next) {
        (_, Heading(..)) => 20.0,
        (Heading(..), _) => 8.0,
        (Paragraph(..), Paragraph(..)) => 14.0,
        (_, Code(..)) => 12.0,
        (Code(..), _) => 14.0,
        (_, List(..)) => 10.0,
        (List(..), _) => 14.0,
        (_, Quote(..)) | (Quote(..), _) => 12.0,
        (_, Alert(..)) | (Alert(..), _) => 12.0,
        (_, Table { .. }) | (Table { .. }, _) => 14.0,
        (Rule, _) => 14.0,
        (_, Image { .. }) | (Image { .. }, _) => 14.0,
        _ => 10.0,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_block(
    block: &Block,
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    theme: Theme,
    copied_sections: CopiedSections,
    expanded_blocks: ExpandedBlocks,
    collapsible: bool,
    settled: bool,
    scroller: MessageScrollerState,
) -> AnyElement {
    match block {
        Block::Paragraph(lines) => paragraph_text_live(
            &lines.join(" "),
            14.,
            26.,
            FontWeight::NORMAL,
            theme.assistant_text,
            md_id(ix, id_namespace, block_ix, 0),
            theme,
            !settled,
        )
        .into_any_element(),
        Block::Heading(level, text) => {
            let (size, line_height, color) = match level {
                1 => (20., 30., theme.text_primary),
                2 => (18., 28., theme.text_primary),
                3 => (16., 26., theme.text_primary),
                4 => (15., 24., theme.text_primary),
                _ => (14., 24., theme.text_secondary),
            };
            paragraph_text(
                text,
                size,
                line_height,
                FontWeight::SEMIBOLD,
                color,
                md_id(ix, id_namespace, block_ix, 0),
                theme,
            )
            .into_any_element()
        }
        Block::Code(language, lines) => render_code_block(
            language.as_deref(),
            lines,
            ix,
            id_namespace,
            block_ix,
            theme,
            copied_sections,
            expanded_blocks,
            collapsible,
            settled,
            scroller,
        )
        .into_any_element(),
        Block::Rule => div().w_full().h(px(1.)).bg(theme.hairline()).into_any_element(),
        Block::Alert(kind, lines) => {
            render_alert(*kind, lines, ix, id_namespace, block_ix, theme).into_any_element()
        }
        Block::Quote(lines) => div()
            .w_full()
            .min_w_0()
            .border_l_2()
            .border_color(theme.text_muted)
            .bg(theme.overlay)
            .rounded_r(Radius::Large.px(&theme))
            .pl(px(14.))
            .pr(DynamicSpacing::Base12.px(&theme))
            .py(DynamicSpacing::Base08.px(&theme))
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base04.px(&theme))
            .children(lines.iter().enumerate().map(move |(sub, line)| {
                render_container_line(
                    line,
                    ix,
                    id_namespace,
                    block_ix,
                    sub,
                    14.,
                    26.,
                    FontWeight::NORMAL,
                    theme.text_secondary,
                    theme,
                )
            }))
            .into_any_element(),
        Block::List(items) => div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base08.px(&theme))
            .children(items.iter().enumerate().map(move |(sub, item)| {
                render_list_item(item, ix, id_namespace, block_ix, sub, theme)
            }))
            .into_any_element(),
        Block::Table {
            header,
            rows,
            aligns,
        } => {
            render_table(header, rows, aligns, ix, id_namespace, block_ix, theme).into_any_element()
        }
        Block::Image { alt, url } => {
            render_markdown_image(alt, url, ix, id_namespace, block_ix, 0, theme).into_any_element()
        }
    }
}

/// The tallest an inline Markdown image paints at the default UI size before it
/// scales down, so one tall screenshot cannot push a whole message off screen.
const MARKDOWN_IMAGE_MAX_H_REMS: f32 = 30.;
/// The loading bar's height while a remote image's size is not known yet.
const MARKDOWN_IMAGE_LOADING_H_REMS: f32 = 6.;

thread_local! {
    /// Natural sizes of remote Markdown images, recorded by the image source
    /// once GPUI's loader has decoded them. Layout needs the size up front:
    /// a GPUI `img` left at an auto size paints at its pixel size, and a
    /// `max_w` then squeezes the box without keeping its aspect ratio.
    static MARKDOWN_IMAGE_SIZES: RefCell<HashMap<SharedString, gpui::Size<Pixels>>> =
        RefCell::new(HashMap::new());
    /// The decoded bitmaps behind those sizes. GPUI's asset cache keeps every
    /// image it has ever decoded for the life of the process, and a long
    /// visual-debug transcript of full-size screenshots is gigabytes; holding
    /// the bitmap here is what lets an old one be released.
    static MARKDOWN_IMAGE_BITMAPS: RefCell<MarkdownImageBitmaps> =
        RefCell::new(MarkdownImageBitmaps::default());
}

/// How much decoded Markdown imagery stays resident — roughly eight 2560px
/// screenshots — before the ones that scrolled away are let go.
const MARKDOWN_IMAGE_BITMAP_BUDGET: usize = 128 * 1024 * 1024;
/// How recently an image must have been painted to be safe from release.
/// Every image in the frame that is drawing is painted *now*; one that has not
/// been painted for this long is off screen.
const MARKDOWN_IMAGE_RELEASE_AGE: Duration = Duration::from_secs(2);

/// The decoded Markdown images in use, least recently painted first, so the
/// ones no longer on screen can be dropped once the budget is passed.
struct MarkdownImageBitmaps {
    entries: HashMap<SharedString, RetainedBitmap>,
    byte_budget: usize,
    bytes: usize,
}

impl Default for MarkdownImageBitmaps {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            byte_budget: MARKDOWN_IMAGE_BITMAP_BUDGET,
            bytes: 0,
        }
    }
}

struct RetainedBitmap {
    image: Arc<gpui::RenderImage>,
    bytes: usize,
    used: Instant,
}

impl MarkdownImageBitmaps {
    /// Record the bitmap behind `url`, returning the ones that fell out of the
    /// budget with the URL each was fetched for.
    fn retain(
        &mut self,
        url: SharedString,
        image: Arc<gpui::RenderImage>,
    ) -> Vec<(SharedString, Arc<gpui::RenderImage>)> {
        let now = Instant::now();
        // Frame 0 stands for the image: an animated one is small either way.
        let bytes = image.as_bytes(0).map_or(0, <[u8]>::len);
        let entry = RetainedBitmap {
            image,
            bytes,
            used: now,
        };
        match self.entries.insert(url, entry) {
            Some(previous) => self.bytes = self.bytes - previous.bytes + bytes,
            None => self.bytes += bytes,
        }
        let mut released = Vec::new();
        while self.bytes > self.byte_budget {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(url, entry)| (url.clone(), entry.used));
            let Some((url, used)) = oldest else { break };
            // A transcript whose *visible* images alone exceed the budget
            // stops here rather than reloading them frame after frame.
            if now.saturating_duration_since(used) < MARKDOWN_IMAGE_RELEASE_AGE {
                break;
            }
            if let Some(entry) = self.entries.remove(&url) {
                self.bytes -= entry.bytes;
                released.push((url, entry.image));
            }
        }
        released
    }
}

/// The natural size of a remote Markdown image, once it has loaded.
fn markdown_image_size(url: &str) -> Option<gpui::Size<Pixels>> {
    MARKDOWN_IMAGE_SIZES.with(|sizes| sizes.borrow().get(url).copied())
}

/// A remote image loaded through GPUI's own image cache (and the app's bounded
/// HTTPS client), recording the decoded size the first time it is known and
/// asking for one more frame so the layout can take it. Every load also hands
/// the bitmap to the bounded retention set, which releases the ones that
/// scrolled away.
fn markdown_image_source(url: SharedString) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window, cx| {
        let resource = gpui::Resource::Uri(gpui::SharedUri::from(url.to_string()));
        let result = window.use_asset::<gpui::ImgResourceLoader>(&resource, cx)?;
        if let Ok(image) = &result {
            let size = image.size(0);
            let size = gpui::size(px(size.width.0 as f32), px(size.height.0 as f32));
            let fresh = MARKDOWN_IMAGE_SIZES
                .with(|sizes| sizes.borrow_mut().insert(url.clone(), size).is_none());
            let released = MARKDOWN_IMAGE_BITMAPS
                .with(|bitmaps| bitmaps.borrow_mut().retain(url.clone(), image.clone()));
            for (released_url, released_image) in released {
                let resource = gpui::Resource::Uri(gpui::SharedUri::from(released_url.to_string()));
                cx.remove_asset::<gpui::ImgResourceLoader>(&resource);
                let _ = window.drop_image(released_image);
            }
            if fresh {
                // `refresh` is a no-op while the frame is drawing, which is when
                // the loader runs: ask for the next frame by name.
                window.request_animation_frame();
            }
        }
        Some(result)
    }))
}

/// The box an image of `natural` size takes: its own width, narrowed to the
/// column and to the width at which it reaches `max_h`; the height follows the
/// aspect ratio. Pure, so the arithmetic is tested without a window.
fn markdown_image_max_w(natural: gpui::Size<Pixels>, max_h: Pixels) -> Option<(Pixels, f32)> {
    let (w, h) = (f32::from(natural.width), f32::from(natural.height));
    if w <= 0. || h <= 0. {
        return None;
    }
    let ratio = w / h;
    Some((px(w.min(f32::from(max_h) * ratio)), ratio))
}

/// A Markdown image, inline. HTTPS images load through the app's bounded
/// client and paint at their own size, narrowed to the column and to a maximum
/// height; a click opens the image in the browser. While it loads a quiet bar
/// holds its place; if it cannot load (a private attachment, a dead link, a
/// non-HTTPS URL) the alt text and an explicit Open action take its place.
/// Local-file and data URLs never load and never open.
fn render_markdown_image(
    alt: &str,
    url: &str,
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    sub: usize,
    theme: Theme,
) -> impl IntoElement {
    let open_selector = format!("markdown-image-open-{ix}-{id_namespace}-{block_ix}-{sub}");
    let open_url = markdown_image_open_url(url);
    let open_action = {
        let open_url = open_url.clone();
        move || {
            open_url.clone().map(|url| {
                let selector = open_selector.clone();
                div()
                    .flex_none()
                    .debug_selector(move || selector.clone())
                    .child(
                        crate::ui::button::LinkButton::new(
                            md_id(ix, id_namespace, block_ix, sub),
                            tr!("explorer.open"),
                        )
                        .external()
                        .size(TextSize::Small)
                        .on_click(&theme, move |_, _, cx| {
                            // Nested in the image's own frame: one open, not two.
                            cx.stop_propagation();
                            cx.open_url(&url);
                        }),
                    )
                    .into_any_element()
            })
        }
    };
    let column = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        // Not stretched: an image narrower than the column keeps its width.
        .items_start();
    let Some(url) = open_url else {
        return column.child(markdown_image_fallback(alt, open_action(), theme));
    };

    let alt = alt.to_string();
    let image_selector = format!("markdown-image-{ix}-{id_namespace}-{block_ix}-{sub}");
    let loading_h = theme.rems(MARKDOWN_IMAGE_LOADING_H_REMS);
    let image = img(markdown_image_source(SharedString::from(url.clone())))
        .size_full()
        .object_fit(ObjectFit::Contain)
        .rounded(panel::RADIUS.px(&theme))
        .with_loading(move || {
            crate::ui::feedback::skeleton_bar(px(0.), loading_h, &theme)
                .w_full()
                .into_any_element()
        })
        .with_fallback({
            let alt = alt.clone();
            move || markdown_image_fallback(&alt, open_action(), theme)
        });
    let open_url = url.clone();
    let frame = div()
        .id(SharedString::from(image_selector.clone()))
        .debug_selector(move || image_selector.clone())
        .w_full()
        .cursor_pointer()
        .tip(if alt.trim().is_empty() {
            tr!("explorer.open")
        } else {
            alt.clone()
        })
        .on_click(move |_, _, cx| cx.open_url(&open_url));
    let frame = match markdown_image_size(&url)
        .and_then(|natural| markdown_image_max_w(natural, theme.rems(MARKDOWN_IMAGE_MAX_H_REMS)))
    {
        Some((max_w, ratio)) => {
            let mut frame = frame.max_w(max_w);
            // The height follows the width through the image's own ratio.
            frame.style().aspect_ratio = Some(ratio);
            frame
        }
        // Not loaded yet (or it failed): no box of our own, so the loading
        // bar and the fallback card size themselves.
        None => frame,
    };
    column.child(frame.child(image))
}

/// Normalize the URL handed to the OS opener, rejecting malformed targets and
/// every scheme besides HTTP(S), including local-file and data URLs.
fn markdown_image_open_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    Some(parsed.to_string())
}

/// The quiet surface for a markdown image: the alt text when it says
/// something, otherwise a muted "image unavailable" note, plus an optional
/// explicit browser action.
fn markdown_image_fallback(alt: &str, open: Option<AnyElement>, theme: Theme) -> AnyElement {
    let label = if alt.trim().is_empty() {
        tr!("markdown.image_unavailable")
    } else {
        alt.to_string()
    };
    div()
        .w_full()
        .min_w_0()
        .px(DynamicSpacing::Base08.px(&theme))
        .py(DynamicSpacing::Base08.px(&theme))
        .rounded(panel::RADIUS.px(&theme))
        .border_1()
        .border_color(theme.hairline())
        .bg(theme.overlay)
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .text_size(TextSize::Small.px(&theme))
        .text_color(theme.text_muted)
        .child(div().flex_1().min_w_0().truncate().child(label))
        .children(open)
        .into_any_element()
}

/// A GitHub-style callout: a tinted, rounded container with a semantic
/// icon + label and readable body copy. Deliberately no accent bar — the
/// tint, icon, and label carry the meaning without a heavy left edge.
fn render_alert(
    kind: AlertKind,
    lines: &[String],
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    theme: Theme,
) -> impl IntoElement {
    let color = kind.color(theme);
    div()
        .w_full()
        .min_w_0()
        .rounded(panel::RADIUS.px(&theme))
        .bg(color.opacity(0.08))
        .px(DynamicSpacing::Base12.px(&theme))
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base06.px(&theme))
        .child(
            div()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(glyph(kind.icon(), IconSize::Small.px(&theme), color))
                .child(
                    div()
                        .text_size(TextSize::Small.px(&theme))
                        .line_height(theme.ui_px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(kind.label()),
                ),
        )
        .children(lines.iter().enumerate().map(move |(sub, line)| {
            render_container_line(
                line,
                ix,
                id_namespace,
                block_ix,
                sub,
                14.,
                26.,
                FontWeight::NORMAL,
                theme.assistant_text,
                theme,
            )
        }))
}

/// Render one line inside a quote or alert. A standalone image line (GitHub
/// quotes a bug report whose screenshot was pasted as a raw `<img>` tag) gets
/// the passive image fallback instead of showing the tag as text.
#[allow(clippy::too_many_arguments)]
fn render_container_line(
    line: &str,
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    sub: usize,
    size: f32,
    line_height: f32,
    weight: FontWeight,
    color: Hsla,
    theme: Theme,
) -> AnyElement {
    if let Some((alt, url)) = image_line(line) {
        return render_markdown_image(&alt, &url, ix, id_namespace, block_ix, sub, theme)
            .into_any_element();
    }
    paragraph_text(
        line,
        size,
        line_height,
        weight,
        color,
        md_id(ix, id_namespace, block_ix, sub),
        theme,
    )
    .into_any_element()
}

/// `ml-5` bullet / numbered item with a hanging indent on wrap. GFM task
/// items swap the marker for a checkbox and mute checked text.
fn render_list_item(
    item: &ListItem,
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    sub: usize,
    theme: Theme,
) -> AnyElement {
    let marker: AnyElement = match item.checked {
        Some(checked) => task_checkbox(checked, theme),
        None => {
            let text = if item.ordered {
                format!("{}.", item.number)
            } else {
                "•".to_string()
            };
            div()
                .text_size(TextSize::Default.px(&theme))
                .line_height(theme.ui_px(26.))
                .text_color(if item.ordered {
                    theme.text_primary
                } else {
                    theme.text_muted
                })
                .child(text)
                .into_any_element()
        }
    };
    // Completed tasks recede but stay above the 4.5:1 body-contrast floor.
    let text_color = if item.checked == Some(true) {
        theme.text_secondary
    } else {
        theme.assistant_text
    };
    // Bespoke: a block with a hanging indent and an absolutely placed marker,
    // not a flex row. gpui 0.2.2's text element paints the wrap from its last
    // measurement, and a `flex_1` text column is re-measured at a near-zero
    // width after the row's height is settled — the item kept its height but
    // painted one glyph per line. As a block child the text measures exactly
    // like a paragraph.
    let indent = 20. + 20. * item.depth as f32;
    div()
        .w_full()
        .min_w_0()
        .relative()
        .pl(px(indent + 20.))
        .child(
            div()
                .absolute()
                .top_0()
                .left(px(indent))
                .w(px(20.))
                .flex()
                .items_center()
                .justify_start()
                .child(marker),
        )
        .child(div().w_full().min_w_0().child(render_container_line(
            &item.text,
            ix,
            id_namespace,
            block_ix,
            sub,
            14.,
            26.,
            FontWeight::NORMAL,
            text_color,
            theme,
        )))
        .into_any_element()
}

/// GFM task-list checkbox: accent-filled check when done, hairline empty box
/// when open. The `action_fg` check color stays legible on the fill in both
/// appearances.
fn task_checkbox(checked: bool, theme: Theme) -> AnyElement {
    let size = 14.0;
    let mut box_ = div()
        .flex_none()
        .size(px(size))
        .rounded(Radius::Small.px(&theme))
        .flex()
        .items_center()
        .justify_center();
    if checked {
        box_ = box_.bg(theme.accent).child(glyph(
            "icons/check.svg",
            IconSize::Indicator.px(&theme),
            theme.accent_fg,
        ));
    } else {
        box_ = box_.border_1().border_color(theme.border_strong);
    }
    div()
        .h(px(26.))
        .flex()
        .items_center()
        .child(box_)
        .into_any_element()
}

/// A first-class code block: a title strip naming the language with a copy
/// affordance, then syntax-highlighted monospace lines that scroll
/// horizontally rather than wrapping or clipping. Highlight colors come from
/// [`Theme::token_color`], the same map the review diff uses, so a snippet
/// reads identically in the transcript and the side pane.
///
/// Settled blocks taller than [`CODE_COLLAPSE_LINES`] show a
/// [`CODE_PREVIEW_LINES`]-line preview with a "Show remaining N lines" bar;
/// copy always carries the complete code regardless of the fold.
#[allow(clippy::too_many_arguments)]
fn render_code_block(
    language: Option<&str>,
    lines: &[String],
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    theme: Theme,
    copied_sections: CopiedSections,
    expanded_blocks: ExpandedBlocks,
    collapsible: bool,
    settled: bool,
    scroller: MessageScrollerState,
) -> AnyElement {
    let code = lines.join("\n");
    // A mermaid fence Orbit can lay out becomes a diagram (D2); one it cannot
    // — another diagram type, or a statement outside the supported subset —
    // keeps the source block below, so a fence never reads as a broken preview.
    // Only once the text settles: a half-streamed fence is not a graph yet, and
    // laying one out per heartbeat would trade a frame for a flicker.
    let diagram = if settled {
        mermaid_diagram(language, &code)
    } else {
        None
    };
    if let Some(diagram) = diagram {
        return render_mermaid_block(
            diagram,
            lines,
            ix,
            id_namespace,
            block_ix,
            theme,
            copied_sections,
            expanded_blocks,
            scroller,
        );
    }
    let tokens = language
        .and_then(highlight::lang_for_tag)
        .map(|lang| highlight::tokenize_cached(lang, &code));
    let label = code_block_label(language);
    // Block identity within the message: the prose id_namespace scopes the index to
    // the step/user run it was parsed from, so two steps' third blocks
    // never share copy feedback, element state, or fold state.
    let block_key = id_namespace as usize + block_ix;
    let copy_button = code_copy_button(ix, block_key, &code, &copied_sections, theme);
    // Title strip: the language name and the copy affordance in one row, so
    // context and action sit in the same place on every code block.
    let header = div()
        .w_full()
        .min_w_0()
        .h(px(34.))
        .px(DynamicSpacing::Base12.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .bg(theme.overlay)
        // The title strip is the card's first child; gpui clips children to a
        // rectangle, so the strip carries the card's top radius itself.
        .rounded_t(panel::RADIUS.px(&theme))
        .border_b_1()
        .border_color(theme.hairline())
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted)
                .child(label),
        )
        .child(copy_button);

    // Long settled blocks fold to a prefix preview; the fold state is keyed
    // by (message, prose run, block) so steps never collide.
    let folded = collapsible && lines.len() > CODE_COLLAPSE_LINES;
    let expanded = folded
        && expanded_blocks
            .borrow()
            .contains(&(ix, id_namespace, block_ix));
    let visible = if folded && !expanded {
        &lines[..CODE_PREVIEW_LINES]
    } else {
        lines
    };

    let mut card = code_block_surface(div().w_full().min_w_0(), theme)
        .overflow_hidden()
        .child(header)
        .child(code_lines_body(
            visible,
            tokens.as_deref(),
            ix,
            id_namespace,
            block_ix,
            theme,
        ));

    if folded {
        let hidden = lines.len() - CODE_PREVIEW_LINES;
        let label = if expanded {
            tr!("transcript.show_less")
        } else {
            tr!("transcript_view.show_remaining_lines", count = hidden)
        };
        // The hover crosses from `text_secondary` to `text_primary` over the
        // wash, which is exactly `Hover::row` — the fade the row layer uses.
        // The click goes on the element itself: a fade wraps the element, so
        // it is the last *styling* call and the children attach to the wrapper.
        let fold = div()
            .id(ElementId::NamedInteger(
                "code-fold".into(),
                (ix as u64) << 32 | block_key as u64,
            ))
            .w_full()
            .h(px(30.))
            .px(DynamicSpacing::Base12.px(&theme))
            .border_t_1()
            .border_color(theme.hairline())
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base06.px(&theme))
            .cursor_pointer()
            .text_size(TextSize::Small.px(&theme))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_secondary)
            .on_click(move |_, _, cx| {
                let key = (ix, id_namespace, block_ix);
                let mut open = expanded_blocks.borrow_mut();
                if !open.remove(&key) {
                    open.insert(key);
                }
                drop(open);
                scroller.remeasure_toggle(ix);
                cx.refresh_windows();
            });
        card = card.child(
            crate::motion::fade(
                fold,
                format!("code-fold-{ix}-{block_ix}"),
                &theme,
                Hover::row(&theme),
            )
            .child(label)
            .child(div().flex_1())
            .child(disclosure_chevron(
                format!("code-caret-{ix}-{block_ix}"),
                expanded,
                IconSize::XSmall.px(&theme),
                theme.text_muted,
                &theme,
            )),
        );
    }

    card.into_any_element()
}

/// The copy affordance shared by code blocks and diagrams: copies `code` and
/// flashes a check for [`COPY_FEEDBACK`], keyed by block so two blocks never
/// share the flash.
fn code_copy_button(
    ix: usize,
    block_key: usize,
    code: &str,
    copied_sections: &CopiedSections,
    theme: Theme,
) -> AnyElement {
    let code = code.to_string();
    let copied_sections = copied_sections.clone();
    let copied = copied_sections
        .borrow()
        .get(&(ix, block_key, CODE_COPY_SECTION))
        .is_some_and(|at| at.elapsed() < COPY_FEEDBACK);
    IconButton::glyph(
        ElementId::NamedInteger("copy-code".into(), (ix as u64) << 32 | block_key as u64),
        glyph(
            if copied {
                "icons/check.svg"
            } else {
                "icons/copy.svg"
            },
            CODE_COPY_BUTTON.icon_size().px(&theme),
            if copied {
                theme.success
            } else {
                theme.text_muted
            },
        ),
    )
    .size(CODE_COPY_BUTTON)
    .variant(IconButtonVariant::Glass)
    .tip(tr!("transcript.copy_code"))
    .on_click(&theme, move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
        copied_sections
            .borrow_mut()
            .insert((ix, block_key, CODE_COPY_SECTION), Instant::now());
        cx.refresh_windows();
    })
    .into_any_element()
}

/// One code block's body: syntax-highlighted monospace lines that scroll
/// horizontally rather than wrapping or clipping. Shared by the code block
/// and a diagram's source disclosure.
fn code_lines_body(
    lines: &[String],
    tokens: Option<&Vec<Vec<Token>>>,
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    theme: Theme,
) -> impl IntoElement {
    let block_key = id_namespace as usize + block_ix;
    div()
        .id(ElementId::NamedInteger(
            "code-scroll".into(),
            (ix as u64) << 32 | block_key as u64,
        ))
        .debug_selector(move || format!("code-scroll-{ix}-{block_key}"))
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .overflow_x_scroll()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .px(DynamicSpacing::Base16.px(&theme))
                .pt(DynamicSpacing::Base08.px(&theme))
                .pb(DynamicSpacing::Base12.px(&theme))
                .font_family(theme::code_font_family())
                .text_size(theme.code_px(13.))
                .line_height(theme.code_px(21.))
                .text_color(theme.code_text)
                .children(lines.iter().enumerate().map(|(line_ix, line)| {
                    let line_id = ElementId::NamedInteger(
                        "code-line".into(),
                        code_line_id(ix, id_namespace, block_ix, line_ix),
                    );
                    code_line(
                        line,
                        tokens
                            .and_then(|lines| lines.get(line_ix))
                            .map(Vec::as_slice),
                        line_id,
                        theme,
                    )
                })),
        )
}

/// The laid-out diagram for a fence, or `None` when it is not a mermaid fence
/// this build can draw.
fn mermaid_diagram(language: Option<&str>, code: &str) -> Option<Rc<crate::mermaid::Flowchart>> {
    match language {
        Some(tag) if tag.eq_ignore_ascii_case("mermaid") => crate::mermaid::diagram(code),
        _ => None,
    }
}

/// A rendered mermaid fence: the diagram on the code block's card, with the
/// source one click away.
///
/// The diagram is the fast path — reading a flow at a glance — but the source
/// stays a real code block, selectable and copyable, because that is what a
/// reader takes to their editor. The disclosure reuses the code fold's state:
/// the two never coexist for one block, so one key covers both.
#[allow(clippy::too_many_arguments)]
fn render_mermaid_block(
    diagram: Rc<crate::mermaid::Flowchart>,
    lines: &[String],
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    theme: Theme,
    copied_sections: CopiedSections,
    expanded_blocks: ExpandedBlocks,
    scroller: MessageScrollerState,
) -> AnyElement {
    let code = lines.join("\n");
    let block_key = id_namespace as usize + block_ix;
    let showing_source = expanded_blocks
        .borrow()
        .contains(&(ix, id_namespace, block_ix));
    let copy_button = code_copy_button(ix, block_key, &code, &copied_sections, theme);

    let header = div()
        .w_full()
        .min_w_0()
        .h(px(34.))
        .px(DynamicSpacing::Base12.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .bg(theme.overlay)
        .rounded_t(panel::RADIUS.px(&theme))
        .border_b_1()
        .border_color(theme.hairline())
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(TextSize::Small.px(&theme))
                .line_height(theme.ui_px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted)
                .child(tr!("transcript_view.mermaid_diagram")),
        )
        .child(copy_button);

    let body: AnyElement = if showing_source {
        let tokens =
            highlight::lang_for_tag("mermaid").map(|lang| highlight::tokenize_cached(lang, &code));
        code_lines_body(lines, tokens.as_deref(), ix, id_namespace, block_ix, theme)
            .into_any_element()
    } else {
        div()
            .id(ElementId::NamedInteger(
                "diagram-scroll".into(),
                (ix as u64) << 32 | block_key as u64,
            ))
            .w_full()
            .min_w_0()
            .flex()
            .items_start()
            .overflow_x_scroll()
            .child(
                div()
                    .flex_none()
                    .p(DynamicSpacing::Base16.px(&theme))
                    .child(crate::mermaid::render_diagram(&diagram, theme)),
            )
            .into_any_element()
    };

    let toggle_label = if showing_source {
        tr!("transcript.show_less")
    } else {
        tr!("transcript_view.show_source")
    };
    let toggle_body = div()
        .id(ElementId::NamedInteger(
            "diagram-source".into(),
            (ix as u64) << 32 | block_key as u64,
        ))
        .w_full()
        .min_w_0()
        .h(px(30.))
        .px(DynamicSpacing::Base12.px(&theme))
        .border_t_1()
        .border_color(theme.hairline())
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .cursor_pointer()
        .text_size(TextSize::Small.px(&theme))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_secondary)
        .on_click(move |_, _, cx| {
            let key = (ix, id_namespace, block_ix);
            let mut open = expanded_blocks.borrow_mut();
            if !open.remove(&key) {
                open.insert(key);
            }
            drop(open);
            scroller.remeasure_toggle(ix);
            cx.refresh_windows();
        });
    let toggle = crate::motion::fade(
        toggle_body,
        format!("diagram-source-{ix}-{block_ix}"),
        &theme,
        Hover::row(&theme),
    )
    .child(toggle_label)
    .child(div().flex_1())
    .child(disclosure_chevron(
        format!("mermaid-caret-{ix}-{block_ix}"),
        showing_source,
        IconSize::XSmall.px(&theme),
        theme.text_muted,
        &theme,
    ));

    code_block_surface(div().w_full().min_w_0(), theme)
        .overflow_hidden()
        .child(header)
        .child(body)
        .child(toggle)
        .into_any_element()
}

/// The card a code block (and a Mermaid diagram) sits on. Where the
/// transcript's inspector glass frosts, it is that glass — the code well's
/// contrast-floored fill over a blurred backdrop, as a tool card's terminal
/// plane is — so code reads over a wallpaper without an opaque slab. Where it
/// does not (light palettes, Reduce Transparency, Increase Contrast, no
/// backdrop pass) it stays the opaque `code_bg` card with its hairline.
fn code_block_surface(el: gpui::Div, theme: Theme) -> gpui::Div {
    if let Some(fill) = theme.on_page_glass_code_card(theme.code_bg) {
        el.inspector_card(&theme, fill)
    } else if theme.floating_glass_sigma().is_some() {
        el.inspector_card(&theme, theme.inspector_well(theme.code_bg))
    } else {
        el.rounded(panel::RADIUS.px(&theme))
            .border_1()
            .border_color(theme.hairline())
            .bg(theme.code_bg)
    }
}

/// Display label for a code block's title strip: a friendly language name
/// for known fences, the raw tag when the language is unrecognized, and
/// `Plain text` for a bare fence.
fn code_block_label(language: Option<&str>) -> String {
    match language {
        // D2: this is the *fallback* label. A mermaid fence that lays out is
        // drawn by `render_mermaid_block` and never reaches here; one that does
        // not keeps its source, and the label says so instead of pretending to
        // preview.
        Some(tag) if tag.eq_ignore_ascii_case("mermaid") => {
            tr!("transcript_view.mermaid_source")
        }
        Some(tag) => highlight::language_label(tag)
            .map(str::to_string)
            .unwrap_or_else(|| tag.to_string()),
        None => tr!("transcript_view.plain_text"),
    }
}

/// One code line as syntax-colored `TextRun`s over the monospace face.
/// `whitespace_nowrap` keeps indentation exact and lets the block scroll
/// instead of wrap; an empty line carries a space so its row keeps height.
fn code_line(text: &str, tokens: Option<&[Token]>, key: ElementId, theme: Theme) -> AnyElement {
    div()
        .flex_none()
        .whitespace_nowrap()
        .child(syntax_line(text, tokens, key, theme.code_text, theme))
        .into_any_element()
}

/// A selectable syntax-highlighted line; the selection wash rides the line's
/// runs, so wrapped/folded lines highlight exactly with the text.
fn syntax_line(
    text: &str,
    tokens: Option<&[Token]>,
    key: ElementId,
    base: Hsla,
    theme: Theme,
) -> SelectableText {
    let (display, runs) = syntax_runs(text, tokens, base, theme);
    let plain: SharedString = text.to_string().into();
    let scope = text_scope();
    let range = scope
        .as_ref()
        .and_then(|scope| scope.state.borrow().range_for(&key, &display));
    let runs = highlight_runs(runs, range, selection_color(theme));
    SelectableText::new(
        key,
        StyledText::new(display).with_runs(runs),
        plain,
        Vec::new(),
        scope,
    )
}

/// A line of syntax-colored text as display string + runs: plain gaps and
/// token spans over the monospace face, with an empty line carrying a space
/// so its row keeps height. Shared by code blocks and tool detail.
fn syntax_runs(
    text: &str,
    tokens: Option<&[Token]>,
    base: Hsla,
    theme: Theme,
) -> (SharedString, Vec<TextRun>) {
    let font = mono_font();
    let display: SharedString = if text.is_empty() {
        " ".into()
    } else {
        text.to_string().into()
    };
    let mut runs: Vec<TextRun> = Vec::new();
    if let Some(spans) = tokens {
        let mut offset = 0usize;
        for token in spans {
            let start = token.range.start.min(text.len());
            let end = token.range.end.min(text.len());
            if start > offset {
                runs.push(code_run(start - offset, base, &font));
            }
            if end > start {
                runs.push(code_run(end - start, theme.token_color(token.class), &font));
            }
            offset = offset.max(end);
        }
        if offset < text.len() {
            runs.push(code_run(text.len() - offset, base, &font));
        }
    }
    if runs.is_empty() {
        runs.push(code_run(display.len(), base, &font));
    }
    (display, runs)
}

/// Element id for one line inside a code block.
fn code_line_id(ix: usize, id_namespace: u64, block_ix: usize, line_ix: usize) -> u64 {
    ((ix as u64) << 40)
        | ((id_namespace & 0xff_ffff) << 16)
        | ((block_ix as u64) << 10)
        | line_ix as u64
}

fn code_run(len: usize, color: Hsla, font: &Font) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn mono_font() -> Font {
    Font {
        family: theme::code_font_family(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// Shared sizing policy for both the cells and the strip-breakout decision.
/// Columns follow their content, with a readable baseline and a wrapping cap.
fn table_column_widths(header: &[String], rows: &[Vec<String>]) -> Vec<f32> {
    let columns = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut widths = vec![96f32; columns];
    for (col, width) in widths.iter_mut().enumerate() {
        let mut longest = 4usize;
        if let Some(cell) = header.get(col) {
            longest = longest.max(cell.chars().count());
        }
        for row in rows {
            if let Some(cell) = row.get(col) {
                longest = longest.max(cell.chars().count());
            }
        }
        *width = (longest as f32 * 6.8 + 28.).clamp(96., 340.);
    }
    widths
}

/// GFM table: outer border, semibold header, dividers, content-weighted
/// columns (`th`/`td` markdown-table styling).
fn render_table(
    header: &[String],
    rows: &[Vec<String>],
    aligns: &[TableAlign],
    ix: usize,
    id_namespace: u64,
    block_ix: usize,
    theme: Theme,
) -> AnyElement {
    let widths = table_column_widths(header, rows);
    let columns = widths.len();
    if columns == 0 {
        return div().into_any_element();
    }
    let table_width: f32 = widths.iter().sum();
    let make_cell = |text: &str,
                     col: usize,
                     strong: bool,
                     align: TableAlign,
                     sub: usize,
                     id_namespace: u64,
                     theme: Theme| {
        div()
            .flex_none()
            .w(px(widths[col]))
            .min_w_0()
            .px(DynamicSpacing::Base12.px(&theme))
            .py(DynamicSpacing::Base08.px(&theme))
            .text_align(align.text_align())
            .child(paragraph_text(
                text,
                13.,
                22.,
                if strong {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                },
                theme.assistant_text,
                // Table cells get their own id namespace: `md_id`'s 8-bit
                // `sub` overflows for taller tables and would collide with
                // other blocks (selection keys depend on unique ids).
                ElementId::NamedInteger(
                    "md-table".into(),
                    ((ix as u64) << 40)
                        | ((id_namespace & 0xffff) << 24)
                        | ((block_ix as u64) << 16)
                        | (sub as u64 & 0xffff),
                ),
                theme,
            ))
    };
    let align_at = |col: usize| aligns.get(col).copied().unwrap_or_default();
    let mut inner = div()
        .flex_none()
        // Keep the actual content extent for horizontal scrolling. Neither
        // the table nor its last column should grow into unused space.
        .w(px(table_width))
        .flex()
        .flex_col();
    inner = inner.child(
        div()
            .w_full()
            .flex_none()
            .flex()
            .bg(theme.overlay)
            .children((0..columns).map(|col| {
                make_cell(
                    header.get(col).map(String::as_str).unwrap_or_default(),
                    col,
                    true,
                    align_at(col),
                    col,
                    id_namespace,
                    theme,
                )
            })),
    );
    for (row_ix, row) in rows.iter().enumerate() {
        inner = inner.child(
            div()
                .w_full()
                .flex_none()
                .flex()
                .border_t_1()
                .border_color(theme.hairline())
                .children((0..columns).map(|col| {
                    make_cell(
                        row.get(col).map(String::as_str).unwrap_or_default(),
                        col,
                        false,
                        align_at(col),
                        64 + (row_ix * 64) + col,
                        id_namespace,
                        theme,
                    )
                })),
        );
    }
    div()
        .w(px(table_width + 2.))
        .max_w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(panel::RADIUS.px(&theme))
        .border_1()
        .border_color(theme.hairline())
        .child(
            div()
                .id(ElementId::NamedInteger(
                    "table-scroll".into(),
                    ((ix as u64) << 40)
                        | ((id_namespace & 0xffff) << 24)
                        | ((block_ix as u64) << 8),
                ))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .child(inner),
        )
        .into_any_element()
}
/// Footer stamp for the changed-files summary: `Today 1:15 PM`,
/// `Yesterday 6:07 PM`, then a short date (`Sep 6`) once past yesterday.
fn summary_time_label(millis: i64) -> String {
    summary_time_label_at(millis, chrono::Local::now())
}

fn summary_time_label_at(millis: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::{DateTime, Local, TimeZone};
    let Some(utc) = DateTime::from_timestamp_millis(millis) else {
        return String::new();
    };
    let dt: DateTime<Local> = Local.from_utc_datetime(&utc.naive_local());
    let days = (now.date_naive() - dt.date_naive()).num_days();
    let clock = dt.format("%-I:%M %p");
    match days {
        0 => tr!("transcript_view.today_clock", clock = clock.to_string()),
        1 => tr!("transcript_view.yesterday_clock", clock = clock.to_string()),
        _ => dt.format("%b %-d").to_string(),
    }
}

fn changed_files_title(count: usize) -> String {
    if count == 1 {
        tr!("transcript_view.changed_file_one", count = count)
    } else {
        tr!("transcript_view.changed_file_other", count = count)
    }
}

/// Show a changed-file path relative to the session workspace when possible.
fn workspace_relative_path(path: &str, workspace: Option<&Path>) -> String {
    let path = Path::new(path);
    if let Some(root) = workspace {
        if path.is_absolute() {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel = rel.to_string_lossy();
                let rel = rel.trim_start_matches(['/', '\\']);
                if !rel.is_empty() {
                    return rel.replace('\\', "/");
                }
            }
        }
    }
    path.to_string_lossy().replace('\\', "/")
}

/// The changed-files summary's surface: the transcript's inspector card, on
/// the same [`frosted_transcript_fill`] as the tool, thought and delegation
/// cards beside it. It used to be a `surface_secondary` well at the
/// wallpaper's card opacity, which in dark palettes landed a shade *below* the
/// canvas (1.02:1) and vanished; the inspector fill has a contrast floor over
/// glass and the `overlay` plate where it is opaque, so it reads as a card
/// everywhere the others do.
fn changed_files_surface(el: gpui::Div, theme: Theme) -> gpui::Div {
    el.inspector_card(&theme, frosted_transcript_fill(theme))
}

/// End-of-task changed-files summary: an inspector card
/// ([`changed_files_surface`]) — no hairline, no icon tile — with one header
/// line ("Changed N files +a −d" and a Review chip) and roomy file rows. Shows
/// 3 rows; expanded shows up to 12 with a clip note.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_changed_files(
    files: &[ChangedFile],
    theme: Theme,
    nerd: Option<&SharedString>,
    message_ix: usize,
    workspace: Option<&Path>,
    expanded: bool,
    expanded_files: Rc<RefCell<HashSet<usize>>>,
    scroller: MessageScrollerState,
    review_changes: Option<(usize, ReviewOpener)>,
) -> impl IntoElement {
    const EXPANDED_PREVIEW_LIMIT: usize = 12;
    let additions: u64 = files.iter().map(|(_, added, _)| *added).sum();
    let deletions: u64 = files.iter().map(|(_, _, removed)| *removed).sum();
    let title = changed_files_title(files.len());
    let can_expand = files.len() > CHANGED_FILES_PREVIEW_LIMIT;
    let visible = if expanded {
        files.len().min(EXPANDED_PREVIEW_LIMIT)
    } else {
        files.len().min(CHANGED_FILES_PREVIEW_LIMIT)
    };

    // The well's tone groups header and rows; no rule between them.
    let mut rows = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .pb(DynamicSpacing::Base04.px(&theme));
    for (path, added, removed) in files.iter().take(visible) {
        let label = workspace_relative_path(path, workspace);
        rows = rows.child(
            div()
                .h(px(32.))
                .px(px(14.))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(file_glyph(
                    path,
                    theme.mode == ThemeMode::Dark,
                    nerd,
                    IconSize::Small.px(&theme),
                    file_badge(path, theme),
                ))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(TextSize::Small.px(&theme))
                        .line_height(theme.ui_px(16.))
                        .text_color(theme.text_secondary)
                        .child(label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(TextSize::XSmall.px(&theme))
                        .text_color(theme.success)
                        .child(format!("+{added}")),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(TextSize::XSmall.px(&theme))
                        .text_color(theme.error)
                        .child(format!("-{removed}")),
                ),
        );
    }

    // Review affordance: opens the changed-files diff in the right side
    // pane's Review tab (no external editor hop).
    let review = review_changes.map(|(turn, review)| {
        Button::keyed(ElementId::NamedInteger(
                "review-changes".into(),
                message_ix as u64,
            ), ButtonVariant::Secondary)
.size(ButtonSize::Medium)
.render(&theme)
        .child(glyph(
            "icons/file-diff.svg",
            ButtonSize::Medium.icon_size().px(&theme),
            theme.text_muted,
        ))
        .child(tr!("transcript_view.review"))
        .on_click(move |_, window, cx| review(turn, window, cx))
    });

    // One header line: the diff glyph bare (no tile), the title, the total
    // delta beside it, and the Review chip at the end.
    let mut header = div()
        .debug_selector(move || format!("changed-files-header-{message_ix}"))
        .min_h(px(44.))
        .px(px(14.))
        .py(DynamicSpacing::Base08.px(&theme))
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.px(&theme))
        .child(glyph(
            "icons/file-diff.svg",
            IconSize::Small.px(&theme),
            theme.text_muted,
        ))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_baseline()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(TextSize::Default.px(&theme))
                        .line_height(theme.ui_px(17.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .gap(DynamicSpacing::Base04.px(&theme))
                        .text_size(TextSize::Small.px(&theme))
                        .child(
                            div()
                                .text_color(theme.success)
                                .child(format!("+{additions}")),
                        )
                        .child(div().text_color(theme.error).child(format!("-{deletions}"))),
                ),
        );
    if let Some(review) = review {
        header = header.child(review);
    }

    // The transcript's card material, so the summary reads as a card beside
    // the tool cards rather than a well sunk into the canvas.
    let mut card = changed_files_surface(
        div()
            .debug_selector(move || format!("changed-files-{message_ix}"))
            .w_full()
            .min_w_0(),
        theme,
    )
    .overflow_hidden()
        .child(header)
        .child(rows);

    if can_expand {
        let remaining = files.len() - CHANGED_FILES_PREVIEW_LIMIT;
        let label = if expanded {
            tr!("transcript_view.show_fewer_files")
        } else if remaining == 1 {
            tr!("transcript_view.show_one_more_file")
        } else {
            tr!("transcript_view.show_more_files", count = remaining)
        };
        let clipped = expanded && files.len() > EXPANDED_PREVIEW_LIMIT;
        let toggle_body = div()
            .id(ElementId::NamedInteger(
                "changed-files-toggle".into(),
                message_ix as u64,
            ))
            .h(px(34.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base06.px(&theme))
            .cursor_pointer()
            .text_size(TextSize::Small.px(&theme))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_secondary)
            .on_click(move |_, _, cx| {
                toggle_index(&expanded_files, message_ix);
                scroller.remeasure_toggle(message_ix);
                cx.refresh_windows();
            });
        let mut toggle = crate::motion::fade(
            toggle_body,
            format!("changed-files-toggle-{message_ix}"),
            &theme,
            Hover::row(&theme),
        )
        .child(label);
        if clipped {
            toggle = toggle.child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::NORMAL)
                    .text_size(TextSize::Small.px(&theme))
                    .text_color(theme.text_muted)
                    .child(tr!(
                        "transcript_view.showing_first_of",
                        limit = EXPANDED_PREVIEW_LIMIT,
                        total = files.len()
                    )),
            );
        }
        card = card.child(toggle.child(div().flex_1()).child(disclosure_chevron(
            format!("files-caret-{message_ix}"),
            expanded,
            IconSize::XSmall.px(&theme),
            theme.text_muted,
            &theme,
        )));
    }

    card
}

fn toggle_index(set: &Rc<RefCell<HashSet<usize>>>, ix: usize) {
    let mut set = set.borrow_mut();
    if !set.remove(&ix) {
        set.insert(ix);
    }
}

/// The leading glyph for a tool card — a HugeIcons stroke-rounded SVG from
/// `assets/icons/tools/`. Tools are grouped by the kind of work so a turn
/// scans by shape: explore (read/search/find/list), mutate (edit/write),
/// execute (bash), delegate (task/skill/mcp/web), and a wrench fallback so
/// an unknown tool still renders a real mark.
pub(crate) fn activity_icon(name: &str) -> &'static str {
    match name {
        "edit" => "icons/tools/edit.svg",
        "write" => "icons/tools/write.svg",
        "read" | "view" => "icons/tools/read.svg",
        "grep" | "search" => "icons/tools/search.svg",
        "find" | "glob" => "icons/tools/find.svg",
        "list" | "ls" | "tree" => "icons/tools/list.svg",
        "bash" | "shell" | "terminal" | "exec" | "run" => "icons/tools/bash.svg",
        "task" | "agent" | "subagent" => "icons/tools/task.svg",
        "web_search" | "websearch" | "search_web" | "browse" => "icons/tools/web.svg",
        "web_fetch" | "webfetch" | "fetch" | "open_url" => "icons/tools/fetch.svg",
        "skill" => "icons/tools/skill.svg",
        "ask" | "ask_user" | "question" | "elicit" => "icons/tools/ask.svg",
        "todo" | "todo_write" | "plan" | "update_plan" => "icons/tools/todo.svg",
        "notebook" | "eval" | "execute_code" | "codemode" => "icons/tools/code.svg",
        "tool_search" => "icons/tools/search.svg",
        name if name.starts_with("mcp") || name.contains("mcp_resource") => "icons/tools/mcp.svg",
        _ => "icons/tools/tool.svg",
    }
}

/// A tool glyph in its category badge: a 22px rounded square washed at a low
/// alpha of the tone, the glyph at full strength. The wash lifts the icon out
/// of the prose column so a tool row reads as a control at a glance, in every
/// palette. `tone` is the state color while the call runs/fails, the work
/// kind's tint once it settles (see `work_tint`).
fn activity_badge(icon: &'static str, tone: Hsla, theme: &Theme) -> gpui::Div {
    icon_tile(
        glyph(icon, IconSize::Small.px(theme), tone),
        TileLook::Tinted(tone),
        theme,
    )
}

/// A row's leading glyph inside an expanded activity group: the bare tool
/// glyph, no tile. The glyph shape names the kind; the group's rail already
/// groups the rows, so a tinted square per row was a third container.
fn activity_glyph(icon: &'static str, tone: Hsla, theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .size(activity_glyph_size(theme))
        .flex()
        .items_center()
        .justify_center()
        .child(glyph(icon, activity_glyph_size(theme), tone))
}

fn activity_glyph_size(theme: &Theme) -> Pixels {
    IconSize::Small.px(theme)
}

/// One row height for thoughts and tool calls inside an activity group, so
/// their glyphs, labels and carets hold one column down the turn.
fn activity_row_height(theme: &Theme) -> Pixels {
    ButtonSize::Medium.height(theme)
}

/// A settled activity row: no fill, no frost — only the inspector radius so
/// its hover wash has the card's shape, and a transparent 1px edge so it is
/// the same size as the card it becomes when opened (no layout jump).
fn flat_activity_row<E: Styled>(el: E, theme: &Theme) -> E {
    el.rounded(crate::theme::tokens::panel::RADIUS.px(theme))
        .border_1()
        .border_color(gpui::transparent_black())
}

/// Split a Pi MCP tool name (`mcp__<server>__<tool>`) into `(server, tool)`
/// for the card header. Pi sanitizes both halves to `[A-Za-z0-9_-]` and joins
/// them with `__`; a server name that itself contains `__` would split early,
/// which is the one lossy case — the full name still reaches the model and the
/// expanded args.
pub(crate) fn mcp_tool_parts(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server, tool))
}

/// Human label for a tool card header. Known pi tools get a short, scannable
/// verb ("Run", "Read", "Find files"); anything else falls back to the
/// capitalized tool name so an unknown tool never renders blank.
fn activity_action_label(name: &str) -> String {
    let known = match name {
        "bash" | "shell" | "terminal" | "exec" | "run" => Some("Run"),
        "read" | "view" => Some("Read"),
        "edit" => Some("Edit"),
        "write" => Some("Write"),
        "grep" | "search" => Some("Search"),
        "find" | "glob" => Some("Find files"),
        "list" | "ls" | "tree" => Some("List"),
        "task" | "agent" | "subagent" => Some("Task"),
        "web_search" | "websearch" | "search_web" | "browse" => Some("Web search"),
        "web_fetch" | "webfetch" | "fetch" | "open_url" => Some("Fetch"),
        "skill" => Some("Skill"),
        "ask" | "ask_user" | "question" | "elicit" => Some("Ask"),
        "todo" | "todo_write" | "plan" | "update_plan" => Some("Plan"),
        "notebook" | "eval" | "execute_code" | "codemode" => Some("Run code"),
        "tool_search" => Some("Find tools"),
        "list_mcp_resources" | "list_mcp_resource_templates" => Some("List resources"),
        "read_mcp_resource" => Some("Read resource"),
        _ => None,
    };
    if let Some(label) = known {
        return label.to_string();
    }
    if name.starts_with("mcp") {
        return "MCP".to_string();
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Tool".to_string(),
    }
}

pub(crate) fn active_user_index(
    messages: &[ChatMessage],
    streaming: Option<usize>,
    viewport_hint: Option<usize>,
) -> Option<usize> {
    if messages.is_empty() {
        return None;
    }
    // The reader scrolled away from the live edge: the active tick is the
    // turn the viewport is reading — the newest user turn at or above the
    // first visible row — not the latest turn in the transcript. This holds
    // while a run streams too: scrolling up to read history must move the
    // rail, and clicking a tick must be able to leave the streaming turn.
    if let Some(first_visible) = viewport_hint {
        let clamped = first_visible.min(messages.len() - 1);
        if let Some(ix) = messages[..clamped + 1]
            .iter()
            .enumerate()
            .rev()
            .find(|(_, message)| message.user)
            .map(|(ix, _)| ix)
        {
            return Some(ix);
        }
    }
    let end = streaming
        .unwrap_or(messages.len() - 1)
        .min(messages.len() - 1);
    messages[..end + 1]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message.user)
        .map(|(ix, _)| ix)
}

fn starts_followup_turn(messages: &[ChatMessage], ix: usize) -> bool {
    ix > 0 && messages[ix].user && !messages[ix - 1].user
}

#[cfg(test)]
mod tests {

    /// A running child names what it is actually doing: a tool call or a
    /// guard's refusal is not "thinking", whatever the run status says.
    #[test]
    fn a_running_childs_status_word_follows_its_phase() {
        let label = |phase: &str| {
            subagent_status_label(&crate::subagent::SubagentChild::from_value(
                &serde_json::json!({"agent": "scout", "status": "running", "phase": phase}),
            ))
        };
        assert_eq!(label("thinking"), tr!("transcript_view.subagent_thinking"));
        assert_eq!(label("tool"), tr!("transcript_view.subagent_running_tool"));
        assert_eq!(label("blocked"), tr!("transcript_view.subagent_blocked"));
        assert_eq!(label("queued"), tr!("transcript_view.subagent_waiting_slot"));
    }
    use super::*;

    /// Settled activity rows are flat: a thought never paints a card, and a
    /// tool call paints the shared transcript card fill only once it holds
    /// something (open detail or an error strip).
    #[test]
    fn settled_activity_rows_are_flat_and_open_tool_cards_frost() {
        for base in [Theme::dark(), Theme::light()] {
            for (active, glass) in [(false, false), (true, false), (true, true)] {
                let theme = base.with_wallpaper(theme::SurfaceTreatment {
                    active,
                    glass,
                    card_alpha: 0.8,
                    ..theme::SurfaceTreatment::OPAQUE
                });
                let mut card =
                    div().inspector_card(&theme, frosted_transcript_fill(theme));
                let expected = Some(frosted_transcript_fill(theme).into());
                assert_eq!(card.style().background, expected);
            }
        }
        // A flat row has no fill and keeps the card's 1px edge, so opening it
        // into a card does not move anything.
        let theme = Theme::dark();
        let mut row = flat_activity_row(div(), &theme);
        assert_eq!(row.style().background, None);
        assert_eq!(row.style().border_color, Some(gpui::transparent_black()));
        // The thought row's source stays flat (guards a card or an `overlay`
        // slab creeping back), and the tool card frosts only when carded.
        let source = include_str!("transcript_view.rs");
        let start = source.find("fn render_thinking_body(").expect("thinking body");
        let body = &source[start..start + 4000];
        assert!(body.contains("flat_activity_row(div(), &theme)"));
        assert!(!body.contains(".inspector_card("));
        assert!(!body.contains(".bg(theme.overlay)"));
        let start = source.find("fn render_activity_card(").expect("tool card");
        let card = &source[start..start + 6000];
        assert!(card.contains("if carded {"));
    }

    /// A code block frosts exactly where the inspector glass does, on the
    /// code well's contrast-floored fill; elsewhere it is the opaque card.
    #[test]
    fn code_blocks_frost_with_the_inspector_glass() {
        for base in [Theme::dark(), Theme::light()] {
            for active in [false, true] {
                let theme = base.with_wallpaper(theme::SurfaceTreatment {
                    active,
                    glass: true,
                    card_alpha: 0.8,
                    ..theme::SurfaceTreatment::OPAQUE
                });
                let mut card = code_block_surface(div(), theme);
                let style = card.style();
                if theme.floating_glass_sigma().is_some() {
                    assert_eq!(
                        style.background,
                        Some(theme.inspector_well(theme.code_bg).into())
                    );
                    assert_ne!(style.border_color, Some(theme.hairline()));
                } else {
                    assert_eq!(style.background, Some(theme.code_bg.into()));
                    assert_eq!(style.border_color, Some(theme.hairline()));
                }
            }
        }
    }

    /// The reader's bubble and the tool card's terminal plane are glass only
    /// while wallpaper glass actually frosts behind them; every other case
    /// keeps the opaque palette surface.
    #[test]
    fn bubble_and_terminal_plane_go_glass_only_with_active_glass() {
        for base in [Theme::dark(), Theme::light()] {
            for (active, glass) in [(false, false), (false, true), (true, false), (true, true)] {
                let theme = base.with_wallpaper(theme::SurfaceTreatment {
                    active,
                    glass,
                    card_alpha: 0.8,
                    ..theme::SurfaceTreatment::OPAQUE
                });
                let frosted = active && glass;
                let (bubble, code) = if frosted {
                    (
                        theme.card_fill(theme.surface_elevated),
                        theme.card_fill(theme.code_bg),
                    )
                } else {
                    (theme.surface_elevated, theme.code_bg)
                };
                assert_eq!(theme.glass_fill(theme.code_bg), code);
                let mut row = user_message_bubble("hi", theme, None);
                assert_eq!(row.style().background, Some(bubble.into()));
                if frosted {
                    assert!(bubble.a < 1.0, "the bubble lets the frost through");
                }
            }
        }
    }

    #[test]
    fn frosted_transcript_fill_uses_guarded_surface_only_for_active_glass() {
        for base in [Theme::dark(), Theme::light()] {
            for (active, glass) in [(false, false), (false, true), (true, false), (true, true)] {
                let theme = base.with_wallpaper(theme::SurfaceTreatment {
                    active,
                    glass,
                    card_alpha: 0.8,
                    ..theme::SurfaceTreatment::OPAQUE
                });
                // Over a wallpaper the wallpaper decides; with none, the
                // inspector rule frosts dark palettes (where the renderer and
                // the OS allow) and keeps light palettes on the opaque plane.
                let expected = match (active, glass) {
                    (true, true) => theme.card_fill(theme.surface_secondary),
                    (true, false) => theme.overlay,
                    (false, _) if theme.floating_glass_sigma().is_some() => {
                        theme.inspector_fill(theme.surface_secondary)
                    }
                    (false, _) => theme.overlay,
                };
                assert_eq!(frosted_transcript_fill(theme), expected);
                if !active && theme.mode == ThemeMode::Light {
                    assert_eq!(frosted_transcript_fill(theme), theme.overlay);
                }
            }
        }
    }

    #[test]
    fn streaming_fade_only_affects_new_text_and_finishes() {
        let mut fade = StreamFade::default();
        let start = Instant::now();
        let run = |len| TextRun {
            len,
            font: ui_font(),
            color: gpui::hsla(0., 0., 0., 1.),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        fade.apply("Hi", vec![run(2)], start);
        let appended = fade.apply("Hi é", vec![run(5)], start);
        assert_eq!(appended.iter().map(|r| r.len).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(appended[0].color.a, 1.);
        assert!((appended[1].color.a - 0.55).abs() < 0.001);
        let finished = fade.apply("Hi é", vec![run(5)], start + Duration::from_millis(140));
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].color.a, 1.);
    }

    #[test]
    fn copy_hover_retargets_from_the_visible_opacity() {
        let theme = Theme::dark();
        let half = Motion::Interaction.duration(&theme) / 2;
        let mut hover = SectionHover::default();
        assert!(hover.retarget(true, &theme));
        // Repeating the same target must not restart the transition.
        assert!(!hover.retarget(true, &theme));
        assert!((hover.opacity_at(Duration::ZERO) - COPY_REST_OPACITY).abs() < 0.001);
        let mid = hover.opacity_at(half);
        assert!(mid > COPY_REST_OPACITY && mid < 1.0);
        // Make the transition half-elapsed, then reverse it. The new target
        // must begin at the value that was already on screen.
        hover.started = Instant::now() - half;
        assert!(hover.retarget(false, &theme));
        assert!((hover.opacity_at(Duration::ZERO) - mid).abs() < 0.001);
    }

    /// Reduce Motion collapses the fade instead of animating it — the leak this
    /// fade used to have, because it read the role's `nominal()` duration.
    #[test]
    fn copy_hover_collapses_under_reduce_motion() {
        let mut theme = Theme::dark();
        theme.ui.motion = crate::theme::MotionPreference::Reduced;
        let mut hover = SectionHover::default();
        assert!(hover.retarget(true, &theme));
        assert_eq!(hover.duration, Duration::ZERO);
        assert_eq!(hover.opacity_at(Duration::ZERO), 1.0);
        assert!(hover.retarget(false, &theme));
        assert_eq!(hover.opacity_at(Duration::ZERO), COPY_REST_OPACITY);
    }

    #[test]
    fn streaming_fade_handles_replaced_unicode_text() {
        let mut fade = StreamFade::default();
        let start = Instant::now();
        fade.apply("éclair", Vec::new(), start);
        fade.apply("ê", Vec::new(), start);
        assert_eq!(fade.chunks[0].0, 0.."ê".len());
    }

    #[test]
    fn fold_label_falls_back_without_elapsed() {
        assert_eq!(fold_label(None), "Worked");
        assert_eq!(
            fold_label(Some(Duration::from_secs(341))),
            "Worked for 5 minutes 41 seconds"
        );
    }

    #[test]
    fn step_thinking_duration_prefers_live_and_estimates_on_reload() {
        let step = |thinking: &str, timestamp: Option<i64>, duration: Option<Duration>| Step {
            thinking: thinking.into(),
            timestamp,
            thinking_duration: duration,
            ..Step::default()
        };
        // A measured duration always wins over the timestamp estimate.
        let live = vec![
            step("a", Some(1_000), Some(Duration::from_millis(2_500))),
            step("b", Some(9_999), None),
        ];
        assert_eq!(
            step_thinking_duration(&live, 0),
            Some(Duration::from_millis(2_500))
        );
        // Reload: estimated from the gap to the next step's timestamp.
        let reload = vec![step("a", Some(1_000), None), step("b", Some(4_500), None)];
        assert_eq!(
            step_thinking_duration(&reload, 0),
            Some(Duration::from_millis(3_500))
        );
        // The last step has no following timestamp to measure against.
        assert_eq!(step_thinking_duration(&reload, 1), None);
        // A step without reasoning has no duration at all.
        let no_think = vec![step("", Some(1_000), None), step("b", Some(2_000), None)];
        assert_eq!(step_thinking_duration(&no_think, 0), None);
    }

    #[test]
    fn split_thinking_scroll_chains_only_past_the_edges() {
        // Mid-card: the full delta stays on the card, nothing forwarded.
        assert_eq!(
            split_thinking_scroll(px(-40.), px(100.), px(-10.)),
            (px(-50.), px(0.))
        );
        // At the bottom: the overshoot is clamped off and forwarded whole.
        assert_eq!(
            split_thinking_scroll(px(-95.), px(100.), px(-10.)),
            (px(-100.), px(-5.))
        );
        // At the top scrolling up: the overshoot goes back to the transcript.
        assert_eq!(
            split_thinking_scroll(px(-5.), px(100.), px(10.)),
            (px(0.), px(5.))
        );
        // A card that cannot scroll forwards everything (short content).
        assert_eq!(
            split_thinking_scroll(px(0.), px(0.), px(-10.)),
            (px(0.), px(-10.))
        );
    }

    #[test]
    fn thinking_follow_only_detaches_on_an_upward_wheel() {
        // At the card's bottom (or too short to scroll): follow the stream.
        assert_eq!(
            thinking_follow_after(px(-100.), px(100.), px(-10.)),
            Some(true)
        );
        assert_eq!(thinking_follow_after(px(0.), px(0.), px(-10.)), Some(true));
        assert_eq!(thinking_follow_after(px(0.), px(0.), px(10.)), Some(true));
        // Mid-card, a wheel up detaches; a wheel down leaves the choice be.
        assert_eq!(
            thinking_follow_after(px(-50.), px(100.), px(10.)),
            Some(false)
        );
        assert_eq!(thinking_follow_after(px(-50.), px(100.), px(-10.)), None);
        // A wheel up from the bottom moves off it and detaches.
        assert_eq!(
            thinking_follow_after(px(-90.), px(100.), px(10.)),
            Some(false)
        );
    }

    #[test]
    fn activity_title_counts_delegations_instead_of_other_tools() {
        // A delegation is not "Ran 1 tool": the turn delegated work, and the
        // children's own calls are not the parent's (§9.6).
        let tool = |name: &str| ToolCall {
            name: name.to_string(),
            summary: String::new(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: None,
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        let steps = vec![Step {
            thinking: "plan".into(),
            tools: vec![tool("subagent"), tool("subagent"), tool("bash")],
            ..Step::default()
        }];
        assert_eq!(
            activity_title(&steps, false),
            "Delegated to 2 agents · Ran 1 command · 1 thought"
        );
    }

    fn read_tool(args: Value, text: &str) -> ToolCall {
        ToolCall {
            name: "read".into(),
            summary: String::new(),
            path: Some("/repo/src/ui/button.rs".into()),
            added: 0,
            removed: 0,
            id: None,
            args: Some(args),
            output: Some(serde_json::json!({ "content": [{ "type": "text", "text": text }] })),
            failed: false,
            facts: Default::default(),
            details: None,
        }
    }

    #[test]
    fn read_listing_strips_pis_note_and_reads_the_range() {
        let tool = read_tool(
            serde_json::json!({ "path": "/repo/src/ui/button.rs", "offset": 900, "limit": 3 }),
            "        a,\n            b,\n        c\n\n[512 more lines in file. Use offset=903 to continue.]",
        );
        let listing = read_listing(&tool).expect("a listing");
        assert_eq!(listing.code, "        a,\n            b,\n        c");
        assert_eq!(listing.display, "a,\n    b,\nc");
        assert_eq!((listing.first_line, listing.last_line), (900, 902));
        assert_eq!(listing.total, Some(1414));
        assert!(listing.is_partial());

        let tool = read_tool(
            serde_json::json!({ "path": "/repo/a.rs" }),
            "x\ny\n\n[Showing lines 1-2 of 4000. Use offset=3 to continue.]",
        );
        let listing = read_listing(&tool).expect("a listing");
        assert_eq!(listing.total, Some(4000));
        assert!(listing.is_partial());

        // A whole small file: no note, nothing to say about a range.
        let listing = read_listing(&read_tool(serde_json::json!({}), "fn main() {}\n")).unwrap();
        assert_eq!(listing.total, None);
        assert!(!listing.is_partial());

        // A bracket inside the file is content, not pi's note.
        let listing =
            read_listing(&read_tool(serde_json::json!({}), "let a = 1;\n\n[b]")).unwrap();
        assert_eq!(listing.code, "let a = 1;\n\n[b]");

        // pi's own notice, a failed call and other tools are left to the
        // generic detail.
        let notice = "[Line 1 is 80KB, exceeds 50KB limit. Use bash: sed -n '1p' a]";
        assert!(read_listing(&read_tool(serde_json::json!({}), notice)).is_none());
        let mut failed = read_tool(serde_json::json!({}), "x");
        failed.failed = true;
        assert!(read_listing(&failed).is_none());
        let mut other = read_tool(serde_json::json!({}), "x");
        other.name = "grep".into();
        assert!(read_listing(&other).is_none());
    }

    #[test]
    fn path_lang_reads_extension_or_bare_name() {
        assert_eq!(path_lang("/r/src/main.rs"), Some(highlight::Lang::Rust));
        assert_eq!(path_lang("Dockerfile"), Some(highlight::Lang::Shell));
        assert_eq!(path_lang("/r/notes.txt"), None);
    }

    #[test]
    fn command_preview_drops_the_workspace_prelude_only() {
        let root = Path::new("/Users/me/repo");
        let cmd = r#"cd /Users/me/repo && export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p devices"#;
        assert_eq!(command_preview(cmd, Some(root)), "cargo test -p devices");
        // A trailing slash, quotes and `;` read the same.
        assert_eq!(
            command_preview("cd '/Users/me/repo/'; ls -la", Some(root)),
            "ls -la"
        );
        // A `cd` elsewhere is a fact about where it ran: kept.
        assert_eq!(
            command_preview("cd /tmp && ls", Some(root)),
            "cd /tmp && ls"
        );
        assert_eq!(command_preview("cd /Users/me/repo && ls", None), "cd /Users/me/repo && ls");
        // Never strips to nothing, and a quote hiding the separator stops it.
        assert_eq!(
            command_preview("cd /Users/me/repo &&", Some(root)),
            "cd /Users/me/repo &&"
        );
        assert_eq!(
            command_preview(r#"export X="a && b" && run"#, Some(root)),
            r#"export X="a && b" && run"#
        );
        assert_eq!(command_preview("export 1X=2 && run", Some(root)), "export 1X=2 && run");
        assert_eq!(command_preview("sed -n 1,2p f; git diff", Some(root)), "sed -n 1,2p f; git diff");
    }

    #[test]
    fn thought_preview_is_the_first_plain_sentence() {
        assert_eq!(
            thought_preview("\n## **Plan**\nmore").as_deref(),
            Some("Plan")
        );
        assert_eq!(
            thought_preview("Formatting needs `cargo fmt`. Then clippy.").as_deref(),
            Some("Formatting needs cargo fmt.")
        );
        assert_eq!(thought_preview("  \n "), None);
    }

    #[test]
    fn whitespace_only_thoughts_are_skipped_and_paragraphs_trim_blank_runs() {
        assert!(normalize_thinking_paragraphs("\n\n  \n").is_empty());
        assert_eq!(
            normalize_thinking_paragraphs(
                "**Launching Automation Tasks**\n\nI've initiated the watcher.\nSecond line.  \n\n\n"
            ),
            vec![
                "**Launching Automation Tasks**".to_string(),
                "I've initiated the watcher.\nSecond line.".to_string(),
            ]
        );
    }

    #[test]
    fn settled_thoughts_fold_unless_the_reader_opened_them() {
        assert!(!thought_collapsed(None, true), "a live thought is open");
        assert!(thought_collapsed(None, false), "a settled thought folds");
        assert!(!thought_collapsed(Some(false), false));
        assert!(thought_collapsed(Some(true), true));
    }

    #[test]
    fn activity_group_marks_only_work_in_progress_or_failure() {
        assert_eq!(activity_group_state(false, false), None);
        assert_eq!(
            activity_group_state(false, true),
            Some(ActivityGroupState::Failed)
        );
        assert_eq!(
            activity_group_state(true, false),
            Some(ActivityGroupState::Working)
        );
        assert_eq!(
            activity_group_state(true, true),
            Some(ActivityGroupState::Working)
        );
    }

    #[test]
    fn activity_title_aggregates_every_step() {
        let tool = |name: &str| ToolCall {
            name: name.to_string(),
            summary: String::new(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: None,
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        // Two steps' worth of work lands on one summary line — counts span
        // every step instead of one "Ran …" row per step.
        let steps = vec![
            Step {
                thinking: "first".into(),
                tools: vec![tool("edit")],
                ..Step::default()
            },
            Step {
                thinking: "second".into(),
                tools: vec![tool("bash"), tool("read")],
                ..Step::default()
            },
        ];
        assert_eq!(
            activity_title(&steps, false),
            "Ran 1 command · Read 1 file · Edited 1 file · 2 thoughts"
        );
        assert_eq!(
            activity_title(&steps, true),
            "Ran 1 command · Read 1 file · Edited 1 file · Thinking"
        );
        assert_eq!(activity_title(&[], false), "Worked");
        // A failed call is said in words, with its count, after the work.
        let mut failing = steps.clone();
        failing[1].tools[0].failed = true;
        assert_eq!(
            activity_title(&failing, false),
            "Ran 1 command · Read 1 file · Edited 1 file · 2 thoughts · 1 failed"
        );
    }

    /// The thought row's caret follows the shared contract: `›` folded, `⌄`
    /// open — the same reading as the tool rows beside it.
    #[test]
    fn thought_caret_passes_open_not_collapsed() {
        let source = include_str!("transcript_view.rs");
        let start = source.find("\"thought-caret-{}-{}\"").expect("thought caret");
        let call = &source[start..start + 120];
        assert!(call.contains("!collapsed,"), "{call}");
    }

    #[test]
    fn duration_format_matches_spoken_forms() {
        assert_eq!(format_duration(Duration::from_secs(1)), "1 second");
        assert_eq!(format_duration(Duration::from_secs(12)), "12 seconds");
        assert_eq!(format_duration(Duration::from_secs(60)), "1 minute");
        assert_eq!(
            format_duration(Duration::from_secs(100)),
            "1 minute 40 seconds"
        );
        assert_eq!(
            format_duration(Duration::from_secs(341)),
            "5 minutes 41 seconds"
        );
        assert_eq!(format_duration(Duration::from_secs(3_600)), "1 hour");
        assert_eq!(
            format_duration(Duration::from_secs(3_721)),
            "1 hour 2 minutes"
        );
    }

    #[test]
    fn working_elapsed_uses_short_form() {
        assert_eq!(format_working_elapsed(Duration::from_secs(0)), "0s");
        assert_eq!(format_working_elapsed(Duration::from_secs(12)), "12s");
        assert_eq!(format_working_elapsed(Duration::from_secs(60)), "1m");
        assert_eq!(format_working_elapsed(Duration::from_secs(341)), "5m 41s");
        assert_eq!(format_working_elapsed(Duration::from_secs(3_600)), "1h");
        assert_eq!(format_working_elapsed(Duration::from_secs(3_721)), "1h 2m");
    }

    #[test]
    fn streaming_tps_prefers_reported_output_and_guards_early() {
        let message = |output: u64, text: &str| ChatMessage {
            user: false,
            summary: None,
            steps: vec![Step {
                text: text.into(),
                usage: (output > 0).then_some(MessageUsage {
                    input: 0,
                    output,
                    cache_read: 0,
                    cache_write: 0,
                    total: output,
                    cost: None,
                }),
                ..Step::default()
            }],
            images: Vec::new(),
            elapsed: None,
            finished_at: None,
            error: None,
            aborted: false,
        };

        // Provider-reported output wins over the char estimate.
        let reported = message(80, "short");
        assert_eq!(streamed_output_tokens(&reported), 80);
        assert_eq!(
            streaming_tps(&reported, Some(Duration::from_secs(2))),
            Some(40.0)
        );
        // Under a second, and with no clock, there is no rate yet.
        assert_eq!(
            streaming_tps(&reported, Some(Duration::from_millis(800))),
            None
        );
        assert_eq!(streaming_tps(&reported, None), None);

        // Without provider usage the estimate is chars/4: 40 chars -> 10
        // tokens over 2s -> 5.0.
        let estimated = message(0, &"a".repeat(40));
        assert_eq!(streamed_output_tokens(&estimated), 10);
        assert_eq!(
            streaming_tps(&estimated, Some(Duration::from_secs(2))),
            Some(5.0)
        );

        // No text and no usage: no rate.
        let empty = message(0, "");
        assert_eq!(streaming_tps(&empty, Some(Duration::from_secs(2))), None);
    }

    /// A streaming turn's clock sums the settled steps' durations plus the
    /// live step's elapsed time, so a step that follows a tool call is not
    /// measured against the whole run's token count.
    #[test]
    fn live_generation_clock_spans_settled_and_streaming_steps() {
        let step = |duration: Option<Duration>, generation_time: Option<Duration>| Step {
            duration,
            generation_time,
            ..Step::default()
        };
        let message = |steps: Vec<Step>| ChatMessage {
            user: false,
            summary: None,
            steps,
            images: Vec::new(),
            elapsed: None,
            finished_at: None,
            error: None,
            aborted: false,
        };

        // A single streaming step uses just its own request clock.
        let one = message(vec![step(None, None)]);
        assert_eq!(
            live_generation_clock(&one, Some(Duration::from_secs(5))),
            Some(Duration::from_secs(5))
        );

        // A settled step's pi duration plus the live step's elapsed time.
        let two = message(vec![
            step(Some(Duration::from_secs(3)), None),
            step(None, None),
        ]);
        assert_eq!(
            live_generation_clock(&two, Some(Duration::from_secs(2))),
            Some(Duration::from_secs(5))
        );

        // Without a live clock, the step's client measurement is the fallback.
        let fallback = message(vec![step(None, Some(Duration::from_secs(4)))]);
        assert_eq!(
            live_generation_clock(&fallback, None),
            Some(Duration::from_secs(4))
        );

        // No steps: no clock at all.
        assert_eq!(
            live_generation_clock(&message(Vec::new()), Some(Duration::from_secs(1))),
            None
        );
    }

    #[test]
    fn format_tps_reads_compactly() {
        assert_eq!(format_tps(42.4), "42");
        assert_eq!(format_tps(7.44), "7.4");
        assert_eq!(format_tps(0.0), "0");
        assert_eq!(format_tps(f64::NAN), "0");
    }

    /// The resting footer metric is tokens in and out only; cache share, cost
    /// and output rate live in the hover breakdown card.
    #[test]
    fn footer_metric_rests_on_tokens_in_and_out() {
        let usage = MessageUsage {
            input: 141_400,
            output: 24_700,
            cache_read: 135_000,
            cache_write: 0,
            total: 166_100,
            cost: Some(0.42),
        };
        let label = footer_metric_label(&usage);
        assert_eq!(label, "↑141.4K ↓24.7K");
        assert!(!label.contains('·'), "no trailing statistics: {label}");
    }

    /// The changed-files summary is a borderless well with ONE header line:
    /// title and delta side by side (not stacked under an icon tile), three
    /// file rows, and the "show more" toggle for the rest.
    #[gpui::test]
    fn changed_files_well_has_a_one_line_header(cx: &mut gpui::TestAppContext) {
        struct Probe {
            files: Vec<crate::turn_review::ChangedFile>,
            scroller: MessageScrollerState,
        }
        impl gpui::Render for Probe {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let theme = Theme::for_id(theme::ThemeId::Orbit);
                div().w(px(640.)).child(render_changed_files(
                    &self.files,
                    theme,
                    None,
                    0,
                    None,
                    false,
                    Rc::default(),
                    self.scroller.clone(),
                    None,
                ))
            }
        }

        cx.update(|cx| cx.set_global(Theme::for_id(theme::ThemeId::Orbit)));
        let files = (0..5)
            .map(|ix| (format!("src/file_{ix}.rs"), 10 + ix as u64, ix as u64))
            .collect();
        let (view, cx) = cx.add_window_view(|_, _| Probe {
            files,
            scroller: MessageScrollerState::new(1),
        });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(700.), px(400.)),
            |_, _| view.clone(),
        );
        let header = cx
            .debug_bounds("changed-files-header-0")
            .expect("changed-files header laid out");
        assert!(
            header.size.height <= px(44.51),
            "the header is one line, not a stacked title and delta: {header:?}"
        );
        let card = cx.debug_bounds("changed-files-0").expect("changed-files well");
        // Header, three 32px rows, the bottom inset and the 34px toggle.
        assert!(
            card.size.height <= header.size.height + px(3. * 32. + 4. + 34. + 2.5),
            "the well shows three rows and its toggle: card {card:?}, header {header:?}"
        );
    }

    #[test]
    fn generation_tps_uses_output_over_active_decode_time() {
        let usage = MessageUsage {
            input: 100,
            output: 90,
            cache_read: 0,
            cache_write: 0,
            total: 190,
            cost: None,
        };
        assert_eq!(
            generation_tps(&usage, Some(Duration::from_secs(3))),
            Some(30.0)
        );
        // No clock, under a second, or no output: not a rate yet.
        assert_eq!(generation_tps(&usage, None), None);
        assert_eq!(
            generation_tps(&usage, Some(Duration::from_millis(900))),
            None
        );
        let no_output = MessageUsage {
            output: 0,
            ..usage.clone()
        };
        assert_eq!(
            generation_tps(&no_output, Some(Duration::from_secs(3))),
            None
        );
    }

    /// The changed-files summary sits on the same material as the transcript's
    /// other cards in every wallpaper treatment, and with no wallpaper it is a
    /// visible step off the canvas: the `surface_secondary` well it replaced
    /// was 1.02:1, darker than the canvas, in dark palettes.
    #[test]
    fn changed_files_card_is_the_transcript_card_material() {
        for base in [Theme::dark(), Theme::light()] {
            for (active, glass) in [(false, false), (false, true), (true, false), (true, true)] {
                let theme = base.with_wallpaper(theme::SurfaceTreatment {
                    active,
                    glass,
                    card_alpha: 0.8,
                    ..theme::SurfaceTreatment::OPAQUE
                });
                let mut card = changed_files_surface(div(), theme);
                assert_eq!(
                    card.style().background,
                    Some(frosted_transcript_fill(theme).into()),
                    "{:?} active {active} glass {glass}",
                    theme.mode
                );
            }
        }
        // Opaque, no wallpaper: the card's plate lifts it off the canvas
        // instead of sinking below it.
        for id in theme::ThemeId::ALL {
            let theme = Theme::for_id(id).with_wallpaper(theme::SurfaceTreatment::OPAQUE);
            if theme.floating_glass_sigma().is_some() {
                continue;
            }
            let plate = frosted_transcript_fill(theme);
            let (canvas, ink) = (theme.background.to_rgb(), plate.to_rgb());
            let a = plate.a;
            let card = [
                ink.r * a + canvas.r * (1. - a),
                ink.g * a + canvas.g * (1. - a),
                ink.b * a + canvas.b * (1. - a),
            ];
            let ratio =
                crate::wallpaper::contrast_ratio(card, [canvas.r, canvas.g, canvas.b]);
            assert!(
                ratio >= 1.045,
                "{id:?}: the card must be a visible step off the canvas, got {ratio:.3}"
            );
        }
    }

    #[test]
    fn changed_files_title_uses_screenshot_copy() {
        assert_eq!(changed_files_title(1), "Changed 1 file");
        assert_eq!(changed_files_title(2), "Changed 2 files");
    }

    /// The run footer (copy + time + usage) lives once, on the tail summary;
    /// the last message's own footer steps aside so the details don't repeat.
    #[test]
    fn tail_summary_owns_the_single_footer() {
        // No summary: every message keeps its footer.
        assert!(!suppress_message_footer(false, 0, 3));
        assert!(!suppress_message_footer(false, 2, 3));
        // Summary present: only the last message's footer is suppressed.
        assert!(!suppress_message_footer(true, 0, 3));
        assert!(!suppress_message_footer(true, 1, 3));
        assert!(suppress_message_footer(true, 2, 3));
    }

    #[test]
    fn workspace_relative_path_strips_workspace_prefix() {
        // `Path::is_absolute` needs a drive prefix on Windows, so the root is
        // built from a path that is absolute on whatever host runs the test.
        let root = crate::platform::home_dir().join("orbit-ws");
        let file = root.join("src").join("main.rs");
        assert_eq!(
            workspace_relative_path(&file.to_string_lossy(), Some(&root)),
            "src/main.rs"
        );
        assert_eq!(
            workspace_relative_path("src/main.rs", Some(&root)),
            "src/main.rs"
        );
    }

    #[test]
    fn message_cost_keeps_sub_cent_precision() {
        assert_eq!(format_message_cost(0.0), "$0.00");
        assert_eq!(format_message_cost(0.0012), "$0.0012");
        assert_eq!(format_message_cost(0.45), "$0.45");
        assert_eq!(format_message_cost(12.345), "$12.35");
        assert_eq!(format_message_cost(250.0), "$250");
        assert_eq!(format_message_cost(f64::NAN), "$0.00");
    }

    #[test]
    fn summary_time_label_matches_screenshot_copy() {
        use chrono::{Duration, TimeZone, Timelike, Utc};
        let at = |y: i32, m: u32, d: u32, h: u32, min: u32| {
            Utc.with_ymd_and_hms(y, m, d, h, min, 0)
                .single()
                .unwrap()
                .with_timezone(&chrono::Local)
        };
        // Bucket boundaries are relative to `now`, so the test is
        // timezone-independent.
        let now = at(2026, 9, 8, 16, 0);
        let millis = |dt: chrono::DateTime<chrono::Local>| dt.timestamp_millis();
        // 18:07 local yesterday — the screenshot's "Yesterday 6:07 PM".
        let yesterday = (now - Duration::days(1))
            .with_hour(18)
            .unwrap()
            .with_minute(7)
            .unwrap();
        assert_eq!(
            summary_time_label_at(millis(yesterday), now),
            "Yesterday 6:07 PM"
        );
        // Same day → Today + 12-hour clock, no leading zero on the hour.
        let today = now.with_hour(13).unwrap().with_minute(5).unwrap();
        assert_eq!(summary_time_label_at(millis(today), now), "Today 1:05 PM");
        // Older than yesterday falls back to a short date.
        let older = now - Duration::days(3);
        assert_eq!(
            summary_time_label_at(millis(older), now),
            older.format("%b %-d").to_string()
        );
    }

    #[test]
    fn activity_icon_maps_pi_tools() {
        assert_eq!(activity_icon("edit"), "icons/tools/edit.svg");
        assert_eq!(activity_icon("write"), "icons/tools/write.svg");
        assert_eq!(activity_icon("read"), "icons/tools/read.svg");
        assert_eq!(activity_icon("bash"), "icons/tools/bash.svg");
        assert_eq!(activity_icon("grep"), "icons/tools/search.svg");
        assert_eq!(activity_icon("glob"), "icons/tools/find.svg");
        assert_eq!(activity_icon("mcp"), "icons/tools/mcp.svg");
        assert_eq!(activity_icon("mcp__filesystem"), "icons/tools/mcp.svg");
        assert_eq!(activity_icon("codemode"), "icons/tools/code.svg");
        assert_eq!(activity_icon("tool_search"), "icons/tools/search.svg");
        assert_eq!(activity_icon("read_mcp_resource"), "icons/tools/mcp.svg");
        assert_eq!(activity_icon("list_mcp_resources"), "icons/tools/mcp.svg");
        // An unknown tool keeps a real mark instead of a blank slot.
        assert_eq!(activity_icon("frobnicate"), "icons/tools/tool.svg");
    }

    #[test]
    fn activity_action_label_reads_as_a_verb() {
        assert_eq!(activity_action_label("bash"), "Run");
        assert_eq!(activity_action_label("read"), "Read");
        assert_eq!(activity_action_label("glob"), "Find files");
        assert_eq!(activity_action_label("mcp__github"), "MCP");
        assert_eq!(activity_action_label("codemode"), "Run code");
        assert_eq!(activity_action_label("tool_search"), "Find tools");
        assert_eq!(activity_action_label("read_mcp_resource"), "Read resource");
        // Unknown tools still get a readable, never-blank label.
        assert_eq!(activity_action_label("frobnicate"), "Frobnicate");
        assert_eq!(activity_action_label(""), "Tool");
    }

    #[test]
    fn mcp_tool_names_split_into_server_and_tool() {
        assert_eq!(
            mcp_tool_parts("mcp__github__search_repositories"),
            Some(("github", "search_repositories"))
        );
        assert_eq!(
            mcp_tool_parts("mcp__my_server__get_issue"),
            Some(("my_server", "get_issue"))
        );
        // Non-MCP names and malformed shapes never produce a fake split.
        assert_eq!(mcp_tool_parts("bash"), None);
        assert_eq!(mcp_tool_parts("mcp__github"), None);
        assert_eq!(mcp_tool_parts("mcp____tool"), None);
        assert_eq!(mcp_tool_parts("mcp__server__"), None);
    }

    #[test]
    fn truncation_label_reports_the_line_budget() {
        // A capped read: the agent saw 1,172 of 1,303 lines.
        assert_eq!(
            truncation_label(&ToolFacts {
                truncated: true,
                output_lines: Some(1172),
                total_lines: Some(1303),
            })
            .as_deref(),
            Some("truncated · 1172/1303")
        );
        // A cap with no reported budget still reads as truncated.
        assert_eq!(
            truncation_label(&ToolFacts {
                truncated: true,
                ..ToolFacts::default()
            })
            .as_deref(),
            Some("truncated")
        );
        // A complete result never shows the chip.
        assert_eq!(truncation_label(&ToolFacts::default()), None);
    }

    #[test]
    fn command_tools_surface_the_shell_command_not_json() {
        let bash = ToolCall {
            name: "bash".into(),
            summary: r#"{"command":"ls -la"}"#.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "command": "ls -la" })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert_eq!(tool_command(&bash).as_deref(), Some("ls -la"));
        // The header preview shows the command, not the raw JSON summary.
        assert_eq!(activity_preview(&bash), "ls -la");
        // Non-command tools do not fabricate a command.
        let edit = ToolCall {
            name: "edit".into(),
            ..bash.clone()
        };
        assert_eq!(tool_command(&edit), None);
    }

    #[test]
    fn codemode_previews_the_first_script_line() {
        let codemode = ToolCall {
            name: "codemode".into(),
            summary: r#"{"code":"..."}"#.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({
                "code": "\n\nconst repos = await tools.search_repositories({ q: \"rust gpui\" });\nreturn repos;"
            })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert_eq!(
            activity_preview(&codemode),
            "const repos = await tools.search_repositories({ q: \"rust gpui\" });"
        );
    }

    #[test]
    fn fetch_tools_preview_the_url_not_json() {
        let fetch = ToolCall {
            name: "web_fetch".into(),
            summary: r#"{"url":"https://example.com/docs/start"}"#.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "url": "https://example.com/docs/start" })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert_eq!(
            tool_url(&fetch).as_deref(),
            Some("https://example.com/docs/start")
        );
        // The header drops the scheme so the host leads the line.
        assert_eq!(activity_preview(&fetch), "example.com/docs/start");
        assert_eq!(display_url("http://www.example.com/x"), "example.com/x");
        assert_eq!(display_url("https://example.com"), "example.com");
        assert_eq!(display_url("example.com"), "example.com");

        let search = ToolCall {
            name: "web_search".into(),
            summary: r#"{"query":"rust async book"}"#.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "query": "rust async book" })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert_eq!(
            tool_search_query(&search).as_deref(),
            Some("rust async book")
        );
        assert_eq!(activity_preview(&search), "rust async book");
        // Other tools never fabricate a link or a query.
        assert_eq!(tool_url(&search), None);
        assert_eq!(tool_search_query(&fetch), None);
    }

    #[test]
    fn only_file_tools_get_the_file_glyph() {
        let read = ToolCall {
            name: "read".into(),
            summary: String::new(),
            path: Some("src/main.rs".into()),
            added: 0,
            removed: 0,
            id: None,
            args: None,
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert_eq!(file_preview_path(&read), Some("src/main.rs"));
        // The preview still shows the path (unchanged behavior).
        assert_eq!(activity_preview(&read), "src/main.rs");
        // A search tool's `path` is a scope, not the thing it read; it keeps
        // its generic icon instead of a file glyph.
        let grep = ToolCall {
            name: "grep".into(),
            ..read.clone()
        };
        assert_eq!(file_preview_path(&grep), None);
    }

    #[test]
    fn multiline_command_preview_is_single_line_without_changing_the_command() {
        let command = "python3 - <<'PY'\n  print('hello')\nPY";
        let tool = ToolCall {
            name: "bash".into(),
            summary: command.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "command": command })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert_eq!(
            activity_preview(&tool),
            "python3 - <<'PY' print('hello') PY"
        );
        assert_eq!(tool_command(&tool).as_deref(), Some(command));
    }

    #[test]
    fn long_command_preview_is_left_to_the_row_ellipsis() {
        // Regression: the header used to cut every command at 72 graphemes,
        // leaving half a wide row empty after `-D warn…`.
        let command = "source ~/.cargo/env && cargo clippy -p orbit-pi --all-targets -- -D warnings 2>&1 | tail -40";
        let tool = ToolCall {
            name: "bash".into(),
            summary: command.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "command": command })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        assert!(command.len() > 72);
        assert_eq!(activity_preview(&tool), command);
        let huge = "x".repeat(HEADER_PREVIEW_CAP + 10);
        let tool = ToolCall {
            args: Some(serde_json::json!({ "command": huge })),
            ..tool
        };
        assert!(activity_preview(&tool).ends_with('…'));
    }

    #[test]
    fn line_diff_keeps_context_around_an_insertion() {
        let old =
            "let columns = self.tool_columns();\nlet mut elements = Vec::new();\nfor row in rows {";
        let new = "let columns = self.tool_columns();\nlet total_calls = snapshot.tools.calls.max(1);\nlet mut elements = Vec::new();\nfor row in rows {";
        let rows = line_diff(old, new, Some(highlight::Lang::Rust));
        let kinds: Vec<DiffRowKind> = rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            vec![
                DiffRowKind::Context,
                DiffRowKind::Addition,
                DiffRowKind::Context,
                DiffRowKind::Context,
            ]
        );
        assert_eq!(
            rows[1].text,
            "let total_calls = snapshot.tools.calls.max(1);"
        );
        // The line is lexed, so the keyword carries a token.
        assert!(rows[1].tokens.as_ref().is_some_and(|t| !t.is_empty()));
    }

    #[test]
    fn build_edit_diff_walks_pi_edit_arguments() {
        let tool = ToolCall {
            name: "edit".into(),
            summary: String::new(),
            path: Some("src/view.rs".into()),
            added: 1,
            removed: 1,
            id: None,
            args: Some(serde_json::json!({
                "path": "src/view.rs",
                "edits": [{ "oldText": "let a = 1;", "newText": "let a = 2;" }]
            })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        let rows = build_edit_diff(&tool).expect("diff");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, DiffRowKind::Deletion);
        assert_eq!(rows[1].kind, DiffRowKind::Addition);
        assert_eq!(edit_patch_text(&rows), "-let a = 1;\n+let a = 2;\n");
        // A read tool has no edit text to show.
        let read = ToolCall {
            name: "read".into(),
            ..tool
        };
        assert!(build_edit_diff(&read).is_none());
    }

    #[test]
    fn write_diff_marks_every_line_added() {
        let tool = ToolCall {
            name: "write".into(),
            summary: String::new(),
            path: Some("src/new.rs".into()),
            added: 2,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "path": "src/new.rs", "content": "a\nb\n" })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        let rows = build_edit_diff(&tool).expect("diff");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.kind == DiffRowKind::Addition));
        assert_eq!(rows[1].text, "b");
    }

    #[test]
    fn section_lang_only_highlights_structured_values() {
        assert_eq!(section_lang(None), None);
        assert_eq!(
            section_lang(Some(&Value::String("raw output".into()))),
            None
        );
        assert_eq!(
            section_lang(Some(&serde_json::json!({ "a": 1 }))),
            Some(highlight::Lang::Json)
        );
    }

    #[test]
    fn first_error_line_picks_first_nonempty_string() {
        assert_eq!(
            first_error_line(&Value::String(
                "error: file not found\n  at main.rs:1".into()
            )),
            Some("error: file not found".to_string())
        );
        // Structured results dig out the first text-bearing value.
        assert_eq!(
            first_error_line(&serde_json::json!({"message": {"text": "boom"}})),
            Some("boom".to_string())
        );
        assert_eq!(first_error_line(&serde_json::json!(null)), None);
    }

    #[test]
    fn active_user_index_tracks_streaming_turn() {
        let messages = vec![
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "a".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "b".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "c".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "d".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
        ];
        assert_eq!(active_user_index(&messages, Some(1), None), Some(0));
        assert_eq!(active_user_index(&messages, Some(3), None), Some(2));
        assert_eq!(active_user_index(&messages, None, None), Some(2));
    }

    #[test]
    fn active_user_index_follows_viewport_when_scrolled() {
        let messages = vec![
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "a".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "b".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "c".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "d".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
        ];
        // Reader scrolled back to the first turn: the tick for turn 0 is
        // active even though the newest turn is turn 2.
        assert_eq!(active_user_index(&messages, None, Some(0)), Some(0));
        // Still reading within the first turn's run (row 1).
        assert_eq!(active_user_index(&messages, None, Some(1)), Some(0));
        // Reached the second user turn: its tick takes over.
        assert_eq!(active_user_index(&messages, None, Some(2)), Some(2));
        assert_eq!(active_user_index(&messages, None, Some(3)), Some(2));
        // Out-of-range hint clamps to the last row.
        assert_eq!(active_user_index(&messages, None, Some(99)), Some(2));
        // The viewport wins while a run streams too: clicking a rail tick to
        // read an earlier turn must leave the streaming turn's tick behind.
        assert_eq!(active_user_index(&messages, Some(3), Some(0)), Some(0));
        assert_eq!(active_user_index(&messages, Some(3), Some(1)), Some(0));
        assert_eq!(active_user_index(&messages, Some(3), Some(2)), Some(2));
    }

    #[test]
    fn parse_inline_extracts_bold_code_and_links() {
        let spans = parse_inline("plain **bold** and `code` and [x](https://a.b)");
        assert_eq!(spans.len(), 6);
        assert_eq!(spans[0].text, "plain ");
        assert!(spans[1].bold);
        assert_eq!(spans[1].text, "bold");
        assert!(spans[3].code);
        assert_eq!(spans[3].text, "code");
        assert_eq!(spans[5].link.as_deref(), Some("https://a.b"));
        assert_eq!(spans[5].text, "x");
    }

    #[test]
    fn parse_inline_keeps_unmatched_markers_literal() {
        let spans = parse_inline("a * b ` c [d");
        let joined: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined, "a * b ` c [d");
        assert!(spans.iter().all(|s| !s.bold && !s.code && s.link.is_none()));
    }

    #[test]
    fn parse_inline_escapes_render_literally() {
        let spans = parse_inline(r"\*not bold\*");
        let joined: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined, "*not bold*");
        assert!(spans.iter().all(|s| !s.bold));
    }

    #[test]
    fn parse_blocks_splits_paragraphs_headings_and_fences() {
        let blocks = parse_blocks("one\ntwo\n\n## Title\n\n```rs\nlet a = 1;\n```");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], Block::Paragraph(lines) if lines.join(" ") == "one two"));
        assert!(matches!(&blocks[1], Block::Heading(2, title) if title == "Title"));
        assert!(
            matches!(&blocks[2], Block::Code(Some(lang), lines) if lang == "rs"
            && lines == &["let a = 1;".to_string()])
        );
        // A bare fence carries no language; the chip is simply absent.
        let bare = parse_blocks("```\nx\n```");
        assert!(matches!(&bare[0], Block::Code(None, lines) if lines == &["x".to_string()]));
    }

    #[test]
    fn mermaid_fences_stay_copyable_code_blocks() {
        // D2 revised: a mermaid fence is still parsed as a code block — the
        // renderer upgrades it to a diagram only when it can lay one out, and
        // the source stays one click away. The fallback label is honest about
        // the case where it cannot.
        let blocks = parse_blocks("```mermaid\ngraph TD; A-->B;\n```");
        assert!(matches!(&blocks[0], Block::Code(Some(lang), lines)
                if lang == "mermaid" && lines == &["graph TD; A-->B;".to_string()]));
        assert_eq!(
            code_block_label(Some("Mermaid")),
            "Mermaid · source (preview unavailable)"
        );
    }

    #[gpui::test]
    fn a_mermaid_fence_paints_a_diagram(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));

        struct DiagramDocView;
        impl gpui::Render for DiagramDocView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div().w(px(360.)).child(render_markdown_document(
                    "```mermaid\ngraph TD\n  A[Ask] --> B{Ready?}\n  B -->|yes| C[Ship]\n  B -->|no| A\n```",
                    theme::Theme::for_id(theme::ThemeId::Orbit),
                ))
            }
        }

        let view = cx.update(|_, cx| cx.new(|_| DiagramDocView));
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(420.), px(420.)),
            move |_, _| view.clone(),
        );
        cx.run_until_parked();

        // The drawing gets real bounds: a fallback source block would paint
        // no diagram at all, and a zero-height element would mean layout
        // never reached the canvas.
        let bounds = cx
            .debug_bounds("mermaid-diagram")
            .expect("the diagram is painted");
        assert!(
            bounds.size.width > px(100.),
            "width {:?}",
            bounds.size.width
        );
        assert!(
            bounds.size.height > px(100.),
            "height {:?}",
            bounds.size.height
        );
    }

    #[gpui::test]
    fn user_message_code_block_stays_inside_bubble(cx: &mut gpui::TestAppContext) {
        struct UserMessageView;
        impl gpui::Render for UserMessageView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let theme = theme::Theme::for_id(theme::ThemeId::Orbit);
                let text = "can you remove the\n\n### macOS — Gatekeeper warning\n\nIf macOS blocks the app, run once in Terminal after installing:\n\n```bash\nxattr -cr /Applications/Vox.app\n```\n\nfrom changelog now its signed app";
                div().w_full().flex().flex_col().items_end().child(
                    user_message_bubble(text, theme, None)
                        .debug_selector(|| "test-bubble".into())
                        .child(render_prose(
                            text,
                            0,
                            0,
                            theme,
                            Rc::new(RefCell::new(HashMap::new())),
                            Rc::new(RefCell::new(HashSet::new())),
                            true,
                            true,
                            MessageScrollerState::new(1),
                            None,
                        )),
                )
            }
        }

        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let view = cx.update(|_, cx| cx.new(|_| UserMessageView));
        for width in [320., 700.] {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(600.)),
                |_, _| view.clone(),
            );
            let bubble = cx.debug_bounds("test-bubble").expect("message bubble");
            let code = cx.debug_bounds("code-scroll-0-3").expect("code block");
            assert!(
                code.origin.x >= bubble.origin.x && code.right() <= bubble.right(),
                "code {code:?} exceeds bubble {bubble:?}"
            );
            assert!(bubble.size.width <= px(width));
        }
    }

    #[gpui::test]
    fn a_streaming_fence_keeps_its_source_block(cx: &mut gpui::TestAppContext) {
        // "Once generation is complete": a half-streamed fence is not a graph
        // yet, and laying one out per heartbeat would trade a frame for a
        // flicker. The same fence upgrades as soon as the row settles.
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let settled = Rc::new(Cell::new(false));

        struct StreamingView(Rc<Cell<bool>>);
        impl gpui::Render for StreamingView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let theme = theme::Theme::for_id(theme::ThemeId::Orbit);
                div().w(px(360.)).child(render_code_block(
                    Some("mermaid"),
                    &["graph TD".to_string(), "  A --> B".to_string()],
                    0,
                    0,
                    0,
                    theme,
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashSet::new())),
                    false,
                    self.0.get(),
                    MessageScrollerState::new(1),
                ))
            }
        }

        let view = cx.update(|_, cx| cx.new(|_| StreamingView(settled.clone())));
        let paint = |cx: &mut gpui::VisualTestContext| {
            let view = view.clone();
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(420.), px(420.)),
                move |_, _| view.clone(),
            );
            cx.run_until_parked();
        };
        paint(cx);
        assert!(
            cx.debug_bounds("mermaid-diagram").is_none(),
            "a live row keeps the source block until it settles"
        );

        settled.set(true);
        paint(cx);
        assert!(
            cx.debug_bounds("mermaid-diagram").is_some(),
            "the settled row draws the diagram"
        );
    }

    #[test]
    fn mermaid_fences_upgrade_only_when_a_diagram_lays_out() {
        // The fence tag picks the renderer, not the body: a mermaid fence
        // Orbit cannot draw keeps its source block, and no other fence ever
        // becomes a diagram.
        assert!(mermaid_diagram(Some("mermaid"), "graph TD\n A --> B").is_some());
        assert!(mermaid_diagram(Some("Mermaid"), "flowchart LR\n A --> B").is_some());
        assert!(mermaid_diagram(Some("mermaid"), "pie title Pets").is_none());
        assert!(mermaid_diagram(Some("rust"), "graph TD\n A --> B").is_none());
        assert!(mermaid_diagram(None, "graph TD\n A --> B").is_none());
    }

    #[test]
    fn parse_blocks_collects_loose_and_nested_lists() {
        let blocks = parse_blocks("- a\n- b\n\n  - nested\n\n3. third\n4. fourth");
        assert_eq!(blocks.len(), 2);
        let Block::List(items) = &blocks[0] else {
            panic!("expected list");
        };
        assert_eq!(items.len(), 3);
        assert!(!items[0].ordered);
        assert_eq!(items[2].depth, 1);
        assert_eq!(items[2].text, "nested");
        let Block::List(ordered) = &blocks[1] else {
            panic!("expected ordered list");
        };
        assert!(ordered[0].ordered);
        assert_eq!(ordered[0].number, 3);
    }

    #[test]
    fn parse_blocks_handles_rules_quotes_and_tables() {
        let blocks =
            parse_blocks("---\n\n> quoted\n> lines\n\n| a | b |\n| --- | --- |\n| 1 | 2 |");
        assert!(matches!(blocks[0], Block::Rule));
        assert!(matches!(&blocks[1], Block::Quote(lines) if lines.len() == 2));
        let Block::Table { header, rows, .. } = &blocks[2] else {
            panic!("expected table");
        };
        assert_eq!(header, &["a", "b"]);
        assert_eq!(rows, &[vec!["1".to_string(), "2".to_string()]]);
    }

    #[test]
    fn parse_blocks_turns_standalone_images_into_image_blocks() {
        // Markdown image on its own line, with a title and an angle-wrapped
        // URL (GitHub's escape for spaces).
        let blocks = parse_blocks(
            "Screenshots or recordings\n\n![shot](<https://example.com/a b.png> \"title\")\n\n<img src=\"https://example.com/c.png\" alt=\"html\" />",
        );
        assert!(
            matches!(&blocks[0], Block::Paragraph(lines) if lines == &["Screenshots or recordings".to_string()])
        );
        assert!(matches!(&blocks[1], Block::Image { alt, url }
                if alt == "shot" && url == "https://example.com/a b.png"));
        assert!(matches!(&blocks[2], Block::Image { alt, url }
                if alt == "html" && url == "https://example.com/c.png"));
    }

    #[test]
    fn parse_blocks_handles_github_pasted_image_tags() {
        // GitHub stores a pasted screenshot as a raw `<img>` whose attributes
        // are ordered `alt width height src`, without a self-closing slash.
        let tag = "<img alt=\"Image\" width=\"1450\" height=\"932\" src=\"https://private-user-images.githubusercontent.com/1/2-a.png?jwt=eyJ0eXAi.eyJpc3Mi.OiJnaXRodWI\">";
        let blocks = parse_blocks(&format!(
            "### What happened?\n\n{tag}\n\n### Steps\n\n1. Open\n"
        ));
        assert!(
            matches!(&blocks[1], Block::Image { alt, url }
                if alt == "Image"
                    && url.starts_with("https://private-user-images.githubusercontent.com/1/2-a.png?jwt=")),
            "expected an image block at index 1"
        );
    }

    #[test]
    fn image_markdown_inside_prose_is_not_split() {
        // A line that only *contains* an image stays prose; only a standalone
        // image line becomes a block, so sentences are never cut in half.
        let blocks = parse_blocks("see ![inline](https://example.com/x.png) here");
        assert!(matches!(&blocks[0], Block::Paragraph(lines)
                if lines.join(" ") == "see ![inline](https://example.com/x.png) here"));
    }

    #[test]
    fn quoted_image_lines_are_recognized() {
        // A quoted bug report keeps its `<img>` on a `> ` line; the block stays
        // a Quote, but the line inside it must still parse as an image.
        let blocks = parse_blocks(
            "> ### What happened?\n> <img alt=\"Image\" width=\"1450\" height=\"932\" src=\"https://private-user-images.githubusercontent.com/1/2-a.png?jwt=eyJ0eXAi.eyJpc3Mi.OiJnaXRodWI\">\n> \n> ### Steps\n> 1. Open\n",
        );
        let Block::Quote(lines) = &blocks[0] else {
            panic!("expected the blockquote to stay a Quote");
        };
        assert!(image_line(&lines[1]).is_some());
        assert_eq!(
            image_line(&lines[1]).unwrap().1,
            "https://private-user-images.githubusercontent.com/1/2-a.png?jwt=eyJ0eXAi.eyJpc3Mi.OiJnaXRodWI"
        );
    }

    #[test]
    fn markdown_image_open_action_only_accepts_absolute_http_urls() {
        for url in [
            "https://example.com/shot.png",
            "http://example.com/shot.png",
        ] {
            assert_eq!(markdown_image_open_url(url).as_deref(), Some(url));
        }
        for url in [
            "file:///tmp/shot.png",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
            "ftp://example.com/shot.png",
            "example.com/shot.png",
            "/tmp/shot.png",
            "https://",
            "not a URL",
        ] {
            assert_eq!(
                markdown_image_open_url(url),
                None,
                "unsafe or malformed image target: {url}"
            );
        }
    }

    #[test]
    fn signed_cdn_urls_rewrite_to_the_durable_asset_url() {
        // A screenshot pasted into a reply is stored as a signed
        // `private-user-images` URL whose JWT expires within minutes; the same
        // asset is served forever from `github.com/user-attachments/assets/…`.
        let signed = "https://private-user-images.githubusercontent.com/74659438/656345150-69f721c8-e025-44cd-8242-4e87eef54f7e.png?jwt=eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.expired";
        assert_eq!(
            normalize_image_url(signed),
            "https://github.com/user-attachments/assets/69f721c8-e025-44cd-8242-4e87eef54f7e"
        );
        // The durable form and other hosts are left exactly as written.
        assert_eq!(
            normalize_image_url(
                "https://github.com/user-attachments/assets/69f721c8-e025-44cd-8242-4e87eef54f7e"
            ),
            "https://github.com/user-attachments/assets/69f721c8-e025-44cd-8242-4e87eef54f7e"
        );
        assert_eq!(
            normalize_image_url("https://user-images.githubusercontent.com/1/2-a.png"),
            "https://user-images.githubusercontent.com/1/2-a.png"
        );
        // A signed path without the asset-id–UUID shape stays untouched rather
        // than guessing at a URL that may not exist.
        assert_eq!(
            normalize_image_url(
                "https://private-user-images.githubusercontent.com/1/2-a.png?jwt=x"
            ),
            "https://private-user-images.githubusercontent.com/1/2-a.png?jwt=x"
        );
    }

    #[test]
    fn parse_blocks_reads_task_list_state() {
        let blocks = parse_blocks("- [ ] open\n- [x] done\n- plain");
        let Block::List(items) = &blocks[0] else {
            panic!("expected list");
        };
        assert_eq!(items[0].checked, Some(false));
        assert_eq!(items[0].text, "open");
        assert_eq!(items[1].checked, Some(true));
        assert_eq!(items[1].text, "done");
        assert_eq!(items[2].checked, None);
        assert_eq!(items[2].text, "plain");
    }

    #[test]
    fn parse_blocks_reads_table_alignment() {
        let blocks = parse_blocks("| a | b | c |\n| :-- | :-: | --: |\n| 1 | 2 | 3 |");
        let Block::Table { aligns, .. } = &blocks[0] else {
            panic!("expected table");
        };
        assert_eq!(
            aligns,
            &[TableAlign::Left, TableAlign::Center, TableAlign::Right]
        );
    }

    #[test]
    fn parse_blocks_detects_github_alerts() {
        let blocks = parse_blocks("> [!WARNING]\n> This overwrites the file.");
        let Block::Alert(kind, lines) = &blocks[0] else {
            panic!("expected alert");
        };
        assert_eq!(*kind, AlertKind::Warning);
        assert_eq!(lines, &["This overwrites the file.".to_string()]);
        // A plain blockquote stays a quote.
        let quote = parse_blocks("> just a quote");
        assert!(matches!(&quote[0], Block::Quote(_)));
        // An unknown marker is body text, not an alert.
        let unknown = parse_blocks("> [!SOMETHING]\n> x");
        assert!(matches!(&unknown[0], Block::Quote(_)));
    }

    #[test]
    fn code_block_label_prefers_friendly_names() {
        assert_eq!(code_block_label(Some("ts")), "TypeScript");
        assert_eq!(code_block_label(Some("rs")), "Rust");
        // Unknown fence: keep the raw tag rather than dropping context.
        assert_eq!(code_block_label(Some("brainfuck")), "brainfuck");
        // Bare fence: a generic label keeps the header consistent.
        assert_eq!(code_block_label(None), "Plain text");
    }

    #[test]
    fn block_rhythm_separates_headings_more_than_paragraphs() {
        let para = || Block::Paragraph(vec!["x".into()]);
        let heading = || Block::Heading(2, "h".into());
        let list = || Block::List(Vec::new());
        assert!(block_gap(&para(), &heading()) > block_gap(&para(), &para()));
        assert!(block_gap(&heading(), &para()) < block_gap(&para(), &heading()));
        assert!(block_gap(&para(), &list()) < block_gap(&list(), &para()));
    }

    /// #168: inline code paints as the keycap's shape over its own wash —
    /// 4px corners, 3px each side, 1px over the text — and only runs with
    /// exactly that wash take it.
    #[test]
    fn inline_code_chip_uses_the_keycap_shape_over_the_code_wash() {
        for theme in [Theme::dark(), Theme::light()] {
            let chip = inline_code_chip(&theme);
            assert_eq!(chip.color, theme.inline_code_bg);
            assert_eq!(chip.corner_radius, Radius::Small.px(&theme));
            assert_eq!(chip.padding_x, DynamicSpacing::Base03.px(&theme));
            assert_eq!(chip.padding_y, DynamicSpacing::Base01.px(&theme));
            assert_ne!(chip.color, theme.selection, "a selection stays a rectangle");
        }
    }

    /// The chip geometry the vendored gpui paints (`TextBackgroundChip`).
    #[test]
    fn a_background_chip_hugs_the_text_and_pads_its_sides() {
        let chip = gpui::TextBackgroundChip {
            color: Theme::dark().inline_code_bg,
            corner_radius: px(4.),
            padding_x: px(3.),
            padding_y: px(1.),
        };
        let run = gpui::Bounds {
            origin: gpui::point(px(100.), px(50.)),
            size: gpui::size(px(40.), px(26.)),
        };
        // 26px line, 14px of text (ascent 11 + descent 3): the text box sits
        // 6px down; the chip is that box plus 1px above and below, plus 3px
        // each side.
        let bounds = chip.bounds(run, px(26.), px(11.), px(3.));
        assert_eq!(bounds.origin, gpui::point(px(97.), px(55.)));
        assert_eq!(bounds.size, gpui::size(px(46.), px(16.)));
        // A line no taller than the text clips the padding to the line.
        let tight = chip.bounds(run, px(14.), px(11.), px(3.));
        assert_eq!((tight.origin.y, tight.size.height), (px(50.), px(14.)));
        // The radius never exceeds a capsule.
        assert_eq!(chip.radius(px(16.)), px(4.));
        assert_eq!(chip.radius(px(6.)), px(3.));
    }

    #[test]
    fn markdown_file_destinations_keep_unicode_spaces_and_parentheses() {
        for (markdown, path) in [
            ("[notes](文档 (draft) 100% #1.md:12:3)", "文档 (draft) 100% #1.md:12:3"),
            ("[notes](<~/文档 (draft.md#L3>)", "~/文档 (draft.md#L3"),
            (r"[notes](./notes\).md)", "./notes).md"),
            ("[notes](file:///tmp/%E6%96%87%20%E6%A1%A3.md#L2)", "file:///tmp/%E6%96%87%20%E6%A1%A3.md#L2"),
        ] {
            let spans = parse_inline(markdown);
            let link = spans.iter().find_map(|span| span.link.as_deref()).unwrap();
            assert_eq!(markdown_links::classify(link), MarkdownLink::File(path));
        }
    }

    #[test]
    fn inline_runs_pairs_link_ranges_with_urls() {
        let theme = Theme::dark();
        let spans = parse_inline("see [docs](https://pi.dev) now");
        let (body, runs, links, marks) =
            inline_runs(&spans, FontWeight::NORMAL, theme.text_primary, theme);
        assert_eq!(body.as_ref(), "see docs now");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].1, "https://pi.dev");
        assert_eq!(&body[links[0].0.clone()], "docs");
        assert!(marks.is_empty());
        // Underline style rides on the link run.
        assert!(runs.iter().any(|run| run.underline.is_some()));
    }

    #[test]
    fn color_highlights_preserve_text_links_and_correct_background() {
        for theme in [Theme::dark(), Theme::light()] {
            let spans =
                parse_inline("🎨 `#F4711D` and [#fff](https://example.com) then rgb(244 113 29)");
            let (body, runs, links, _) =
                inline_runs(&spans, FontWeight::NORMAL, theme.text_primary, theme);
            let (runs, links) = highlight_color_values(&body, runs, links, false, theme);
            assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), body.len());
            assert_eq!(&body[links[0].0.clone()], "#fff");
            assert_eq!(links[0].1, "https://example.com");
            let mut offset = 0;
            let mut highlighted = Vec::new();
            for run in &runs {
                let range = offset..offset + run.len;
                if let Some(bg) = run.background_color {
                    if &body[range.clone()] == "#F4711D" {
                        let actual: gpui::Rgba = bg.into();
                        assert!((actual.r - 244. / 255.).abs() < 0.01);
                        assert!((actual.g - 113. / 255.).abs() < 0.01);
                        assert!((actual.b - 29. / 255.).abs() < 0.01);
                        highlighted.push(range);
                    }
                }
                offset += run.len;
            }
            assert_eq!(highlighted.len(), 1);
            assert!(links
                .iter()
                .any(|(range, target)| &body[range.clone()] == "#F4711D"
                    && target == "orbit-color-copy:#F4711D"));
        }
    }

    #[test]
    fn bare_urls_autolink_and_trim_trailing_punctuation() {
        let spans = parse_inline("see https://pi.dev/docs. and http://a.b/(x) now");
        let links: Vec<&str> = spans.iter().filter_map(|s| s.link.as_deref()).collect();
        assert_eq!(links, vec!["https://pi.dev/docs", "http://a.b/(x)"]);
        let autolinks: Vec<&str> = spans
            .iter()
            .filter(|s| s.autolink)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(autolinks, vec!["https://pi.dev/docs", "http://a.b/(x)"]);
        // A closing bracket with no opener inside the URL is prose.
        let spans = parse_inline("(see https://x.dev/a)");
        assert_eq!(
            spans
                .iter()
                .filter_map(|s| s.link.as_deref())
                .collect::<Vec<_>>(),
            vec!["https://x.dev/a"]
        );
        // Angle brackets stay prose; the URL itself is the link.
        let spans = parse_inline("<https://x.dev>");
        assert_eq!(
            spans
                .iter()
                .filter_map(|s| s.link.as_deref())
                .collect::<Vec<_>>(),
            vec!["https://x.dev"]
        );
        // Markdown links are not autolinks, and code spans stay literal.
        let spans = parse_inline("[docs](https://pi.dev)");
        assert!(spans.iter().all(|s| !s.autolink));
        let spans = parse_inline("`https://pi.dev`");
        assert!(spans.iter().all(|s| s.link.is_none()));
    }

    #[test]
    fn autolink_range_covers_the_rendered_url() {
        let theme = Theme::dark();
        let spans = parse_inline("go https://pi.dev/x now");
        let (body, runs, links, marks) =
            inline_runs(&spans, FontWeight::NORMAL, theme.text_primary, theme);
        assert_eq!(body.as_ref(), "go https://pi.dev/x \u{2197} now");
        assert_eq!(links.len(), 1);
        // The range covers the URL and its external-link mark.
        assert_eq!(&body[links[0].0.clone()], "https://pi.dev/x \u{2197}");
        // The mark is its own run, so the transcript can blank the font
        // glyph and paint the hugeicon arrow over the space.
        assert_eq!(marks.len(), 1);
        assert_eq!(&body[marks[0].clone()], "\u{2197}");
        let hidden = hide_autolink_marks(runs, &marks);
        assert!(hidden.iter().any(|run| run.color.a == 0.0));
    }

    struct SwatchParagraphView {
        selection: TextSelectionState,
    }

    impl gpui::Render for SwatchParagraphView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            self.selection.borrow_mut().begin_frame();
            let _scope = TextScopeGuard::enter(TextScope {
                state: self.selection.clone(),
                message_ix: 0,
                color_swatches: true,
            });
            let theme = Theme::dark();
            div().w_full().child(paragraph_text(
                "Accent #F4711D.",
                14.,
                26.,
                FontWeight::NORMAL,
                theme.assistant_text,
                ElementId::Name("swatch-test".into()),
                theme,
            ))
        }
    }

    /// The right-click text menu has a keyboard path: with nothing selected
    /// the cursor skips the disabled Copy Selection, Enter copies the message,
    /// and closing hands focus back to whatever held it.
    #[gpui::test]
    fn the_text_menu_runs_from_the_keyboard_and_returns_focus(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let opener = cx.update(|window, cx| {
            let opener = cx.focus_handle();
            window.focus(&opener);
            let focus = cx.focus_handle();
            window.focus(&focus);
            selection.borrow_mut().menu = Some(TextMenu {
                position: gpui::point(px(10.), px(10.)),
                message_text: "the whole message".to_string(),
                file: None,
                focus,
                restore: Some(opener.clone()),
                highlight: crate::ui::menu::MenuState::default(),
                keyed: false,
            });
            opener
        });
        cx.update(|window, cx| {
            // Enter before any arrow does nothing: a pointer-opened menu has
            // no cursor yet.
            text_menu_key(&selection, "enter", window, cx);
            assert!(selection.borrow().menu.is_some());
            text_menu_key(&selection, "down", window, cx);
            let menu = selection.borrow().menu.clone().expect("still open");
            assert_eq!(
                menu.highlight.selected(TextMenuItem::ALL.len()),
                Some(1),
                "Copy Selection is disabled without a selection"
            );
            text_menu_key(&selection, "up", window, cx);
            let menu = selection.borrow().menu.clone().expect("still open");
            assert_eq!(menu.highlight.selected(TextMenuItem::ALL.len()), Some(1));
            text_menu_key(&selection, "enter", window, cx);
        });
        assert!(
            selection.borrow().menu.is_none(),
            "running an item closes the menu"
        );
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("the whole message"));
        assert!(
            cx.update(|window, _| opener.is_focused(window)),
            "focus returns to the opener"
        );
    }

    #[gpui::test]
    fn the_text_menu_quotes_the_clicked_message_from_the_keyboard(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let quoted = Rc::new(RefCell::new(Vec::new()));
        cx.update(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus);
            let mut state = selection.borrow_mut();
            let quoted = quoted.clone();
            state.quote_text = Some(Rc::new(move |text, _| quoted.borrow_mut().push(text)));
            state.menu = Some(TextMenu {
                position: gpui::point(px(10.), px(10.)),
                message_text: "the clicked message".to_string(),
                file: None,
                focus,
                restore: None,
                highlight: crate::ui::menu::MenuState::default(),
                keyed: false,
            });
        });
        cx.update(|window, cx| {
            text_menu_key(&selection, "down", window, cx);
            text_menu_key(&selection, "down", window, cx);
            text_menu_key(&selection, "enter", window, cx);
        });
        assert_eq!(*quoted.borrow(), vec!["the clicked message".to_string()]);
        assert!(selection.borrow().menu.is_none());
    }

    #[gpui::test]
    fn file_link_context_menu_dispatches_keyboard_actions_and_restores_focus(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let state = Rc::new(RefCell::new(TextSelection::new()));
        let calls = Rc::new(RefCell::new(Vec::new()));
        let target = "文档 (draft).md:12:3";
        cx.update(|window, cx| {
            let opener = cx.focus_handle();
            let handler: FileLinkHandler = {
                let calls = calls.clone();
                Rc::new(move |target, action, _| calls.borrow_mut().push((target, action)))
            };
            for (keys, expected) in [
                (&["down", "enter"][..], FileLinkAction::Open),
                (&["down", "down", "enter"][..], FileLinkAction::Reveal),
                (&["down", "end", "enter"][..], FileLinkAction::CopyPath),
            ] {
                let focus = cx.focus_handle();
                window.focus(&focus);
                state.borrow_mut().menu = Some(TextMenu {
                    position: point(px(10.), px(10.)),
                    message_text: String::new(),
                    file: Some((target.to_owned(), handler.clone())),
                    focus,
                    restore: Some(opener.clone()),
                    highlight: crate::ui::menu::MenuState::default(),
                    keyed: false,
                });
                for key in keys {
                    text_menu_key(&state, key, window, cx);
                }
                assert_eq!(calls.borrow_mut().pop(), Some((target.to_owned(), expected)));
                assert!(state.borrow().menu.is_none());
                assert!(opener.is_focused(window));
            }
        });
    }

    #[gpui::test]
    fn right_click_on_markdown_file_link_opens_file_menu(cx: &mut gpui::TestAppContext) {
        struct FileLinkTestView {
            state: TextSelectionState,
            messages: Rc<RefCell<Vec<ChatMessage>>>,
            scroller: MessageScrollerState,
            handler: FileLinkHandler,
        }

        impl gpui::Render for FileLinkTestView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let view = test_view(self.state.clone(), self.messages.clone(), self.scroller.clone());
                with_file_link_handler(self.handler.clone(), || render_transcript(view, cx))
            }
        }

        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        messages.borrow_mut()[0].steps[0].text = "[notes](<文档 (draft).md:12:3>)".into();
        let view = cx.update(|_, cx| {
            cx.new(|_| FileLinkTestView {
                state: state.clone(),
                messages,
                scroller: MessageScrollerState::new(2),
                handler: Rc::new(|_, _, _| {}),
            })
        });
        cx.draw(point(px(0.), px(0.)), gpui::size(px(900.), px(600.)), |_, _| view.clone());
        let position = {
            let state = state.borrow();
            let block = state.blocks.iter().find(|block| !block.links.is_empty()).unwrap();
            let offset = block.links[0].0.start + 1;
            let glyph = block.layout.position_for_index(offset).unwrap();
            point(glyph.x + px(1.), glyph.y + px(4.))
        };
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        cx.simulate_mouse_down(position, MouseButton::Right, gpui::Modifiers::none());
        let state = state.borrow();
        let menu = state.menu.as_ref().expect("right click opens a menu");
        assert_eq!(menu.file.as_ref().map(|(path, _)| path.as_str()), Some("文档 (draft).md:12:3"));
        assert_eq!(TextMenuItem::for_menu(menu), &TextMenuItem::FILE);
    }

    #[gpui::test]
    fn color_highlight_has_unmodified_text_and_click_target(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let view = cx.update(|_, cx| {
            cx.new(|_| SwatchParagraphView {
                selection: selection.clone(),
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(200.)),
            |_, _| view.clone(),
        );
        let position = {
            let state = selection.borrow();
            let block = &state.blocks[0];
            assert_eq!(block.text.as_ref(), "Accent #F4711D.");
            let value = &block.links[0].0;
            assert_eq!(&block.text[value.clone()], "#F4711D");
            let start = block.layout.position_for_index(value.start).unwrap();
            let end = block.layout.position_for_index(value.start + 1).unwrap();
            assert!(end.x > start.x);
            point(
                (start.x + end.x) * 0.5,
                start.y + block.layout.line_height() * 0.5,
            )
        };
        let mut state = selection.borrow_mut();
        state.begin_selection(position);
        assert_eq!(
            state.finish_selection(position).as_deref(),
            Some("orbit-color-copy:#F4711D")
        );
    }

    struct AutolinkParagraphView {
        selection: TextSelectionState,
    }

    impl gpui::Render for AutolinkParagraphView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            self.selection.borrow_mut().begin_frame();
            let _scope = TextScopeGuard::enter(TextScope {
                state: self.selection.clone(),
                message_ix: 0,
                color_swatches: true,
            });
            let theme = theme::Theme::for_id(theme::ThemeId::Orbit);
            div().w_full().child(paragraph_text(
                "PR created: https://github.com/imrj05/orbit/pull/36",
                14.,
                26.,
                FontWeight::NORMAL,
                theme.assistant_text,
                ElementId::Name("autolink-paragraph".into()),
                theme,
            ))
        }
    }

    #[gpui::test]
    fn autolink_mark_paints_the_hugeicon_over_its_glyph(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let view = cx.update(|_, cx| {
            cx.new(|_| AutolinkParagraphView {
                selection: selection.clone(),
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(200.)),
            |_, _| view.clone(),
        );
        let state = selection.borrow();
        assert_eq!(state.blocks.len(), 1);
        let block = &state.blocks[0];
        // The mark stays in the copied text and inside the link target...
        let arrow = block.text.find('\u{2197}').expect("mark in the copy text");
        assert!(block.links[0].0.contains(&arrow));
        // ...and keeps a box on the line, which is where the hugeicon draws.
        let start = block.layout.position_for_index(arrow).expect("mark box");
        let end = block
            .layout
            .position_for_index(arrow + '\u{2197}'.len_utf8())
            .expect("mark box end");
        assert!(end.x > start.x, "the mark reserves room for the icon");
    }

    #[gpui::test]
    fn clicks_below_link_do_not_open_it(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let view = cx.update(|_, cx| {
            cx.new(|_| AutolinkParagraphView {
                selection: selection.clone(),
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(200.)),
            |_, _| view.clone(),
        );
        let (link_position, card_position) = {
            let state = selection.borrow();
            let block = &state.blocks[0];
            let start = block.links[0].0.start;
            let first = block.layout.position_for_index(start).unwrap();
            let next = block.layout.position_for_index(start + 1).unwrap();
            let x = (first.x + next.x) * 0.5;
            (
                point(x, first.y + block.layout.line_height() * 0.5),
                point(x, block.bounds.bottom() + px(5.)),
            )
        };
        let mut state = selection.borrow_mut();
        state.begin_selection(card_position);
        assert_eq!(state.finish_selection(card_position), None);
        state.begin_selection(link_position);
        assert_eq!(
            state.finish_selection(link_position).as_deref(),
            Some("https://github.com/imrj05/orbit/pull/36")
        );
        state.begin_selection(link_position);
        assert_eq!(state.finish_selection(card_position), None);
    }

    #[test]
    fn followup_gap_is_user_after_assistant() {
        let messages = vec![
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "a".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "b".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "c".into(),
                    ..Step::default()
                }],
                elapsed: None,
                images: Vec::new(),
                finished_at: None,
                error: None,
                aborted: false,
            },
        ];
        assert!(!starts_followup_turn(&messages, 0));
        assert!(!starts_followup_turn(&messages, 1));
        assert!(starts_followup_turn(&messages, 2));
    }

    #[test]
    fn working_indicator_does_not_repeat_tool_details() {
        let bash = ToolCall {
            name: "bash".into(),
            summary: r#"{"command":"cargo test"}"#.into(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "command": "cargo test" })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        let step = Step {
            tools: vec![bash],
            ..Step::default()
        };
        assert_eq!(working_activity_label(&step), None);

        let read = ToolCall {
            name: "read".into(),
            summary: "src/auth.rs".into(),
            path: Some("src/auth.rs".into()),
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "path": "src/auth.rs" })),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        let step = Step {
            tools: vec![read],
            ..Step::default()
        };
        assert_eq!(working_activity_label(&step), None);

        // Thinking-only work reads as thinking; an empty step yields no
        // label so the caller falls back to the generic working form.
        let thinking = Step {
            thinking: "reasoning".into(),
            ..Step::default()
        };
        assert_eq!(
            working_activity_label(&thinking).as_deref(),
            Some("Thinking…")
        );
        // Once the step carries answer text, reasoning is done and the label
        // falls back to the generic working form instead of "Thinking…".
        let answered = Step {
            thinking: "reasoning".into(),
            text: "the answer".into(),
            ..Step::default()
        };
        assert_eq!(working_activity_label(&answered).as_deref(), None);
        assert_eq!(working_activity_label(&Step::default()), None);
    }

    #[test]
    fn thinking_card_settles_when_the_step_moves_on() {
        let thinking = Step {
            thinking: "reasoning".into(),
            ..Step::default()
        };
        // The last step of a live row is the one still reasoning.
        assert!(thinking_is_live(true, true, &thinking));
        // An earlier step is settled even while the row streams.
        assert!(!thinking_is_live(true, false, &thinking));
        // Answer text ends the reasoning phase without waiting for the turn.
        let answered = Step {
            thinking: "reasoning".into(),
            text: "the answer".into(),
            ..Step::default()
        };
        assert!(!thinking_is_live(true, true, &answered));
        // A settled row is never live.
        assert!(!thinking_is_live(false, true, &thinking));
    }

    #[test]
    fn activity_group_live_follows_the_newest_step() {
        let work = |thinking: &str| Step {
            thinking: thinking.into(),
            ..Step::default()
        };
        let answered = Step {
            text: "the answer".into(),
            ..Step::default()
        };
        // A group running to the newest work-only step is live.
        assert!(activity_group_is_live(true, 1, &[work("reasoning")]));
        // Once the newest step holds answer text, the work group settles.
        assert!(!activity_group_is_live(true, 2, &[work("a"), answered]));
        // An earlier group is never live, even while the row streams.
        assert!(!activity_group_is_live(
            true,
            1,
            &[work("first"), work("second")]
        ));
        // A settled row is never live.
        assert!(!activity_group_is_live(false, 1, &[work("reasoning")]));
    }

    #[test]
    fn parse_cache_returns_the_same_blocks_for_the_same_text() {
        let text = "# Title\n\nSome **bold** prose.\n\n- one\n- two\n";
        let first = parse_blocks_cached(text);
        let second = parse_blocks_cached(text);
        // Same content, shared allocation — the streaming hot path must not
        // re-parse an unchanged message every frame.
        assert!(Rc::ptr_eq(&first, &second));
        assert!(matches!(first[0], Block::Heading(1, _)));
        let third = parse_blocks_cached("# Title\n\nchanged\n");
        assert!(!Rc::ptr_eq(&first, &third));
    }

    /// A selection over `texts` with keys `block-0..block-N` — the shape the
    /// panel builds on mouse-down.
    fn selection_over(
        texts: &[&str],
        anchor: (usize, usize),
        focus: (usize, usize),
    ) -> TextSelection {
        let blocks = texts
            .iter()
            .enumerate()
            .map(|(ix, text)| SelectedBlock {
                key: ElementId::Name(format!("block-{ix}").into()),
                text: (*text).to_string().into(),
            })
            .collect();
        let mut state = TextSelection::new();
        state.selection = Some(Selection {
            blocks,
            anchor: SelectPoint {
                block: anchor.0,
                offset: anchor.1,
            },
            focus: SelectPoint {
                block: focus.0,
                offset: focus.1,
            },
            granularity: SelectGranularity::Character,
            initial: None,
        });
        state
    }

    fn test_key(ix: usize) -> ElementId {
        ElementId::Name(format!("block-{ix}").into())
    }

    #[test]
    fn selection_spans_blocks_with_partial_ends() {
        // Cross-paragraph: first block from the anchor offset to its end,
        // middle blocks whole, last block up to the focus offset.
        let state = selection_over(
            &["hello world", "second paragraph", "third"],
            (0, 6),
            (2, 5),
        );
        assert_eq!(
            state.selected_text().as_deref(),
            Some("world\nsecond paragraph\nthird")
        );
        // A backwards drag normalizes to the same text.
        let state = selection_over(
            &["hello world", "second paragraph", "third"],
            (2, 5),
            (0, 6),
        );
        assert_eq!(
            state.selected_text().as_deref(),
            Some("world\nsecond paragraph\nthird")
        );
        // A collapsed selection is nothing to copy.
        let state = selection_over(&["only"], (0, 2), (0, 2));
        assert_eq!(state.selected_text(), None);
    }

    #[test]
    fn selection_ranges_are_per_block() {
        let state = selection_over(
            &["first block", "middle block", "last block"],
            (0, 6),
            (2, 4),
        );
        assert_eq!(state.range_for(&test_key(0), "first block"), Some(6..11));
        assert_eq!(state.range_for(&test_key(1), "middle block"), Some(0..12));
        assert_eq!(state.range_for(&test_key(2), "last block"), Some(0..4));
        // A block outside the selection washes nothing.
        let state = selection_over(&["one", "two"], (1, 1), (1, 2));
        assert_eq!(state.range_for(&test_key(0), "one"), None);
    }

    #[test]
    fn selection_offsets_snap_to_char_boundaries_and_shrinking_text() {
        // Offset 2 sits inside the multi-byte 'é' (bytes 1..3): the start
        // snaps back so the highlighted range is a whole char.
        let state = selection_over(&["héllo"], (0, 2), (0, 3));
        assert_eq!(state.selected_text().as_deref(), Some("é"));
        // Offsets past the current text end (stale mid-stream selection)
        // clamp instead of panicking.
        let state = selection_over(&["short"], (0, 2), (0, 50));
        assert_eq!(state.selected_text().as_deref(), Some("ort"));
    }

    #[test]
    fn highlight_runs_splits_only_the_selected_slice() {
        let font = ui_font();
        let color = Hsla::default();
        let runs = vec![
            code_run(4, Hsla::default(), &font),
            code_run(4, Hsla::default(), &font),
        ];
        let out = highlight_runs(runs, Some(3..6), color);
        let lens: Vec<usize> = out.iter().map(|run| run.len).collect();
        assert_eq!(lens, vec![3, 1, 2, 2]);
        assert_eq!(out[1].background_color, Some(color));
        assert_eq!(out[2].background_color, Some(color));
        assert_eq!(out[3].background_color, None);
        // Without a selection the runs are untouched.
        let out = highlight_runs(vec![code_run(4, Hsla::default(), &font)], None, color);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].background_color, None);
    }

    /// A minimal transcript view: one assistant paragraph and one user
    /// prompt, with fresh shared state for every collaborator.
    fn test_messages() -> Rc<RefCell<Vec<ChatMessage>>> {
        Rc::new(RefCell::new(vec![
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "Alpha bravo charlie delta echo foxtrot golf hotel india juliet \
                           kilo lima mike november oscar papa quebec romeo sierra tango \
                           uniform victor whiskey x-ray yankee zulu."
                        .into(),
                    ..Step::default()
                }],
                images: Vec::new(),
                elapsed: None,
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "Second paragraph in a follow-up turn.".into(),
                    ..Step::default()
                }],
                images: Vec::new(),
                elapsed: None,
                finished_at: None,
                error: None,
                aborted: false,
            },
        ]))
    }

    fn test_view(
        state: TextSelectionState,
        messages: Rc<RefCell<Vec<ChatMessage>>>,
        scroller: MessageScrollerState,
    ) -> TranscriptView {
        let user_turns = Rc::new(
            messages
                .borrow()
                .iter()
                .enumerate()
                .filter(|(_, message)| message.user)
                .map(|(ix, _)| ix)
                .collect::<Vec<usize>>(),
        );
        TranscriptView {
            scroller,
            messages,
            user_turns,
            text_selection: state,
            streaming: Rc::new(Cell::new(None)),
            stream_started: Rc::new(Cell::new(None)),
            awaiting_reply: Rc::new(Cell::new(false)),
            turn_started: Rc::new(Cell::new(None)),
            expanded_turns: Rc::new(RefCell::new(HashSet::new())),
            expanded_files: Rc::new(RefCell::new(HashSet::new())),
            agent_calls: crate::agent_call_display::AgentCallDisplay::FollowRun,
            expanded_activities: Rc::new(RefCell::new(HashMap::new())),
            expanded_tools: Rc::new(RefCell::new(HashSet::new())),
            open_child_logs: Rc::new(RefCell::new(HashMap::new())),
            copied: Rc::new(RefCell::new(HashMap::new())),
            copied_sections: Rc::new(RefCell::new(HashMap::new())),
            hovered_sections: Rc::new(RefCell::new(HashMap::new())),
            expanded_sections: Rc::new(RefCell::new(HashSet::new())),
            expanded_blocks: Rc::new(RefCell::new(HashSet::new())),
            thinking_scrolls: Rc::new(RefCell::new(HashMap::new())),
            collapsed_thoughts: Rc::new(RefCell::new(HashMap::new())),
            thinking_detached: Rc::new(RefCell::new(HashSet::new())),
            hovered_turn: Rc::new(Cell::new(None)),
            hovered_usage: Rc::new(Cell::new(None)),
            rail_hint_dismissed: Rc::new(Cell::new(true)),
            rail_hint_shown_at: Rc::new(Cell::new(None)),
            workspace: None,
            viewport_height: px(600.),
            main_width: px(900.),
            rail_scroll: ScrollHandle::new(),
            rail_autoscroll: Rc::new(Cell::new(None)),
            summary_files: None,
            summary_turn: None,
            history_cards: Vec::new(),
            suppress_trailing_error: false,
            summary_finished_at: None,
            summary_usage: None,
            review_changes: None,
            image_opener: None,
            dock_opener: None,
            rewind: None,
            regenerate: None,
            export_response: None,
            search_hits: None,
            search_active: None,
        }
    }

    struct ActivityCardTestView {
        open: ExpandedTools,
        sections: ExpandedSections,
        scroller: MessageScrollerState,
        output: Option<Value>,
        image_opener: Option<ImageOpener>,
    }

    impl gpui::Render for ActivityCardTestView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            // A generic tool (labelled Output section, fold, Copy): a `read`
            // draws its own bare file listing instead.
            let tool = ToolCall {
                name: "grep".into(),
                summary: "example.txt".into(),
                path: Some("example.txt".into()),
                added: 0,
                removed: 0,
                id: None,
                args: None,
                output: self.output.clone().or_else(|| {
                    Some(Value::String(
                        (0..40).map(|i| format!("line {i}\n")).collect(),
                    ))
                }),
                failed: false,
                facts: ToolFacts::default(),
                details: None,
            };
            render_activity_card(
                &tool,
                false,
                theme::Theme::for_id(theme::ThemeId::Orbit),
                None,
                (0, 0),
                self.open.borrow().contains(&(0, 0)),
                self.open.clone(),
                Rc::new(RefCell::new(HashMap::new())),
                Rc::new(RefCell::new(HashMap::new())),
                Rc::new(RefCell::new(HashMap::new())),
                self.sections.clone(),
                self.scroller.clone(),
                self.image_opener.clone(),
                None,
                None,
            )
        }
    }

    #[test]
    fn step_output_shows_its_first_lines_and_marks_the_rest() {
        assert_eq!(subagent_output_lines("a\n\nb\n"), vec!["a", "b"]);
        let long: String = (0..10).map(|ix| format!("line {ix}\n")).collect();
        let lines = subagent_output_lines(&long);
        assert_eq!(lines.len(), SUBAGENT_OUTPUT_LINES + 1);
        assert_eq!(lines.last().map(String::as_str), Some("…"));
    }

    #[test]
    fn reasoning_keeps_its_newest_part_cut_at_a_word() {
        assert_eq!(subagent_reasoning_tail("short thought", 100), "short thought");
        let tail = subagent_reasoning_tail("alpha beta gamma delta", 12);
        assert!(tail.starts_with('…'), "{tail}");
        assert!(tail.ends_with("delta"), "{tail}");
        assert!(!tail.contains("alph"), "never opens mid-word: {tail}");
    }

    /// The right pane's subagent panel shows what each state needs: a failed
    /// child leads with its error and blocked call; a running one says what it
    /// is doing now and lists its setup and tools — and no fact is invented.
    #[gpui::test]
    fn the_subagent_panel_shows_each_states_facts(cx: &mut gpui::TestAppContext) {
        struct PanelView {
            failed: bool,
        }
        impl gpui::Render for PanelView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let child = if self.failed {
                    serde_json::json!({
                        "agent": "worker", "status": "failed", "phase": "settled",
                        "task": "fix the auth flow", "error": "the edit was refused",
                        "stderrTail": "permission denied",
                        "blocked": [{"tool": "edit", "target": "src/auth.rs", "reason": "Blocked: Plan mode"}]
                    })
                } else {
                    serde_json::json!({
                        "agent": "scout", "status": "running", "phase": "tool",
                        "task": "find where auth lives", "current": "grep /auth/ in src/",
                        "capability": "read", "model": "anthropic/claude-haiku-4-5",
                        "tools": 3, "toolCounts": {"grep": 2, "read": 1},
                        "thinkingText": "The router mounts auth first.",
                        "steps": [{"name": "grep", "preview": "auth in src/", "status": "ok",
                                   "output": "src/auth.rs:12: pub fn login"}],
                        "startedAt": 1_000
                    })
                };
                let tool = ToolCall {
                    name: "subagent".into(),
                    summary: String::new(),
                    path: None,
                    added: 0,
                    removed: 0,
                    id: None,
                    args: None,
                    output: None,
                    failed: false,
                    facts: ToolFacts::default(),
                    details: Some(serde_json::json!({
                        "orbit": "subagent/1", "mode": "single", "children": [child]
                    })),
                };
                let run = crate::subagent::SubagentRun::from_tool(&tool).unwrap();
                // Hosted the way the right pane hosts it: inside a vertical
                // scroller, which measures its content at min-content width.
                div()
                    .w(px(420.))
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("panel-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .child(render_subagent_panel(
                                &run,
                                0,
                                (1, 0),
                                Rc::new(RefCell::new(HashMap::new())),
                                theme::Theme::for_id(theme::ThemeId::Orbit),
                            )),
                    )
            }
        }
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));

        let (_view, cx_failed) = cx.add_window_view(|_, _| PanelView { failed: true });
        cx_failed.run_until_parked();
        assert!(cx_failed.debug_bounds("subagent-panel-header").is_some());
        assert!(cx_failed.debug_bounds("subagent-panel-task").is_some());
        assert!(
            cx_failed.debug_bounds("subagent-panel-error-1-0-0").is_some(),
            "a failure leads with its error"
        );
        assert!(cx_failed.debug_bounds("subagent-panel-blocked-1-0-0").is_some());
        assert!(
            cx_failed.debug_bounds("subagent-panel-thinking").is_none(),
            "no reasoning was sent, so none is shown"
        );
        assert!(
            cx_failed.debug_bounds("subagent-panel-now").is_none(),
            "a settled child is not doing anything now"
        );

        let (_view, cx_live) = cx.add_window_view(|_, _| PanelView { failed: false });
        cx_live.run_until_parked();
        assert!(cx_live.debug_bounds("subagent-panel-now").is_some());
        assert!(cx_live.debug_bounds("subagent-panel-setup").is_some());
        assert!(cx_live.debug_bounds("subagent-panel-tools").is_some());
        assert!(cx_live.debug_bounds("subagent-panel-facts").is_some());
        assert!(cx_live.debug_bounds("subagent-panel-thinking").is_some(), "live reasoning");
        assert!(cx_live.debug_bounds("subagent-step-output").is_some(), "the step's output");
        // Each output line spans the column beside the verb, not just the
        // width of its ellipsis (every line used to paint as a lone "…").
        let line = cx_live
            .debug_bounds("subagent-step-output-line")
            .expect("an output line");
        assert!(
            line.size.width > px(150.),
            "an output line has room for its text: {:?}",
            line.size
        );
        assert!(
            cx_live.debug_bounds("subagent-panel-error-1-0-0").is_none(),
            "no error is invented for a healthy run"
        );
    }

    /// A delegated child's log on its card offers "Open in side pane", and
    /// the click hands the app exactly that child's tab key.
    #[gpui::test]
    fn a_childs_log_opens_in_the_side_pane(cx: &mut gpui::TestAppContext) {
        struct DetailView {
            opened: Rc<RefCell<Vec<crate::right_dock::SubagentTab>>>,
        }
        impl gpui::Render for DetailView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let tool = ToolCall {
                    name: "subagent".into(),
                    summary: String::new(),
                    path: None,
                    added: 0,
                    removed: 0,
                    id: None,
                    args: None,
                    output: None,
                    failed: false,
                    facts: ToolFacts::default(),
                    details: Some(serde_json::json!({
                        "orbit": "subagent/1",
                        "mode": "parallel",
                        "children": [
                            {"agent": "scout", "status": "running", "task": "find auth"},
                            {"agent": "worker", "status": "running", "task": "fix auth"}
                        ]
                    })),
                };
                let run = crate::subagent::SubagentRun::from_tool(&tool).unwrap();
                let opened = self.opened.clone();
                let opener: DockOpener = Rc::new(move |tab, _, _| opened.borrow_mut().push(tab));
                div().w(px(600.)).child(render_subagent_detail(
                    &run,
                    1,
                    (2, 3),
                    Rc::new(RefCell::new(HashMap::new())),
                    theme::Theme::for_id(theme::ThemeId::Orbit),
                    Some(opener),
                ))
            }
        }
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let (_view, cx) = cx.add_window_view(|_, _| DetailView {
            opened: opened.clone(),
        });
        cx.run_until_parked();
        let button = cx
            .debug_bounds("subagent-open-in-pane-1")
            .expect("the button is on the second child's log");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert_eq!(
            opened.borrow().as_slice(),
            &[crate::right_dock::SubagentTab {
                message_ix: 2,
                tool_ix: 3,
                child_ix: 1,
            }]
        );
    }

    struct SubagentCardTestView {
        open: ExpandedTools,
        open_children: OpenChildLogs,
        scroller: MessageScrollerState,
        status: &'static str,
        phase: &'static str,
    }

    impl gpui::Render for SubagentCardTestView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let details = serde_json::json!({
                "orbit": "subagent/1",
                "mode": "parallel",
                "children": [
                    {
                        "agent": "scout",
                        "status": self.status,
                        "phase": self.phase,
                        "current": "grep /auth/ in src/",
                        "capability": "read",
                        "workflowMode": "build",
                        "model": "anthropic/claude-haiku-4-5",
                        "tools": 12,
                        "toolCounts": {"read": 4, "grep": 7, "bash": 1},
                        "steps": [{"kind": "tool", "name": "grep", "preview": "auth in src/"}],
                        "stepsTotal": 13,
                        "report": "Auth lives in `src/auth.rs`.",
                        "error": null,
                        "usage": {"input": 3100, "output": 812, "cost": 0.0123},
                        "startedAt": 1_000,
                        "endedAt": if self.status == "running" { 0 } else { 34_000 }
                    },
                    {
                        "agent": "worker",
                        "status": "failed",
                        "phase": "refused",
                        "capability": "exec",
                        "workflowMode": "plan",
                        "error": "worker runs commands; this session is Plan · Full access",
                        "blocked": [{"tool": "edit", "target": "src/auth.rs", "reason": "Blocked: Plan mode"}],
                        "usage": {"input": 0, "output": 0}
                    }
                ]
            });
            let mut tool = ToolCall {
                name: "subagent".into(),
                summary: String::new(),
                path: None,
                added: 0,
                removed: 0,
                id: None,
                args: None,
                output: None,
                failed: self.status == "failed",
                facts: ToolFacts::default(),
                details: None,
            };
            tool.details = Some(details);
            let run = crate::subagent::SubagentRun::from_tool(&tool).expect("details parse");
            render_subagent_card(
                &run,
                self.status == "running",
                theme::Theme::for_id(theme::ThemeId::Orbit),
                (0, 0),
                self.open.borrow().contains(&(0, 0)),
                self.open.clone(),
                self.open_children.clone(),
                Rc::new(RefCell::new(HashMap::new())),
                self.scroller.clone(),
                None,
            )
        }
    }

    /// Renders one card from a raw `details` payload, for the reason lines.
    struct SubagentPayloadTestView {
        details: serde_json::Value,
    }

    impl gpui::Render for SubagentPayloadTestView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let tool = ToolCall {
                name: "subagent".into(),
                summary: String::new(),
                path: None,
                added: 0,
                removed: 0,
                id: None,
                args: None,
                output: None,
                failed: false,
                facts: ToolFacts::default(),
                details: Some(self.details.clone()),
            };
            let run = crate::subagent::SubagentRun::from_tool(&tool).expect("details parse");
            render_subagent_card(
                &run,
                false,
                theme::Theme::for_id(theme::ThemeId::Orbit),
                (0, 0),
                false,
                Rc::new(RefCell::new(HashSet::new())),
                Rc::new(RefCell::new(HashMap::new())),
                Rc::new(RefCell::new(HashMap::new())),
                MessageScrollerState::new(1),
                None,
            )
        }
    }

    /// Draws a closed card from `details` and reports which selectors painted.
    fn subagent_paints<const N: usize>(
        cx: &mut gpui::TestAppContext,
        details: serde_json::Value,
        selectors: [&'static str; N],
    ) -> [bool; N] {
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let (view, cx) = cx.add_window_view(|_, _| SubagentPayloadTestView { details });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(600.)),
            |_, _| view.clone(),
        );
        selectors.map(|selector| cx.debug_bounds(selector).is_some())
    }

    fn subagent_strips(cx: &mut gpui::TestAppContext, details: serde_json::Value) -> (bool, bool) {
        let [error, warning] = subagent_paints(
            cx,
            details,
            ["subagent-strip-error", "subagent-strip-warning"],
        );
        (error, warning)
    }

    /// Opens the card on its only child, so the log is the body.
    struct SubagentOpenTestView {
        details: serde_json::Value,
        copied: CopiedSections,
    }

    impl gpui::Render for SubagentOpenTestView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let tool = ToolCall {
                name: "subagent".into(),
                summary: String::new(),
                path: None,
                added: 0,
                removed: 0,
                id: None,
                args: None,
                output: None,
                failed: false,
                facts: ToolFacts::default(),
                details: Some(self.details.clone()),
            };
            let run = crate::subagent::SubagentRun::from_tool(&tool).expect("details parse");
            render_subagent_card(
                &run,
                false,
                theme::Theme::for_id(theme::ThemeId::Orbit),
                (0, 0),
                true,
                Rc::new(RefCell::new(HashSet::from([(0, 0)]))),
                Rc::new(RefCell::new(HashMap::new())),
                self.copied.clone(),
                MessageScrollerState::new(1),
                None,
            )
        }
    }

    fn settled_child(report: &str) -> serde_json::Value {
        serde_json::json!({
            "orbit": "subagent/1",
            "mode": "single",
            "children": [{
                "agent": "scout",
                "status": "done",
                "phase": "settled",
                "task": "Find where auth is wired",
                "capability": "read",
                "model": "anthropic/claude-haiku-4-5",
                "thinking": "medium",
                "tools": 3,
                "toolCounts": {"grep": 2, "read": 1},
                "steps": [
                    {"name": "grep", "preview": "auth", "status": "ok"},
                    {"name": "read", "preview": "src/auth.rs", "status": "ok"}
                ],
                "stepsTotal": 3,
                "report": report,
                "startedAt": 1_000,
                "endedAt": 35_000
            }]
        })
    }

    /// §9.3: the open log says what the child was asked, what it ran under and
    /// which tools it leaned on; a single child's footer does not restate the
    /// row's "done"; and copy hands over the whole report, not the display cap.
    #[gpui::test]
    fn an_open_child_log_shows_its_brief_and_copies_the_full_report(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let report = "Auth lives in `src/auth.rs`.";
        let copied: CopiedSections = Rc::new(RefCell::new(HashMap::new()));
        let (view, cx) = cx.add_window_view(|_, _| SubagentOpenTestView {
            details: settled_child(report),
            copied: copied.clone(),
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(800.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);
        assert!(cx.debug_bounds("subagent-detail-task").is_some());
        assert!(cx.debug_bounds("subagent-detail-tally").is_some());
        assert!(
            cx.debug_bounds("subagent-footer-state").is_none(),
            "one child: the row already says it is done"
        );
        assert!(
            cx.debug_bounds("subagent-report-capped").is_none(),
            "a short report reached the parent whole"
        );

        let at = cx
            .debug_bounds("subagent-copy-report")
            .expect("copy report")
            .center();
        cx.simulate_click(at, gpui::Modifiers::none());
        draw(cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(report.to_string())
        );
        assert!(copied
            .borrow()
            .contains_key(&(0, 0, SUBAGENT_REPORT_COPY_SECTION)));
    }

    /// A report longer than the parent's prefix says how much the parent got.
    #[gpui::test]
    fn a_report_longer_than_the_parents_copy_says_so(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let report = "x".repeat(SUBAGENT_PARENT_REPORT_BYTES + 1);
        let (view, cx) = cx.add_window_view(|_, _| SubagentOpenTestView {
            details: settled_child(&report),
            copied: Rc::new(RefCell::new(HashMap::new())),
        });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(800.)),
            |_, _| view.clone(),
        );
        assert!(cx.debug_bounds("subagent-report-capped").is_some());
        assert_eq!(format_kib(SUBAGENT_PARENT_REPORT_BYTES), "4 KiB");
        assert_eq!(format_kib(SUBAGENT_PARENT_REPORT_BYTES + 1), "5 KiB");
    }

    /// A single child's usage sits beside its state, so a collapsed card
    /// never needs a second row just for token counts.
    #[gpui::test]
    fn subagent_single_usage_stays_in_the_status_row(cx: &mut gpui::TestAppContext) {
        let child = serde_json::json!({
            "agent": "scout", "status": "done", "tools": 3,
            "startedAt": 1_000, "endedAt": 9_000,
            "usage": {"input": 124_200, "output": 3_200, "cost": 0.0123}
        });
        let [usage, footer] = subagent_paints(
            cx,
            serde_json::json!({"orbit": "subagent/1", "mode": "single", "children": [child]}),
            ["subagent-row-usage", "subagent-footer"],
        );
        assert!(usage, "usage is visible on the agent row");
        assert!(!footer, "the agent row is the whole card");
    }

    /// A parallel run reads as a table: the clock column lines up even when
    /// one child has run tools and another has not.
    #[gpui::test]
    fn parallel_rows_align_their_metric_columns(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let details = serde_json::json!({"orbit": "subagent/1", "mode": "parallel", "children": [
            {"agent": "scout", "status": "done", "tools": 12, "startedAt": 1_000, "endedAt": 95_000},
            {"agent": "reviewer", "status": "done", "tools": 0, "startedAt": 1_000, "endedAt": 3_000}
        ]});
        let (view, cx) = cx.add_window_view(|_, _| SubagentPayloadTestView { details });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(600.)),
            |_, _| view.clone(),
        );
        let first = cx
            .debug_bounds("subagent-row-clock-0-0-0")
            .expect("clock 0");
        let second = cx
            .debug_bounds("subagent-row-clock-0-0-1")
            .expect("clock 1");
        assert_eq!(first.right(), second.right());
        assert!(cx.debug_bounds("subagent-footer").is_some());
    }

    /// A chain numbers its rows; a parallel run, which has no order, does not.
    #[gpui::test]
    fn chain_rows_carry_their_step_number(cx: &mut gpui::TestAppContext) {
        let children = serde_json::json!([
            {"agent": "scout", "status": "done", "endedAt": 1},
            {"agent": "worker", "status": "running"}
        ]);
        let [first, second] = subagent_paints(
            cx,
            serde_json::json!({"orbit": "subagent/1", "mode": "chain", "children": children}),
            ["subagent-row-step-0-0-0", "subagent-row-step-0-0-1"],
        );
        assert!(first && second);
    }

    #[gpui::test]
    fn parallel_rows_are_not_numbered(cx: &mut gpui::TestAppContext) {
        let [step] = subagent_paints(
            cx,
            serde_json::json!({"orbit": "subagent/1", "mode": "parallel", "children": [
                {"agent": "a", "status": "done", "endedAt": 1},
                {"agent": "b", "status": "running"}
            ]}),
            ["subagent-row-step-0-0-0"],
        );
        assert!(!step);
    }

    #[test]
    fn the_verb_column_widens_for_a_long_verb_only() {
        assert_eq!(
            subagent_verb_column(["Read".to_string(), "Search".to_string()]),
            68.
        );
        assert_eq!(
            subagent_verb_column(["Read".to_string(), "List resources".to_string()]),
            112.
        );
    }

    /// A parallel run's footer counts its children; there is more than one.
    #[gpui::test]
    fn a_parallel_footer_counts_its_children(cx: &mut gpui::TestAppContext) {
        let [state] = subagent_paints(
            cx,
            serde_json::json!({"orbit": "subagent/1", "mode": "parallel", "children": [
                {"agent": "a", "status": "done", "endedAt": 1},
                {"agent": "b", "status": "running"}
            ]}),
            ["subagent-footer-state"],
        );
        assert!(state);
    }

    /// A tool that ran and failed is the work's outcome, not a guard's
    /// decision: it never paints the "blocked" line. Older payloads stamped
    /// every failed call `Tool failed`, and those stay quiet too.
    #[gpui::test]
    fn a_failed_tool_call_is_not_reported_as_blocked(cx: &mut gpui::TestAppContext) {
        let (error, warning) = subagent_strips(
            cx,
            serde_json::json!({
                "orbit": "subagent/1",
                "mode": "single",
                "children": [{
                    "agent": "worker",
                    "status": "done",
                    "phase": "settled",
                    "endedAt": 2,
                    "steps": [{"name": "bash", "preview": "cargo test", "status": "error"}],
                    "blocked": [{"tool": "bash", "target": "cargo test", "reason": "Tool failed"}]
                }]
            }),
        );
        assert!(!error, "a finished run has no failure line");
        assert!(!warning, "a failed tool is not a blocked call");
    }

    /// A guard's refusal reads in `warning` with the guard's own sentence, and
    /// a child that also failed keeps its `error` line above it.
    #[gpui::test]
    fn a_guard_refusal_and_a_failure_each_get_their_own_line(cx: &mut gpui::TestAppContext) {
        let (error, warning) = subagent_strips(
            cx,
            serde_json::json!({
                "orbit": "subagent/1",
                "mode": "single",
                "children": [{
                    "agent": "worker",
                    "status": "failed",
                    "phase": "settled",
                    "endedAt": 2,
                    "error": "child exited 1",
                    "blocked": [{
                        "tool": "edit",
                        "target": "src/auth.rs",
                        "reason": "Plan mode: edit is disabled. Switch to Build to make changes."
                    }]
                }]
            }),
        );
        assert!(error, "the failure is reported");
        assert!(warning, "the refusal is reported beside it");
    }

    /// §9.3: one child's log at a time. A single-child run has nothing to
    /// choose between, so its log is the card's body the moment it opens; a
    /// parallel run stays at the rows until the reader picks a child.
    #[test]
    fn only_one_child_log_is_open_at_a_time() {
        assert_eq!(subagent_open_child(None, 0), None);
        assert_eq!(subagent_open_child(None, 1), Some(0));
        assert_eq!(subagent_open_child(None, 3), None);
        assert_eq!(subagent_open_child(Some(2), 3), Some(2));
        // A selection left over from a shorter run cannot paint a stranger's
        // log, and it does not panic on the missing index.
        assert_eq!(subagent_open_child(Some(1), 1), None);
    }

    /// Clicking a child row is the whole third zoom level (§9.3): it opens that
    /// child's log and the card that holds it, a second click closes both, and
    /// picking the other child swaps the body instead of adding a second one.
    #[gpui::test]
    fn clicking_a_child_row_opens_that_childs_log(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let open = Rc::new(RefCell::new(HashSet::new()));
        let open_children = Rc::new(RefCell::new(HashMap::new()));
        let (view, cx) = cx.add_window_view(|_, _| SubagentCardTestView {
            open: open.clone(),
            open_children: open_children.clone(),
            scroller: MessageScrollerState::new(1),
            status: "done",
            phase: "settled",
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(600.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let at = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_mouse_move(at, None, gpui::Modifiers::none());
            draw(cx);
            cx.simulate_click(at, gpui::Modifiers::none());
            draw(cx);
        };

        click(cx, "subagent-row-0-0-1");
        assert_eq!(open_children.borrow().get(&(0, 0)), Some(&1));
        assert!(
            open.borrow().contains(&(0, 0)),
            "the card opens with the log"
        );

        // The other child replaces it; one log at a time.
        click(cx, "subagent-row-0-0-0");
        assert_eq!(open_children.borrow().get(&(0, 0)), Some(&0));
        assert!(open.borrow().contains(&(0, 0)));

        // Clicking the open row closes the card.
        click(cx, "subagent-row-0-0-0");
        assert_eq!(open_children.borrow().get(&(0, 0)), None);
        assert!(!open.borrow().contains(&(0, 0)));
    }

    /// §9.8: a child row is a keyboard stop. Tab reaches it and shows the ring;
    /// Enter opens that child's log and Escape closes it. A pointer click opens
    /// a log without taking focus, so the composer keeps the caret.
    #[gpui::test]
    fn a_child_row_opens_and_closes_from_the_keyboard(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            crate::bind_keys(cx);
        });
        let open = Rc::new(RefCell::new(HashSet::new()));
        let open_children = Rc::new(RefCell::new(HashMap::new()));
        let (view, cx) = cx.add_window_view(|_, _| SubagentCardTestView {
            open: open.clone(),
            open_children: open_children.clone(),
            scroller: MessageScrollerState::new(1),
            status: "done",
            phase: "settled",
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(600.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);

        // A click opens the log but leaves focus alone: no ring.
        let second = cx
            .debug_bounds("subagent-row-0-0-1")
            .expect("second row")
            .center();
        cx.simulate_click(second, gpui::Modifiers::none());
        draw(cx);
        assert_eq!(open_children.borrow().get(&(0, 0)), Some(&1));
        assert!(
            cx.debug_bounds("subagent-row-focus-ring").is_none(),
            "no focus ring"
        );
        cx.simulate_click(second, gpui::Modifiers::none());
        draw(cx);
        assert!(!open.borrow().contains(&(0, 0)));

        // Tab reaches the first row and paints its ring over the row.
        cx.update(|window, _| window.focus_next());
        draw(cx);
        // Tab still reaches the row; Orbit just paints no ring on it.
        assert!(
            cx.debug_bounds("subagent-row-focus-ring").is_none(),
            "a focused row draws no ring"
        );

        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(open_children.borrow().get(&(0, 0)), Some(&0));
        assert!(open.borrow().contains(&(0, 0)));

        cx.simulate_keystrokes("escape");
        draw(cx);
        assert_eq!(open_children.borrow().get(&(0, 0)), None);
        assert!(!open.borrow().contains(&(0, 0)));

        // Nothing left to close: Escape falls through rather than reopening.
        cx.simulate_keystrokes("escape");
        draw(cx);
        assert!(!open.borrow().contains(&(0, 0)));

        cx.simulate_keystrokes("space");
        draw(cx);
        assert_eq!(open_children.borrow().get(&(0, 0)), Some(&0));
    }

    /// A tool row with detail is a keyboard stop like a child row: a click
    /// toggles it without taking focus, Tab reaches it and paints the ring
    /// exactly on the header, and Enter / Space fold it.
    #[gpui::test]
    fn a_tool_row_folds_from_the_keyboard(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            crate::bind_keys(cx);
        });
        let open = Rc::new(RefCell::new(HashSet::new()));
        let (view, cx) = cx.add_window_view(|_, _| ActivityCardTestView {
            open: open.clone(),
            sections: Rc::new(RefCell::new(HashSet::new())),
            scroller: MessageScrollerState::new(1),
            output: None,
            image_opener: None,
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(600.), px(1200.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);

        let header = cx.debug_bounds("tool-header-0-0").expect("header").center();
        cx.simulate_click(header, gpui::Modifiers::none());
        draw(cx);
        assert!(open.borrow().contains(&(0, 0)), "a click opens the row");
        assert!(
            cx.debug_bounds("tool-toggle-focus-0-0-ring").is_none(),
            "no focus ring"
        );
        cx.simulate_click(header, gpui::Modifiers::none());
        draw(cx);
        assert!(!open.borrow().contains(&(0, 0)));

        cx.update(|window, _| window.focus_next());
        draw(cx);
        // Tab still reaches the row; Orbit just paints no ring on it.
        assert!(
            cx.debug_bounds("tool-toggle-focus-0-0-ring").is_none(),
            "a focused row draws no ring"
        );

        cx.simulate_keystrokes("enter");
        draw(cx);
        assert!(open.borrow().contains(&(0, 0)), "Enter opens");
        cx.simulate_keystrokes("space");
        draw(cx);
        assert!(!open.borrow().contains(&(0, 0)), "Space folds");
    }

    /// The delegation card paints in every state and at both zoom levels: the
    /// rows while it runs, the reason a child was refused, and the expanded
    /// steps + report. Layout is asserted by drawing, not by restating it.
    #[gpui::test]
    fn subagent_cards_render_collapsed_and_expanded(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        for (status, phase) in [
            ("running", "tool"),
            ("done", "settled"),
            ("failed", "refused"),
        ] {
            for open in [false, true] {
                let view = cx.update(|_, cx| {
                    cx.new(|_| SubagentCardTestView {
                        open: Rc::new(RefCell::new(if open {
                            HashSet::from([(0, 0)])
                        } else {
                            HashSet::new()
                        })),
                        // A parallel run shows one child's log at a time; the
                        // drawing test opens the first child with the card.
                        open_children: Rc::new(RefCell::new(if open {
                            HashMap::from([((0, 0), 0)])
                        } else {
                            HashMap::new()
                        })),
                        scroller: MessageScrollerState::new(1),
                        status,
                        phase,
                    })
                });
                cx.draw(
                    point(px(0.), px(0.)),
                    gpui::size(px(900.), px(600.)),
                    |_, _| view.clone(),
                );
            }
        }
    }

    /// A failed child's reason line carries the child's own stderr beneath the
    /// sentence, and paints no second block when there is no tail to show.
    #[gpui::test]
    fn a_failed_child_shows_its_stderr_under_the_reason(cx: &mut gpui::TestAppContext) {
        struct StderrCardTestView {
            stderr: &'static str,
        }

        impl gpui::Render for StderrCardTestView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let details = serde_json::json!({
                    "orbit": "subagent/1",
                    "mode": "single",
                    "children": [{
                        "agent": "scout",
                        "status": "failed",
                        "phase": "settled",
                        "error": "child exited 1",
                        "stderrTail": self.stderr,
                        "usage": {"input": 0, "output": 0}
                    }]
                });
                let tool = ToolCall {
                    name: "subagent".into(),
                    summary: String::new(),
                    path: None,
                    added: 0,
                    removed: 0,
                    id: None,
                    args: None,
                    output: None,
                    failed: true,
                    facts: ToolFacts::default(),
                    details: Some(details),
                };
                let run = crate::subagent::SubagentRun::from_tool(&tool).expect("details parse");
                render_subagent_card(
                    &run,
                    false,
                    theme::Theme::for_id(theme::ThemeId::Orbit),
                    (0, 0),
                    false,
                    Rc::new(RefCell::new(HashSet::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    MessageScrollerState::new(1),
                    None,
                )
            }
        }

        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        for (stderr, painted) in [
            ("Error: Failed to load extension \"/x\"", true),
            ("", false),
        ] {
            let (view, cx) = cx.add_window_view(|_, _| StderrCardTestView { stderr });
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(600.)),
                |_, _| view.clone(),
            );
            assert_eq!(
                cx.debug_bounds("subagent-strip-stderr").is_some(),
                painted,
                "stderr tail {stderr:?}"
            );
        }
    }

    /// Both prompt and response footers expose the fork picker. The response
    /// footer also saves the exact response, not whichever happens to be last.
    #[gpui::test]
    fn response_footer_offers_fork_and_exports_its_own_text(cx: &mut gpui::TestAppContext) {
        struct RowsView {
            messages: Rc<RefCell<Vec<ChatMessage>>>,
            state: TextSelectionState,
            scroller: MessageScrollerState,
            exported: Rc<RefCell<Vec<(String, bool)>>>,
            forked: Rc<RefCell<Vec<usize>>>,
            regenerated: Rc<RefCell<Vec<usize>>>,
        }

        impl gpui::Render for RowsView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let mut view = test_view(
                    self.state.clone(),
                    self.messages.clone(),
                    self.scroller.clone(),
                );
                let forked = self.forked.clone();
                view.rewind = Some(Rc::new(move |row, _, _| forked.borrow_mut().push(row)));
                let regenerated = self.regenerated.clone();
                view.regenerate =
                    Some(Rc::new(move |row, _, _| regenerated.borrow_mut().push(row)));
                view.viewport_height = px(300.);
                let exported = self.exported.clone();
                view.export_response = Some(Rc::new(move |text, pdf, _, _, _| {
                    exported.borrow_mut().push((text, pdf))
                }));
                render_transcript(view, cx)
            }
        }

        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let message = |user: bool, text: &str| ChatMessage {
            user,
            summary: None,
            steps: vec![Step {
                text: text.into(),
                ..Step::default()
            }],
            images: Vec::new(),
            elapsed: None,
            finished_at: None,
            error: None,
            aborted: false,
        };
        let messages = Rc::new(RefCell::new(vec![
            message(true, "first prompt"),
            message(false, "first answer"),
        ]));
        let exported = Rc::new(RefCell::new(Vec::new()));
        let forked = Rc::new(RefCell::new(Vec::new()));
        let regenerated = Rc::new(RefCell::new(Vec::new()));
        let (view, cx) = cx.add_window_view(|_, _| RowsView {
            messages,
            state: Rc::new(RefCell::new(TextSelection::new())),
            scroller: MessageScrollerState::new(2),
            exported: exported.clone(),
            forked: forked.clone(),
            regenerated: regenerated.clone(),
        });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(300.)),
            |_, _| view.clone(),
        );
        assert!(
            cx.debug_bounds("rewind-turn-0").is_some(),
            "the user message's footer offers a rewind"
        );
        assert!(
            cx.debug_bounds("rewind-turn-1").is_some(),
            "the assistant response offers the fork picker"
        );
        let button = cx
            .debug_bounds("export-response-1")
            .expect("response export button");
        let position = button.center();
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(300.)),
            |_, _| view.clone(),
        );
        cx.simulate_click(position, gpui::Modifiers::none());
        assert_eq!(
            &*exported.borrow(),
            &[("first answer".to_string(), false)],
            "button bounds: {button:?}"
        );
        let pdf = cx.debug_bounds("export-response-pdf-1").unwrap().center();
        cx.simulate_mouse_move(pdf, None, gpui::Modifiers::none());
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(300.)),
            |_, _| view.clone(),
        );
        cx.simulate_click(pdf, gpui::Modifiers::none());
        assert_eq!(exported.borrow()[1], ("first answer".to_string(), true));
        let fork = cx.debug_bounds("rewind-turn-1").unwrap().center();
        cx.simulate_mouse_move(fork, None, gpui::Modifiers::none());
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(300.)),
            |_, _| view.clone(),
        );
        cx.simulate_click(fork, gpui::Modifiers::none());
        assert_eq!(&*forked.borrow(), &[1]);
        assert!(
            cx.debug_bounds("regenerate-response-0").is_none(),
            "a user message has no regenerate action"
        );
        let regenerate = cx
            .debug_bounds("regenerate-response-1")
            .expect("the response offers regenerate")
            .center();
        cx.simulate_mouse_move(regenerate, None, gpui::Modifiers::none());
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(300.)),
            |_, _| view.clone(),
        );
        cx.simulate_click(regenerate, gpui::Modifiers::none());
        assert_eq!(&*regenerated.borrow(), &[1]);
    }

    /// A failed turn without text has no footer, so its error card carries the
    /// retry. A failed turn with text uses the footer's regenerate instead, so
    /// the two affordances never sit on top of each other.
    #[gpui::test]
    fn an_error_only_response_retries_from_its_error_card(cx: &mut gpui::TestAppContext) {
        struct ErrorView {
            messages: Rc<RefCell<Vec<ChatMessage>>>,
            state: TextSelectionState,
            scroller: MessageScrollerState,
            retried: Rc<RefCell<Vec<usize>>>,
        }

        impl gpui::Render for ErrorView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let mut view = test_view(
                    self.state.clone(),
                    self.messages.clone(),
                    self.scroller.clone(),
                );
                let retried = self.retried.clone();
                view.regenerate = Some(Rc::new(move |row, _, _| retried.borrow_mut().push(row)));
                view.viewport_height = px(300.);
                render_transcript(view, cx)
            }
        }

        cx.update(|cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let messages = Rc::new(RefCell::new(vec![
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "first prompt".into(),
                    ..Step::default()
                }],
                images: Vec::new(),
                elapsed: None,
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: Vec::new(),
                images: Vec::new(),
                elapsed: None,
                finished_at: None,
                error: Some("provider overloaded".into()),
                aborted: false,
            },
        ]));
        let retried = Rc::new(RefCell::new(Vec::new()));
        let (view, cx) = cx.add_window_view(|_, _| ErrorView {
            messages: messages.clone(),
            state: Rc::new(RefCell::new(TextSelection::new())),
            scroller: MessageScrollerState::new(2),
            retried: retried.clone(),
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            let _ = cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(300.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);
        assert!(
            cx.debug_bounds("regenerate-response-1").is_none(),
            "an error-only turn has no response footer"
        );
        let retry = cx
            .debug_bounds("retry-response-1")
            .expect("the error card offers retry")
            .center();
        cx.simulate_mouse_move(retry, None, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_click(retry, gpui::Modifiers::none());
        assert_eq!(&*retried.borrow(), &[1]);

        // The same failed turn with text moves the action into the footer, so
        // the card does not duplicate it. A fresh view keeps the assertion
        // independent of the previous frame's painted tree.
        let with_text = vec![
            ChatMessage {
                user: true,
                summary: None,
                steps: vec![Step {
                    text: "first prompt".into(),
                    ..Step::default()
                }],
                images: Vec::new(),
                elapsed: None,
                finished_at: None,
                error: None,
                aborted: false,
            },
            ChatMessage {
                user: false,
                summary: None,
                steps: vec![Step {
                    text: "partial answer".into(),
                    ..Step::default()
                }],
                images: Vec::new(),
                elapsed: None,
                finished_at: None,
                error: Some("provider overloaded".into()),
                aborted: false,
            },
        ];
        let (text_view, text_cx) = cx.add_window_view(|_, _| ErrorView {
            messages: Rc::new(RefCell::new(with_text)),
            state: Rc::new(RefCell::new(TextSelection::new())),
            scroller: MessageScrollerState::new(2),
            retried: Rc::new(RefCell::new(Vec::new())),
        });
        let _ = text_cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(300.)),
            |_, _| text_view.clone(),
        );
        assert!(
            text_cx.debug_bounds("retry-response-1").is_none(),
            "the card does not duplicate the footer action"
        );
        assert!(
            text_cx.debug_bounds("regenerate-response-1").is_some(),
            "the footer offers regenerate for a response with text"
        );
    }

    /// The copy control is in the label row's flow: in a narrow card the
    /// section label truncates before it instead of running underneath the
    /// "Copy" text that used to float over the row.
    #[gpui::test]
    fn section_label_never_runs_under_the_copy_control(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| ActivityCardTestView {
            open: Rc::new(RefCell::new(HashSet::from([(0, 0)]))),
            sections: Rc::new(RefCell::new(HashSet::new())),
            scroller: MessageScrollerState::new(1),
            output: None,
            image_opener: None,
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(150.), px(1200.)),
            |_, _| view.clone(),
        );
        // The fixture has no arguments: its one section is the Output
        // (section 1).
        let label = cx
            .debug_bounds("tool-section-label-0-0-1")
            .expect("section label");
        // The "Copy" text, not just the button: it used to float, absolutely
        // positioned, outside the control's box and over the label row.
        let control = cx
            .debug_bounds("tool-section-copy-0-0-1")
            .expect("copy control");
        let copy = cx
            .debug_bounds("tool-section-copy-label-0-0-1")
            .expect("copy label");
        assert!(
            copy.left() >= control.left() && copy.right() <= control.right(),
            "the Copy text {copy:?} owns a slot inside the control {control:?}"
        );
        assert!(
            label.right() <= control.left(),
            "label {label:?} overlaps the copy control {control:?}"
        );
    }

    struct ReadCardTestView {
        tool: ToolCall,
    }

    impl gpui::Render for ReadCardTestView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            render_activity_card(
                &self.tool,
                false,
                theme::Theme::for_id(theme::ThemeId::Orbit),
                None,
                (0, 0),
                true,
                Rc::new(RefCell::new(HashSet::new())),
                Rc::new(RefCell::new(HashMap::new())),
                Rc::new(RefCell::new(HashMap::new())),
                Rc::new(RefCell::new(HashMap::new())),
                Rc::new(RefCell::new(HashSet::new())),
                MessageScrollerState::new(1),
                None,
                None,
                None,
            )
        }
    }

    /// An open text read is bare code: no Arguments or Output label row, and
    /// its one copy control sits in the code's corner.
    #[gpui::test]
    fn an_open_read_is_bare_code(cx: &mut gpui::TestAppContext) {
        let tool = read_tool(
            serde_json::json!({ "path": "/repo/src/ui/button.rs", "offset": 900, "limit": 3 }),
            "a\nb\nc\n\n[9 more lines in file. Use offset=903 to continue.]",
        );
        let (view, cx) = cx.add_window_view(|_, _| ReadCardTestView { tool });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(600.)),
            |_, _| view.clone(),
        );
        assert!(cx.debug_bounds("tool-section-label-0-0-0").is_none(), "no Arguments");
        assert!(cx.debug_bounds("tool-section-label-0-0-1").is_none(), "no Output label");
        assert!(cx.debug_bounds("tool-section-copy-0-0-1").is_some(), "one copy control");
    }

    fn bash_tool(command: &str, output: &str) -> ToolCall {
        ToolCall {
            name: "bash".into(),
            summary: String::new(),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({ "command": command })),
            output: Some(serde_json::json!({ "content": [{ "type": "text", "text": output }] })),
            failed: false,
            facts: Default::default(),
            details: None,
        }
    }

    /// An open command card says its command once: the header drops its
    /// truncated preview, the command block has no "Command" label (its `$`
    /// names it) and keeps one copy control, and the output keeps its label
    /// and line count. Its long lines scroll sideways instead of wrapping.
    #[gpui::test]
    fn an_open_command_card_shows_the_command_once(cx: &mut gpui::TestAppContext) {
        let long = format!("src/app/remote_ui_tests.rs:181:{}", "x".repeat(400));
        let tool = bash_tool("rg -n workflow_mode src/app", &format!("{long}\nshort.rs:3:ok"));
        struct Column(ToolCall);
        impl gpui::Render for Column {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div().w(px(500.)).min_w_0().flex().flex_col().child(render_activity_card(
                    &self.0,
                    false,
                    theme::Theme::for_id(theme::ThemeId::Orbit),
                    None,
                    (0, 0),
                    true,
                    Rc::new(RefCell::new(HashSet::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashSet::new())),
                    MessageScrollerState::new(1),
                    None,
                    None,
                    None,
                ))
            }
        }
        let (view, cx) = cx.add_window_view(|_, _| Column(tool));
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(600.)),
            |_, _| view.clone(),
        );
        assert!(
            cx.debug_bounds("tool-command-preview-0-0").is_none(),
            "the open header does not repeat the command"
        );
        assert!(cx.debug_bounds("tool-section-label-0-0-0").is_none(), "no Command label");
        assert!(cx.debug_bounds("tool-section-copy-0-0-0").is_some(), "the command copies");
        assert!(cx.debug_bounds("tool-section-label-0-0-1").is_some(), "Output keeps its label");
        // Two output lines are two rows: the 400-character one did not wrap.
        // Inside a 500px column (the transcript's role), the 400-character
        // line scrolls inside its block: neither copy control is pushed out.
        for copy in ["tool-section-copy-0-0-0", "tool-section-copy-0-0-1"] {
            let bounds = cx.debug_bounds(copy).expect("copy control");
            assert!(bounds.right() <= px(500.), "{copy} at {bounds:?} left the column");
        }
    }

    /// Folded, the header still previews the command.
    #[gpui::test]
    fn a_folded_command_card_previews_its_command(cx: &mut gpui::TestAppContext) {
        struct Folded(ToolCall);
        impl gpui::Render for Folded {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                render_activity_card(
                    &self.0,
                    false,
                    theme::Theme::for_id(theme::ThemeId::Orbit),
                    None,
                    (0, 0),
                    false,
                    Rc::new(RefCell::new(HashSet::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashMap::new())),
                    Rc::new(RefCell::new(HashSet::new())),
                    MessageScrollerState::new(1),
                    None,
                    None,
                    None,
                )
            }
        }
        let (view, cx) =
            cx.add_window_view(|_, _| Folded(bash_tool("cargo test", "ok")));
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(600.)),
            |_, _| view.clone(),
        );
        assert!(cx.debug_bounds("tool-command-preview-0-0").is_some());
    }

    #[test]
    fn grep_locations_are_found_and_prose_is_left_alone() {
        assert_eq!(location_prefix_len("src/a.rs:12:fn main() {"), Some(12));
        assert_eq!(location_prefix_len("src/a.rs:12:4: error"), Some(14));
        assert_eq!(location_prefix_len("crates/x/y_tests.rs:181:    app"), Some(24));
        // Not locations: prose, a word with no path shape, no line number.
        assert_eq!(location_prefix_len("error:12: boom"), None);
        assert_eq!(location_prefix_len("note: see above"), None);
        assert_eq!(location_prefix_len("src/a.rs: no number"), None);
        assert_eq!(location_prefix_len("two words.rs:3: x"), None);
        assert_eq!(location_prefix_len(""), None);
    }

    #[gpui::test]
    fn activity_details_do_not_toggle_the_card(cx: &mut gpui::TestAppContext) {
        let open = Rc::new(RefCell::new(HashSet::from([(0, 0)])));
        let sections = Rc::new(RefCell::new(HashSet::new()));
        let (view, cx) = cx.add_window_view(|_, _| ActivityCardTestView {
            open: open.clone(),
            sections: sections.clone(),
            scroller: MessageScrollerState::new(1),
            output: None,
            image_opener: None,
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(600.), px(1200.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);
        let header = cx.debug_bounds("tool-header-0-0").unwrap();
        let body = point(header.left() + px(30.), header.bottom() + px(55.));
        cx.simulate_mouse_move(body, None, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_down(body, MouseButton::Left, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_up(body, MouseButton::Left, gpui::Modifiers::none());
        assert!(
            open.borrow().contains(&(0, 0)),
            "clicking text must not close the card"
        );
        draw(cx);
        let fold = cx.debug_bounds("tool-section-fold-0-0-1").unwrap();
        let position = point(fold.left() + px(20.), fold.top() + px(10.));
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_down(position, MouseButton::Left, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_up(position, MouseButton::Left, gpui::Modifiers::none());
        assert!(
            sections.borrow().contains(&(0, 0, 1)),
            "show more expands the output"
        );
        assert!(
            open.borrow().contains(&(0, 0)),
            "show more must not close the card"
        );
        draw(cx);
        let header = cx.debug_bounds("tool-header-0-0").unwrap();
        let position = point(header.left() + px(25.), header.top() + px(10.));
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_down(position, MouseButton::Left, gpui::Modifiers::none());
        draw(cx);
        cx.simulate_mouse_up(position, MouseButton::Left, gpui::Modifiers::none());
        assert!(
            !open.borrow().contains(&(0, 0)),
            "the header still closes the card"
        );
    }

    #[gpui::test]
    fn clicking_tool_image_uses_attachment_opener(cx: &mut gpui::TestAppContext) {
        use base64::Engine as _;

        let opened = Rc::new(Cell::new(0));
        let count = opened.clone();
        let open = Rc::new(RefCell::new(HashSet::from([(0, 0)])));
        let card_open = open.clone();
        let (view, cx) = cx.add_window_view(|_, _| ActivityCardTestView {
            open,
            sections: Rc::new(RefCell::new(HashSet::new())),
            scroller: MessageScrollerState::new(1),
            output: Some(serde_json::json!({"content": [{
                "type": "image", "mimeType": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(fixture_png())
            }]})),
            image_opener: Some(Rc::new(move |_, _, _| count.set(count.get() + 1))),
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(600.), px(600.)),
            |_, _| view.clone(),
        );
        let bounds = cx.debug_bounds("tool-image-0-0-0").expect("tool image");
        let position = point(bounds.left() + px(30.), bounds.top() + px(30.));
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        cx.simulate_click(position, gpui::Modifiers::none());
        assert_eq!(opened.get(), 1);
        assert!(card_open.borrow().contains(&(0, 0)));
    }

    #[test]
    fn tool_result_images_reuse_their_decoded_form_and_stay_bounded() {
        use base64::Engine as _;

        let output = |byte: u8| {
            serde_json::json!({"content": [{
                "type": "image", "mimeType": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode([byte; 8])
            }]})
        };
        let first = tool_result_images(&output(0));
        assert!(Arc::ptr_eq(&first[0], &tool_result_images(&output(0))[0]));
        // Far more images than one card holds: the cache evicts one at a time
        // rather than clearing, so the newest stays warm and the map is capped.
        let last = ToolImageCache::CAP as u8 + 8;
        for byte in 1..=last {
            tool_result_images(&output(byte));
        }
        TOOL_IMAGE_CACHE.with(|cache| assert!(cache.borrow().images.len() <= ToolImageCache::CAP));
        assert!(Arc::ptr_eq(
            &tool_result_images(&output(last))[0],
            &tool_result_images(&output(last))[0]
        ));
    }

    struct TableTestView {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
        selection: TextSelectionState,
    }

    impl gpui::Render for TableTestView {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            self.selection.borrow_mut().begin_frame();
            let _scope = TextScopeGuard::enter(TextScope {
                state: self.selection.clone(),
                message_ix: 0,
                color_swatches: true,
            });
            div().w_full().child(render_table(
                &self.header,
                &self.rows,
                &[],
                0,
                0,
                0,
                theme::Theme::for_id(theme::ThemeId::Orbit),
            ))
        }
    }

    #[gpui::test]
    fn table_cells_keep_readable_wrapping_when_the_pane_narrows(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let prose =
            "Long prose with **bold** and `inline code` should wrap inside its cell. ".repeat(6);
        let token = "long_unbroken_identifier_".repeat(16);
        let view = cx.update(|_, cx| {
            cx.new(|_| TableTestView {
                header: vec!["Description".into(), "Identifier".into()],
                rows: vec![
                    vec![prose, token.clone()],
                    vec!["Next row".into(), "Short value".into()],
                ],
                selection: selection.clone(),
            })
        });
        let mut narrow_height = None;
        for width in [300., 600.] {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(1600.)),
                |_, _| view.clone(),
            );
            let state = selection.borrow();
            assert_eq!(state.blocks.len(), 6);
            let prose = &state.blocks[2];
            let identifier = &state.blocks[3];
            for cell in [prose, identifier] {
                assert!(cell.bounds.left() >= px(0.));
                assert_eq!(
                    cell.bounds.size.width,
                    px(316.),
                    "340 px column minus padding"
                );
                assert!(cell.layout.wrapped_text().lines().count() > 1);
                assert!(cell.bounds.size.height > px(22.));
                assert!(state.blocks[4].bounds.top() >= cell.bounds.bottom());
            }
            assert_eq!(
                identifier.text.as_ref(),
                token.as_str(),
                "wrapping preserves copy text"
            );
            if let Some(height) = narrow_height {
                assert_eq!(
                    prose.bounds.size.height, height,
                    "narrowing the viewport must not squeeze the columns"
                );
            } else {
                narrow_height = Some(prose.bounds.size.height);
            }
        }
    }

    #[gpui::test]
    fn five_prose_columns_overflow_instead_of_squeezing_into_the_chat(
        cx: &mut gpui::TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let view = cx.update(|_, cx| {
            cx.new(|_| TableTestView {
                header: (0..5).map(|ix| format!("Column {ix}")).collect(),
                rows: vec![vec!["A detailed explanation that should remain readable even in a table with many columns. ".repeat(3); 5]],
                selection: selection.clone(),
            })
        });
        for width in [600., 960.] {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(800.)),
                |_, _| view.clone(),
            );
            let state = selection.borrow();
            assert_eq!(state.blocks.len(), 10);
            for cell in &state.blocks[5..] {
                assert_eq!(cell.bounds.size.width, px(316.));
            }
            assert!(state.blocks[9].bounds.right() > px(width));
        }
    }

    #[gpui::test]
    fn wide_table_can_scroll_to_its_last_column(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let selection = Rc::new(RefCell::new(TextSelection::new()));
        let view = cx.update(|_, cx| {
            cx.new(|_| TableTestView {
                header: (0..6).map(|ix| format!("Col {ix}")).collect(),
                // Missing cells must not stretch earlier cells out of alignment.
                rows: vec![vec!["Value".into()]],
                selection: selection.clone(),
            })
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(300.), px(300.)),
                |_, _| view.clone(),
            );
        };
        draw(cx);
        let last_before = selection.borrow().blocks[5].bounds;
        assert!(last_before.right() > px(300.));
        assert_eq!(
            selection.borrow().blocks[0].bounds.left(),
            selection.borrow().blocks[6].bounds.left()
        );

        cx.simulate_event(gpui::ScrollWheelEvent {
            position: point(px(150.), px(20.)),
            delta: gpui::ScrollDelta::Pixels(point(px(-1000.), px(0.))),
            ..Default::default()
        });
        draw(cx);
        let state = selection.borrow();
        let last_after = state.blocks[5].bounds;
        assert!(last_after.left() < last_before.left());
        assert!(
            last_after.right() <= px(300.),
            "the last column must be reachable"
        );
    }

    /// A prompt sent with attached files ends with the mention block the
    /// composer folded in. It renders as file chips — the same 20px tile the
    /// composer tray uses — instead of leaving a raw `@/path` line inside the
    /// bubble, and because the block is read back out of the message text a
    /// reloaded session shows the same chips.
    #[gpui::test]
    fn attached_files_render_as_chips_in_the_sent_message(cx: &mut gpui::TestAppContext) {
        struct BubbleView {
            messages: Rc<RefCell<Vec<ChatMessage>>>,
            state: TextSelectionState,
            scroller: MessageScrollerState,
        }

        impl gpui::Render for BubbleView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let view = test_view(
                    self.state.clone(),
                    self.messages.clone(),
                    self.scroller.clone(),
                );
                render_transcript(view, cx)
            }
        }

        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages: Rc<RefCell<Vec<ChatMessage>>> = Rc::new(RefCell::new(vec![ChatMessage {
            user: true,
            summary: None,
            steps: vec![Step {
                text: "check the install process\n\n@/Users/someone/Downloads/APP-Install.md"
                    .into(),
                ..Step::default()
            }],
            images: Vec::new(),
            elapsed: None,
            finished_at: None,
            error: None,
            aborted: false,
        }]));
        let scroller = MessageScrollerState::new(1);
        let view = cx.update(|_, cx| {
            cx.new(|_| BubbleView {
                messages,
                state,
                scroller,
            })
        });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(600.)),
            |_, _| view.clone(),
        );

        let chip = cx
            .debug_bounds("user-file-0-0")
            .expect("the folded mention block renders as a file chip");
        let tile = cx.debug_bounds("user-file-tile-0-0").expect("file tile");
        let text = cx.debug_bounds("user-file-0-0-name").expect("path text");

        // The icon and the path share one centreline: a taller inherited line
        // height used to centre the text's box while its glyphs sat low, making
        // the tile read as sitting too high.
        assert_eq!(
            (tile.origin.y + tile.size.height / 2.).round(),
            (text.origin.y + text.size.height / 2.).round(),
            "the file tile and the path are vertically centred on each other"
        );
        assert_eq!(
            (chip.origin.y + chip.size.height / 2.).round(),
            (tile.origin.y + tile.size.height / 2.).round(),
            "the tile is centred in the chip"
        );
        assert_eq!(tile.size, gpui::size(px(20.), px(20.)), "one tile size");
        // Equal insets: the icon and the end of the path sit the same distance
        // from the chip's left and right borders.
        let left_inset = tile.origin.x - chip.origin.x;
        let right_inset = (chip.origin.x + chip.size.width) - (text.origin.x + text.size.width);
        assert!(
            (left_inset - right_inset).abs() <= px(0.5),
            "icon inset {left_inset:?} must match the path's {right_inset:?}"
        );
        // One 16px line box — the same `line_height(1.)` every button and chip
        // uses — not the taller default whose extra leading leaves the glyphs
        // sitting low in the box while the tile stays centred.
        assert!(
            text.size.height <= px(16.),
            "the path renders in one button-height line box, got {:?}",
            text.size.height
        );
    }

    /// The entity wrapper `list()` requires (it reads `window.current_view`).
    struct SelectTestView {
        messages: Rc<RefCell<Vec<ChatMessage>>>,
        state: TextSelectionState,
        scroller: MessageScrollerState,
        main_width: Pixels,
        open_work: bool,
        live: bool,
    }

    impl gpui::Render for SelectTestView {
        fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            let mut view = test_view(
                self.state.clone(),
                self.messages.clone(),
                self.scroller.clone(),
            );
            view.main_width = self.main_width;
            if self.open_work {
                view.expanded_turns.borrow_mut().insert(0);
                for tool_ix in 0..self.messages.borrow()[0].tools().count() {
                    view.expanded_tools.borrow_mut().insert((0, tool_ix));
                }
                for step_ix in 0..self.messages.borrow()[0].steps.len() {
                    view.expanded_activities
                        .borrow_mut()
                        .insert((0, step_ix), true);
                    // Settled thoughts fold by default; "open work" opens them.
                    view.collapsed_thoughts
                        .borrow_mut()
                        .insert((0, step_ix), false);
                }
            }
            if self.live {
                view.streaming.set(Some(0));
            }
            render_transcript(view, cx)
        }
    }

    #[gpui::test]
    fn long_user_markdown_does_not_overlap_the_reply(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        {
            let mut messages = messages.borrow_mut();
            messages.swap(0, 1);
            messages[1].steps[0].text = "Assistant response begins here.".into();
        }
        let scroller = MessageScrollerState::new(2);
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller: scroller.clone(),
                main_width: px(700.),
                open_work: false,
                live: false,
            })
        });
        for code in [false, true] {
            let fence = if code {
                format!(
                    "```css\n{}\n```\n\n",
                    "--text-primary: #f1f1f4;\n".repeat(15)
                )
            } else {
                String::new()
            };
            messages.borrow_mut()[0].steps[0].text = format!(
                "# Palette\n\n{}\n\n{fence}## Rules\n\n1. First rule.\n2. Second rule.\n\nLast user paragraph.",
                "Long description with enough text to wrap onto several lines. ".repeat(20),
            );
            for width in [700., 450.] {
                scroller.reset(2);
                cx.update(|_, cx| {
                    view.update(cx, |view, cx| {
                        view.main_width = px(width);
                        cx.notify();
                    })
                });
                cx.draw(
                    point(px(0.), px(0.)),
                    gpui::size(px(width), px(900.)),
                    |_, _| view.clone(),
                );
                let selection = state.borrow();
                let last_user = selection
                    .blocks
                    .iter()
                    .find(|block| block.text.as_ref() == "Last user paragraph.")
                    .expect("last user paragraph");
                let reply = selection
                    .blocks
                    .iter()
                    .find(|block| block.text.as_ref() == "Assistant response begins here.")
                    .expect("reply paragraph");
                assert!(
                    last_user.bounds.bottom() <= reply.bounds.top(),
                    "code={code}, width={width}: user {:?} overlaps reply {:?}",
                    last_user.bounds,
                    reply.bounds
                );
            }
        }
    }

    #[gpui::test]
    fn first_message_remains_above_reply_after_resizing(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        {
            let mut messages = messages.borrow_mut();
            messages.swap(0, 1);
            messages[0].steps[0].text = format!(
                "# Color System\n\nUse these colors consistently across all UI elements:\n\n{}\n\n## CSS Variables\n\n```css\n:root {{\n{}\n}}\n```\n\n## Rules\n\n1. Never mix colors outside this system.\n2. Maintain WCAG AA contrast for all text on backgrounds.\n3. Use semantic colors only for their intended purpose.\n4. Primary is for main actions.\n5. Use surface for elevated containers, background for the page.",
                "- **primary**: #5E6AD2 — Main brand color — CTAs, active states, key UI elements\n".repeat(13),
                "  --text-primary: #F1F1F4;\n".repeat(14),
            );
            messages[1].steps[0].text = "Assistant response begins here.".into();
        }
        let scroller = MessageScrollerState::new(2);
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages,
                state: state.clone(),
                scroller,
                main_width: px(1000.),
                open_work: false,
                live: false,
            })
        });
        for width in [1000., 700., 1000.] {
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.main_width = px(width);
                    cx.notify();
                })
            });
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(1000.)),
                |_, _| view.clone(),
            );
            let selection = state.borrow();
            let last_user = selection
                .blocks
                .iter()
                .filter(|block| block.message_ix == 0)
                .map(|block| block.bounds.bottom())
                .max()
                .expect("user text");
            let first_reply = selection
                .blocks
                .iter()
                .filter(|block| block.message_ix == 1)
                .map(|block| block.bounds.top())
                .min()
                .expect("reply text");
            assert!(
                last_user <= first_reply,
                "width={width}: user ends at {last_user:?}, reply starts at {first_reply:?}"
            );
        }
    }

    /// A prompt whose first token has not arrived yet paints the live row at
    /// the tail of the transcript. The regression this guards is the send being
    /// acknowledged by nothing at all until pi produced its first event.
    #[gpui::test]
    fn the_pending_reply_row_paints_before_any_token(cx: &mut gpui::TestAppContext) {
        struct PendingReplyView {
            messages: Rc<RefCell<Vec<ChatMessage>>>,
            state: TextSelectionState,
            scroller: MessageScrollerState,
        }

        impl gpui::Render for PendingReplyView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let view = test_view(
                    self.state.clone(),
                    self.messages.clone(),
                    self.scroller.clone(),
                );
                // The state `submit_as` arms: the prompt is out, the clock runs.
                view.awaiting_reply.set(true);
                view.stream_started.set(Some(Instant::now()));
                render_transcript(view, cx)
            }
        }

        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages: Rc<RefCell<Vec<ChatMessage>>> = Rc::new(RefCell::new(vec![ChatMessage {
            user: true,
            summary: None,
            steps: vec![Step {
                text: "run the tests".into(),
                ..Step::default()
            }],
            images: Vec::new(),
            elapsed: None,
            finished_at: None,
            error: None,
            aborted: false,
        }]));
        // One message row + the pending tail slot, which is what
        // `Transcript::expect_reply` makes the scroller hold.
        let scroller = MessageScrollerState::new(2);
        let view = cx.update(|_, cx| {
            cx.new(|_| PendingReplyView {
                messages,
                state,
                scroller,
            })
        });
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(600.)),
            |_, _| view.clone(),
        );

        let bounds = cx
            .debug_bounds("working-indicator")
            .expect("the live row is painted while the reply is pending");
        assert!(bounds.size.width > px(0.), "the indicator carries a label");
    }

    /// The compaction / branch-summary boundary cards must paint — collapsed
    /// and expanded — with pi's summary content, never a blank row.
    #[gpui::test]
    fn summary_cards_render_collapsed_and_expanded(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let boundary = |branch: bool, summary: &str, tokens: Option<u64>| ChatMessage {
            user: false,
            summary: Some(SummaryRow {
                branch,
                summary: summary.to_string(),
                tokens_before: tokens,
            }),
            steps: vec![Step::default()],
            images: Vec::new(),
            elapsed: None,
            finished_at: None,
            error: None,
            aborted: false,
        };
        let messages: Rc<RefCell<Vec<ChatMessage>>> = Rc::new(RefCell::new(vec![
            boundary(false, "## Goal\n\nShip the fix.", Some(150_700)),
            boundary(true, "Explored approach A.", None),
        ]));
        // Collapsed paints the header alone; `open_work` expands row 0 (the
        // disclosure state summaries share with the turn fold).
        for open in [false, true] {
            let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
            let scroller = MessageScrollerState::new(messages.borrow().len());
            let view = cx.update(|_, cx| {
                cx.new(|_| SelectTestView {
                    messages: messages.clone(),
                    state,
                    scroller,
                    main_width: px(900.),
                    open_work: open,
                    live: false,
                })
            });
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(800.)),
                |_, _| view.clone(),
            );
        }
    }

    #[gpui::test]
    fn tables_fit_their_content_without_filling_the_strip_or_pane(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        let prose = "Normal prose keeps its centered reading width. "
            .repeat(10)
            .trim()
            .to_owned();
        let long_cell =
            "A detailed explanation needs a readable column rather than being squeezed. ".repeat(3);
        messages.borrow_mut()[0].steps[0].text = format!(
            "{prose}\n\n\
             | Repeated group | New component |\n| --- | --- |\n\
             | Gradient, material card, border, window margins | `MiriWindowSurface` |\n\
             | Scroll view and page insets | `MiriPageScrollContainer` |\n\n\
             | One | Two | Three | Four |\n| --- | --- | --- | --- |\n\
             | A | B | C | D |\n\n\
             | Skill | Strengths | Reservations |\n| --- | --- | --- |\n\
             | {long_cell} | {long_cell} | {long_cell} |"
        );
        let scroller = MessageScrollerState::new(messages.borrow().len());
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller,
                main_width: px(1400.),
                open_work: false,
                live: false,
            })
        });
        for width in [1400., 900., 1800.] {
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.main_width = px(width);
                    cx.notify();
                })
            });
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(1600.)),
                |_, _| view.clone(),
            );
            let selection = state.borrow();
            let bounds = |text: &str| {
                selection
                    .blocks
                    .iter()
                    .find(|block| block.text.as_ref() == text)
                    .unwrap()
                    .bounds
            };
            let paragraph = bounds(&prose);
            assert_eq!(paragraph.size.width, px(CONTENT_MAX_WIDTH.min(width - 40.)));
            // Both two-column prose tables and four-column short tables fit.
            // Width depends on content, not merely the number of columns.
            for (first, last) in [("Repeated group", "New component"), ("One", "Four")] {
                assert_eq!(bounds(first).left(), paragraph.left() + px(13.));
                assert!(
                    bounds(last).right() < paragraph.right() - px(100.),
                    "small tables must not stretch"
                );
            }
            // Four short columns need 4 × 96px; three prose columns cap at
            // 3 × 340px. The measured text excludes 12px padding at each end.
            assert_eq!(bounds("Four").right() - bounds("One").left(), px(360.));
            assert_eq!(
                bounds("Reservations").right() - bounds("Skill").left(),
                px(996.)
            );
            if width > CONTENT_MAX_WIDTH + 40. {
                assert!(bounds("Skill").left() < paragraph.left());
                assert!(bounds("Reservations").right() > paragraph.right());
                let table_left = bounds("Skill").left() - px(13.);
                let table_right = bounds("Reservations").right() + px(13.);
                assert_eq!(table_right - table_left, px(1022.));
                assert_eq!(table_left, (px(width) - px(1022.)) / 2.);
            }
        }
    }

    /// Exercise the whole virtualized row, not just an isolated table: the
    /// old row-level width cap hid the breakout even when its cells were wide.
    #[gpui::test]
    fn transcript_table_viewport_breaks_out_of_the_prose_strip(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        let before = "Before the table, prose keeps its reading width. "
            .repeat(8)
            .trim()
            .to_owned();
        let after = "After the table, prose returns to the same reading width. "
            .repeat(8)
            .trim()
            .to_owned();
        let cell =
            "A detailed explanation stays readable instead of being squeezed into a thin column. "
                .repeat(3);
        messages.borrow_mut()[0].steps[0].text = format!(
            "{before}\n\n| Skill | Strengths | Reservations |\n| --- | --- | --- |\n| {cell} | {cell} | {cell} |\n\n{after}"
        );
        let scroller = MessageScrollerState::new(messages.borrow().len());
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller,
                main_width: px(1400.),
                open_work: false,
                live: false,
            })
        });

        for width in [1400., 800., 1400.] {
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.main_width = px(width);
                    cx.notify();
                })
            });
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(1600.)),
                |_, _| view.clone(),
            );
            let selection = state.borrow();
            let before = selection
                .blocks
                .iter()
                .find(|block| block.text.as_ref() == before)
                .unwrap()
                .bounds;
            let after = selection
                .blocks
                .iter()
                .find(|block| block.text.as_ref() == after)
                .unwrap()
                .bounds;
            let first = selection
                .blocks
                .iter()
                .find(|block| block.text.as_ref() == "Skill")
                .unwrap()
                .bounds;
            let last = selection
                .blocks
                .iter()
                .find(|block| block.text.as_ref() == "Reservations")
                .unwrap()
                .bounds;
            assert_eq!(before.size.width, px(CONTENT_MAX_WIDTH.min(width - 40.)));
            assert_eq!(before.left(), after.left());
            assert_eq!(before.size.width, after.size.width);
            assert!(after.top() > last.bottom());
            if width > CONTENT_MAX_WIDTH + 40. {
                assert!(
                    first.left() < before.left(),
                    "table extends into the left margin"
                );
                assert!(
                    last.right() > before.right(),
                    "table extends into the right margin"
                );
                assert!(
                    last.right() < px(width),
                    "all three columns are visible without scrolling"
                );
            } else {
                assert!(
                    first.left() > before.left(),
                    "narrow panes contain the table viewport"
                );
            }
        }
    }

    #[gpui::test]
    fn expanded_activity_stays_inside_the_original_message_column(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        let prose = "A wrapping paragraph before the next activity group. "
            .repeat(10)
            .trim()
            .to_owned();
        let second = "A second paragraph after the first activity group. "
            .repeat(10)
            .trim()
            .to_owned();
        let tool = ToolCall {
            name: "batch_web_fetch".into(),
            summary: "https://example.com/a-long-path/".repeat(12),
            path: None,
            added: 0,
            removed: 0,
            id: None,
            args: Some(serde_json::json!({"url": "https://example.com"})),
            output: None,
            failed: false,
            facts: Default::default(),
            details: None,
        };
        messages.borrow_mut()[0].steps = vec![
            Step { text: prose.clone(), thinking: "**First** thought\nChecking references".into(), tools: vec![tool.clone()], ..Step::default() },
            Step { text: second.clone(), thinking: "Second thought\nChecking more references".into(), tools: vec![tool], ..Step::default() },
            Step { text: "| A | B | C | D |\n| --- | --- | --- | --- |\n| A wide table | preserves | the normal | activity layout |".into(), ..Step::default() },
        ];
        let scroller = MessageScrollerState::new(messages.borrow().len());
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller,
                main_width: px(1800.),
                open_work: true,
                live: false,
            })
        });
        for (width, live) in [(1800., false), (1100., false), (800., false), (1800., true)] {
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.main_width = px(width);
                    view.live = live;
                    cx.notify();
                })
            });
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width), px(1600.)),
                |_, _| view.clone(),
            );
            let column_width = px(CONTENT_MAX_WIDTH.min(width - 40.));
            let column_left = (px(width) - column_width) / 2.;
            for selector in ["activity-group-0-0", "activity-group-0-1"] {
                let bounds = cx
                    .debug_bounds(selector)
                    .expect("expanded activity is visible");
                assert_eq!(
                    bounds.size.width, column_width,
                    "{selector} width at {width}"
                );
                assert_eq!(
                    bounds.left(),
                    column_left,
                    "{selector} alignment at {width}"
                );
            }
            for selector in [
                "thought-card-0-0",
                "thought-card-0-1",
                "tool-card-0-0",
                "tool-card-0-1",
            ] {
                let bounds = cx.debug_bounds(selector).expect("card is visible");
                assert!(bounds.left() >= column_left);
                assert!(
                    bounds.right() <= column_left + column_width + px(6.),
                    "{selector} overflows the message column at {width}: {bounds:?}"
                );
            }
            let selection = state.borrow();
            let first = selection
                .blocks
                .iter()
                .find(|block| block.text.as_ref() == prose)
                .unwrap();
            // Reasoning renders its inline Markdown: the bold heading paints
            // without its asterisks (and selection copies what is shown).
            assert!(
                selection
                    .blocks
                    .iter()
                    .any(|block| block.text.as_ref() == "First thought\nChecking references"),
                "the thought body renders `**First**` as bold, not literal asterisks"
            );
            let next = selection
                .blocks
                .iter()
                .find(|block| block.text.as_ref() == second)
                .unwrap();
            assert_eq!(first.bounds.size.width, column_width);
            assert_eq!(next.bounds.left(), first.bounds.left());
            assert!(
                next.bounds.top() >= first.bounds.bottom() + px(8.),
                "paragraphs must not overlap"
            );
        }
    }

    #[gpui::test]
    fn repeated_tools_with_short_thoughts_do_not_accumulate_bottom_space(
        cx: &mut gpui::TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        messages.borrow_mut().truncate(1);
        messages.borrow_mut()[0].steps = vec![Step {
            text: "I will investigate the system appearance behavior.".into(),
            ..Step::default()
        }];
        let scroller = MessageScrollerState::new(1);
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller: scroller.clone(),
                main_width: px(1400.),
                open_work: false,
                live: true,
            })
        });
        let height = px(1100.);
        for count in 1..=12 {
            if count == 6 {
                // Exercise the same growth with a wide table mixed into the
                // prose. Fixing the gap must not reintroduce zero-width prose
                // during table layout on a narrow pane.
                let cell = "A detailed explanation keeps a readable column. ".repeat(4);
                messages.borrow_mut()[0].steps[0].text.push_str(&format!(
                    "\n\n| Skill | Strengths | Reservations |\n| --- | --- | --- |\n\
                     | {cell} | {cell} | {cell} |\n\nContinuing the investigation."
                ));
            }
            messages.borrow_mut()[0].steps.push(Step {
                thinking: "Adding explicit backdrop imports".into(),
                tools: vec![ToolCall {
                    name: "read".into(),
                    summary: "crates/orbit-pi/src/app/backdrop_layout_tests.rs".into(),
                    path: None,
                    added: 0,
                    removed: 0,
                    id: Some(format!("call-{count}")),
                    args: None,
                    output: None,
                    failed: false,
                    facts: Default::default(),
                    details: None,
                }],
                ..Step::default()
            });
            // Match successive tool updates: invalidate the existing row,
            // without manually jumping to the bottom to hide scroll errors.
            scroller.remeasure_items(0..1);
            scroller.note_activity();
            for width in [1400., 800., 1800.] {
                cx.update(|_, cx| {
                    view.update(cx, |view, cx| {
                        view.main_width = px(width);
                        cx.notify();
                    });
                });
                cx.draw(
                    point(px(0.), px(0.)),
                    gpui::size(px(width), height),
                    |_, _| view.clone(),
                );
                let indicator = cx.debug_bounds("working-indicator").unwrap();
                // The row's `pb` is `DynamicSpacing::Base24`; only that final
                // padding belongs below the indicator, never per-row
                // accumulation.
                let row_bottom_pad =
                    DynamicSpacing::Base24.px(&theme::Theme::for_id(theme::ThemeId::Orbit));
                assert_eq!(
                    height - indicator.bottom(),
                    row_bottom_pad,
                    "only the final row padding belongs below the indicator: {count} tools at {width}px"
                );
                if count >= 6 {
                    let selection = state.borrow();
                    let paragraph = selection
                        .blocks
                        .iter()
                        .find(|block| block.text.as_ref() == "Continuing the investigation.")
                        .unwrap();
                    assert_eq!(
                        paragraph.bounds.size.width,
                        px(CONTENT_MAX_WIDTH.min(width - 40.))
                    );
                }
                assert_eq!(scroller.item_count(), 1);
                assert!(scroller.is_following_tail());
            }
        }

        // Settling changes the footer and default activity expansion. Keep
        // the work expanded and ensure its measured height still fits it.
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.live = false;
                view.open_work = true;
                cx.notify();
            });
        });
        scroller.remeasure_items(0..1);
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1800.), height),
            |_, _| view.clone(),
        );
        let last_tool = cx.debug_bounds("tool-card-0-11").unwrap();
        assert!(
            (px(0.)..px(100.)).contains(&(height - last_tool.bottom())),
            "only the footer and row padding should follow the settled work"
        );
    }

    /// The rule is a judgement about *what kind* of work trails, not just how
    /// much: a thought after the answer hoists, tool calls never do.
    #[test]
    fn only_a_trailing_thought_hoists_above_the_answer() {
        fn step(text: &str, thinking: &str, tools: usize) -> Step {
            let mut step = Step {
                text: text.into(),
                thinking: thinking.into(),
                ..Default::default()
            };
            for _ in 0..tools {
                step.tools.push(crate::transcript::ToolCall {
                    name: "read".into(),
                    summary: String::new(),
                    path: None,
                    added: 0,
                    removed: 0,
                    id: None,
                    args: None,
                    output: None,
                    failed: false,
                    facts: Default::default(),
                    details: None,
                });
            }
            step
        }

        // Answer, then a trailing thought: hoist.
        let trailing_thought = [step("answer", "", 0), step("", "hmm", 0)];
        assert!(hoists_trailing_thought(&trailing_thought, Some(0)));

        // Answer, then tool calls: never hoist — those effects happened after
        // the sentence that announced them.
        let trailing_tools = [step("answer", "", 0), step("", "hmm", 2)];
        assert!(!hoists_trailing_thought(&trailing_tools, Some(0)));

        // Work between two text blocks reads in the order it was spoken.
        let interleaved = [
            step("first", "", 0),
            step("", "hmm", 2),
            step("second", "", 0),
        ];
        assert!(!hoists_trailing_thought(&interleaved, Some(0)));

        // Two text blocks with only thinking after them still hoist: a thought
        // has no effects and no order to preserve, so it belongs with the
        // reasoning above the answer rather than stranded at the bottom.
        let two_texts = [
            step("first", "", 0),
            step("second", "", 0),
            step("", "hmm", 0),
        ];
        assert!(hoists_trailing_thought(&two_texts, Some(0)));

        // No answer at all: everything hoists into one group at the top.
        let work_only = [step("", "hmm", 1)];
        assert!(hoists_trailing_thought(&work_only, None));
    }

    #[test]
    fn double_click_word_follows_pi_joiners() {
        let text = "行数。unity-codegraph pi";
        let start = text.find("unity-codegraph").unwrap();
        let end = start + "unity-codegraph".len();
        // Any offset inside the token, including the hyphen, selects all of it.
        for offset in start..end {
            assert_eq!(word_range_at(text, offset), start..end, "{offset}");
        }
        // The ideographic stop and the following space stay their own segments.
        let stop = text.find('。').unwrap();
        assert_eq!(word_range_at(text, stop), stop..stop + '。'.len_utf8());
        let space = text.find(' ').unwrap();
        assert_eq!(word_range_at(text, space), space..space + 1);

        for token in ["foo/bar", "a.b.c", "file_name.rs", "a--b", "a+b", "-x", "x-"] {
            assert_eq!(word_range_at(token, 0), 0..token.len(), "{token}");
            let last = token.char_indices().next_back().unwrap().0;
            assert_eq!(word_range_at(token, last), 0..token.len(), "{token}");
        }

        assert_eq!(word_range_at("read,", 0), 0..4);
        assert_eq!(word_range_at("read,", 4), 4..5);

        let url = "https://x.com/a-b?q=1";
        let domain = url.find("/x").unwrap() + 1;
        assert_eq!(&url[word_range_at(url, domain)], "//x.com/a-b");

        // A caret past the last glyph still belongs to that word.
        assert_eq!(word_range_at("unity-codegraph", 15), 0..15);
        assert_eq!(word_range_at("", 0), 0..0);
    }

    #[test]
    fn margin_past_a_row_stays_on_that_row() {
        // Past the glyphs, layout reports the next row's first byte: the
        // newline, or the first character of the wrapped row. Word and line
        // hits step back onto the row under the pointer.
        let text = "unity-codegraph\npi";
        let newline = text.find('\n').unwrap();
        let probe = unit_probe(text, newline, true);
        assert_eq!(&text[word_range_at(text, probe)], "unity-codegraph");
        assert_eq!(logical_line_range(text, probe), 0..newline);

        let wrapped = "alpha beta";
        let beta = wrapped.find('b').unwrap();
        assert_eq!(unit_probe(wrapped, beta, false), beta);
        let probe = unit_probe(wrapped, beta, true);
        assert!(probe < beta);
        assert_eq!(logical_line_range(wrapped, probe), 0..wrapped.len());

        let han = "行数";
        assert_eq!(
            unit_probe(han, han.len(), true),
            han.find('数').unwrap()
        );
        assert_eq!(unit_probe(han, 0, true), 0);
    }

    #[test]
    fn double_click_word_is_one_han_character() {
        // UAX #29, not ICU's dictionary: each Han character is its own word.
        let text = "互转不改变行数";
        assert_eq!(word_range_at(text, 0), 0..'互'.len_utf8());
        let change = text.find('改').unwrap();
        assert_eq!(
            word_range_at(text, change),
            change..change + '改'.len_utf8()
        );
    }

    #[test]
    fn click_count_cycles_word_then_line_then_character() {
        let block = ElementId::Name("block".into());
        let line = 0..20;
        let word = 0..15;
        let start = Instant::now();
        let mut previous = None;
        let mut counts = Vec::new();
        for step in 0..4 {
            let now = start + Duration::from_millis(100 * step);
            let count = next_click_count(previous.as_ref(), now, &block, &line, &word);
            counts.push(count);
            previous = Some(LastClick {
                at: now,
                count,
                block: block.clone(),
                line_start: line.start,
                line_end: line.end,
                word_start: word.start,
                word_end: word.end,
            });
        }
        assert_eq!(counts, vec![1, 2, 3, 1]);

        let previous = previous.unwrap();
        let soon = previous.at + Duration::from_millis(10);
        assert_eq!(
            next_click_count(Some(&previous), soon, &block, &line, &(16..18)),
            1,
            "a different word starts over"
        );
        assert_eq!(
            next_click_count(Some(&previous), soon, &block, &(20..40), &word),
            1,
            "a different visual line starts over"
        );
        assert_eq!(
            next_click_count(
                Some(&previous),
                soon,
                &ElementId::Name("other".into()),
                &line,
                &word
            ),
            1,
            "a different block starts over"
        );
        let later = previous.at + DOUBLE_CLICK_INTERVAL + Duration::from_millis(1);
        assert_eq!(
            next_click_count(Some(&previous), later, &block, &line, &word),
            1,
            "past 500ms starts over"
        );
    }

    #[test]
    fn word_drag_keeps_the_original_word_and_extends_by_words() {
        let text = "unity-codegraph pi read";
        let first = word_range_at(text, 0);
        let pi = word_range_at(text, text.find("pi").unwrap());
        let mut state = selection_over(&[text], (0, first.start), (0, first.end));
        {
            let selection = state.selection.as_mut().unwrap();
            selection.granularity = SelectGranularity::Word;
            selection.initial = Some(SelectionOrigin {
                block: 0,
                start: first.start,
                end: first.end,
            });
        }
        // A twitch inside the word does not shrink it to the caret.
        state.retarget_unit(0, word_range_at(text, 4));
        assert_eq!(state.selected_text().as_deref(), Some("unity-codegraph"));
        state.retarget_unit(0, pi.clone());
        assert_eq!(
            state.selected_text().as_deref(),
            Some("unity-codegraph pi")
        );

        // Dragging back from `pi` takes the start of the earlier word.
        let mut state = selection_over(&[text], (0, pi.start), (0, pi.end));
        {
            let selection = state.selection.as_mut().unwrap();
            selection.granularity = SelectGranularity::Word;
            selection.initial = Some(SelectionOrigin {
                block: 0,
                start: pi.start,
                end: pi.end,
            });
        }
        state.retarget_unit(0, first);
        assert_eq!(
            state.selected_text().as_deref(),
            Some("unity-codegraph pi")
        );

        // Across blocks the middle block is copied whole.
        let mut state = selection_over(
            &["alpha-beta", "mid", "gamma"],
            (0, 0),
            (0, "alpha-beta".len()),
        );
        {
            let selection = state.selection.as_mut().unwrap();
            selection.granularity = SelectGranularity::Word;
            selection.initial = Some(SelectionOrigin {
                block: 0,
                start: 0,
                end: "alpha-beta".len(),
            });
        }
        state.retarget_unit(2, 0.."gamma".len());
        assert_eq!(
            state.selected_text().as_deref(),
            Some("alpha-beta\nmid\ngamma")
        );
    }

    #[gpui::test]
    fn transcript_double_click_selects_a_word(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        let scroller = MessageScrollerState::new(messages.borrow().len());
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller: scroller.clone(),
                main_width: px(900.),
                open_work: false,
                live: false,
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(600.)),
            |_, _| view.clone(),
        );
        let position = {
            let state = state.borrow();
            let block = state
                .blocks
                .iter()
                .find(|block| block.text.contains("Alpha bravo"))
                .unwrap();
            let start = block.text.find("bravo").unwrap();
            let a = block.layout.position_for_index(start + 1).unwrap();
            point(a.x, a.y + block.layout.line_height() * 0.5)
        };
        // The panel counts clicks itself, so this is two real presses on the
        // same word. The standalone window re-registers listeners only when
        // painted, so draw between events.
        let paint = |cx: &mut gpui::VisualTestContext| {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(600.)),
                |_, _| view.clone(),
            );
        };
        for click_count in 1..=2 {
            cx.simulate_event(MouseDownEvent {
                position,
                button: MouseButton::Left,
                click_count,
                modifiers: gpui::Modifiers::none(),
                first_mouse: false,
            });
            paint(cx);
            cx.simulate_event(MouseUpEvent {
                position,
                button: MouseButton::Left,
                click_count,
                modifiers: gpui::Modifiers::none(),
            });
            paint(cx);
        }
        assert_eq!(state.borrow().selected_text().as_deref(), Some("bravo"));
        assert!(!state.borrow().dragging);
    }


    #[gpui::test]
    fn transcript_triple_click_selects_the_line_then_a_fourth_clears(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        let scroller = MessageScrollerState::new(messages.borrow().len());
        let view = cx.update(|_, cx| {
            cx.new(|_| SelectTestView {
                messages: messages.clone(),
                state: state.clone(),
                scroller: scroller.clone(),
                main_width: px(900.),
                open_work: false,
                live: false,
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(900.), px(600.)),
            |_, _| view.clone(),
        );
        let position = {
            let state = state.borrow();
            let block = state
                .blocks
                .iter()
                .find(|block| block.text.contains("Alpha bravo"))
                .unwrap();
            let start = block.text.find("bravo").unwrap();
            let a = block.layout.position_for_index(start + 1).unwrap();
            point(a.x, a.y + block.layout.line_height() * 0.5)
        };
        // The panel counts clicks itself, so this is two real presses on the
        // same word. The standalone window re-registers listeners only when
        // painted, so draw between events.
        let paint = |cx: &mut gpui::VisualTestContext| {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(600.)),
                |_, _| view.clone(),
            );
        };
        let line = {
            let state = state.borrow();
            let block = state
                .blocks
                .iter()
                .find(|block| block.text.contains("Alpha bravo"))
                .unwrap();
            let probe = block.text.find("bravo").unwrap() + 1;
            block.text[visual_line_range(&block.text, &block.layout, probe)].to_string()
        };
        for click_count in 1..=3 {
            cx.simulate_event(MouseDownEvent {
                position,
                button: MouseButton::Left,
                click_count,
                modifiers: gpui::Modifiers::none(),
                first_mouse: false,
            });
            paint(cx);
            cx.simulate_event(MouseUpEvent {
                position,
                button: MouseButton::Left,
                click_count,
                modifiers: gpui::Modifiers::none(),
            });
            paint(cx);
        }
        assert!(line.contains("Alpha bravo"));
        assert_eq!(
            state.borrow().selected_text().as_deref(),
            Some(line.as_str()),
            "the third press selects the whole visual line"
        );
        // The fourth press in the cycle is a plain click again: a caret.
        cx.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: 4,
            modifiers: gpui::Modifiers::none(),
            first_mouse: false,
        });
        paint(cx);
        assert_eq!(state.borrow().selected_text(), None);
    }

    /// The panel's selection plumbing end-to-end: a simulated drag from the
    /// assistant paragraph into the user prompt must produce a cross-block
    /// selection (this caught a panel hitbox that never filled its bounds).
    #[gpui::test]
    fn transcript_drag_selects_across_paragraphs(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));
        let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
        let messages = test_messages();
        let scroller = MessageScrollerState::new(messages.borrow().len());
        let state_in = state.clone();
        let messages_in = messages.clone();
        let scroller_in = scroller.clone();
        let view = cx.update(|_, cx| {
            cx.new(move |_| SelectTestView {
                messages: messages_in,
                state: state_in,
                scroller: scroller_in,
                main_width: px(900.),
                open_work: false,
                live: false,
            })
        });
        // The standalone test window only re-registers the panel's mouse
        // listeners when the entity is painted, so redraw between input
        // events (a real window paints a frame after every event anyway).
        let paint = |cx: &mut gpui::VisualTestContext| {
            let view = view.clone();
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(600.)),
                move |_, _| view.clone(),
            );
        };
        paint(cx);

        let blocks = state.borrow();
        assert!(
            blocks.blocks.len() >= 2,
            "expected the rendered paragraphs to register as selectable blocks, got {}",
            blocks.blocks.len()
        );
        let first = blocks.blocks[0].bounds;
        let last = blocks.blocks[blocks.blocks.len() - 1].bounds;
        drop(blocks);

        let start = point(first.left() + px(2.), first.top() + px(8.));
        let end = point(last.left() + px(60.), last.top() + px(8.));
        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::none());
        paint(cx);
        cx.simulate_mouse_move(end, Some(MouseButton::Left), gpui::Modifiers::none());
        paint(cx);
        cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::none());

        let selected = state.borrow().selected_text();
        assert!(
            selected.is_some(),
            "drag across paragraphs produced no selection"
        );
        let selected = selected.unwrap();
        assert!(
            selected.contains("zulu") && selected.contains("Second"),
            "unexpected selection text: {selected:?}"
        );
    }

    /// Serves a fixed 200×100 PNG for local-image tests and records every URI,
    /// so the markdown tests can also prove that rendering made no request.
    #[derive(Default)]
    struct PngHttpClient {
        requested: Arc<std::sync::Mutex<Vec<String>>>,
    }

    /// A 200×100 gray PNG, encoded per request so no fixture file is needed.
    fn fixture_png() -> Vec<u8> {
        let pixels = image::RgbaImage::from_pixel(200, 100, image::Rgba([120, 120, 120, 255]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .expect("encode the fixture png");
        bytes.into_inner()
    }

    impl gpui::http_client::HttpClient for PngHttpClient {
        fn type_name(&self) -> &'static str {
            "PngHttpClient"
        }

        fn user_agent(&self) -> Option<&gpui::http_client::http::HeaderValue> {
            None
        }

        fn proxy(&self) -> Option<&gpui::http_client::Url> {
            None
        }

        fn send(
            &self,
            request: gpui::http_client::Request<gpui::http_client::AsyncBody>,
        ) -> futures::future::BoxFuture<
            'static,
            anyhow::Result<gpui::http_client::Response<gpui::http_client::AsyncBody>>,
        > {
            self.requested
                .lock()
                .expect("request log is not poisoned")
                .push(request.uri().to_string());
            let png = fixture_png();
            Box::pin(async move {
                Ok(gpui::http_client::Response::builder()
                    .status(200)
                    .header("content-type", "image/png")
                    .body(gpui::http_client::AsyncBody::from(png))
                    .expect("build the fixture response"))
            })
        }
    }

    /// A wrapping list item in a document rendered outside the transcript
    /// (the Git panel's issue body) must wrap at the column width, not paint
    /// one glyph per line.
    #[gpui::test]
    fn document_list_items_wrap_at_column_width(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));

        struct ListDocView;
        impl gpui::Render for ListDocView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
                    .id("list-doc")
                    .w(px(600.))
                    .debug_selector(|| "list-doc".to_string())
                    .child(render_markdown_document(
                        "- **edit / write** — the change as a diff (reuse `src/diff_view.rs` and the paint-only lexer in `highlight.rs`), with the file path and a one-line summary.\n- **todo** — the checklist with its state.",
                        theme::Theme::for_id(theme::ThemeId::Orbit),
                    ))
            }
        }

        let view = cx.update(|_, cx| cx.new(|_| ListDocView));
        let paint = |cx: &mut gpui::VisualTestContext| {
            let view = view.clone();
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(800.), px(4000.)),
                move |_, _| view.clone(),
            );
        };
        paint(cx);
        cx.run_until_parked();
        paint(cx);

        let host = cx
            .debug_bounds("list-doc")
            .expect("the document is visible");
        // Two short-wrapped items fit in a handful of 26px lines at 600px;
        // a glyph-per-line wrap would run to thousands of pixels.
        assert!(
            host.size.height < px(26. * 6.),
            "list items must wrap at the column width, got {:?}",
            host.size.height
        );
    }

    /// An HTTP client that answers every request with 404, for the image
    /// fallback: a private attachment or a dead link.
    struct NotFoundHttpClient {
        requested: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl gpui::http_client::HttpClient for NotFoundHttpClient {
        fn type_name(&self) -> &'static str {
            "NotFoundHttpClient"
        }

        fn user_agent(&self) -> Option<&gpui::http_client::http::HeaderValue> {
            None
        }

        fn proxy(&self) -> Option<&gpui::http_client::Url> {
            None
        }

        fn send(
            &self,
            request: gpui::http_client::Request<gpui::http_client::AsyncBody>,
        ) -> futures::future::BoxFuture<
            'static,
            anyhow::Result<gpui::http_client::Response<gpui::http_client::AsyncBody>>,
        > {
            self.requested
                .lock()
                .expect("request log is not poisoned")
                .push(request.uri().to_string());
            Box::pin(async move {
                Ok(gpui::http_client::Response::builder()
                    .status(404)
                    .body(gpui::http_client::AsyncBody::from(Vec::new()))
                    .expect("build the 404 response"))
            })
        }
    }

    /// Paint `markdown` in a `width`-wide column until its images settle.
    fn paint_markdown_doc<'a>(
        cx: &'a mut gpui::TestAppContext,
        client: Arc<dyn gpui::http_client::HttpClient>,
        markdown: &'static str,
        width: f32,
    ) -> &'a mut gpui::VisualTestContext {
        struct DocView(&'static str, f32);
        impl gpui::Render for DocView {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
                    .id("image-doc")
                    .w(px(self.1))
                    .debug_selector(|| "image-doc".to_string())
                    .child(render_markdown_document(
                        self.0,
                        theme::Theme::for_id(theme::ThemeId::Orbit),
                    ))
            }
        }

        let cx = cx.add_empty_window();
        cx.update(|_, cx| {
            cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
            cx.set_http_client(client);
        });
        let view = cx.update(|_, cx| cx.new(|_| DocView(markdown, width)));
        for _ in 0..4 {
            let view = view.clone();
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(width + 200.), px(600.)),
                move |_, _| view.clone(),
            );
            cx.run_until_parked();
        }
        cx
    }

    /// Remote Markdown images load inline, at their own size and aspect ratio;
    /// a local file URL never loads and never opens.
    #[gpui::test]
    fn markdown_images_load_inline_and_local_files_stay_passive(cx: &mut gpui::TestAppContext) {
        let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cx = paint_markdown_doc(
            cx,
            Arc::new(PngHttpClient {
                requested: requested.clone(),
            }),
            "<img alt=\"remote\" src=\"https://example.com/inline-shot.png\" />\n\n<img alt=\"local\" src=\"file:///tmp/shot.png\" />",
            300.,
        );

        assert_eq!(
            requested.lock().expect("request log is not poisoned").as_slice(),
            ["https://example.com/inline-shot.png"],
            "only the HTTPS image is requested"
        );
        let image = cx
            .debug_bounds("markdown-image-0-0-0-0")
            .expect("the HTTPS image paints inline");
        // The fixture is 200×100: narrower than the column, so it keeps its
        // own width, and its height follows the 2:1 ratio.
        assert_eq!(image.size.width, px(200.));
        assert_eq!(image.size.height, px(100.));
        assert!(
            cx.debug_bounds("markdown-image-open-0-0-0-0").is_none(),
            "a loaded image is the content, not a link card"
        );
        assert!(cx.debug_bounds("markdown-image-0-0-1-0").is_none());
        assert!(
            cx.debug_bounds("markdown-image-open-0-0-1-0").is_none(),
            "a file URL has no Open action"
        );
        assert!(markdown_image_open_url("file:///tmp/shot.png").is_none());
    }

    /// An image wider than its column scales down to the column and keeps its
    /// aspect ratio rather than squeezing the box.
    #[gpui::test]
    fn a_wide_markdown_image_fits_its_column(cx: &mut gpui::TestAppContext) {
        let cx = paint_markdown_doc(
            cx,
            Arc::new(PngHttpClient {
                requested: Arc::default(),
            }),
            "![wide](https://example.com/wide-shot.png)",
            120.,
        );
        let image = cx
            .debug_bounds("markdown-image-0-0-0-0")
            .expect("the image paints inline");
        assert_eq!(image.size.width, px(120.));
        assert_eq!(image.size.height, px(60.));
    }

    /// A quoted GitHub screenshot loads from its durable asset URL, not the
    /// expired signed one.
    #[gpui::test]
    fn quoted_reply_image_loads_the_durable_asset(cx: &mut gpui::TestAppContext) {
        let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cx = paint_markdown_doc(
            cx,
            Arc::new(PngHttpClient {
                requested: requested.clone(),
            }),
            "> ### What happened?\n> <img alt=\"Image\" width=\"1450\" height=\"932\" src=\"https://private-user-images.githubusercontent.com/74659438/656345150-69f721c8-e025-44cd-8242-4e87eef54f7e.png?jwt=eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.expired\">\n> ### Steps to reproduce\n> 1. Open OrbitPI on windows\n",
            240.,
        );
        assert_eq!(
            requested.lock().expect("request log is not poisoned").as_slice(),
            ["https://github.com/user-attachments/assets/69f721c8-e025-44cd-8242-4e87eef54f7e"],
            "the durable asset is requested, never the expired signed URL"
        );
        assert!(cx.debug_bounds("markdown-image-0-0-0-1").is_some());
    }

    /// An image that cannot load (a private attachment, a dead link) shows its
    /// alt text and an explicit Open action instead.
    #[gpui::test]
    fn an_image_that_cannot_load_falls_back_to_open(cx: &mut gpui::TestAppContext) {
        let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cx = paint_markdown_doc(
            cx,
            Arc::new(NotFoundHttpClient {
                requested: requested.clone(),
            }),
            "![shot](https://example.com/missing-shot.png)",
            300.,
        );
        assert_eq!(requested.lock().expect("request log is not poisoned").len(), 1);
        let open = cx
            .debug_bounds("markdown-image-open-0-0-0-0")
            .expect("a failed image offers Open");
        assert!(open.size.width > px(0.) && open.size.height > px(0.));
    }

    /// The box arithmetic: an image keeps its own width up to the height cap,
    /// and the ratio carries the height.
    #[test]
    fn markdown_image_width_follows_the_height_cap() {
        let max_h = px(480.);
        assert_eq!(
            markdown_image_max_w(gpui::size(px(200.), px(100.)), max_h),
            Some((px(200.), 2.))
        );
        assert_eq!(
            markdown_image_max_w(gpui::size(px(2560.), px(1600.)), max_h),
            Some((px(768.), 1.6))
        );
        assert_eq!(
            markdown_image_max_w(gpui::size(px(1000.), px(5000.)), max_h),
            Some((px(96.), 0.2))
        );
        assert_eq!(markdown_image_max_w(gpui::size(px(0.), px(10.)), max_h), None);
    }

    /// GPUI's asset cache never evicts, so the transcript holds each decoded
    /// bitmap only until the budget pushes the least recently painted one out
    /// — and never one the current frame is still drawing.
    #[test]
    fn decoded_markdown_images_are_released_oldest_first() {
        // A 4×4 RGBA frame is 64 bytes, so a 100-byte budget holds one.
        let bitmap = |edge: u32| {
            Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(edge, edge),
            )]))
        };
        let mut bitmaps = MarkdownImageBitmaps {
            byte_budget: 100,
            ..Default::default()
        };
        assert!(bitmaps.retain("a".into(), bitmap(4)).is_empty());
        // `a` scrolled away a while ago; `b` needs the room.
        bitmaps.entries.get_mut("a").expect("recorded").used =
            Instant::now() - MARKDOWN_IMAGE_RELEASE_AGE * 2;
        let released = bitmaps.retain("b".into(), bitmap(4));
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].0, "a", "the least recently painted image goes");
        assert_eq!(bitmaps.bytes, 64);

        // Both were painted this frame: over budget is not a reason to reload
        // what is on screen.
        let mut visible = MarkdownImageBitmaps {
            byte_budget: 0,
            ..Default::default()
        };
        assert!(visible.retain("a".into(), bitmap(4)).is_empty());
        assert!(visible.retain("b".into(), bitmap(4)).is_empty());
        assert_eq!(visible.entries.len(), 2);
    }

    /// Issue #80: an agent call the reader never touched must obey Settings →
    /// Agent instead of snapping shut when the run settles. `follow_run` is the
    /// old behavior (open while live, closed once settled); the fixed modes
    /// ignore the run state, and an explicit toggle still wins over both.
    #[gpui::test]
    fn agent_call_display_sets_the_untouched_default(cx: &mut gpui::TestAppContext) {
        use crate::agent_call_display::AgentCallDisplay;

        struct CallsView {
            messages: Rc<RefCell<Vec<ChatMessage>>>,
            state: TextSelectionState,
            scroller: MessageScrollerState,
            mode: AgentCallDisplay,
            live: bool,
            explicit_open: bool,
            fold_open: bool,
        }

        impl gpui::Render for CallsView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let mut view = test_view(
                    self.state.clone(),
                    self.messages.clone(),
                    self.scroller.clone(),
                );
                view.agent_calls = self.mode;
                if self.explicit_open {
                    view.expanded_activities.borrow_mut().insert((0, 0), true);
                }
                if self.fold_open {
                    view.expanded_turns.borrow_mut().insert(0);
                }
                if self.live {
                    view.streaming.set(Some(0));
                }
                render_transcript(view, cx)
            }
        }

        let cx = cx.add_empty_window();
        cx.update(|_, cx| cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit)));

        // One turn that has worked but not yet spoken, so the group has work
        // to fold. No answer text: that is what makes a group "live" — the
        // run is still inside it.
        let fixture = || {
            let messages: Rc<RefCell<Vec<ChatMessage>>> =
                Rc::new(RefCell::new(vec![ChatMessage {
                    user: false,
                    summary: None,
                    steps: vec![Step {
                        text: String::new(),
                        tools: vec![ToolCall {
                            name: "read_file".into(),
                            summary: "src/main.rs".into(),
                            path: Some("src/main.rs".into()),
                            added: 0,
                            removed: 0,
                            id: None,
                            args: Some(serde_json::json!({"path": "src/main.rs"})),
                            output: Some("fn main() {}".into()),
                            failed: false,
                            facts: Default::default(),
                            details: None,
                        }],
                        ..Step::default()
                    }],
                    images: Vec::new(),
                    elapsed: None,
                    finished_at: None,
                    error: None,
                    aborted: false,
                }]));
            let scroller = MessageScrollerState::new(1);
            (messages, scroller)
        };

        // `true` means the activity group painted its body — the only way a
        // tool card inside it exists at all. `fold_open` opens the settled
        // turn fold, which is what makes pre-answer work visible once a run
        // has finished.
        let group_open = |cx: &mut gpui::VisualTestContext,
                          mode: AgentCallDisplay,
                          live: bool,
                          fold_open: bool,
                          explicit_open: bool| {
            let (messages, scroller) = fixture();
            let state: TextSelectionState = Rc::new(RefCell::new(TextSelection::new()));
            let view = cx.update(|_, cx| {
                cx.new(|_| CallsView {
                    messages,
                    state,
                    scroller,
                    mode,
                    live,
                    explicit_open,
                    fold_open,
                })
            });
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(900.), px(1200.)),
                |_, _| view.clone(),
            );
            cx.debug_bounds("tool-card-0-0").is_some()
        };

        // FollowRun keeps the pre-#80 behavior: open while live, shut after.
        assert!(
            group_open(cx, AgentCallDisplay::FollowRun, true, false, false),
            "follow_run opens a live group"
        );
        assert!(
            !group_open(cx, AgentCallDisplay::FollowRun, false, true, false),
            "follow_run closes a settled group inside an open fold"
        );
        // The fixed modes ignore the run state entirely.
        assert!(
            group_open(cx, AgentCallDisplay::Expanded, false, true, false),
            "always expanded keeps a settled group open"
        );
        assert!(
            !group_open(cx, AgentCallDisplay::Collapsed, true, false, false),
            "always collapsed keeps even a live group closed"
        );
        // An explicit toggle wins over both fixed modes.
        assert!(
            group_open(cx, AgentCallDisplay::Collapsed, false, true, true),
            "an explicitly opened group stays open under always collapsed"
        );
    }
}
