// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 scan.cc.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scan {
    Diagonal,
    Horizontal,
    Vertical,
}

// HEVC uses ungrouped scans up to 8x8 for coefficient groups and
// scaling lists. Generate the larger public orders separately, so the
// decoder needs neither heap allocation nor inverse maps for them.
const fn orders<const N: usize>(side: usize) -> [[(u8, u8); N]; 3] {
    assert!(N == side * side);
    let mut table = [[(0, 0); N]; 3];
    let mut i = 0;
    let mut sum = 0;
    while sum < 2 * side - 1 {
        let mut x = sum.saturating_sub(side - 1);
        while x <= sum && x < side {
            let y = sum - x;
            table[Scan::Diagonal as usize][i] = (x as u8, y as u8);
            table[Scan::Horizontal as usize][i] = ((i % side) as u8, (i / side) as u8);
            table[Scan::Vertical as usize][i] = ((i / side) as u8, (i % side) as u8);
            i += 1;
            x += 1;
        }
        sum += 1;
    }
    table
}

const ORDER1: [[(u8, u8); 1]; 3] = orders(1);
const ORDER2: [[(u8, u8); 4]; 3] = orders(2);
pub(crate) const ORDER4: [[(u8, u8); 16]; 3] = orders(4);
const ORDER8: [[(u8, u8); 64]; 3] = orders(8);

const fn small_orders(i: usize) -> [&'static [(u8, u8)]; 4] {
    [&ORDER1[i], &ORDER2[i], &ORDER4[i], &ORDER8[i]]
}

const SMALL: [[&[(u8, u8)]; 4]; 3] = [small_orders(0), small_orders(1), small_orders(2)];

const INVERSE: [[[u8; 64]; 4]; 3] = {
    let mut tables = [[[0; 64]; 4]; 3];
    let mut scan = 0;
    while scan < 3 {
        let mut log = 0;
        while log < 4 {
            let order = SMALL[scan][log];
            let mut i = 0;
            while i < order.len() {
                let (x, y) = order[i];
                tables[scan][log][((y as usize) << log) + x as usize] = i as u8;
                i += 1;
            }
            log += 1;
        }
        scan += 1;
    }
    tables
};

impl Scan {
    // Keep 16x16 and 32x32 ungrouped scans out of the decoder library.
    #[inline]
    pub(crate) fn small_order(self, log2_side: u8) -> Option<&'static [(u8, u8)]> {
        SMALL[self as usize].get(usize::from(log2_side)).copied()
    }

    /// Ungrouped scan for square blocks of side 1, 2, 4, 8, 16 or 32.
    pub fn order(self, log2_side: u8) -> Option<&'static [(u8, u8)]> {
        const ORDER16: [[(u8, u8); 256]; 3] = orders(16);
        const ORDER32: [[(u8, u8); 1024]; 3] = orders(32);
        match log2_side {
            4 => Some(&ORDER16[self as usize]),
            5 => Some(&ORDER32[self as usize]),
            _ => self.small_order(log2_side),
        }
    }

    /// Return the 4x4 group index and the coefficient's scan position in it.
    #[inline]
    pub fn position(self, log2_side: u8, x: usize, y: usize) -> Option<(u8, u8)> {
        if !(2..=5).contains(&log2_side) || x >= 1 << log2_side || y >= 1 << log2_side {
            return None;
        }
        let tables = &INVERSE[self as usize];
        let group = usize::from(log2_side - 2);
        let sb = tables[group][((y / 4) << group) + x / 4];
        let pos = tables[2][(y % 4) * 4 + x % 4];
        Some((sb, pos))
    }
}

#[test]
fn grouped_scans_roundtrip() {
    for scan in [Scan::Diagonal, Scan::Horizontal, Scan::Vertical] {
        assert_eq!(scan.order(6), None);
        assert_eq!(scan.position(2, 4, 0), None);
        for size in 2..=5 {
            for (sb, &(sx, sy)) in scan.order(size - 2).unwrap().iter().enumerate() {
                for (sp, &(x, y)) in scan.order(2).unwrap().iter().enumerate() {
                    assert_eq!(
                        scan.position(size, (4 * sx + x).into(), (4 * sy + y).into()),
                        Some((sb as u8, sp as u8))
                    );
                }
            }
        }
    }
}

#[test]
fn ungrouped_orders_match_scan_coordinates() {
    for log in 0..=5 {
        let n = 1usize << log;
        let raster = (0..n).flat_map(|y| (0..n).map(move |x| (x as u8, y as u8)));
        for scan in [Scan::Diagonal, Scan::Horizontal, Scan::Vertical] {
            let mut expected: Vec<_> = raster.clone().collect();
            match scan {
                Scan::Diagonal => expected.sort_by_key(|&(x, y)| (x + y, x)),
                Scan::Horizontal => (),
                Scan::Vertical => expected.sort_by_key(|&(x, y)| (x, y)),
            }
            assert_eq!(scan.order(log).unwrap(), expected);
        }
    }
}
