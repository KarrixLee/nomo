//! The pairing QR: a byte-mode encoder for versions 1..10 at EC levels L and Q, and the standalone SVG
//! the pairing page embeds (`qr/qr.ts`, `qr/qr-svg.ts`).
//!
//! A faithful port of Project Nayuki's public-domain reference (ISO/IEC 18004), as the TypeScript is:
//! same data encoding, Reed–Solomon, block interleaving, mask-penalty selection and format/version BCH.
//! Its matrices are byte-identical to qrcode@1.5.4 once the mask is pinned (the two libraries' N3
//! penalty scans legitimately differ, so for some payloads they auto-pick different masks); the
//! fixtures in `spec/fixtures/qr-fixtures.json` pin that against OUR auto-selected mask. The terminal
//! half-block renderer is not ported (D6: dead code; no QR art ever reaches stdout).

/// Error-correction level (`ECLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcLevel {
    /// ~7% recovery, the largest capacity.
    L,
    /// ~25% recovery: room for the logo the pairing page overlays dead-centre.
    Q,
}

/// The highest version this encoder knows (the tables stop at 10).
const MAX_VERSION: usize = 10;

impl EcLevel {
    /// Total data codewords of `version` (1..=10).
    fn total_data(self, version: usize) -> usize {
        let table: [usize; MAX_VERSION] = match self {
            Self::L => [19, 34, 55, 80, 108, 136, 156, 194, 232, 274],
            Self::Q => [13, 22, 34, 48, 62, 76, 88, 110, 132, 154],
        };
        table.get(version.wrapping_sub(1)).copied().unwrap_or(0)
    }

    /// EC codewords per block of `version`.
    fn ec_per_block(self, version: usize) -> usize {
        let table: [usize; MAX_VERSION] = match self {
            Self::L => [7, 10, 15, 20, 26, 18, 20, 24, 30, 18],
            Self::Q => [13, 22, 18, 26, 18, 24, 18, 22, 20, 24],
        };
        table.get(version.wrapping_sub(1)).copied().unwrap_or(0)
    }

    /// Block structure of `version`: `[blockCount, dataCodewordsPerBlock]` groups.
    fn groups(self, version: usize) -> &'static [(usize, usize)] {
        match (self, version) {
            (Self::L, 1) => &[(1, 19)],
            (Self::L, 2) => &[(1, 34)],
            (Self::L, 3) => &[(1, 55)],
            (Self::L, 4) => &[(1, 80)],
            (Self::L, 5) => &[(1, 108)],
            (Self::L, 6) => &[(2, 68)],
            (Self::L, 7) => &[(2, 78)],
            (Self::L, 8) => &[(2, 97)],
            (Self::L, 9) => &[(2, 116)],
            (Self::L, 10) => &[(2, 68), (2, 69)],
            (Self::Q, 1) => &[(1, 13)],
            (Self::Q, 2) => &[(1, 22)],
            (Self::Q, 3) => &[(2, 17)],
            (Self::Q, 4) => &[(2, 24)],
            (Self::Q, 5) => &[(2, 15), (2, 16)],
            (Self::Q, 6) => &[(4, 19)],
            (Self::Q, 7) => &[(2, 14), (4, 15)],
            (Self::Q, 8) => &[(4, 18), (2, 19)],
            (Self::Q, 9) => &[(4, 16), (4, 17)],
            (Self::Q, 10) => &[(6, 19), (2, 20)],
            _ => &[],
        }
    }

    /// The 2-bit format EC indicator (L = 01, Q = 11).
    fn format_indicator(self) -> u32 {
        match self {
            Self::L => 0b01,
            Self::Q => 0b11,
        }
    }
}

/// Alignment-pattern centre coordinates of `version`.
fn alignment_centres(version: usize) -> &'static [usize] {
    match version {
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        _ => &[],
    }
}

const PENALTY_N1: u32 = 3;
const PENALTY_N2: u32 = 3;
const PENALTY_N3: u32 = 40;
const PENALTY_N4: u32 = 10;

// ── GF(256), primitive polynomial 0x11d, generator 2 ─────────────────────────────────────────────

/// `GF_EXP` (512 entries, the second half repeating the first so a log sum never wraps) and `GF_LOG`.
struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::indexing_slicing,
    reason = "x < 256 after the reduction and i < 255, so both fit u8; and this is const evaluation, \
              where an out-of-bounds index fails the BUILD, never a run"
)]
const GF: Gf = {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u32 = 1;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11d;
        }
        i += 1;
    }
    while i < 512 {
        exp[i] = exp[i - 255];
        i += 1;
    }
    Gf { exp, log }
};

fn gf_exp(i: usize) -> u8 {
    GF.exp.get(i).copied().unwrap_or(0)
}

fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let log = |v: u8| GF.log.get(usize::from(v)).copied().map_or(0, usize::from);
    gf_exp(log(a) + log(b))
}

/// Reed–Solomon error-correction codewords for `data` (the remainder of dividing the message polynomial
/// by the degree-`ec_len` generator), computed with the streaming LFSR method (`reedSolomon`).
pub fn reed_solomon(data: &[u8], ec_len: usize) -> Vec<u8> {
    // Generator polynomial coefficients (monic, length ec_len + 1; gen[0] == 1).
    let mut generator = vec![1u8];
    for i in 0..ec_len {
        let mut next = vec![0u8; generator.len() + 1];
        for (j, &g) in generator.iter().enumerate() {
            if let Some(n) = next.get_mut(j) {
                *n ^= g;
            }
            if let Some(n) = next.get_mut(j + 1) {
                *n ^= gf_mul(g, gf_exp(i));
            }
        }
        generator = next;
    }
    let mut res = vec![0u8; ec_len];
    for &d in data {
        let factor = d ^ res.first().copied().unwrap_or(0);
        if !res.is_empty() {
            res.remove(0);
            res.push(0);
        }
        if factor != 0 {
            for (r, &g) in res.iter_mut().zip(generator.iter().skip(1)) {
                *r ^= gf_mul(g, factor);
            }
        }
    }
    res
}

// ── data codewords ──────────────────────────────────────────────────────────────────────────────

/// Smallest version (1..10) whose capacity at `level` fits `byte_len`; `None` when none does.
fn pick_version(byte_len: usize, level: EcLevel) -> Option<usize> {
    (1..=MAX_VERSION).find(|&v| {
        let count_bits = if v < 10 { 8 } else { 16 };
        4 + count_bits + byte_len * 8 <= level.total_data(v) * 8
    })
}

fn push_bits(bits: &mut Vec<u8>, value: usize, len: usize) {
    for i in (0..len).rev() {
        bits.push(u8::from((value >> i) & 1 == 1));
    }
}

/// Byte-mode bitstream → data codewords: mode(0100) ‖ count ‖ bytes ‖ terminator ‖ pad(0xEC, 0x11)
/// (`buildDataCodewords`).
pub fn build_data_codewords(bytes: &[u8], version: usize, level: EcLevel) -> Vec<u8> {
    let total_data = level.total_data(version);
    let capacity_bits = total_data * 8;
    let mut bits: Vec<u8> = Vec::with_capacity(capacity_bits);
    push_bits(&mut bits, 0b0100, 4); // byte mode
    push_bits(&mut bits, bytes.len(), if version < 10 { 8 } else { 16 });
    for &b in bytes {
        push_bits(&mut bits, usize::from(b), 8);
    }
    // Terminator: up to 4 zero bits, but not past capacity.
    for _ in 0..4 {
        if bits.len() >= capacity_bits {
            break;
        }
        bits.push(0);
    }
    // Pad to a byte boundary.
    while !bits.len().is_multiple_of(8) {
        bits.push(0);
    }
    let mut codewords: Vec<u8> = bits
        .chunks(8)
        .map(|chunk| chunk.iter().fold(0u8, |byte, &bit| (byte << 1) | bit))
        .collect();
    // Pad codewords (alternating 0xEC / 0x11) to fill the data capacity.
    let pad = [0xec_u8, 0x11].into_iter().cycle();
    let missing = total_data.saturating_sub(codewords.len());
    codewords.extend(pad.take(missing));
    codewords
}

/// Split data codewords into blocks, compute EC, interleave into the final codeword sequence.
fn interleave(data_codewords: &[u8], version: usize, level: EcLevel) -> Vec<u8> {
    let ec_len = level.ec_per_block(version);
    let mut blocks: Vec<(&[u8], Vec<u8>)> = Vec::new();
    let mut rest = data_codewords;
    for &(count, data_len) in level.groups(version) {
        for _ in 0..count {
            let (data, tail) = rest.split_at(data_len.min(rest.len()));
            rest = tail;
            blocks.push((data, reed_solomon(data, ec_len)));
        }
    }
    let max_data = blocks.iter().map(|(d, _)| d.len()).max().unwrap_or(0);
    let mut result = Vec::with_capacity(data_codewords.len() + ec_len * blocks.len());
    for i in 0..max_data {
        result.extend(blocks.iter().filter_map(|(d, _)| d.get(i)));
    }
    for i in 0..ec_len {
        result.extend(blocks.iter().filter_map(|(_, ec)| ec.get(i)));
    }
    result
}

// ── the matrix ──────────────────────────────────────────────────────────────────────────────────

/// A module grid, row-major. `func` marks function modules (never overwritten by data or the mask).
struct Grid {
    size: usize,
    dark: Vec<bool>,
    func: Vec<bool>,
}

fn bit(x: u32, i: usize) -> bool {
    (x >> i) & 1 == 1
}

fn signed(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

impl Grid {
    fn new(size: usize) -> Self {
        Self {
            size,
            dark: vec![false; size * size],
            func: vec![false; size * size],
        }
    }

    fn index(&self, r: usize, c: usize) -> Option<usize> {
        (r < self.size && c < self.size).then(|| r * self.size + c)
    }

    fn is_dark(&self, r: usize, c: usize) -> bool {
        self.index(r, c)
            .and_then(|i| self.dark.get(i))
            .copied()
            .unwrap_or(false)
    }

    fn is_func(&self, r: usize, c: usize) -> bool {
        self.index(r, c)
            .and_then(|i| self.func.get(i))
            .copied()
            .unwrap_or(false)
    }

    /// `setFn`, with signed coordinates: the finder's separator ring reaches one module off the symbol,
    /// which is silently skipped.
    fn set_fn(&mut self, r: isize, c: isize, val: bool) {
        let (Ok(r), Ok(c)) = (usize::try_from(r), usize::try_from(c)) else {
            return;
        };
        if let Some(i) = self.index(r, c) {
            if let Some(d) = self.dark.get_mut(i) {
                *d = val;
            }
            if let Some(f) = self.func.get_mut(i) {
                *f = true;
            }
        }
    }

    fn set_fn_at(&mut self, r: usize, c: usize, val: bool) {
        self.set_fn(signed(r), signed(c), val);
    }

    fn place_finder(&mut self, r: usize, c: usize) {
        // 7x7 finder plus a 1-module light separator ring (dr/dc from -1..7).
        for dr in -1..=7isize {
            for dc in -1..=7isize {
                let in_core = (0..=6).contains(&dr) && (0..=6).contains(&dc);
                let is_border = in_core && (dr == 0 || dr == 6 || dc == 0 || dc == 6);
                let is_center = (2..=4).contains(&dr) && (2..=4).contains(&dc);
                self.set_fn(
                    signed(r) + dr,
                    signed(c) + dc,
                    in_core && (is_border || is_center),
                );
            }
        }
    }

    fn place_alignment(&mut self, r: usize, c: usize) {
        for dr in -2..=2isize {
            for dc in -2..=2isize {
                let max_abs = dr.abs().max(dc.abs());
                self.set_fn(signed(r) + dr, signed(c) + dc, max_abs != 1);
            }
        }
    }

    fn draw_function_patterns(&mut self, version: usize) {
        let size = self.size;
        self.place_finder(0, 0);
        self.place_finder(0, size - 7);
        self.place_finder(size - 7, 0);
        // Timing patterns.
        for i in 8..size.saturating_sub(8) {
            let val = i.is_multiple_of(2);
            if !self.is_func(6, i) {
                self.set_fn_at(6, i, val);
            }
            if !self.is_func(i, 6) {
                self.set_fn_at(i, 6, val);
            }
        }
        // Alignment patterns. Skip ONLY the three centres that fall inside finder patterns: the ones
        // straddling a timing line (e.g. centre (6,24)) ARE drawn, and their modules coincide with the
        // timing parity where they cross.
        let centres = alignment_centres(version);
        let last = centres.len().saturating_sub(1);
        for (i, &ci) in centres.iter().enumerate() {
            for (j, &cj) in centres.iter().enumerate() {
                if (i == 0 && (j == 0 || j == last)) || (i == last && j == 0) {
                    continue;
                }
                self.place_alignment(ci, cj);
            }
        }
        // Dark module.
        self.set_fn_at(size - 8, 8, true);
    }

    /// Draw (and reserve) the 15 format-info modules for `mask` at `level`.
    fn draw_format(&mut self, mask: u32, level: EcLevel) {
        let size = self.size;
        let data = (level.format_indicator() << 3) | mask;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412; // 15-bit format value
        // First copy: around the top-left finder. (Nayuki's setFunctionModule takes COLUMN first; these
        // coordinates are already transposed to (row, col).)
        for i in 0..=5 {
            self.set_fn_at(i, 8, bit(bits, i));
        }
        self.set_fn_at(7, 8, bit(bits, 6));
        self.set_fn_at(8, 8, bit(bits, 7));
        self.set_fn_at(8, 7, bit(bits, 8));
        for i in 9..15 {
            self.set_fn_at(8, 14 - i, bit(bits, i));
        }
        // Second copy: bits 0..7 along row 8 under the top-right finder (right→left), bits 8..14 down
        // column 8 beside the bottom-left finder.
        for i in 0..8 {
            self.set_fn_at(8, size - 1 - i, bit(bits, i));
        }
        for i in 8..15 {
            self.set_fn_at(size - 15 + i, 8, bit(bits, i));
        }
        self.set_fn_at(size - 8, 8, true); // dark module (idempotent)
    }

    /// Draw (and reserve) the 18 version-info modules: versions 7..10 only.
    fn draw_version(&mut self, version: usize) {
        let Ok(v) = u32::try_from(version) else {
            return;
        };
        if v < 7 {
            return;
        }
        let size = self.size;
        let mut rem = v;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let bits = (v << 12) | rem; // 18-bit value
        for i in 0..18 {
            let b = bit(bits, i);
            let a = size - 11 + (i % 3);
            let c = i / 3;
            self.set_fn_at(a, c, b);
            self.set_fn_at(c, a, b);
        }
    }

    /// Zig-zag data placement (two columns at a time, right→left, skipping the column-6 timing line).
    fn draw_codewords(&mut self, codewords: &[u8]) {
        let size = self.size;
        let total_bits = codewords.len() * 8;
        let mut bit_index = 0usize;
        let mut right = size - 1;
        loop {
            if right == 6 {
                right = 5; // the vertical timing line is not a data column
            }
            for vert in 0..size {
                for j in 0..2 {
                    let col = right - j;
                    let upward = (right + 1) & 2 == 0;
                    let row = if upward { size - 1 - vert } else { vert };
                    if !self.is_func(row, col) && bit_index < total_bits {
                        let byte = codewords.get(bit_index >> 3).copied().unwrap_or(0);
                        let on = (byte >> (7 - (bit_index & 7))) & 1 == 1;
                        if let Some(i) = self.index(row, col)
                            && let Some(d) = self.dark.get_mut(i)
                        {
                            *d = on;
                        }
                        bit_index += 1;
                    }
                }
            }
            if right < 3 {
                break;
            }
            right -= 2;
        }
    }

    /// XOR the mask into every non-function module (self-inverse: call again to undo).
    fn apply_mask(&mut self, mask: u32) {
        let size = self.size;
        for (i, (d, &f)) in self.dark.iter_mut().zip(self.func.iter()).enumerate() {
            if !f && mask_condition(mask, i / size, i % size) {
                *d = !*d;
            }
        }
    }

    /// Mask penalty (ISO/IEC 18004 rules N1..N4, Nayuki's formulation).
    fn penalty_score(&self) -> u32 {
        let size = self.size;
        let mut result = 0;
        // Rows, then columns: the same scan over a transposed lookup.
        for transposed in [false, true] {
            for y in 0..size {
                let mut run_color = false;
                let mut run = 0usize;
                let mut history = [0usize; 7];
                for x in 0..size {
                    let dark = if transposed {
                        self.is_dark(x, y)
                    } else {
                        self.is_dark(y, x)
                    };
                    if dark == run_color {
                        run += 1;
                        if run == 5 {
                            result += PENALTY_N1;
                        } else if run > 5 {
                            result += 1;
                        }
                    } else {
                        finder_penalty_add_history(run, &mut history, size);
                        if !run_color {
                            result += finder_penalty_count(&history) * PENALTY_N3;
                        }
                        run_color = dark;
                        run = 1;
                    }
                }
                result += finder_penalty_terminate(run_color, run, &mut history, size) * PENALTY_N3;
            }
        }
        // 2x2 blocks of one colour.
        for y in 0..size - 1 {
            for x in 0..size - 1 {
                let color = self.is_dark(y, x);
                if color == self.is_dark(y, x + 1)
                    && color == self.is_dark(y + 1, x)
                    && color == self.is_dark(y + 1, x + 1)
                {
                    result += PENALTY_N2;
                }
            }
        }
        // Dark/light balance: ceil(|dark*20 - total*10| / total) - 1, exactly, in integers.
        let dark_count = self.dark.iter().filter(|&&d| d).count();
        let total = size * size;
        let diff = (dark_count * 20).abs_diff(total * 10);
        let k = u32::try_from(diff.div_ceil(total).saturating_sub(1)).unwrap_or(0);
        result + k * PENALTY_N4
    }
}

fn mask_condition(mask: u32, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c).is_multiple_of(2),
        1 => r.is_multiple_of(2),
        2 => c.is_multiple_of(3),
        3 => (r + c).is_multiple_of(3),
        4 => (r / 2 + c / 3).is_multiple_of(2),
        5 => ((r * c) % 2 + (r * c) % 3) == 0,
        6 => ((r * c) % 2 + (r * c) % 3).is_multiple_of(2),
        _ => ((r + c) % 2 + (r * c) % 3).is_multiple_of(2),
    }
}

fn finder_penalty_add_history(mut run_length: usize, history: &mut [usize; 7], size: usize) {
    if history[0] == 0 {
        run_length += size; // add light border to the initial run
    }
    history.rotate_right(1);
    history[0] = run_length;
}

fn finder_penalty_count(history: &[usize; 7]) -> u32 {
    let n = history[1];
    let core =
        n > 0 && history[2] == n && history[3] == n * 3 && history[4] == n && history[5] == n;
    u32::from(core && history[0] >= n * 4 && history[6] >= n)
        + u32::from(core && history[6] >= n * 4 && history[0] >= n)
}

fn finder_penalty_terminate(
    run_color: bool,
    mut run_length: usize,
    history: &mut [usize; 7],
    size: usize,
) -> u32 {
    if run_color {
        finder_penalty_add_history(run_length, history, size);
        run_length = 0;
    }
    run_length += size; // add light border to the final run
    finder_penalty_add_history(run_length, history, size);
    finder_penalty_count(history)
}

/// `qrGrid(text, undefined, level)`: auto version 1..10 and the lowest-penalty mask. `None` when the
/// payload does not fit v10 at `level` (TypeScript throws).
fn qr_grid(text: &str, level: EcLevel) -> Option<Grid> {
    let bytes = text.as_bytes();
    let version = pick_version(bytes.len(), level)?;
    let codewords = interleave(&build_data_codewords(bytes, version, level), version, level);
    let mut g = Grid::new(17 + 4 * version);
    g.draw_function_patterns(version);
    g.draw_format(0, level); // reserve the format area; overwritten once the mask is chosen
    g.draw_version(version);
    g.draw_codewords(&codewords);
    let mut best_mask = 0;
    let mut best_penalty = u32::MAX;
    for mask in 0..8 {
        g.apply_mask(mask);
        g.draw_format(mask, level);
        let penalty = g.penalty_score();
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
        }
        g.apply_mask(mask); // undo
    }
    g.apply_mask(best_mask);
    g.draw_format(best_mask, level);
    Some(g)
}

/// The module matrix (no quiet zone): its side and the row-major modules, dark = true (`qrModules`).
pub fn qr_modules(text: &str, level: EcLevel) -> Option<(usize, Vec<bool>)> {
    qr_grid(text, level).map(|g| (g.size, g.dark))
}

/// The ISO 18004 quiet zone, in modules.
const QUIET: usize = 4;
/// Rendered pixel side of the SVG.
const PIXEL_SIZE: usize = 512;

/// `renderQRSVG(text, { ecLevel })`, quiet zone 4, 512 px: a white background with one unit `<rect>` per
/// dark module in a black group. At Q a payload that overflows v10 falls back to L (the production
/// pairing URL with `e=` is 165 bytes → L v8). `None` when the payload is too large even at L.
pub fn render_qr_svg(text: &str, level: EcLevel) -> Option<String> {
    use std::fmt::Write as _;
    let (size, dark) = qr_modules(text, level).or_else(|| qr_modules(text, EcLevel::L))?;
    let full = size + QUIET * 2;
    let mut out = String::with_capacity(160 + dark.len() * 24);
    let _ = write!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{PIXEL_SIZE}\" height=\"{PIXEL_SIZE}\" \
         viewBox=\"0 0 {full} {full}\" shape-rendering=\"crispEdges\">\
         <rect width=\"{full}\" height=\"{full}\" fill=\"#ffffff\"/><g fill=\"#000000\">"
    );
    for (i, _) in dark.iter().enumerate().filter(|(_, d)| **d) {
        let (r, c) = (i / size, i % size);
        let _ = write!(
            out,
            "<rect x=\"{}\" y=\"{}\" width=\"1\" height=\"1\"/>",
            c + QUIET,
            r + QUIET
        );
    }
    out.push_str("</g></svg>");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_at(rel: &str) -> serde_json::Value {
        let path = format!("{}/../{rel}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn level_of(v: &serde_json::Value) -> EcLevel {
        match v.as_str() {
            Some("Q") => EcLevel::Q,
            _ => EcLevel::L,
        }
    }

    /// `spec/fixtures/qr-fixtures.json`: generated once with the `qrcode` npm package (1.5.4) as one byte-mode
    /// segment with the mask pinned to the one our auto-selection picks, and pinned (it lived in `src/qr/` with
    /// the TypeScript encoder until M13; its provenance note is in that `qr.test.ts`).
    #[test]
    fn matrices_equal_the_pinned_qrcode_fixtures() {
        let fx = json_at("spec/fixtures/qr-fixtures.json");
        for name in ["short", "pairUrl", "pairUrlQ"] {
            let f = &fx[name];
            let (size, dark) =
                qr_modules(f["text"].as_str().unwrap(), level_of(&f["level"])).unwrap();
            let bits: String = dark.iter().map(|&d| if d { '1' } else { '0' }).collect();
            assert_eq!(size as u64, f["size"].as_u64().unwrap(), "{name}");
            assert_eq!(bits, f["data"].as_str().unwrap(), "{name}");
        }
    }

    fn rows(rel: &str) -> Vec<serde_json::Value> {
        json_at(rel)["rows"].as_array().unwrap().clone()
    }

    #[test]
    fn ledger_qr_matrix_vectors() {
        for row in rows("spec/vectors/ledger-qr-matrix.json") {
            let (name, input, expected) = (&row["name"], &row["input"], &row["expected"]);
            if let Some(ec_len) = input["ecLen"].as_u64() {
                let data: Vec<u8> = serde_json::from_value(input["data"].clone()).unwrap();
                let want: Vec<u8> = serde_json::from_value(expected.clone()).unwrap();
                assert_eq!(
                    reed_solomon(&data, usize::try_from(ec_len).unwrap()),
                    want,
                    "{name}"
                );
            } else if let Some(version) = input["version"].as_u64() {
                let text = input["text"].as_str().unwrap();
                let want: Vec<u8> = serde_json::from_value(expected.clone()).unwrap();
                let got = build_data_codewords(
                    text.as_bytes(),
                    usize::try_from(version).unwrap(),
                    level_of(&input["level"]),
                );
                assert_eq!(got, want, "{name}");
            } else {
                let (size, dark) =
                    qr_modules(input["text"].as_str().unwrap(), level_of(&input["level"])).unwrap();
                let bits: String = dark.iter().map(|&d| if d { '1' } else { '0' }).collect();
                assert_eq!(size as u64, expected["size"].as_u64().unwrap(), "{name}");
                assert_eq!(bits, expected["data"].as_str().unwrap(), "{name}");
            }
        }
    }

    #[test]
    fn ledger_qr_svg_vectors_with_default_quiet_and_size() {
        // The quiet/pixelSize rows exercise options production never passes (not ported).
        let mut checked = 0;
        for row in rows("spec/vectors/ledger-qr-svg.json") {
            let opts = &row["input"]["opts"];
            if opts.get("quiet").is_some() || opts.get("pixelSize").is_some() {
                continue;
            }
            let got = render_qr_svg(
                row["input"]["text"].as_str().unwrap(),
                level_of(&opts["ecLevel"]),
            );
            assert_eq!(got.as_deref(), row["expected"].as_str(), "{}", row["name"]);
            checked += 1;
        }
        assert_eq!(checked, 3);
    }

    #[test]
    fn real_pairing_urls_at_q_match_typescript_including_the_level_l_fallback() {
        let all = rows("spec/vectors/ledger-qr-pair-fallback.json");
        assert_eq!(all.len(), 2);
        for row in all {
            let text = row["input"]["text"].as_str().unwrap();
            let want = &row["expected"];
            assert_eq!(text.len() as u64, want["bytes"].as_u64().unwrap());
            assert!(want["qVersion"].is_null());
            assert!(qr_modules(text, EcLevel::Q).is_none());
            let l = usize::try_from(want["lVersion"].as_u64().unwrap()).unwrap();
            assert_eq!(qr_modules(text, EcLevel::L).unwrap().0, 17 + 4 * l);
            assert_eq!(
                render_qr_svg(text, EcLevel::Q).as_deref(),
                want["svg"].as_str(),
                "{}",
                row["name"]
            );
        }
    }

    #[test]
    fn the_production_url_falls_back_to_level_l_version_8() {
        let url = format!(
            "nomo://pair?v=1&p={}&s={}&e={}",
            "a".repeat(32),
            "b".repeat(22),
            "c".repeat(87)
        );
        assert_eq!(url.len(), 165);
        assert!(qr_modules(&url, EcLevel::Q).is_none());
        assert_eq!(qr_modules(&url, EcLevel::L).unwrap().0, 17 + 4 * 8);
        let svg = render_qr_svg(&url, EcLevel::Q).unwrap();
        assert!(svg.contains("viewBox=\"0 0 57 57\""));
    }

    #[test]
    fn too_large_even_at_l_is_none() {
        // L v10 holds 274 data codewords: 4 + 16 + 8n <= 2192 → n <= 271.
        assert!(render_qr_svg(&"x".repeat(272), EcLevel::Q).is_none());
        assert!(render_qr_svg(&"x".repeat(271), EcLevel::Q).is_some());
    }

    #[test]
    fn reed_solomon_known_answer() {
        // ISO 18004 annex I: "01234567" at 1-M, data codewords → EC codewords.
        let data = [
            16, 32, 12, 86, 97, 128, 236, 17, 236, 17, 236, 17, 236, 17, 236, 17,
        ];
        assert_eq!(
            reed_solomon(&data, 10),
            [165, 36, 212, 193, 237, 54, 199, 135, 44, 85]
        );
    }
}
