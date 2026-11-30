//! The **Usage** page: where the agent's work is measured.
//!
//! Layered deliberately, so the rendering path never touches a record:
//!
//! ```text
//! pi session store (~/.pi/agent/sessions/**.jsonl)
//!         ↓  collect::UsageScanner      — incremental, off-thread
//! collect::UsageIndex                   — normalized records + interned tables
//!         ↓  aggregate::UsageSnapshot   — one pass per (index, filter)
//! page::UsagePage                       — cached snapshot + filter/view state
//!         ↓  view / chart / filters     — GPUI, aggregates only
//!         ↓  table                      — rows dressed as native GPUI rows
//! ```
//!
//! Accounting rules (what counts as a request, how cache hit rate is defined,
//! why retries are unavailable) are documented once, in [`model`].
//!
//! The data tables and the timeline plot are drawn with GPUI's own elements —
//! `div`, `canvas` and the app's theme — so they read exactly like the rest of
//! the surface. The page is one continuous read: Summary, Usage over time,
//! Breakdown, Records, Daily activity.

pub mod aggregate;
pub mod chart;
pub mod collect;
pub mod filters;
pub mod format;
pub mod heatmap;
pub mod model;
pub mod page;
pub mod sparkline;
pub mod table;
pub mod view;

use std::rc::Rc;

use gpui::{prelude::*, App, Div, Stateful, Window};

type BucketHoverFn = Rc<dyn Fn(usize, bool, &mut Window, &mut App)>;

/// Track an individual painted bucket. Mouse moves can re-establish hover
/// after an invalidation even when GPUI still remembers the old hitbox as hot.
fn track_bucket(cell: Stateful<Div>, index: usize, track: BucketHoverFn) -> Stateful<Div> {
    let leave = track.clone();
    cell.on_mouse_move(move |event, window, cx| {
        if event.pressed_button.is_none() && !cx.has_active_drag() {
            track(index, true, window, cx);
        }
    })
    .on_hover(move |entered, window, cx| {
        if !*entered {
            leave(index, false, window, cx);
        }
    })
}

/// An exit only clears its own target. GPUI can dispatch a neighboring cell's
/// entry first when the pointer jumps directly between two targets.
fn next_hover<T: Copy + PartialEq>(current: Option<T>, target: T, entered: bool) -> Option<T> {
    if entered {
        Some(target)
    } else {
        current.filter(|current| *current != target)
    }
}

#[cfg(test)]
mod tests;
