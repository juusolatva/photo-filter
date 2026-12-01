//! Bounded undo/redo of whole edit states. The app settles a step once each
//! continuous gesture (slider drag, held key) ends, so one drag is one step.
use filter_core::{edit::EditState, lut::LutSlot};
use std::collections::{HashMap, VecDeque};

/// Retained undo plus redo steps, excluding the live edit.
pub const MAX_STEPS: usize = 100;
/// Estimated bytes of retained steps (see [`EditState::estimated_bytes`]).
/// Ordinary edits are a few KiB; large opaque preset nodes can evict history.
/// A LUT shared by several steps is counted once.
pub const MAX_BYTES: usize = 64 << 20;

struct Step {
    edit: EditState,
    /// Estimated bytes excluding the shared LUT, which [`Step::lut`] reports.
    bytes: usize,
}
impl Step {
    fn new(edit: EditState) -> Self {
        Self {
            bytes: edit.estimated_bytes() - edit.finishing.lut.estimated_bytes(),
            edit,
        }
    }
    /// The LUT's identity and estimated bytes. The step holds the `Arc`, so the
    /// address stays unique while the step is retained.
    fn lut(&self) -> Option<(usize, usize)> {
        match &self.edit.finishing.lut {
            LutSlot::None => None,
            LutSlot::Cube(lut) => Some((
                std::sync::Arc::as_ptr(lut) as usize,
                self.edit.finishing.lut.estimated_bytes(),
            )),
        }
    }
}

pub struct History {
    /// The live edit as of the last settled step.
    settled: Step,
    undo: VecDeque<Step>,
    /// Next redo at the back, furthest at the front.
    redo: VecDeque<Step>,
    bytes: usize,
    /// Retained steps per distinct LUT, so shared LUT bytes count once.
    luts: HashMap<usize, usize>,
}
impl History {
    pub fn new(edit: &EditState) -> Self {
        Self {
            settled: Step::new(edit.clone()),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            bytes: 0,
            luts: HashMap::new(),
        }
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// Record `current` as a new step unless it equals the settled edit.
    /// A new step discards redo. Returns whether a step was recorded.
    pub fn commit(&mut self, current: &EditState) -> bool {
        if *current == self.settled.edit {
            return false;
        }
        let previous = std::mem::replace(&mut self.settled, Step::new(current.clone()));
        self.retain(&previous);
        self.undo.push_back(previous);
        for step in std::mem::take(&mut self.redo) {
            self.release(&step);
        }
        self.trim();
        true
    }
    /// Replace the settled edit with `current` without recording a new step, so
    /// the latest step now leads to `current`. If that leaves the latest step a
    /// no-op (`current` equals the edit before it), the step is dropped.
    /// Returns whether the settled edit changed.
    pub fn amend(&mut self, current: &EditState) -> bool {
        if *current == self.settled.edit {
            return false;
        }
        self.settled = Step::new(current.clone());
        if let Some(step) = self.undo.pop_back_if(|step| step.edit == *current) {
            self.release(&step);
        }
        true
    }
    /// Settle any unrecorded change, then return the previous edit.
    pub fn undo(&mut self, current: &EditState) -> Option<EditState> {
        self.commit(current);
        let step = self.undo.pop_back()?;
        self.release(&step);
        Some(self.swap(step, |history, live| history.redo.push_back(live)))
    }
    /// Return the next undone edit. An unrecorded change discards redo first.
    pub fn redo(&mut self, current: &EditState) -> Option<EditState> {
        self.commit(current);
        let step = self.redo.pop_back()?;
        self.release(&step);
        Some(self.swap(step, |history, live| history.undo.push_back(live)))
    }
    /// Make `step` the settled edit, retaining the old one through `keep`.
    fn swap(&mut self, step: Step, keep: impl FnOnce(&mut Self, Step)) -> EditState {
        let edit = step.edit.clone();
        let live = std::mem::replace(&mut self.settled, step);
        self.retain(&live);
        keep(self, live);
        self.trim();
        edit
    }
    /// Drop the oldest undo steps, then the furthest redo steps, until within
    /// both limits. A step larger than the byte budget is not retained.
    fn trim(&mut self) {
        while self.undo.len() + self.redo.len() > MAX_STEPS || self.bytes > MAX_BYTES {
            let Some(step) = self.undo.pop_front().or_else(|| self.redo.pop_front()) else {
                break;
            };
            self.release(&step);
        }
    }
    /// Count a step entering the undo or redo stack.
    fn retain(&mut self, step: &Step) {
        self.bytes += step.bytes;
        if let Some((id, bytes)) = step.lut() {
            let count = self.luts.entry(id).or_insert(0);
            if *count == 0 {
                self.bytes += bytes;
            }
            *count += 1;
        }
    }
    /// Uncount a step leaving the undo or redo stack.
    fn release(&mut self, step: &Step) {
        self.bytes -= step.bytes;
        if let Some((id, bytes)) = step.lut() {
            let count = self.luts.get_mut(&id).expect("retained LUT is counted");
            *count -= 1;
            if *count == 0 {
                self.luts.remove(&id);
                self.bytes -= bytes;
            }
        }
    }
    #[cfg(test)]
    fn retained(&self) -> (usize, usize, usize) {
        (self.undo.len(), self.redo.len(), self.bytes)
    }
}

#[cfg(test)]
#[path = "../tests/unit/history_tests.rs"]
mod tests;
