//! TIFF PackBits compression for raster lines (`M 02` mode).
//!
//! Each line is compressed independently: a header byte `n` in `0..=127`
//! copies the next `n + 1` bytes literally; `n` in `-127..=-1` (as `i8`)
//! repeats the next byte `1 − n` times; `-128` is a no-op and never emitted.
//! See `docs/standards/brother-raster.md`.

/// Smallest run worth encoding as a repeat (shorter runs join the literals).
const MIN_RUN: usize = 3;
/// Longest run representable by one repeat header.
const MAX_RUN: usize = 128;
/// Longest literal block representable by one literal header.
const MAX_LITERAL: usize = 128;

/// Compress one raster line with PackBits. The output can be up to slightly
/// larger than the input; a line that does not shrink is sent with
/// `literal_runs`, never as plain bytes.
pub fn pack_bits(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 2);
    let mut i = 0;
    while i < data.len() {
        // Length of the run starting at `i`, capped at MAX_RUN.
        let run = data[i..]
            .iter()
            .take(MAX_RUN)
            .take_while(|&&b| b == data[i])
            .count();
        if run >= MIN_RUN {
            // 1 - run in i8: run 2 -> -1 (repeat 2) ... run 128 -> -127.
            out.push((1i32 - run as i32) as i8 as u8);
            out.push(data[i]);
            i += run;
            continue;
        }
        // Literal block: extend until a long run starts or the block is full.
        let start = i;
        i += run.max(1);
        while i < data.len() && i - start < MAX_LITERAL {
            let next = data[i..]
                .iter()
                .take(MAX_RUN)
                .take_while(|&&b| b == data[i])
                .count();
            if next >= MIN_RUN || i - start + next > MAX_LITERAL {
                break;
            }
            i += next;
        }
        let literal = &data[start..i];
        out.push((literal.len() - 1) as u8);
        out.extend_from_slice(literal);
    }
    out
}

/// Encode a line as literal runs only: each run is at most 128 bytes with
/// header `n - 1`, so the result always decodes to exactly `data`. A line of
/// up to 128 bytes (the 90-byte QL head) is one run of `len + 1` bytes; the
/// 162-byte head is two runs.
pub fn literal_runs(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len().div_ceil(MAX_LITERAL));
    for run in data.chunks(MAX_LITERAL) {
        out.push((run.len() - 1) as u8);
        out.extend_from_slice(run);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference decoder (same semantics as the `reyin-sim` emulator).
    fn unpack_bits(data: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut cursor = 0;
        while cursor < data.len() {
            let header = data[cursor] as i8;
            cursor += 1;
            match header {
                0..=127 => {
                    let count = header as usize + 1;
                    let end = cursor.checked_add(count).ok_or("literal overflow")?;
                    if end > data.len() {
                        return Err("literal run out of bounds".into());
                    }
                    out.extend_from_slice(&data[cursor..end]);
                    cursor = end;
                }
                -127..=-1 => {
                    let count = (1 - i16::from(header)) as usize;
                    let Some(&byte) = data.get(cursor) else {
                        return Err("repeat run out of bounds".into());
                    };
                    out.extend(std::iter::repeat_n(byte, count));
                    cursor += 1;
                }
                -128 => {}
            }
        }
        Ok(out)
    }

    /// Deterministic pseudo-random byte (splitmix64; no external crates).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u8 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 56) as u8
        }
    }

    fn round_trip(data: &[u8]) {
        let packed = pack_bits(data);
        assert!(packed.len() <= data.len() + data.len() / 128 + 2);
        assert_eq!(unpack_bits(&packed).as_deref(), Ok(data));
    }

    #[test]
    fn runs_and_literals() {
        assert_eq!(pack_bits(&[]), Vec::<u8>::new());
        // 128 identical bytes: one repeat header (0x81 = -127) + the byte.
        assert_eq!(pack_bits(&[0x80; 128]), vec![0x81, 0x80]);
        // 129 identical bytes: repeat 128 + literal 1.
        assert_eq!(pack_bits(&[0x80; 129]), vec![0x81, 0x80, 0x00, 0x80]);
        // Literal 3 with no runs: header 2 + 3 bytes (no gain, still valid).
        assert_eq!(pack_bits(&[1, 2, 3]), vec![2, 1, 2, 3]);
        // Two-byte runs stay literal: 0xAA 0xAA 0xBB -> literal 3.
        assert_eq!(pack_bits(&[0xAA, 0xAA, 0xBB]), vec![2, 0xAA, 0xAA, 0xBB]);
        // A long run interrupts a literal block.
        assert_eq!(
            pack_bits(&[1, 2, 0, 0, 0, 0, 3]),
            vec![1, 1, 2, 0xFD, 0, 0, 3]
        );
    }

    #[test]
    fn pseudo_random_inputs_round_trip() {
        let mut rng = Rng(0x0B10_7A11_5EED_u64);
        for len in [1usize, 2, 3, 7, 64, 90, 129, 162, 500] {
            for _ in 0..50 {
                let data: Vec<u8> = (0..len).map(|_| rng.next()).collect();
                round_trip(&data);
            }
        }
    }

    #[test]
    fn structured_inputs_round_trip_and_compress() {
        let mut rng = Rng(42);
        for _ in 0..25 {
            // Blocks of identical bytes with random lengths and values.
            let mut data = Vec::new();
            while data.len() < 400 {
                let run = 1 + (rng.next() % 40) as usize;
                data.extend(std::iter::repeat_n(rng.next(), run));
            }
            round_trip(&data);
        }
        // Worst case for expansion: alternating pairs never form runs.
        let mut alternating = Vec::new();
        for i in 0..162u8 {
            alternating.push(i % 2);
        }
        round_trip(&alternating);
    }

    #[test]
    fn literal_runs_decode_to_the_input() {
        assert_eq!(literal_runs(&[]), Vec::<u8>::new());
        assert_eq!(literal_runs(&[7, 7, 7]), vec![2, 7, 7, 7]);
        for len in [1usize, 90, 128, 129, 162, 256, 300] {
            let data: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
            let packed = literal_runs(&data);
            assert_eq!(packed.len(), len + len.div_ceil(128), "{len}");
            assert_eq!(unpack_bits(&packed).as_deref(), Ok(&data[..]), "{len}");
        }
        // 90 bytes: one literal run of 91 bytes with header 89.
        let packed = literal_runs(&[0xAA; 90]);
        assert_eq!((packed.len(), packed[0]), (91, 89));
    }

    #[test]
    fn solid_rows_compress_below_raw() {
        assert!(pack_bits(&[0xFF; 90]).len() < 90);
        assert!(pack_bits(&[0x00; 162]).len() < 162);
        // A checkerboard row expands; the caller must send it uncompressed.
        let checker: Vec<u8> = (0..90).map(|i| 0xAAu8 >> (i % 2)).collect();
        assert!(pack_bits(&checker).len() >= 90);
    }
}
