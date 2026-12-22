// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of motion.cc spatial/temporal merge and AMVP candidates.
use super::{
    video::{RecoveryWarning, Reference},
    Block, Picture, Reader,
};

pub(super) type Vector = [i16; 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Prediction {
    // Slot zero encodes None. Byte storage avoids a padding byte per
    // list in the full 4x4 grid without borrowing unaligned i16s.
    slot: std::num::NonZeroU8,
    components: [[u8; 2]; 2],
}

impl Prediction {
    pub fn new(index: usize, mv: Vector) -> Self {
        debug_assert!(index < 16);
        Self {
            slot: std::num::NonZeroU8::new(index as u8 + 1).expect("bounded reference index"),
            components: mv.map(i16::to_ne_bytes),
        }
    }

    #[inline]
    pub fn mv(self) -> Vector {
        self.components.map(i16::from_ne_bytes)
    }

    pub fn index(self) -> usize {
        usize::from(self.slot.get() - 1)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Motion(pub [Option<Prediction>; 2]);

impl Motion {
    pub fn inter(self) -> bool {
        self.0 != [None, None]
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Partition {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

fn restrict_bipred(mut motion: Motion, part: Partition) -> Motion {
    if part.w + part.h == 12 && motion.0[0].is_some() {
        motion.0[1] = None;
    }
    motion
}

impl From<Block> for Partition {
    fn from(b: Block) -> Self {
        Self {
            x: b.x,
            y: b.y,
            w: b.side(),
            h: b.side(),
        }
    }
}

impl Partition {
    // A1, B1, B0, A0, B2. Wrapping coordinates fall outside the picture.
    fn neighbours(self) -> [(usize, usize); 5] {
        let Self { x, y, w, h } = self;
        let left = x.wrapping_sub(1);
        let top = y.wrapping_sub(1);
        [
            (left, y + h - 1),
            (x + w - 1, top),
            (x + w, top),
            (left, y + h),
            (left, top),
        ]
    }
}

impl Picture {
    #[inline]
    fn motion_at(&self, (x, y): (usize, usize)) -> Option<Motion> {
        if !self.planes[0].tile.contains(x, y) {
            return None;
        }
        let i = y / 4 * self.map.stride + x / 4;
        self.map.cells[i]
            .has(super::Cell::INTER)
            .then(|| self.map.motions[i])
    }
}
impl super::PictureMap {
    #[inline]
    pub(super) fn motion_differs(&self, a: Motion, ai: u32, b: Motion, bi: u32) -> bool {
        if ai == bi && a == b {
            return false;
        }
        let (left, right) = (self.refs.at(ai), self.refs.at(bi));
        let matches = |l: usize, k: usize| match (a.0[l], b.0[k]) {
            (Some(p), Some(q)) => {
                left[l][p.index()].poc == right[k][q.index()].poc
                    && p.mv()[0].abs_diff(q.mv()[0]) < 4
                    && p.mv()[1].abs_diff(q.mv()[1]) < 4
            }
            (None, None) => true,
            _ => false,
        };
        !((matches(0, 0) && matches(1, 1)) || (matches(0, 1) && matches(1, 0)))
    }
}

fn scale(mv: Vector, from: i32, to: i32) -> Vector {
    if from == to || from == 0 {
        return mv;
    }
    // The clipped POC difference is a signed byte. Precompute HEVC's
    // rounded reciprocals once, leaving zero to the identity case above.
    const RECIPROCAL: [i16; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let td = i as i32 - 128;
            if td != 0 {
                table[i] = ((16384 + (td.abs() >> 1)) / td) as i16;
            }
            i += 1;
        }
        table
    };
    let td = (from.clamp(-128, 127) + 128) as usize;
    let tb = to.clamp(-128, 127);
    let tx = i32::from(RECIPROCAL[td]);
    let factor = ((tb * tx + 32) >> 6).clamp(-4096, 4095);
    let component = |v| {
        let n = factor * i32::from(v);
        // Arithmetic right shift rounds down. For negative products,
        // adding one more preserves the specified ties toward zero.
        ((n + 127 + i32::from(n < 0)) >> 8).clamp(-32768, 32767) as i16
    };
    [component(mv[0]), component(mv[1])]
}

impl Reader<'_> {
    fn temporal(&mut self, p: Partition, l: usize, index: usize) -> Option<Vector> {
        let (list, entry) = self.collocated?;
        let col = entry.motion_picture()?;
        let target = self.picture.map.refs.active[l][index];
        let sps = &self.slice.pps.sps;
        let (x0, y0) = (self.origin.0 + p.x, self.origin.1 + p.y);
        let br = (x0 + p.w, y0 + p.h);
        let center = (x0 + p.w / 2, y0 + p.h / 2);
        // Test C0 against the current picture before reducing either
        // candidate to a 16x16 cell in the collocated picture.
        for (x, y) in [br, center] {
            if (x, y) == br
                && ((y >> sps.log2_ctb) != (y0 >> sps.log2_ctb)
                    || x >= sps.coded_width as usize
                    || y >= sps.coded_height as usize)
            {
                continue;
            }
            let (m, lists) = match col.collocated(x, y) {
                Ok(Some(data)) => data,
                Ok(None) => continue,
                Err(warning) => {
                    self.picture.reference_warning(warning);
                    continue;
                }
            };
            let prefer = if self
                .picture
                .map
                .refs
                .active
                .iter()
                .flatten()
                .all(|r| r.poc <= self.picture.poc)
            {
                l
            } else {
                1 - list
            };
            let k = if m.0[prefer].is_some() {
                prefer
            } else {
                1 - prefer
            };
            let pred = m.0[k]?;
            let from = lists[k][pred.index()];
            if from.long != target.long {
                continue;
            }
            return Some(if target.long {
                pred.mv()
            } else {
                scale(
                    pred.mv(),
                    col.poc.saturating_sub(from.poc),
                    self.picture.poc.saturating_sub(target.poc),
                )
            });
        }
        None
    }

    fn collocated_size_mismatch(&self) -> bool {
        matches!(
            self.collocated,
            Some((
                _,
                Reference::Mismatch(_, RecoveryWarning::ReferenceSizeMismatch)
            ))
        )
    }

    #[inline]
    pub(super) fn predictor(
        &mut self,
        p: Partition,
        l: usize,
        index: usize,
        choice: usize,
    ) -> Vector {
        // AMVP probes A0 before A1 and the signalled list first. An
        // identical slot is necessarily a direct match. A size mismatch
        // must still probe unused candidates for warning 1026.
        if choice == 0 && !self.collocated_size_mismatch() {
            let [a1, _, _, a0, _] = p.neighbours();
            let first = self
                .picture
                .motion_at(a0)
                .or_else(|| self.picture.motion_at(a1));
            if let Some(pred) = first.and_then(|m| m.0[l]) {
                if pred.index() == index {
                    return pred.mv();
                }
            }
        }
        self.predictor_candidates(p, l, index, choice)
    }

    #[inline(never)]
    fn predictor_candidates(
        &mut self,
        p: Partition,
        l: usize,
        index: usize,
        choice: usize,
    ) -> Vector {
        let pic = &self.picture;
        let target = pic.map.refs.active[l][index];
        let [a1, b1, b0, a0, b2] = p.neighbours();
        let left = [pic.motion_at(a0), pic.motion_at(a1)];
        let above = [pic.motion_at(b0), pic.motion_at(b1), pic.motion_at(b2)];
        let find = |set: &[Option<Motion>], scaled: bool| {
            for m in set.iter().flatten() {
                for k in [l, 1 - l] {
                    let Some(pred) = m.0[k] else {
                        continue;
                    };
                    let r = pic.map.refs.active[k][pred.index()];
                    if !scaled && r.poc == target.poc {
                        return Some(pred.mv());
                    }
                    if scaled && r.long == target.long {
                        return Some(if target.long {
                            pred.mv()
                        } else {
                            scale(
                                pred.mv(),
                                pic.poc.saturating_sub(r.poc),
                                pic.poc.saturating_sub(target.poc),
                            )
                        });
                    }
                }
            }
            None
        };
        let mut a = find(&left, false).or_else(|| find(&left, true));
        let mut b = find(&above, false);
        if left[0].is_none() && left[1].is_none() {
            a = b;
            b = find(&above, true);
        }
        if a == b {
            b = None;
        }
        if let (Some(first), Some(second)) = (a, b) {
            return [first, second][choice];
        }
        let spatial = a.or(b);
        if choice == usize::from(spatial.is_some()) {
            return self.temporal(p, l, index).unwrap_or_default();
        }
        // v1.1.3 also derives the unused temporal candidate. Only a size
        // mismatch can make that lookup observable through warning 1026.
        if self.collocated_size_mismatch() {
            self.temporal(p, l, index);
        }
        spatial.unwrap_or_default()
    }

    #[inline]
    pub(super) fn merge(
        &mut self,
        cu: Block,
        part: Partition,
        number: usize,
        idx: usize,
    ) -> Motion {
        // A first partition at the minimum merge level has no CU
        // exclusions. Its left and top neighbours are in different 4x4
        // regions, and the first available motion cannot be a duplicate.
        if idx == 0
            && number == 0
            && self.slice.pps.log2_parallel_merge == 2
            && (part.x | part.y) & 3 == 0
        {
            let [a1, b1, ..] = part.neighbours();
            if let Some(m) = self
                .picture
                .motion_at(a1)
                .or_else(|| self.picture.motion_at(b1))
            {
                return restrict_bipred(m, part);
            }
        }
        self.merge_candidates(cu, part, number, idx)
    }

    #[inline(never)]
    fn merge_candidates(
        &mut self,
        cu: Block,
        part: Partition,
        number: usize,
        idx: usize,
    ) -> Motion {
        let level = self.slice.pps.log2_parallel_merge;
        let single = level > 2 && cu.side() == 8;
        let p = if single { cu.into() } else { part };
        let mut candidates = [Motion::default(); 5];
        let mut n = 0;
        let mut spatial = [None; 5];
        for (i, (x, y)) in p.neighbours().into_iter().enumerate() {
            if n == 4 {
                break;
            }
            if (x >> level, y >> level) == (p.x >> level, p.y >> level) {
                continue;
            }
            if !single
                && number == 1
                && ((i == 0 && p.h == cu.side()) || (i == 1 && p.w == cu.side()))
            {
                continue;
            }
            let Some(m) = self.picture.motion_at((x, y)) else {
                continue;
            };
            spatial[i] = Some(m);
            let duplicate = match i {
                1 | 3 => spatial[0] == Some(m),
                2 => spatial[1] == Some(m),
                4 => spatial[0] == Some(m) || spatial[1] == Some(m),
                _ => false,
            };
            if !duplicate {
                // Later candidates can only append to this ordered list.
                if n == idx {
                    return restrict_bipred(m, part);
                }
                candidates[n] = m;
                n += 1;
            }
        }
        let bi = !self.references[1].is_empty();
        if n <= idx {
            let mut t = Motion::default();
            for (l, item) in t.0.iter_mut().enumerate().take(usize::from(bi) + 1) {
                *item = self.temporal(p, l, 0).map(|mv| Prediction::new(0, mv));
            }
            if t.inter() {
                candidates[n] = t;
                n += 1;
            }
        }
        if bi && n <= idx {
            let orig = n;
            for (i, j) in [
                (0, 1),
                (1, 0),
                (0, 2),
                (2, 0),
                (1, 2),
                (2, 1),
                (0, 3),
                (3, 0),
                (1, 3),
                (3, 1),
                (2, 3),
                (3, 2),
            ] {
                if i >= orig || j >= orig || n > idx {
                    break;
                }
                if let (Some(a), Some(b)) = (candidates[i].0[0], candidates[j].0[1]) {
                    if self.picture.map.refs.active[0][a.index()].poc
                        != self.picture.map.refs.active[1][b.index()].poc
                        || a.mv() != b.mv()
                    {
                        candidates[n] = Motion([Some(a), Some(b)]);
                        n += 1;
                    }
                }
            }
        }
        if n <= idx {
            let count = if bi {
                self.references[0].len().min(self.references[1].len())
            } else {
                self.references[0].len()
            };
            let index = if idx - n < count { idx - n } else { 0 };
            let zero = Prediction::new(index, [0, 0]);
            candidates[idx] = Motion([Some(zero), bi.then_some(zero)]);
        }
        restrict_bipred(candidates[idx], part)
    }
}

#[test]
fn distance_scaling_handles_negative_vectors_and_saturation() {
    assert_eq!(scale([64, -12], 4, 2), [32, -6]);
    assert_eq!(scale([12, -8], -4, 2), [-6, 4]);
    assert_eq!(scale([32767, -32768], 1, 127), [32767, -32768]);
    assert_eq!(scale([10, 5], 0, 1), [10, 5]);
}

#[test]
fn compact_slots_preserve_every_parsed_reference_index() {
    assert_eq!(size_of::<Motion>(), 10);
    for index in 0..16 {
        let p = Prediction::new(index, [i16::MIN, i16::MAX]);
        let motion = Motion([None, Some(p)]);
        assert!(motion.inter());
        assert_eq!(motion.0[1].unwrap().mv(), [i16::MIN, i16::MAX]);
        assert_eq!(motion.0[1].unwrap().index(), index);
    }
}

#[test]
fn distance_scaling_matches_signed_division_and_rounding() {
    let reference = |mv: Vector, from: i32, to: i32| {
        if from == to || from == 0 {
            return mv;
        }
        let td = from.clamp(-128, 127);
        let tx = (16384 + (td.abs() >> 1)) / td;
        let factor = ((to.clamp(-128, 127) * tx + 32) >> 6).clamp(-4096, 4095);
        mv.map(|v| {
            let n = factor * i32::from(v);
            (n.signum() * ((n.abs() + 127) >> 8)).clamp(-32768, 32767) as i16
        })
    };
    // Cover every clipped POC pair, the unclipped identity check, half
    // ties of either sign, and saturation at the limits of both domains.
    let distances = || (-129..=128).chain([i32::MIN, i32::MAX]);
    for from in distances() {
        for to in distances() {
            for mv in [[1, -1], [127, -128], [i16::MIN, i16::MAX], [521, -673]] {
                assert_eq!(
                    scale(mv, from, to),
                    reference(mv, from, to),
                    "{mv:?} {from} {to}"
                );
            }
        }
    }
}

#[test]
fn deblock_motion_matches_poc_pairs_across_tables_and_lists() {
    use super::video::RefId;
    use crate::{params::Chroma, PixelFormat};
    let fmt = PixelFormat {
        chroma: Chroma::Yuv420,
        luma_depth: 8,
        chroma_depth: 8,
    };
    let mut map = Picture::new(8, 8, 1, fmt).unwrap().map;
    let refs = |pocs: [i32; 3]| pocs.map(|poc| RefId { poc, long: false }).to_vec();
    // Shared and duplicated POCs, with the same slots reassigned on a
    // slice boundary. Both pairings must still be considered.
    map.refs.select(true, [refs([3, 7, 3]), refs([7, 3, 8])]);
    map.refs.select(false, [refs([7, 3, 8]), refs([3, 7, 3])]);
    let resolve = |m: Motion, table| {
        let lists = map.refs.at(table);
        std::array::from_fn::<_, 2, _>(|l| m.0[l].map(|p| (lists[l][p.index()].poc, p.mv())))
    };
    let mut choices = vec![None];
    for slot in 0..3 {
        for v in [
            [0, 0],
            [3, -3],
            [4, 0],
            [0, -4],
            [i16::MIN, 0],
            [i16::MAX, 0],
        ] {
            choices.push(Some(Prediction::new(slot, v)));
        }
    }
    let mut motions = Vec::new();
    for &a in &choices {
        for &b in &choices {
            motions.push(Motion([a, b]));
        }
    }
    for &a in &motions {
        let left = resolve(a, 0);
        for &b in &motions {
            for table in [0, 1] {
                let right = resolve(b, table);
                let equal = |i: usize, j: usize| match (left[i], right[j]) {
                    (None, None) => true,
                    (Some((p, x)), Some((q, y))) => {
                        p == q && (0..2).all(|k| (i32::from(x[k]) - i32::from(y[k])).abs() < 4)
                    }
                    _ => false,
                };
                let same = (0..2).any(|k| equal(0, k) && equal(1, 1 - k));
                assert_eq!(
                    map.motion_differs(a, 0, b, table),
                    !same,
                    "{a:?} {b:?} {table}"
                );
            }
        }
    }
}

#[test]
fn first_motion_candidates_match_full_search_with_missing_neighbours() {
    use super::{compensation::Scratch, video::RefId, Cell};
    use crate::{
        nal::{InputTag, NalUnit},
        params::{Metadata, ParameterSets, SlicePrefix, SliceType},
    };
    fn input() -> (NalUnit, SlicePrefix) {
        use crate::nal::NalParser;
        let mut parser = NalParser::default();
        parser
            .push_data(
                include_bytes!("../../tests/data/main10.h265"),
                InputTag::default(),
            )
            .unwrap();
        parser.flush().unwrap();
        let mut sets = ParameterSets::default();
        loop {
            let unit = parser.pop().unwrap();
            if let Metadata::Slice(s) = sets.inspect(&unit).unwrap() {
                if s.fields.kind == SliceType::P {
                    return (unit, s);
                }
            }
        }
    }

    let (unit, mut slice) = input();
    let refs = [vec![Reference::Missing; 2], vec![Reference::Missing; 2]];
    let id = |poc| RefId { poc, long: false };
    let bi = |n: i16| {
        Motion([
            Some(Prediction::new(0, [n, -n])),
            Some(Prediction::new(0, [-n, n])),
        ])
    };
    for level in [2, 3, 4] {
        std::sync::Arc::get_mut(&mut slice.pps)
            .unwrap()
            .log2_parallel_merge = level;
        let mut pic =
            Picture::new(32, 32, 1, crate::PixelFormat::from_sps(&slice.pps.sps)).unwrap();
        pic.map.prepare_motion(&slice).unwrap();
        pic.map.refs.active = [vec![id(-1), id(-2)], vec![id(1), id(2)]];
        let mut r = Reader::new(
            &slice,
            slice.substream(&unit, 0).unwrap(),
            pic,
            &refs,
            (0, 0),
            Scratch::new().unwrap(),
        )
        .unwrap();
        let cu = Block {
            x: 8,
            y: 8,
            log2: 3,
        };
        let full = Partition::from(cu);
        for (number, x, y, w, h) in [
            (0, 8, 8, 8, 8),
            (0, 8, 8, 4, 8),
            (1, 12, 8, 4, 8),
            (0, 8, 8, 8, 4),
            (1, 8, 12, 8, 4),
        ] {
            let part = Partition { x, y, w, h };
            let p = if level > 2 { full } else { part };
            for mask in 0..128 {
                // The extra bit hides the left edge of the current tile.
                r.picture.planes[0].tile.left = if mask & 32 != 0 { 8 } else { 0 };
                let map = &mut r.picture.map;
                for cell in &mut map.cells {
                    cell.flags = 0;
                }
                for (i, (x, y)) in p.neighbours().into_iter().enumerate() {
                    let j = y / 4 * map.stride + x / 4;
                    map.motions[j] = bi(i as i16 + 1);
                    if mask & 64 != 0 {
                        map.motions[j].0[i % 2] = None;
                    }
                    if mask & (1 << i) != 0 {
                        map.cells[j].flags |= Cell::INTER;
                    }
                }
                for l in 0..2 {
                    for choice in 0..2 {
                        for idx in 0..2 {
                            assert_eq!(
                                r.predictor(part, l, idx, choice),
                                r.predictor_candidates(part, l, idx, choice)
                            );
                        }
                    }
                }
                for idx in 0..5 {
                    assert_eq!(
                        r.merge(cu, part, number, idx),
                        r.merge_candidates(cu, part, number, idx),
                        "{level} {number} {mask} {idx}"
                    );
                }
            }
        }
        assert!(r.picture.reference_warnings.is_empty());
    }
}
