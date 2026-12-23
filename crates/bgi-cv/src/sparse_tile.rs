use std::collections::VecDeque;

#[cfg(feature = "opencv411")]
use opencv::core::{self, Mat, MatTraitConst, MatTraitConstManual, MatTraitManual, Rect, Scalar};

#[cfg(feature = "opencv411")]
use crate::CvError;

/// Fixed tile edge length (in pixels) for [`SparseTileGrayMap`].
pub const TILE_SIZE: i32 = 256;

/// Default LRU capacity in tiles (16 × 64 KiB = ~1 MiB).
pub const DEFAULT_TILE_CACHE_CAP: usize = 16;

const LZ4_MIN_MATCH: usize = 4;
const LZ4_MF_LIMIT: usize = 12;
const LZ4_LAST_LITERALS: usize = 5;
const LZ4_MAX_OFFSET: usize = 65535;
const LZ4_HASH_LOG: usize = 12;
const LZ4_HASH_SIZE: usize = 1 << LZ4_HASH_LOG;

#[inline]
fn read_u32_le(src: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]])
}

#[inline]
fn lz4_hash(val: u32) -> usize {
    (val.wrapping_mul(2654435761u32) >> (32 - LZ4_HASH_LOG)) as usize
}

fn write_lz4_len(dst: &mut Vec<u8>, mut len: usize) {
    while len >= 255 {
        dst.push(255);
        len -= 255;
    }
    dst.push(len as u8);
}

fn emit_literals(dst: &mut Vec<u8>, literals: &[u8]) {
    let lit_len = literals.len();
    let token = (lit_len.min(15) as u8) << 4;
    dst.push(token);
    if lit_len >= 15 {
        write_lz4_len(dst, lit_len - 15);
    }
    dst.extend_from_slice(literals);
}

/// Compresses `input` into a standard LZ4 block (zero unsafe, zero external deps).
pub fn lz4_compress_block(input: &[u8]) -> Vec<u8> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut dst = Vec::with_capacity(input.len() / 2 + 16);
    let mut hash_table = [0u32; LZ4_HASH_SIZE];
    lz4_compress_block_into(input, &mut dst, &mut hash_table);
    dst
}

/// Appends a standard LZ4 block for `input` directly into `dst`, reusing `hash_table`.
fn lz4_compress_block_into(
    input: &[u8],
    dst: &mut Vec<u8>,
    hash_table: &mut [u32; LZ4_HASH_SIZE],
) {
    if input.is_empty() {
        return;
    }
    if input.len() < LZ4_MF_LIMIT {
        emit_literals(dst, input);
        return;
    }

    hash_table.fill(0);
    let limit = input.len() - LZ4_MF_LIMIT;
    let match_limit = input.len() - LZ4_LAST_LITERALS;

    let mut anchor = 0usize;
    let mut ip = 0usize;
    let mut step_acc = 1u32 << 6;

    while ip <= limit {
        let cur = read_u32_le(input, ip);
        let h = lz4_hash(cur);
        let prev_plus1 = hash_table[h];
        hash_table[h] = (ip + 1) as u32;

        if prev_plus1 == 0 {
            let step = (step_acc >> 6) as usize;
            step_acc += 1;
            ip += step;
            continue;
        }
        let match_pos = (prev_plus1 - 1) as usize;
        let offset = ip - match_pos;
        if offset == 0 || offset > LZ4_MAX_OFFSET || read_u32_le(input, match_pos) != cur {
            let step = (step_acc >> 6) as usize;
            step_acc += 1;
            ip += step;
            continue;
        }

        // Extend match forward.
        let mut match_len = LZ4_MIN_MATCH;
        while ip + match_len < match_limit && input[match_pos + match_len] == input[ip + match_len]
        {
            match_len += 1;
        }

        let lit_len = ip - anchor;
        let ml_code = match_len - LZ4_MIN_MATCH;
        let token = ((lit_len.min(15) as u8) << 4) | (ml_code.min(15) as u8);
        dst.push(token);
        if lit_len >= 15 {
            write_lz4_len(dst, lit_len - 15);
        }
        dst.extend_from_slice(&input[anchor..ip]);
        dst.extend_from_slice(&(offset as u16).to_le_bytes());
        if ml_code >= 15 {
            write_lz4_len(dst, ml_code - 15);
        }

        ip += match_len;
        anchor = ip;
        step_acc = 1u32 << 6;

        if ip <= limit {
            let h_prev = lz4_hash(read_u32_le(input, ip.saturating_sub(2)));
            hash_table[h_prev] = (ip.saturating_sub(2) + 1) as u32;
        }
    }

    emit_literals(dst, &input[anchor..]);
}

/// Decompresses a standard LZ4 block into a `Vec<u8>` of length `expected_len`.
pub fn lz4_decompress_block(src: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    if expected_len == 0 {
        return if src.is_empty() {
            Ok(Vec::new())
        } else {
            Err(format!("LZ4 期望空输出，但输入有 {} 字节", src.len()))
        };
    }
    let mut dst = Vec::with_capacity(expected_len);
    let mut ip = 0usize;

    while ip < src.len() {
        let token = src[ip];
        ip += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                if ip >= src.len() {
                    return Err("LZ4 字面量长度截断".to_string());
                }
                let add = src[ip] as usize;
                ip += 1;
                lit_len = lit_len
                    .checked_add(add)
                    .ok_or_else(|| "LZ4 字面量长度溢出".to_string())?;
                if add != 255 {
                    break;
                }
            }
        }

        let lit_end = ip
            .checked_add(lit_len)
            .ok_or_else(|| "LZ4 字面量偏移溢出".to_string())?;
        if lit_end > src.len() {
            return Err("LZ4 字面量数据截断".to_string());
        }
        if dst.len() + lit_len > expected_len {
            return Err("LZ4 字面量超出预期输出长度".to_string());
        }
        dst.extend_from_slice(&src[ip..lit_end]);
        ip = lit_end;

        if ip == src.len() {
            break;
        }

        if ip + 2 > src.len() {
            return Err("LZ4 匹配偏移截断".to_string());
        }
        let offset = u16::from_le_bytes([src[ip], src[ip + 1]]) as usize;
        ip += 2;
        if offset == 0 || offset > dst.len() {
            return Err(format!("LZ4 非法匹配偏移: {offset} (dst={})", dst.len()));
        }

        let mut match_len = (token & 0x0f) as usize + LZ4_MIN_MATCH;
        if (token & 0x0f) == 15 {
            loop {
                if ip >= src.len() {
                    return Err("LZ4 匹配长度截断".to_string());
                }
                let add = src[ip] as usize;
                ip += 1;
                match_len = match_len
                    .checked_add(add)
                    .ok_or_else(|| "LZ4 匹配长度溢出".to_string())?;
                if add != 255 {
                    break;
                }
            }
        }

        if dst.len().checked_add(match_len).is_none_or(|n| n > expected_len) {
            return Err("LZ4 匹配超出预期输出长度".to_string());
        }
        let match_start = dst.len() - offset;
        for i in 0..match_len {
            let b = dst[match_start + i];
            dst.push(b);
        }
    }

    if dst.len() != expected_len {
        return Err(format!(
            "LZ4 解压长度不匹配: 期望 {expected_len}, 实际 {}",
            dst.len()
        ));
    }
    Ok(dst)
}

#[cfg(feature = "opencv411")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TileEntry {
    offset: u32,
    len: u32,
    raw_len: u32,
}

#[cfg(feature = "opencv411")]
impl TileEntry {
    const EMPTY: Self = Self {
        offset: 0,
        len: 0,
        raw_len: 0,
    };

    #[inline]
    fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// LRU cache of decompressed `256x256` grayscale tiles keyed by `(layer_idx, tile_idx)`.
pub struct TileCache {
    entries: VecDeque<((usize, usize), Vec<u8>)>,
    #[cfg_attr(not(feature = "opencv411"), allow(dead_code))]
    cap: usize,
}

impl Default for TileCache {
    fn default() -> Self {
        Self::new(DEFAULT_TILE_CACHE_CAP)
    }
}

impl TileCache {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            entries: VecDeque::with_capacity(cap),
            cap,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(feature = "opencv411")]
    fn get_or_decompress(
        &mut self,
        layer_idx: usize,
        tile_idx: usize,
        compressed: &[u8],
        raw_len: usize,
    ) -> Result<&[u8], CvError> {
        let key = (layer_idx, tile_idx);
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            if pos > 0 {
                let hit = self.entries.remove(pos).unwrap();
                self.entries.push_front(hit);
            }
            return Ok(&self.entries[0].1);
        }
        let raw = lz4_decompress_block(compressed, raw_len).map_err(CvError::InvalidImage)?;
        self.entries.push_front((key, raw));
        if self.entries.len() > self.cap {
            self.entries.pop_back();
        }
        Ok(&self.entries[0].1)
    }
}

/// Sparse 2D `256x256` tile-compressed `CV_8UC1` grayscale map stored in a packed LZ4 arena.
#[cfg(feature = "opencv411")]
pub struct SparseTileGrayMap {
    pub width: i32,
    pub height: i32,
    pub fill_byte: u8,
    tiles_x: i32,
    tiles_y: i32,
    arena: Vec<u8>,
    tiles: Vec<TileEntry>,
}

#[cfg(feature = "opencv411")]
impl SparseTileGrayMap {
    /// Splits a `CV_8UC1` `Mat` into `256x256` tiles, omitting uniform `fill_byte` tiles
    /// and LZ4-compressing non-empty tiles into a single contiguous arena.
    pub fn from_gray_mat(gray: &Mat, fill_byte: u8) -> Result<Self, CvError> {
        if gray.empty() || gray.typ() != core::CV_8UC1 {
            return Err(CvError::InvalidImage(
                "SparseTileGrayMap 输入必须为非空 CV_8UC1".into(),
            ));
        }
        let width = gray.cols();
        let height = gray.rows();
        if width <= 0 || height <= 0 {
            return Err(CvError::InvalidImage("SparseTileGrayMap 尺寸无效".into()));
        }

        let tiles_x = (width + TILE_SIZE - 1) / TILE_SIZE;
        let tiles_y = (height + TILE_SIZE - 1) / TILE_SIZE;
        let total_tiles = (tiles_x as usize) * (tiles_y as usize);

        let mut arena = Vec::new();
        let mut tiles = Vec::with_capacity(total_tiles);
        let mut raw_buf = Vec::with_capacity((TILE_SIZE * TILE_SIZE) as usize);
        let mut hash_table = Box::new([0u32; LZ4_HASH_SIZE]);

        for ty in 0..tiles_y {
            let y0 = ty * TILE_SIZE;
            let th = (height - y0).min(TILE_SIZE);
            for tx in 0..tiles_x {
                let x0 = tx * TILE_SIZE;
                let tw = (width - x0).min(TILE_SIZE);
                let tw_u = tw as usize;
                let x0_u = x0 as usize;

                raw_buf.clear();
                let mut all_fill = true;
                for y in y0..(y0 + th) {
                    let row = gray.at_row::<u8>(y)?;
                    let slice = &row[x0_u..x0_u + tw_u];
                    if all_fill && slice.iter().any(|&b| b != fill_byte) {
                        all_fill = false;
                    }
                    raw_buf.extend_from_slice(slice);
                }

                if all_fill {
                    tiles.push(TileEntry::EMPTY);
                } else {
                    let start = arena.len();
                    lz4_compress_block_into(&raw_buf, &mut arena, &mut hash_table);
                    let offset = u32::try_from(start)
                        .map_err(|_| CvError::InvalidImage("LZ4 arena 超过 4GiB 上限".into()))?;
                    let len = u32::try_from(arena.len() - start)
                        .map_err(|_| CvError::InvalidImage("单个 LZ4 瓦片超过 4GiB".into()))?;
                    let raw_len = raw_buf.len() as u32;
                    tiles.push(TileEntry {
                        offset,
                        len,
                        raw_len,
                    });
                }
            }
        }

        arena.shrink_to_fit();
        Ok(Self {
            width,
            height,
            fill_byte,
            tiles_x,
            tiles_y,
            arena,
            tiles,
        })
    }

    pub fn compressed_bytes(&self) -> usize {
        self.arena.len()
    }

    pub fn uncompressed_bytes(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    pub fn non_empty_tile_count(&self) -> usize {
        self.tiles.iter().filter(|t| !t.is_empty()).count()
    }

    pub fn total_tile_count(&self) -> usize {
        (self.tiles_x as usize) * (self.tiles_y as usize)
    }

    /// Reconstructs `roi` into `dst` (`roi.height x roi.width`, `CV_8UC1`) using `cache`.
    /// Empty tiles remain filled with `self.fill_byte`.
    pub fn extract_roi_into(
        &self,
        layer_idx: usize,
        roi: Rect,
        dst: &mut Mat,
        cache: &mut TileCache,
    ) -> Result<(), CvError> {
        if roi.x < 0
            || roi.y < 0
            || roi.width <= 0
            || roi.height <= 0
            || roi.x.checked_add(roi.width).is_none_or(|r| r > self.width)
            || roi
                .y
                .checked_add(roi.height)
                .is_none_or(|b| b > self.height)
        {
            return Err(CvError::InvalidImage(format!(
                "SparseTileGrayMap ROI ({},{},{}x{}) 超出范围 ({}x{})",
                roi.x, roi.y, roi.width, roi.height, self.width, self.height
            )));
        }

        if dst.rows() != roi.height
            || dst.cols() != roi.width
            || dst.typ() != core::CV_8UC1
            || !dst.is_continuous()
        {
            *dst = Mat::new_rows_cols_with_default(
                roi.height,
                roi.width,
                core::CV_8UC1,
                Scalar::all(self.fill_byte as f64),
            )?;
        } else {
            dst.data_typed_mut::<u8>()?.fill(self.fill_byte);
        }

        let dst_bytes = dst.data_typed_mut::<u8>()?;
        let roi_w = roi.width as usize;

        let tx0 = roi.x / TILE_SIZE;
        let tx1 = (roi.x + roi.width - 1) / TILE_SIZE;
        let ty0 = roi.y / TILE_SIZE;
        let ty1 = (roi.y + roi.height - 1) / TILE_SIZE;

        for ty in ty0..=ty1 {
            let tile_y0 = ty * TILE_SIZE;
            let th = (self.height - tile_y0).min(TILE_SIZE);
            let iy0 = roi.y.max(tile_y0);
            let iy1 = (roi.y + roi.height).min(tile_y0 + th);

            for tx in tx0..=tx1 {
                let tile_idx = (ty * self.tiles_x + tx) as usize;
                let entry = self.tiles[tile_idx];
                if entry.is_empty() {
                    continue;
                }

                let tile_x0 = tx * TILE_SIZE;
                let tw = (self.width - tile_x0).min(TILE_SIZE);
                let ix0 = roi.x.max(tile_x0);
                let ix1 = (roi.x + roi.width).min(tile_x0 + tw);
                let copy_w = (ix1 - ix0) as usize;

                let off = entry.offset as usize;
                let len = entry.len as usize;
                let tile_data = cache.get_or_decompress(
                    layer_idx,
                    tile_idx,
                    &self.arena[off..off + len],
                    entry.raw_len as usize,
                )?;

                let tw_u = tw as usize;
                let sx = (ix0 - tile_x0) as usize;
                let dx = (ix0 - roi.x) as usize;
                for y in iy0..iy1 {
                    let sy = (y - tile_y0) as usize;
                    let dy = (y - roi.y) as usize;
                    let src_start = sy * tw_u + sx;
                    let dst_start = dy * roi_w + dx;
                    dst_bytes[dst_start..dst_start + copy_w]
                        .copy_from_slice(&tile_data[src_start..src_start + copy_w]);
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(data: &[u8]) -> Vec<u8> {
        let compressed = lz4_compress_block(data);
        let decompressed = lz4_decompress_block(&compressed, data.len()).unwrap();
        assert_eq!(decompressed, data);
        compressed
    }

    #[test]
    fn lz4_roundtrip_all_patterns() {
        // Empty
        assert!(roundtrip(&[]).is_empty());

        // Short (< MF_LIMIT)
        roundtrip(b"abc");
        roundtrip(b"hello world");

        // Uniform
        let uniform = vec![42u8; 65536];
        let cu = roundtrip(&uniform);
        assert!(
            cu.len() < uniform.len() / 20,
            "uniform should compress strongly: {} vs {}",
            cu.len(),
            uniform.len()
        );

        // Patterned
        let patterned: Vec<u8> = (0..65536).map(|i| ((i % 13) * 19) as u8).collect();
        let cp = roundtrip(&patterned);
        assert!(
            cp.len() < patterned.len() / 5,
            "patterned should compress strongly: {} vs {}",
            cp.len(),
            patterned.len()
        );

        // Pseudo-random (xorshift64)
        let mut x = 0x1234_5678_9abc_def0u64;
        let random: Vec<u8> = (0..65536)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        roundtrip(&random);
    }

    #[cfg(feature = "opencv411")]
    #[test]
    fn sparse_tile_extract_roi_bit_exact_and_compacts_empty_tiles() {
        // Non-multiple-of-256 dimensions (700 x 600) with sparse non-empty islands.
        let (w, h) = (700, 600);
        let mut mat = Mat::new_rows_cols_with_default(h, w, core::CV_8UC1, Scalar::all(0.0))
            .unwrap();
        let bytes = mat.data_typed_mut::<u8>().unwrap();
        // Fill a region spanning tiles (0,0), (1,0), (0,1), (1,1) around (256, 256).
        for y in 200..320 {
            for x in 180..340 {
                bytes[y * w as usize + x] = ((x * 7 + y * 13) & 0xff) as u8;
            }
        }
        // Fill a tiny region on the far bottom-right boundary tile.
        for y in 580..600 {
            for x in 680..700 {
                bytes[y * w as usize + x] = ((x ^ y) | 1) as u8;
            }
        }

        let sparse = SparseTileGrayMap::from_gray_mat(&mat, 0).unwrap();
        assert!(sparse.non_empty_tile_count() < sparse.total_tile_count());
        assert!(
            sparse.compressed_bytes() * 5 < sparse.uncompressed_bytes(),
            "expected >5x compression on sparse map: {} vs {}",
            sparse.compressed_bytes(),
            sparse.uncompressed_bytes()
        );

        let mut cache = TileCache::new(4);
        let mut dst = Mat::default();
        let rois = [
            // Interior cross-tile ROI
            Rect::new(220, 220, 100, 80),
            // Partial-empty ROI overlapping both data and empty tiles
            Rect::new(100, 100, 300, 300),
            // Purely empty ROI
            Rect::new(450, 50, 120, 120),
            // Bottom-right boundary ROI
            Rect::new(512, 480, 188, 120),
            // Full map ROI
            Rect::new(0, 0, w, h),
        ];

        for roi in rois {
            sparse.extract_roi_into(0, roi, &mut dst, &mut cache).unwrap();
            let expected = Mat::roi(&mat, roi).unwrap().try_clone().unwrap();
            assert_eq!(dst.rows(), expected.rows());
            assert_eq!(dst.cols(), expected.cols());
            assert_eq!(
                dst.data_bytes().unwrap(),
                expected.data_bytes().unwrap(),
                "mismatch for ROI {roi:?}"
            );
        }
    }
}
