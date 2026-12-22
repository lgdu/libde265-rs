// SPDX-License-Identifier: LGPL-3.0-or-later
//! Logical C DPB slots (v1.1.3 dpb.cc). Neither recycled planes nor the
//! lifetime of an external allocation determine IMAGE_BUFFER_FULL.
//! A queue entry holds its slot index until retrieval, even across an IDR
//! reusing the same POC. This table owns no image data.

const NORMAL: usize = 30;

#[derive(Default)]
struct Slot {
    reference: Option<i32>,
    output: bool,
    // In an overlapping step read_slice_NAL allocates the new picture
    // and ALL its missing references before decode_some retires old ones.
    busy_before_commit: bool,
}

impl Slot {
    fn free(&self) -> bool {
        self.reference.is_none() && !self.output
    }
}

#[derive(Default)]
pub(super) struct Slots {
    entries: Vec<Slot>,
    current: usize,
}

impl Slots {
    // new_image reuses the first vacant slot and can trim one unused
    // overflow slot at the tail. Only unavailable references have priority
    // to grow the table past NORMAL, within the size of one signalled RPS.
    fn allocate(&mut self, overlapping: bool) -> usize {
        let vacant = |slot: &Slot| slot.free() && !(overlapping && slot.busy_before_commit);
        if let Some(i) = self.entries.iter().position(vacant) {
            let n = self.entries.len();
            if n > NORMAL && i != n - 1 && vacant(&self.entries[n - 1]) {
                self.entries.pop();
            }
            i
        } else {
            self.entries.push(Slot::default());
            self.entries.len() - 1
        }
    }

    pub(super) fn begin(&mut self, overlapping: bool, keep: &[i32]) {
        self.current = self.allocate(overlapping);
        // Reserve the current image before allocating unavailable pictures.
        // Afterwards its reservation follows Decoder::pending, so dropping
        // an uncommitted picture cannot leave a live slot behind.
        self.entries[self.current].output = true;
        for &poc in keep {
            if !self.entries.iter().any(|s| s.reference == Some(poc)) {
                let i = self.allocate(overlapping);
                self.entries[i].reference = Some(poc);
            }
        }
        self.entries[self.current].output = false;
    }

    pub(super) fn retire(&mut self, keep: &[i32]) {
        for slot in &mut self.entries {
            slot.busy_before_commit = !slot.free();
            if slot.reference.is_some_and(|poc| !keep.contains(&poc)) {
                slot.reference = None;
            }
        }
    }

    pub(super) fn commit(&mut self, poc: i32, output: bool, keep: &[i32]) -> usize {
        self.retire(keep);
        // Even an _N picture remains marked until the next slice executes.
        self.entries[self.current] = Slot {
            reference: Some(poc),
            output,
            busy_before_commit: true,
        };
        self.current
    }

    pub(super) fn release(&mut self, index: usize) {
        if let Some(slot) = self.entries.get_mut(index) {
            slot.output = false;
        }
    }

    pub(super) fn full(&self, pending: bool) -> bool {
        self.entries.len() >= NORMAL
            && self
                .entries
                .iter()
                .enumerate()
                .all(|(i, slot)| (pending && i == self.current) || !slot.free())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_allocations_precede_reference_retirement() {
        let mut slots = Slots::default();
        for poc in 0..27 {
            slots.begin(false, &[]);
            slots.commit(poc, true, &[]);
        }
        slots.begin(false, &[]);
        let hidden = slots.commit(28, false, &[]);
        slots.begin(false, &[28]);
        slots.commit(29, true, &[]);
        // The next picture and an unavailable long-term reference both
        // need storage before picture 29 frees the hidden reference.
        slots.begin(true, &[42]);
        assert_eq!(slots.entries.len(), 31);
        assert!(slots.entries[hidden].free());
        assert!(!slots.full(true));
        slots.commit(30, true, &[42]);
        slots.begin(true, &[]);
        assert_eq!(slots.current, hidden);
        assert!(slots.full(true));
        slots.commit(31, true, &[]);
        assert!(!slots.full(false));
    }
}
