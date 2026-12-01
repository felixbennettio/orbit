//! Data tables: a framed board with a fixed, sortable, resizable header over
//! a body of rows.
//!
//! GPUI ships every primitive a data grid needs — flex rows, a scroll
//! container, hit-testing, drag — so the table is built from them directly.
//! The surface keeps ownership of the data: it computes the rows and the
//! column plan, the table draws them and reports a header click or a divider
//! drag back through [`TableHandlers`].
//!
//! What the table owns: the frame, the header (sort caret, click-to-sort,
//! drag-to-resize), the scrollable body, the row frame ([`table_row`]: height,
//! hairline, hover), the cell shells and text cells, and the empty state. What
//! it does not: any metric, selection state or row action — row content
//! arrives pre-built and a row's id, selection fill and handlers are the
//! caller's.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnyElement, App, CursorStyle, DragMoveEvent, ElementId, Empty, FontWeight,
    Hsla, IntoElement, MouseButton, Pixels, Render, SharedString, Window,
};

use crate::theme::tokens::{panel, DynamicSpacing, IconSize, Radius, TextSize};
use crate::theme::Theme;
use crate::ui::icon::icon;
use crate::ui::style::control::ControlExt;
use crate::ui::style::text::num_font;

/// A body row's height. Every table height is a whole number of these plus the
/// header, so a table never ends by cutting a row in half. Tall enough for a
/// two-line name cell (a title over its context) without crowding.
pub(crate) const ROW_H: f32 = 48.;
/// The header row's height: a slimmer band than the rows it labels.
pub(crate) const HEADER_H: f32 = 36.;

/// Horizontal cell padding (each side). Matches the search field's 12px inset
/// so the first column lines up with the toolbar above the table card.
pub(crate) const CELL_PADDING: f32 = 16.;

/// Width every column budget leaves unspent. The page estimates the card's
/// inner width from its paddings, which grow with the density setting; the
/// fill column takes this slack back, so an estimate that is a few pixels high
/// can never make the table scroll sideways.
pub(crate) const FILL_SLACK: f32 = 24.;

/// Width the resize divider's hit area gets.
const HANDLE_W: f32 = 5.;
/// A column never gets narrower than this, however far it is dragged.
pub(crate) const MIN_COL_W: f32 = 48.;

/// The sum of the columns' widths: the row's minimum width, past which the
/// table scrolls sideways.
pub(crate) fn columns_width(columns: &[Column]) -> f32 {
    columns.iter().map(|column| column.width).sum()
}

/// A body row's frame: [`ROW_H`] tall, at least as wide as its columns, a
/// hairline under every row but the `last`, and the shared hover. The caller
/// adds the id, the selected fill, the cursor and the handlers, then one cell
/// per column.
pub(crate) fn table_row(columns: &[Column], last: bool, theme: &Theme) -> gpui::Div {
    div()
        .h(px(ROW_H))
        .w_full()
        .min_w(px(columns_width(columns)))
        .flex()
        .items_center()
        .when(!last, |row| {
            row.border_b_1().border_color(theme.hairline_subtle())
        })
        .hover_state(theme)
}

/// The sort state drawn on a column header. Three states, like a desktop grid:
/// the third click returns to the page's default ordering.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SortState {
    Default,
    Ascending,
    Descending,
}

impl SortState {
    /// The state a header click lands on next.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Default => Self::Ascending,
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Default,
        }
    }
}

/// One column's presentation. `id` is stable across renders so a resize can be
/// keyed to it; everything else is what the header and cells need.
#[derive(Clone)]
pub(crate) struct Column {
    pub(crate) id: &'static str,
    pub(crate) label: SharedString,
    pub(crate) width: f32,
    pub(crate) numeric: bool,
    pub(crate) sortable: bool,
    pub(crate) resizable: bool,
    pub(crate) sort: SortState,
    /// The column that takes whatever width the card really has left. Its
    /// `width` is a floor, not a size, so the table fills the card exactly and
    /// never overflows by the few pixels a padding or density estimate is off.
    pub(crate) fill: bool,
}

impl Column {
    pub(crate) fn new(id: &'static str, label: impl Into<SharedString>) -> Self {
        Self {
            id,
            label: label.into(),
            width: 0.,
            numeric: false,
            sortable: false,
            resizable: false,
            sort: SortState::Default,
            fill: false,
        }
    }

    pub(crate) fn fill(mut self) -> Self {
        self.fill = true;
        self
    }

    /// [`Self::fill`] when `fills` holds.
    pub(crate) fn when_fill(mut self, fills: bool) -> Self {
        self.fill = fills;
        self
    }

    pub(crate) fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub(crate) fn numeric(mut self) -> Self {
        self.numeric = true;
        self
    }

    pub(crate) fn sortable(mut self) -> Self {
        self.sortable = true;
        self.resizable = true;
        self
    }

    pub(crate) fn sort(mut self, sort: SortState) -> Self {
        self.sort = sort;
        self
    }

    pub(crate) fn resizable(mut self) -> Self {
        self.resizable = true;
        self
    }
}

/// The column dividers' drag payload. Carries the column index so a single
/// handler can serve every divider.
#[derive(Clone)]
struct ResizeDrag(usize);

/// The zero-size view the drag system requires; resizing has no preview.
struct DragGhost;
impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A header click: the column index and the state it should move to.
type SortHandler = dyn Fn(usize, SortState, &mut Window, &mut App);
/// A divider drag step: the column index and the pointer's x in window space.
type ResizeHandler = dyn Fn(usize, f32, &mut Window, &mut App);
/// The end of a divider drag.
type ResizeEndHandler = dyn Fn(&mut Window, &mut App);

/// Callbacks a table routes back to the page. Boxed and reference-counted so a
/// single set can be cloned into every header cell.
#[derive(Clone)]
pub(crate) struct TableHandlers {
    /// A header was clicked; `SortState` is the state to move to.
    pub(crate) sort: Rc<SortHandler>,
    /// A divider drag began; the `f32` is the pointer's x in window space.
    pub(crate) resize_start: Rc<ResizeHandler>,
    /// A divider is being dragged; the `f32` is the pointer's current x.
    pub(crate) resize_move: Rc<ResizeHandler>,
    /// The divider drag ended.
    pub(crate) resize_end: Rc<ResizeEndHandler>,
}

impl TableHandlers {
    pub(crate) fn new(
        sort: impl Fn(usize, SortState, &mut Window, &mut App) + 'static,
        resize_start: impl Fn(usize, f32, &mut Window, &mut App) + 'static,
        resize_move: impl Fn(usize, f32, &mut Window, &mut App) + 'static,
        resize_end: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            sort: Rc::new(sort),
            resize_start: Rc::new(resize_start),
            resize_move: Rc::new(resize_move),
            resize_end: Rc::new(resize_end),
        }
    }
}

/// A data table: a rounded, hairline-framed board with a fixed header over a
/// body. Search, columns, and pagination sit outside this frame.
///
/// The whole table scrolls horizontally once a column has been dragged past
/// the width it was given. The body only scrolls vertically when the frame is
/// shorter than its rows — otherwise the page is the scroller, so a wheel
/// over the table still moves the page.
pub(crate) fn data_table(
    id: &'static str,
    columns: &[Column],
    rows: Vec<AnyElement>,
    height: Pixels,
    empty: AnyElement,
    theme: Theme,
    handlers: TableHandlers,
) -> AnyElement {
    let total_w: f32 = columns.iter().map(|column| column.width).sum();
    let content_h = px(HEADER_H + ROW_H * rows.len().max(1) as f32);
    let scroll_y = !rows.is_empty() && height < content_h;
    let frame_h = if rows.is_empty() || scroll_y {
        height
    } else {
        content_h
    };

    // The header is a quiet tinted band — a well inside the card — so the
    // labels read as the table's frame rather than as a first row.
    let mut header = div()
        .flex_none()
        .h(px(HEADER_H))
        .min_w(px(total_w))
        .flex()
        .items_center()
        .bg(theme.page_fill(theme.surface_secondary))
        .border_b_1()
        .border_color(theme.hairline());
    for (ix, column) in columns.iter().enumerate() {
        header = header.child(header_cell(id, ix, column, theme, handlers.clone()));
    }

    let body = if rows.is_empty() {
        div()
            .flex_1()
            .min_h_0()
            .min_w(px(total_w))
            .flex()
            .items_center()
            .justify_center()
            .child(empty)
            .into_any_element()
    } else if scroll_y {
        div()
            .id(ElementId::Name(SharedString::from(format!("{id}-body"))))
            .flex_1()
            .min_h_0()
            .min_w(px(total_w))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    } else {
        div()
            .id(ElementId::Name(SharedString::from(format!("{id}-body"))))
            .flex_none()
            .min_w(px(total_w))
            .flex()
            .flex_col()
            .children(rows)
            .into_any_element()
    };

    div()
        .w_full()
        .rounded(panel::RADIUS.px(&theme))
        .border_1()
        .border_color(theme.hairline())
        .overflow_hidden()
        .child(
            div()
                .id(ElementId::Name(SharedString::from(id)))
                .w_full()
                .h(frame_h)
                .overflow_x_scroll()
                .child(
                    div()
                        .h_full()
                        .min_w(px(total_w))
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(body),
                ),
        )
        .into_any_element()
}

/// One header cell: label, sort caret, and (for a resizable column) the divider.
///
/// The caret lives in the cell's right padding rather than in the flow, so a
/// numeric column's label still right-aligns with the numbers beneath it, and
/// the label can use the full content width before it truncates.
fn header_cell(
    table: &str,
    ix: usize,
    column: &Column,
    theme: Theme,
    handlers: TableHandlers,
) -> AnyElement {
    let sort_next = column.sort.next();
    let sort = handlers.sort.clone();
    let resize_start = handlers.resize_start.clone();
    let resize_move = handlers.resize_move.clone();
    let resize_end = handlers.resize_end.clone();
    // Sorted columns keep the same ink as the rest of the header; the caret
    // is what marks the active key.
    let mut content = div()
        .h_full()
        .when(column.fill, |cell| cell.flex_1().min_w(px(column.width)))
        .when(!column.fill, |cell| cell.w(px(column.width)).flex_none())
        .relative()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .px(px(CELL_PADDING))
        .when(column.numeric, |cell| cell.justify_end())
        .when(column.sortable, |cell| {
            cell.cursor_pointer().hover_state(&theme).on_mouse_down(
                MouseButton::Left,
                move |_, window, cx| {
                    sort(ix, sort_next, window, cx);
                },
            )
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(TextSize::Small.px(&theme))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted)
                .child(column.label.clone()),
        );

    if column.sortable {
        content = content.child(sort_caret(column.sort, theme));
    }

    if column.resizable {
        content = content.child(
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "{table}-col-handle-{}",
                    column.id
                ))))
                .occlude()
                .absolute()
                .top_0()
                .right(px(-(HANDLE_W / 2.)))
                .h_full()
                .w(px(HANDLE_W))
                .flex()
                .justify_center()
                .cursor(CursorStyle::ResizeLeftRight)
                .child(
                    div()
                        .h_full()
                        .w(px(1.))
                        .bg(theme.hairline().opacity(0.))
                        .hover_divider(&theme),
                )
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    // A divider drag is not a sort click.
                    cx.stop_propagation();
                    resize_start(ix, f32::from(event.position.x), window, cx);
                })
                .on_drag(ResizeDrag(ix), |_, _, _, cx| cx.new(|_| DragGhost))
                .on_drag_move(move |event: &DragMoveEvent<ResizeDrag>, window, cx| {
                    let ix = match event.drag(cx) {
                        ResizeDrag(ix) => *ix,
                    };
                    resize_move(ix, f32::from(event.event.position.x), window, cx);
                })
                .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                    resize_end(window, cx);
                }),
        );
    }

    content.into_any_element()
}

/// The sort caret: both directions on the active column (↑↓), nothing on the
/// others — a grid that draws carets everywhere reads as noise.
fn sort_caret(sort: SortState, theme: Theme) -> AnyElement {
    let visible = sort != SortState::Default;
    let color = if visible {
        theme.text_secondary
    } else {
        theme.text_muted
    };
    div()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .when(!visible, |caret| caret.opacity(0.))
        .child(icon(
            "icons/chevron-up.svg",
            IconSize::Indicator.px(&theme),
            color,
        ))
        .child(icon(
            "icons/chevron-down.svg",
            IconSize::Indicator.px(&theme),
            color,
        ))
        .into_any_element()
}

/// A body cell's shell: fixed width, padded, numeric columns right-aligned.
/// The caller supplies the content, already clipped to the width.
pub(crate) fn cell_shell(column: &Column) -> gpui::Div {
    div()
        .h_full()
        .when(column.fill, |cell| cell.flex_1().min_w(px(column.width)))
        .when(!column.fill, |cell| cell.w(px(column.width)).flex_none())
        .flex()
        .items_center()
        .px(px(CELL_PADDING))
        .when(column.numeric, |cell| cell.justify_end())
}

/// A plain text cell: clipped to the column, tabular figures for numeric
/// columns, the column's tertiary/primary register otherwise.
pub(crate) fn text_cell(column: &Column, text: String, color: Hsla, theme: Theme) -> AnyElement {
    let text = clip_to(
        &text,
        column.width,
        CELL_PADDING * 2.,
        theme.ui_px(13.).into(),
        0.52,
    );
    if column.numeric {
        return cell_shell(column)
            .child(
                div()
                    .font(num_font())
                    .whitespace_nowrap()
                    .text_size(TextSize::Default.px(&theme))
                    .text_color(color)
                    .child(text),
            )
            .into_any_element();
    }
    cell_shell(column)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(TextSize::Default.px(&theme))
                .text_color(color)
                .child(text),
        )
        .into_any_element()
}

/// A name cell in two lines, the way a directory lists a person: the title
/// in primary ink over its context in muted ink, with an optional leading
/// glyph. Both lines are clipped to the column on their own budgets.
pub(crate) fn two_line_cell(
    column: &Column,
    glyph: Option<AnyElement>,
    title: String,
    sub: Option<String>,
    theme: Theme,
) -> AnyElement {
    let glyph_w = if glyph.is_some() { 28. } else { 0. };
    let title = clip_to(
        &title,
        column.width - glyph_w,
        CELL_PADDING * 2.,
        theme.ui_px(13.).into(),
        0.52,
    );
    let sub = sub.map(|sub| {
        clip_to(
            &sub,
            column.width - glyph_w,
            CELL_PADDING * 2.,
            theme.ui_px(11.).into(),
            0.52,
        )
    });
    cell_shell(column)
        .gap(DynamicSpacing::Base08.px(&theme))
        .children(glyph)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div().w_full().flex().child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(TextSize::Default.px(&theme))
                            .text_color(theme.text_primary)
                            .child(title),
                    ),
                )
                .children(sub.map(|sub| {
                    div().w_full().flex().child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(TextSize::Small.px(&theme))
                            .text_color(theme.text_muted)
                            .child(sub),
                    )
                })),
        )
        .into_any_element()
}

/// A status badge: a hairline frame, a small dot in the status role and the
/// label in readable ink. The dot reinforces a label that already reads, so
/// status is never carried by colour alone, and no tint is painted with an
/// ad-hoc opacity.
pub(crate) fn status_badge(label: String, status: Hsla, theme: Theme) -> AnyElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base06.px(&theme))
        .px(DynamicSpacing::Base08.px(&theme))
        .h(theme.ui_px(22.))
        .rounded(Radius::Small.px(&theme))
        .border_1()
        .border_color(theme.hairline())
        .child(div().flex_none().size(px(6.)).rounded_full().bg(status))
        .child(
            div()
                .whitespace_nowrap()
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_secondary)
                .child(label),
        )
        .into_any_element()
}

/// The empty state, centered in the table body.
pub(crate) fn empty_cell(text: &str, theme: Theme) -> AnyElement {
    div()
        .py(DynamicSpacing::Base24.px(&theme))
        .flex()
        .justify_center()
        .text_size(TextSize::Default.px(&theme))
        .text_color(theme.text_muted)
        .child(text.to_string())
        .into_any_element()
}

/// Clip a string to what its column can actually show, on a rough
/// average-glyph factor.
///
/// GPUI's own text ellipsis needs a definite width at shaping time; inside a
/// table cell the width arrives from the layout pass, so a cell that overflows
/// is cut mid-glyph instead of ending in "…". Budgeting the characters
/// ourselves keeps every clipped cell legible, and the element's own
/// `truncate()` remains as the backstop.
pub(crate) fn clip_to(text: &str, width: f32, chrome: f32, font_size: f32, factor: f32) -> String {
    let usable = (width - chrome).max(24.);
    let budget = (usable / (font_size * factor)).floor().max(3.) as usize;
    if text.chars().count() <= budget {
        return text.to_string();
    }
    let mut out: String = text.chars().take(budget.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeId;

    #[test]
    fn sort_cycles_through_three_states() {
        assert_eq!(SortState::Default.next(), SortState::Ascending);
        assert_eq!(SortState::Ascending.next(), SortState::Descending);
        assert_eq!(SortState::Descending.next(), SortState::Default);
    }

    #[test]
    fn clip_keeps_short_text_and_ellipsizes_long_text() {
        assert_eq!(clip_to("short", 200., 32., 13., 0.52), "short");
        let clipped = clip_to(&"x".repeat(200), 120., 32., 13., 0.52);
        assert!(clipped.ends_with('…'));
        assert!(clipped.chars().count() < 200);
        // A column narrower than its chrome still shows a few characters.
        assert!(clip_to("abcdefghij", 10., 32., 13., 0.52).chars().count() >= 3);
    }

    #[test]
    fn rows_divide_with_a_hairline_except_the_last() {
        let theme = Theme::for_id(ThemeId::ALL[0]);
        let columns = [
            Column::new("a", "A").width(100.),
            Column::new("b", "B").width(60.),
        ];
        assert_eq!(columns_width(&columns), 160.);
        let mut inner = table_row(&columns, false, &theme);
        let mut last = table_row(&columns, true, &theme);
        assert_eq!(inner.style().border_color, Some(theme.border_subtle));
        assert!(last.style().border_color.is_none());
    }

    #[gpui::test]
    fn vertical_wheel_over_horizontal_scroller_scrolls_page_without_drifting_sideways(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            point, px, AppContext, Context, Modifiers, Render, ScrollDelta, ScrollHandle,
            ScrollWheelEvent, Window,
        };

        struct ScrollProbe {
            outer: ScrollHandle,
            table: ScrollHandle,
        }
        impl Render for ScrollProbe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .id("outer-scroll")
                    .size(gpui::size(px(300.), px(200.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.outer)
                    .child(
                        div()
                            .w_full()
                            .h(px(600.))
                            .child(
                                div()
                                    .id("table-scroll")
                                    .w(px(300.))
                                    .h(px(150.))
                                    .overflow_x_scroll()
                                    .track_scroll(&self.table)
                                    .child(div().w(px(900.)).h(px(150.))),
                            ),
                    )
            }
        }

        let outer = ScrollHandle::new();
        let table = ScrollHandle::new();
        let ( outer_read, table_read ) = (outer.clone(), table.clone());
        let (_, cx) = cx.add_window_view(|_, _| ScrollProbe { outer, table });
        cx.update(|window, cx| window.draw(cx).clear());

        // Plain vertical mouse wheel or slightly diagonal vertical trackpad swipe:
        // page scrolls vertically, table stays locked at x == 0.
        cx.simulate_event(ScrollWheelEvent {
            position: point(px(100.), px(60.)),
            delta: ScrollDelta::Pixels(point(px(-2.), px(-40.))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear());
        assert_eq!(table_read.offset().x, px(0.), "vertical scroll must not slide table sideways");
        assert!(outer_read.offset().y < px(0.), "outer page scrolls vertically");

        let outer_y = outer_read.offset().y;
        // Predominantly horizontal swipe: table scrolls horizontally, page y stays put.
        cx.simulate_event(ScrollWheelEvent {
            position: point(px(100.), px(60.)),
            delta: ScrollDelta::Pixels(point(px(-50.), px(-3.))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(table_read.offset().x < px(0.), "horizontal swipe scrolls table");
        assert_eq!(outer_read.offset().y, outer_y, "horizontal swipe stops vertical page drift");
    }
}
