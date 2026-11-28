//! Pi reports queue text only. Keep local image payloads and row identities
//! alongside the active snapshot, and serialize queue writes so identical
//! text (including empty image-only messages) can be attributed by position.
use super::*;
use orbit_rpc::PendingQueue;
use std::collections::{HashMap, VecDeque};

const LANES: [QueueLane; 2] = [QueueLane::Steer, QueueLane::FollowUp];
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(super) struct QueueEntry {
    pub id: u64,
    pub text: String,
    pub images: Arc<Vec<Attachment>>,
    // A row observed without a corresponding local command may have images
    // that Pi's text-only RPC cannot return.
    known: bool,
}

#[derive(Clone, Default)]
pub(super) struct QueueRows {
    pub steering: Vec<QueueEntry>,
    pub follow_up: Vec<QueueEntry>,
}

impl QueueRows {
    pub fn lane(&self, lane: QueueLane) -> &[QueueEntry] {
        match lane {
            QueueLane::Steer => &self.steering,
            QueueLane::FollowUp => &self.follow_up,
        }
    }

    pub fn lane_mut(&mut self, lane: QueueLane) -> &mut Vec<QueueEntry> {
        match lane {
            QueueLane::Steer => &mut self.steering,
            QueueLane::FollowUp => &mut self.follow_up,
        }
    }

    fn matches(&self, wire: &PendingQueue) -> bool {
        LANES.into_iter().all(|lane| {
            self.lane(lane).iter().map(|row| &row.text).eq(wire.lane(lane))
        })
    }

    fn into_entries(self) -> impl Iterator<Item = QueueEntry> {
        self.steering.into_iter().chain(self.follow_up)
    }

    fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.steering.iter().chain(&self.follow_up).map(|row| row.id)
    }
}

pub(super) enum QueueClear {
    Replace { original: QueueRows, desired: QueueRows },
    Discard,
    Restore,
}

enum Operation {
    Add { lane: QueueLane, entry: QueueEntry, observed: bool },
    Clear { action: QueueClear, saw_empty: bool },
}

struct Flight {
    id: String,
    sent: Instant,
    operation: Operation,
}

#[derive(Default)]
pub(super) struct QueueState {
    pub active: QueueRows,
    next_id: u64,
    staged: VecDeque<(QueueLane, QueueEntry)>,
    flight: Option<Flight>,
    clear: Option<QueueClear>,
    stop_pending: bool,
    pub recovery: Vec<QueueEntry>,
    pub warning: bool,
    // If a response or snapshot is lost, no subsequent string snapshot can
    // prove the identity of a multimodal row. Keep editing barred for this run.
    uncertain: bool,
}

impl QueueState {
    pub fn len(&self) -> usize {
        self.active.follow_up.len() + self.active.steering.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn has_pending_work(&self) -> bool {
        !self.is_empty() || self.working() || !self.recovery.is_empty() || self.warning
    }

    pub fn working(&self) -> bool {
        self.flight.is_some() || !self.staged.is_empty() || self.clear.is_some()
    }

    pub fn can_submit(&self) -> bool {
        self.clear.is_none()
            && !self.stop_pending
            && !matches!(self.flight.as_ref().map(|flight| &flight.operation), Some(Operation::Clear { .. }))
    }

    pub fn can_rebuild(&self) -> bool {
        !self.working()
            && !self.stop_pending
            && !self.uncertain
            && self.active.steering.iter().chain(&self.active.follow_up).all(|row| row.known)
    }

    fn entry(&mut self, text: String, images: Vec<Attachment>, known: bool) -> QueueEntry {
        self.next_id += 1;
        QueueEntry { id: self.next_id, text, images: Arc::new(images), known }
    }

    pub fn stage(&mut self, lane: QueueLane, text: String, images: Vec<Attachment>) {
        let entry = self.entry(text, images, true);
        self.staged.push_back((lane, entry));
    }

    pub fn clear(&mut self, action: QueueClear) {
        self.clear = Some(action);
    }

    pub fn stop(&mut self) {
        self.recovery.extend(self.staged.drain(..).map(|(_, row)| row));
        self.stop_pending = true;
        if let Some(Flight { operation: Operation::Clear { action, .. }, .. }) = &mut self.flight {
            *action = QueueClear::Restore;
        } else {
            self.clear = Some(QueueClear::Restore);
        }
    }

    pub fn pump(&mut self, mut send: impl FnMut(CommandBody, &'static str) -> Option<String>) {
        if let Some(flight) = &self.flight {
            if flight.sent.elapsed() >= REPLY_TIMEOUT {
                self.warning = true;
                let stopping = self.stop_pending;
                self.interrupted();
                self.stop_pending = stopping;
                self.uncertain = true;
            }
        }
        if self.flight.is_none() {
            if let Some(action) = self.clear.take() {
                if !self.is_empty() || self.uncertain {
                    match send(CommandBody::ClearQueue, "clear_queue") {
                        Some(id) => self.flight = Some(Flight {
                            id,
                            sent: Instant::now(),
                            operation: Operation::Clear { action, saw_empty: false },
                        }),
                        None => self.warning = true,
                    }
                }
            } else if let Some((lane, entry)) = self.staged.pop_front() {
                let mode = match lane {
                    QueueLane::Steer => SendMode::Steer,
                    QueueLane::FollowUp => SendMode::FollowUp,
                };
                let (body, label) = mode.command(
                    true,
                    entry.text.clone(),
                    OrbitApp::prompt_images(&entry.images),
                );
                match send(body, label) {
                    Some(id) => self.flight = Some(Flight {
                        id,
                        sent: Instant::now(),
                        operation: Operation::Add { lane, entry, observed: false },
                    }),
                    None => {
                        self.recovery.push(entry);
                        self.recovery.extend(self.staged.drain(..).map(|(_, row)| row));
                        self.warning = true;
                    }
                }
            }
        }
        if self.stop_pending
            && !matches!(self.flight.as_ref().map(|f| &f.operation), Some(Operation::Add { .. }))
        {
            self.stop_pending = false;
            send(CommandBody::Abort, "abort");
        }
    }

    pub fn update(&mut self, value: &Value) {
        let Some(snapshot) = PendingQueue::try_from_value(value) else {
            self.warning = true;
            self.uncertain = true;
            return;
        };
        // clear_queue emits an empty active snapshot before its reply. Keep
        // the local payloads until the correlated removed-text reply arrives.
        if let Some(Flight { operation: Operation::Clear { saw_empty, .. }, .. }) = &mut self.flight {
            if snapshot.is_empty() {
                *saw_empty = true;
                return;
            }
            if *saw_empty {
                self.warning = true;
                self.uncertain = true;
            }
        }
        for lane in LANES {
            let wire = snapshot.lane(lane);
            let rows = self.active.lane_mut(lane);
            if rows.iter().map(|row| &row.text).eq(wire) {
                continue;
            }
            if let Some(kept) = retained(rows, wire) {
                *rows = kept;
                continue;
            }
            if let Some((last, prefix)) = wire.split_last() {
                if rows.iter().map(|row| &row.text).eq(prefix) {
                    if let Some(Flight { operation: Operation::Add { lane: sent_lane, entry, observed }, .. }) = &mut self.flight {
                        if !*observed && *sent_lane == lane && entry.text == *last {
                            *observed = true;
                            rows.push(entry.clone());
                            continue;
                        }
                    }
                    let entry = self.entry(last.clone(), Vec::new(), false);
                    self.active.lane_mut(lane).push(entry);
                    continue;
                }
            }
            // Pi's normal updates only append or remove queued entries. Do
            // not guess which duplicate now owns an image after a shape change.
            self.warning = true;
            self.uncertain = true;
            let previous = std::mem::take(self.active.lane_mut(lane));
            self.recovery.extend(previous.into_iter().filter(|row| row.known));
            let unknown = wire.iter().map(|text| self.entry(text.clone(), Vec::new(), false)).collect();
            *self.active.lane_mut(lane) = unknown;
        }
    }

    pub fn reply(&mut self, command: &str, id: &str, success: bool, data: Option<&Value>) {
        let Some(flight) = self.flight.as_ref().filter(|flight| flight.id == id) else {
            return;
        };
        let expected = match &flight.operation {
            Operation::Add { lane: QueueLane::Steer, .. } => "steer",
            Operation::Add { lane: QueueLane::FollowUp, .. } => "follow_up",
            Operation::Clear { .. } => "clear_queue",
        };
        if command != expected {
            return;
        }
        let Some(Flight { operation, .. }) = self.flight.take() else { return };
        match operation {
            Operation::Add { entry, observed, .. } => {
                if !success || !observed {
                    self.warning = true;
                    self.uncertain |= success || observed;
                    if !observed {
                        self.recovery.push(entry);
                    }
                    self.recovery.extend(self.staged.drain(..).map(|(_, row)| row));
                }
            }
            Operation::Clear { action, saw_empty } => {
                if !success {
                    self.warning = true;
                    if saw_empty {
                        // The run may have delivered the rows while the clear
                        // was pending. Preserve their drafts for manual review.
                        self.uncertain = true;
                        self.recovery.extend(std::mem::take(&mut self.active).into_entries());
                    }
                    return;
                }
                let removed = data.and_then(PendingQueue::try_from_value);
                let active = std::mem::take(&mut self.active);
                let exact = !self.uncertain && removed.as_ref().is_some_and(|wire| active.matches(wire));
                match action {
                    QueueClear::Replace { original, desired } if exact && original.ids().eq(active.ids()) => {
                        self.staged.extend(desired.steering.into_iter().map(|row| (QueueLane::Steer, row)));
                        self.staged.extend(desired.follow_up.into_iter().map(|row| (QueueLane::FollowUp, row)));
                    }
                    QueueClear::Discard if exact => {}
                    action => {
                        let unknown = active.steering.iter().chain(&active.follow_up).any(|row| !row.known);
                        self.warning |= !exact || unknown || matches!(action, QueueClear::Replace { .. });
                        self.recovery.extend(active.into_entries());
                        let edit = match action {
                            QueueClear::Replace { original, desired } => original
                                .into_entries()
                                .zip(desired.into_entries())
                                // A text edit keeps the same row in the same position.
                                .find(|(old, new)| old.id == new.id && old.text != new.text),
                            _ => None,
                        };
                        let edit = edit.map(|(old, revised)| {
                            let index = self
                                .recovery
                                .iter()
                                .position(|row| row.id == old.id)
                                .unwrap_or_else(|| {
                                    // Pi may already have delivered the original.
                                    self.recovery.push(old);
                                    self.recovery.len() - 1
                                });
                            (index, revised)
                        });
                        if let Some(removed) = removed.filter(|_| !exact) {
                            // Recover additional text pi reports, without
                            // assigning any image to an unproven row.
                            let mut counts = HashMap::new();
                            for row in &self.recovery {
                                *counts.entry(row.text.clone()).or_insert(0usize) += 1;
                            }
                            for text in removed.steering.into_iter().chain(removed.follow_up) {
                                let count = counts.entry(text.clone()).or_default();
                                if *count == 0 {
                                    let entry = self.entry(text, Vec::new(), false);
                                    self.recovery.push(entry);
                                } else {
                                    *count -= 1;
                                }
                            }
                        }
                        if let Some((index, revised)) = edit {
                            // Reconcile Pi's reply against the original text first,
                            // then recover only the revision and its attachments.
                            self.recovery[index] = revised;
                        }
                    }
                }
                self.uncertain = false;
            }
        }
    }

    pub fn settled(&mut self) {
        // Replies can trail the final run event. Wait for a clear reply to
        // identify what was removed before restoring it.
        if !matches!(self.flight.as_ref().map(|f| &f.operation), Some(Operation::Clear { .. })) {
            self.warning |= !self.is_empty() || !self.staged.is_empty();
            self.recovery.extend(std::mem::take(&mut self.active).into_entries());
            self.recovery.extend(self.staged.drain(..).map(|(_, row)| row));
        }
    }

    pub fn take_recovery(&mut self) -> ComposerDraft {
        let recovered = std::mem::take(&mut self.recovery);
        ComposerDraft {
            text: recovered.iter().map(|row| row.text.as_str())
                .filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n\n"),
            attachments: recovered.iter().flat_map(|row| row.images.iter().cloned()).collect(),
            ..ComposerDraft::default()
        }
    }

    pub fn interrupted(&mut self) {
        self.recovery.extend(std::mem::take(&mut self.active).into_entries());
        if let Some(Flight { operation: Operation::Add { entry, observed: false, .. }, .. }) = self.flight.take() {
            self.recovery.push(entry);
        }
        self.recovery.extend(self.staged.drain(..).map(|(_, row)| row));
        self.clear = None;
        self.stop_pending = false;
        self.uncertain = false;
    }

    #[cfg(test)]
    pub fn texts(&self, lane: QueueLane) -> Vec<&str> {
        self.active.lane(lane).iter().map(|row| row.text.as_str()).collect()
    }

    #[cfg(test)]
    pub fn seed(wire: PendingQueue) -> Self {
        let mut state = Self::default();
        for (lane, texts) in [(QueueLane::Steer, wire.steering), (QueueLane::FollowUp, wire.follow_up)] {
            for text in texts {
                let row = state.entry(text, Vec::new(), true);
                state.active.lane_mut(lane).push(row);
            }
        }
        state
    }
}

/// Pi removes the first occurrence of each delivered text. Count removals
/// before matching the retained order so duplicates keep the correct image.
fn retained(rows: &[QueueEntry], wire: &[String]) -> Option<Vec<QueueEntry>> {
    if wire.len() >= rows.len() {
        return None;
    }
    let mut counts = HashMap::<&str, usize>::new();
    for row in rows {
        *counts.entry(&row.text).or_default() += 1;
    }
    for text in wire {
        let count = counts.get_mut(text.as_str())?;
        *count = count.checked_sub(1)?;
    }
    let kept: Vec<_> = rows.iter().filter(|row| {
        let count = counts.entry(&row.text).or_default();
        if *count > 0 {
            *count -= 1;
            false
        } else {
            true
        }
    }).cloned().collect();
    kept.iter().map(|row| &row.text).eq(wire).then_some(kept)
}
