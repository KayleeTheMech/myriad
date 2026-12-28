//! A QR code encoder for the display page's "Try it" panel (D0097):
//! byte mode, error correction level M, versions 1 to 9 (up to 180 bytes), the mask chosen by
//! the standard's penalty rules (ISO/IEC 18004). Small on purpose: one fixed mode and level, no
//! dependency. Versions from 10 on would need a 16-bit length field.

/// Level M per version 1 to 9: error correction codewords per block, and the blocks as
/// (count, data codewords per block).
const LEVEL_M: [(usize, &[(usize, usize)]); 9] = [
    (10, &[(1, 16)]),
    (16, &[(1, 28)]),
    (26, &[(1, 44)]),
    (18, &[(2, 32)]),
    (24, &[(2, 43)]),
    (16, &[(4, 27)]),
    (18, &[(4, 31)]),
    (22, &[(2, 38), (2, 39)]),
    (22, &[(3, 36), (2, 37)]),
];

/// Highest version supported.
const MAX_VERSION: usize = 9;

/// Alignment pattern centres per version 1 to 9 (version 1 has none).
const ALIGNMENT: [&[usize]; 9] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
];

/// Data codewords of `version` at level M.
fn capacity(version: usize) -> usize {
    LEVEL_M[version - 1]
        .1
        .iter()
        .map(|(count, per_block)| count * per_block)
        .sum()
}

/// A QR code: `size` × `size` modules, `true` dark.
pub struct Code {
    pub size: usize,
    modules: Vec<bool>,
}

impl Code {
    pub fn dark(&self, row: usize, col: usize) -> bool {
        self.modules[row * self.size + col]
    }
}

/// `data` as a QR code of the smallest version that holds it; `None` beyond version 9.
pub fn encode(data: &[u8]) -> Option<Code> {
    let grid = unmasked(data)?;
    let mask = (0..8)
        .min_by_key(|&mask| {
            let mut candidate = grid.clone();
            candidate.apply(mask);
            candidate.penalty()
        })
        .expect("eight masks");
    Some(masked(grid, mask))
}

/// The function patterns and the data of `data`, before any mask.
fn unmasked(data: &[u8]) -> Option<Grid> {
    // Mode (4 bits) and length (8 bits) take 12 bits, so 2 bytes rounded up.
    let version = (1..=MAX_VERSION).find(|&version| data.len() + 2 <= capacity(version))?;
    let codewords = interleave(version, &data_codewords(version, data));
    let mut grid = Grid::new(version);
    grid.place(&codewords);
    Some(grid)
}

fn masked(mut grid: Grid, mask: usize) -> Code {
    grid.apply(mask);
    Code {
        size: grid.size,
        modules: grid.dark,
    }
}

/// Mode, length, data, terminator and padding, as the data codewords of `version`.
fn data_codewords(version: usize, data: &[u8]) -> Vec<u8> {
    let capacity = capacity(version);
    let mut bits: Vec<bool> = Vec::with_capacity(capacity * 8);
    let mut push = |value: u32, count: usize| {
        for i in (0..count).rev() {
            bits.push((value >> i) & 1 == 1);
        }
    };
    push(0b0100, 4);
    push(u32::try_from(data.len()).expect("checked by `encode`"), 8);
    for &byte in data {
        push(u32::from(byte), 8);
    }
    let terminator = (capacity * 8 - bits.len()).min(4);
    bits.extend(std::iter::repeat_n(false, terminator));
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut codewords: Vec<u8> = bits
        .chunks(8)
        .map(|byte| byte.iter().fold(0, |acc, &bit| acc << 1 | u8::from(bit)))
        .collect();
    for pad in [0xEC, 0x11].into_iter().cycle() {
        if codewords.len() == capacity {
            break;
        }
        codewords.push(pad);
    }
    codewords
}

/// The data codewords split into blocks, each with its error correction codewords, read out
/// column by column: the order the codewords are placed in.
fn interleave(version: usize, data: &[u8]) -> Vec<u8> {
    let (ec, groups) = LEVEL_M[version - 1];
    let divisor = generator(ec);
    let mut parts: Vec<(&[u8], Vec<u8>)> = Vec::new();
    let mut rest = data;
    for &(count, per_block) in groups {
        for _ in 0..count {
            let (block, after) = rest.split_at(per_block);
            parts.push((block, remainder(block, &divisor)));
            rest = after;
        }
    }
    // Shorter blocks come first; their missing last codeword is skipped in the read-out.
    let longest = parts
        .iter()
        .map(|(block, _)| block.len())
        .max()
        .unwrap_or(0);
    let mut out = Vec::with_capacity(data.len() + parts.len() * ec);
    for i in 0..longest {
        out.extend(parts.iter().filter_map(|(block, _)| block.get(i)));
    }
    for i in 0..ec {
        out.extend(parts.iter().map(|(_, parity)| parity[i]));
    }
    out
}

/// The 18 version bits of `version` (7 and up): BCH(18, 6) with generator 0x1F25.
fn version_bits(version: usize) -> u32 {
    let data = u32::try_from(version).expect("1 to 9");
    let mut rem = data;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    data << 12 | rem
}

/// Multiplication in GF(256) with the QR polynomial x⁸ + x⁴ + x³ + x² + 1.
fn multiply(a: u8, b: u8) -> u8 {
    let mut product: u16 = 0;
    for i in (0..8).rev() {
        product = (product << 1) ^ if product & 0x80 != 0 { 0x11D } else { 0 };
        if (b >> i) & 1 == 1 {
            product ^= u16::from(a);
        }
    }
    u8::try_from(product).expect("reduced below 256")
}

/// The Reed–Solomon generator of degree `degree`, (x − α⁰)(x − α¹)…, highest power first
/// and its leading 1 left out.
fn generator(degree: usize) -> Vec<u8> {
    let mut coefficients = vec![0u8; degree];
    coefficients[degree - 1] = 1;
    let mut root: u8 = 1;
    for _ in 0..degree {
        for j in 0..degree {
            coefficients[j] = multiply(coefficients[j], root);
            if j + 1 < degree {
                coefficients[j] ^= coefficients[j + 1];
            }
        }
        root = multiply(root, 2);
    }
    coefficients
}

/// The error correction codewords of `data`: its remainder by the generator.
fn remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut result = vec![0u8; divisor.len()];
    for &byte in data {
        let factor = byte ^ result[0];
        result.remove(0);
        result.push(0);
        for (r, &d) in result.iter_mut().zip(divisor) {
            *r ^= multiply(d, factor);
        }
    }
    result
}

/// The 15 format bits for level M and `mask`: BCH(15, 5) with the standard's XOR mask.
fn format_bits(mask: usize) -> u32 {
    // Level M is 00.
    let data = u32::try_from(mask).expect("0 to 7");
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    (data << 10 | rem) ^ 0x5412
}

#[derive(Clone)]
struct Grid {
    size: usize,
    dark: Vec<bool>,
    /// Finder, separator, timing, alignment and format modules, which masks leave alone.
    function: Vec<bool>,
}

impl Grid {
    fn new(version: usize) -> Grid {
        let size = 17 + 4 * version;
        let mut grid = Grid {
            size,
            dark: vec![false; size * size],
            function: vec![false; size * size],
        };
        for i in 0..size {
            grid.set(6, i, i % 2 == 0);
            grid.set(i, 6, i % 2 == 0);
        }
        for (row, col) in [(3, 3), (3, size - 4), (size - 4, 3)] {
            grid.finder(row, col);
        }
        // Every pair of centres, but not where a finder pattern sits.
        let centres = ALIGNMENT[version - 1];
        let last = centres.len().saturating_sub(1);
        for (i, &row) in centres.iter().enumerate() {
            for (j, &col) in centres.iter().enumerate() {
                if (i, j) != (0, 0) && (i, j) != (0, last) && (i, j) != (last, 0) {
                    grid.alignment(row, col);
                }
            }
        }
        // Version 7 and up: the version bits in two 6×3 blocks beside the finders.
        if version >= 7 {
            let bits = version_bits(version);
            for i in 0..18 {
                let dark = (bits >> i) & 1 == 1;
                let (near, far) = (i / 3, size - 11 + i % 3);
                grid.set(near, far, dark);
                grid.set(far, near, dark);
            }
        }
        // Format areas reserved now, drawn with the chosen mask; the dark module is fixed.
        grid.format(0);
        grid
    }

    fn set(&mut self, row: usize, col: usize, dark: bool) {
        let i = row * self.size + col;
        self.dark[i] = dark;
        self.function[i] = true;
    }

    /// A finder pattern centred at (`row`, `col`) with its light separator.
    fn finder(&mut self, row: usize, col: usize) {
        for dr in -4i32..=4 {
            for dc in -4i32..=4 {
                let (r, c) = (row as i32 + dr, col as i32 + dc);
                if r < 0 || c < 0 || r >= self.size as i32 || c >= self.size as i32 {
                    continue;
                }
                let ring = dr.abs().max(dc.abs());
                self.set(r as usize, c as usize, ring != 2 && ring != 4);
            }
        }
    }

    fn alignment(&mut self, row: usize, col: usize) {
        for dr in -2i32..=2 {
            for dc in -2i32..=2 {
                let ring = dr.abs().max(dc.abs());
                let (r, c) = ((row as i32 + dr) as usize, (col as i32 + dc) as usize);
                self.set(r, c, ring != 1);
            }
        }
    }

    /// Both copies of the format bits, bit 0 the least significant (as ISO/IEC 18004 places
    /// them), and the dark module.
    fn format(&mut self, mask: usize) {
        let bits = format_bits(mask);
        let bit = |i: usize| (bits >> i) & 1 == 1;
        let size = self.size;
        for i in 0..=5 {
            self.set(i, 8, bit(i));
        }
        self.set(7, 8, bit(6));
        self.set(8, 8, bit(7));
        self.set(8, 7, bit(8));
        for i in 9..15 {
            self.set(8, 14 - i, bit(i));
        }
        for i in 0..8 {
            self.set(8, size - 1 - i, bit(i));
        }
        for i in 8..15 {
            self.set(size - 15 + i, 8, bit(i));
        }
        self.set(size - 8, 8, true);
    }

    /// The codewords' bits, most significant first, in the zigzag of two-module columns from
    /// the bottom right, skipping the vertical timing column; leftover modules stay light.
    fn place(&mut self, codewords: &[u8]) {
        let size = self.size;
        let total = codewords.len() * 8;
        let mut i = 0;
        let mut right = size - 1;
        loop {
            if right == 6 {
                right = 5;
            }
            let upward = (right + 1) & 2 == 0;
            for vert in 0..size {
                let row = if upward { size - 1 - vert } else { vert };
                for col in [right, right - 1] {
                    let at = row * size + col;
                    if !self.function[at] && i < total {
                        self.dark[at] = (codewords[i / 8] >> (7 - i % 8)) & 1 == 1;
                        i += 1;
                    }
                }
            }
            if right < 2 {
                break;
            }
            right -= 2;
        }
    }

    /// Inverts the data modules where `mask`'s condition holds, and draws its format bits.
    fn apply(&mut self, mask: usize) {
        for row in 0..self.size {
            for col in 0..self.size {
                let at = row * self.size + col;
                let (r, c) = (row, col);
                let invert = match mask {
                    0 => (r + c) % 2 == 0,
                    1 => r % 2 == 0,
                    2 => c % 3 == 0,
                    3 => (r + c) % 3 == 0,
                    4 => (r / 2 + c / 3) % 2 == 0,
                    5 => (r * c) % 2 + (r * c) % 3 == 0,
                    6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                    _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                };
                if invert && !self.function[at] {
                    self.dark[at] = !self.dark[at];
                }
            }
        }
        self.format(mask);
    }

    /// The standard's penalty: runs of five or more, 2×2 blocks, finder-like patterns, and the
    /// distance of the dark share from half.
    fn penalty(&self) -> usize {
        let size = self.size;
        let at = |r: usize, c: usize| self.dark[r * size + c];
        let mut score = 0;
        let lines: Vec<Vec<bool>> = (0..size)
            .map(|r| (0..size).map(|c| at(r, c)).collect())
            .chain((0..size).map(|c| (0..size).map(|r| at(r, c)).collect()))
            .collect();
        let pattern = [true, false, true, true, true, false, true];
        for line in &lines {
            let mut run = 1;
            for i in 1..=size {
                if i < size && line[i] == line[i - 1] {
                    run += 1;
                    continue;
                }
                if run >= 5 {
                    score += 3 + (run - 5);
                }
                run = 1;
            }
            // 1:1:3:1:1 with four light modules on one side (outside the code counts as light).
            let light = |i: isize| i < 0 || i >= size as isize || !line[i as usize];
            for start in 0..=size - 7 {
                if line[start..start + 7] != pattern {
                    continue;
                }
                let s = start as isize;
                let before = (s - 4..s).all(light);
                let after = (s + 7..s + 11).all(light);
                if before || after {
                    score += 40;
                }
            }
        }
        for r in 0..size - 1 {
            for c in 0..size - 1 {
                let colour = at(r, c);
                if at(r, c + 1) == colour && at(r + 1, c) == colour && at(r + 1, c + 1) == colour {
                    score += 3;
                }
            }
        }
        let dark = self.dark.iter().filter(|&&d| d).count();
        let total = size * size;
        let k = (dark * 20)
            .abs_diff(total * 10)
            .div_ceil(total)
            .saturating_sub(1);
        score + k * 10
    }
}

/// The code as an inline SVG: one path of unit squares, `fill` attributes only (the CSP allows
/// no `style`), a four-module quiet zone.
pub fn svg(code: &Code, label: &str) -> String {
    let quiet = 4;
    let side = code.size + 2 * quiet;
    let mut path = String::new();
    for row in 0..code.size {
        for col in 0..code.size {
            if code.dark(row, col) {
                path.push_str(&format!("M{},{}h1v1h-1z", col + quiet, row + quiet));
            }
        }
    }
    let label: String = label
        .chars()
        .map(|c| match c {
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '&' => "&amp;".to_owned(),
            '"' => "&quot;".to_owned(),
            c => c.to_string(),
        })
        .collect();
    format!(
        r##"<svg class="qr" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {side} {side}" shape-rendering="crispEdges" role="img" aria-label="{label}"><rect width="{side}" height="{side}" fill="#fff"/><path d="{path}" fill="#000"/></svg>"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bits_match_the_standards_table_for_level_m() {
        // ISO/IEC 18004 table C.1, level M, masks 0 to 7.
        let table = [
            "101010000010010",
            "101000100100101",
            "101111001111100",
            "101101101001011",
            "100010111111001",
            "100000011001110",
            "100111110010111",
            "100101010100000",
        ];
        for (mask, expected) in table.iter().enumerate() {
            assert_eq!(
                format!("{:015b}", format_bits(mask)),
                *expected,
                "mask {mask}"
            );
        }
    }

    #[test]
    fn reed_solomon_parity_matches_the_hello_world_1_m_example() {
        // The widely published 1-M example ("HELLO WORLD" in alphanumeric mode): its 16 data
        // codewords and their 10 error correction codewords.
        let data = [
            32, 91, 11, 120, 209, 114, 220, 77, 67, 64, 236, 17, 236, 17, 236, 17,
        ];
        assert_eq!(
            remainder(&data, &generator(10)),
            [196, 35, 39, 119, 235, 215, 231, 226, 93, 23]
        );
    }

    #[test]
    fn multiplication_is_the_qr_field() {
        assert_eq!(multiply(2, 128), 0x1D);
        assert_eq!(multiply(0x53, 0xCA), multiply(0xCA, 0x53));
        for a in 1..=255u8 {
            assert_eq!(multiply(a, 1), a);
        }
    }

    #[test]
    fn data_codewords_are_mode_length_data_terminator_and_padding() {
        // Byte mode, 2 bytes "AB" in version 1: 0100 00000010 01000001 01000010 0000, then pad.
        let codewords = data_codewords(1, b"AB");
        assert_eq!(&codewords[..4], [0x40, 0x24, 0x14, 0x20]);
        assert_eq!(&codewords[4..8], [0xEC, 0x11, 0xEC, 0x11]);
        assert_eq!(codewords.len(), 16);
    }

    #[test]
    fn the_smallest_version_that_fits_is_used_and_beyond_nine_none() {
        // Byte capacities at level M: 14, 26, 42, 62, 84, 106, 122, 152, 180.
        assert_eq!(encode(&[b'a'; 14]).unwrap().size, 21);
        assert_eq!(encode(&[b'a'; 15]).unwrap().size, 25);
        assert_eq!(encode(&[b'a'; 106]).unwrap().size, 41);
        assert_eq!(encode(&[b'a'; 107]).unwrap().size, 45);
        assert_eq!(encode(&[b'a'; 152]).unwrap().size, 49);
        assert_eq!(encode(&[b'a'; 180]).unwrap().size, 53);
        assert!(encode(&[b'a'; 181]).is_none());
    }

    #[test]
    fn version_bits_match_the_standards_table() {
        // ISO/IEC 18004 table D.1, versions 7 to 9.
        assert_eq!(version_bits(7), 0x07C94);
        assert_eq!(version_bits(8), 0x085BC);
        assert_eq!(version_bits(9), 0x09A99);
    }

    #[test]
    fn function_patterns_sit_where_the_standard_puts_them() {
        let code = encode(b"http://151.217.0.7:7000/").unwrap();
        let size = code.size;
        // Finder corners and their separators.
        for (r, c) in [(0, 0), (0, size - 1), (size - 1, 0)] {
            assert!(code.dark(r, c));
        }
        assert!(!code.dark(7, 7));
        // Timing pattern and the dark module.
        for i in 8..size - 8 {
            assert_eq!(code.dark(6, i), i % 2 == 0);
            assert_eq!(code.dark(i, 6), i % 2 == 0);
        }
        assert!(code.dark(size - 8, 8));
    }

    #[test]
    fn a_lan_address_gives_the_matrix_an_independent_decoder_read() {
        // No published matrix for this string exists to compare with; this one was read back
        // as the same URL by macOS CoreImage's QR detector (the web lane's log, W18), and
        // pins the encoder against regressions.
        let expected = [
            "1111111010000010001111111",
            "1000001011001100001000001",
            "1011101001101111001011101",
            "1011101011000100001011101",
            "1011101001000101001011101",
            "1000001001101000101000001",
            "1111111010101010101111111",
            "0000000010101010000000000",
            "1011011101101000001001011",
            "0011010011000010010000010",
            "1111101011000100010110000",
            "1001000111011111010001100",
            "1000001100110100001110111",
            "0011000010010001011010001",
            "0110001110101100011000110",
            "1001000000001000100001001",
            "0000011111110110111111111",
            "0000000010101111100010001",
            "1111111011111000101011111",
            "1000001010001010100010010",
            "1011101000110000111110001",
            "1011101011001010001110111",
            "1011101011011010001011110",
            "1000001001111101000010100",
            "1111111010111101000111111",
        ];
        let code = encode(b"http://151.217.0.7:7000/").unwrap();
        let rows: Vec<String> = (0..code.size)
            .map(|r| {
                (0..code.size)
                    .map(|c| if code.dark(r, c) { '1' } else { '0' })
                    .collect()
            })
            .collect();
        assert_eq!(rows, expected);
    }

    /// Prints the matrices the manual decode check reads (`cargo test -p web qr::tests::print
    /// -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn print() {
        for text in [
            "http://151.217.0.7:7000/",
            "https://node.congress.example/",
            "A",
            &"v4".repeat(25),
            &"v5".repeat(35),
            &"x".repeat(100),
            &"v7".repeat(60),
            &"v8".repeat(75),
            &"v9".repeat(90),
            "http://151.217.0.7:7000/subscribe?filter=http%3A%2F%2Ffilters-1%3A7005%2Ffilters%2Ftransphobic&key=Q2F0c0FyZUdyZWF0QW5kU29Bcmlz0123456789abcde",
        ] {
            show(text, &encode(text.as_bytes()).unwrap());
        }
        // Every mask once, so each mask's formula is checked by the decoder too.
        for mask in 0..8 {
            let text = format!("mask {mask} http://151.217.0.7:7000/");
            show(&text, &masked(unmasked(text.as_bytes()).unwrap(), mask));
        }
    }

    fn show(text: &str, code: &Code) {
        println!("{text}");
        for r in 0..code.size {
            let line: String = (0..code.size)
                .map(|c| if code.dark(r, c) { '1' } else { '0' })
                .collect();
            println!("{line}");
        }
        println!();
    }
}
