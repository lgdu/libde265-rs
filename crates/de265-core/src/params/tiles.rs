// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 pps.cc, HEVC 6.5.1 and 6.5.2.

use super::bounded_ue;
use crate::{bitstream::BitReader, Result};

/// Boundaries include zero and the far edge. Compute addresses on demand
/// so parsing a header never allocates picture-sized scan tables.
#[derive(Debug)]
pub struct TileGrid {
    columns: Vec<u32>,
    rows: Vec<u32>,
    log2_tbs_per_ctb: u8,
}

fn boundaries(b: &mut BitReader<'_>, count: u32, extent: u32, uniform: bool) -> Result<Vec<u32>> {
    let mut bounds = vec![0];
    let mut pos = 0;
    for i in 1..count {
        pos = if uniform {
            i * extent / count
        } else {
            // Reserve at least one CTB for every remaining tile.
            pos + 1 + bounded_ue(b, extent - pos - (count - i) - 1, "tile size minus one")?
        };
        bounds.push(pos);
    }
    bounds.push(extent);
    Ok(bounds)
}

impl TileGrid {
    pub(super) fn read(
        b: &mut BitReader<'_>,
        enabled: bool,
        (w, h): (u32, u32),
        log2_tbs_per_ctb: u8,
    ) -> Result<Self> {
        let (cols, rows, uniform) = if enabled {
            (
                1 + bounded_ue(b, w.min(10) - 1, "num_tile_columns_minus1")?,
                1 + bounded_ue(b, h.min(10) - 1, "num_tile_rows_minus1")?,
                b.flag()?,
            )
        } else {
            (1, 1, true)
        };
        Ok(Self {
            columns: boundaries(b, cols, w, uniform)?,
            rows: boundaries(b, rows, h, uniform)?,
            log2_tbs_per_ctb,
        })
    }

    pub fn columns(&self) -> &[u32] {
        &self.columns
    }
    pub fn rows(&self) -> &[u32] {
        &self.rows
    }

    pub(crate) fn substream_limit(&self, wpp: bool) -> u32 {
        let rows = if wpp {
            self.rows[self.rows.len() - 1]
        } else {
            self.rows.len() as u32 - 1
        };
        rows * (self.columns.len() as u32 - 1)
    }

    /// Number of substreams strictly after the one containing a CTB.
    /// With WPP each tile contributes one substream per CTB row.
    pub(super) fn entry_limit(&self, addr: u32, wpp: bool) -> Option<u32> {
        let (tile, _) = self.raster_to_tile(addr)?;
        let index = if wpp {
            let cols = self.columns.len() as u32 - 1;
            let row = (tile / cols) as usize;
            let top = self.rows[row];
            let height = self.rows[row + 1] - top;
            let y = addr / self.columns.last()?;
            top * cols + (tile % cols) * height + (y - top)
        } else {
            tile
        };
        Some(self.substream_limit(wpp) - 1 - index)
    }

    /// Return tile ID and tile-scan address for a raster-scan CTB address.
    pub fn raster_to_tile(&self, addr: u32) -> Option<(u32, u32)> {
        let w = *self.columns.last()?;
        let (x, y) = (addr % w, addr / w);
        if y >= *self.rows.last()? {
            return None;
        }
        let col = self.columns.partition_point(|&v| v <= x) - 1;
        let row = self.rows.partition_point(|&v| v <= y) - 1;
        let id = row * (self.columns.len() - 1) + col;
        let (left, top) = (self.columns[col], self.rows[row]);
        let base = top * w + left * (self.rows[row + 1] - top);
        Some((
            id as u32,
            base + (y - top) * (self.columns[col + 1] - left) + (x - left),
        ))
    }

    pub fn tile_to_raster(&self, addr: u32) -> Option<u32> {
        let w = *self.columns.last()?;
        if addr >= w * *self.rows.last()? {
            return None;
        }
        let row = self.rows.partition_point(|&v| v * w <= addr) - 1;
        let top = self.rows[row];
        let h = self.rows[row + 1] - top;
        let in_row = addr - top * w;
        let col = self.columns.partition_point(|&v| v * h <= in_row) - 1;
        let left = self.columns[col];
        let width = self.columns[col + 1] - left;
        let local = in_row - left * h;
        Some((top + local / width) * w + left + local % width)
    }

    /// Coordinates are in minimum transform blocks, including CTB padding.
    pub fn min_tb_zscan(&self, x: u32, y: u32) -> Option<u32> {
        let s = self.log2_tbs_per_ctb;
        let w = *self.columns.last()?;
        if x >> s >= w || y >> s >= *self.rows.last()? {
            return None;
        }
        let (_, ts) = self.raster_to_tile((y >> s) * w + (x >> s))?;
        let mut pos = ts << (2 * s);
        for i in 0..s {
            pos |= (((x >> i) & 1) | (((y >> i) & 1) << 1)) << (2 * i);
        }
        Some(pos)
    }
}
