//! Capacity table test: the encoder's byte-mode capacities for versions 1–40 at
//! M/Q/H must match the published ISO/IEC 18004 table.
//!
//! Published byte-mode capacities (L, M, Q, H) per version, from the Denso Wave
//! version list (qrcode.com/en/about/version.html) as reproduced by Thonky's QR
//! tutorial (thonky.com/qr-code-tutorial/character-capacities). Spot anchors match
//! docs/standards/qr-code.md: 1-M = 14, 10-M = 213, 40-L = 2953, 40-M = 2331,
//! 40-Q = 1663, 40-H = 1273.

use reyin_qr::{Ecc, capacity_bytes};

/// (L, M, Q, H) byte-mode capacities for versions 1–40.
const PUBLISHED: [(usize, usize, usize, usize); 40] = [
    (17, 14, 11, 7),
    (32, 26, 20, 14),
    (53, 42, 32, 24),
    (78, 62, 46, 34),
    (106, 84, 60, 44),
    (134, 106, 74, 58),
    (154, 122, 86, 64),
    (192, 152, 108, 84),
    (230, 180, 130, 98),
    (271, 213, 151, 119),
    (321, 251, 177, 137),
    (367, 287, 203, 155),
    (425, 331, 241, 177),
    (458, 362, 258, 194),
    (520, 412, 292, 220),
    (586, 450, 322, 250),
    (644, 504, 364, 280),
    (718, 560, 394, 310),
    (792, 624, 442, 338),
    (858, 666, 482, 382),
    (929, 711, 509, 403),
    (1003, 779, 565, 439),
    (1091, 857, 611, 461),
    (1171, 911, 661, 511),
    (1273, 997, 715, 535),
    (1367, 1059, 751, 593),
    (1465, 1125, 805, 625),
    (1528, 1190, 868, 658),
    (1628, 1264, 908, 698),
    (1732, 1370, 982, 742),
    (1840, 1452, 1030, 790),
    (1952, 1538, 1112, 842),
    (2068, 1628, 1168, 898),
    (2188, 1722, 1228, 958),
    (2303, 1809, 1283, 983),
    (2431, 1911, 1351, 1051),
    (2563, 1989, 1423, 1093),
    (2699, 2099, 1499, 1139),
    (2809, 2213, 1579, 1219),
    (2953, 2331, 1663, 1273),
];

#[test]
fn capacity_matches_published_table() {
    for (i, &(_l, m, q, h)) in PUBLISHED.iter().enumerate() {
        let version = (i + 1) as u8;
        assert_eq!(
            capacity_bytes(version, Ecc::M),
            m,
            "v{version} M capacity mismatch"
        );
        assert_eq!(
            capacity_bytes(version, Ecc::Q),
            q,
            "v{version} Q capacity mismatch"
        );
        assert_eq!(
            capacity_bytes(version, Ecc::H),
            h,
            "v{version} H capacity mismatch"
        );
    }
}

#[test]
fn standard_doc_anchors() {
    assert_eq!(capacity_bytes(1, Ecc::M), 14);
    assert_eq!(capacity_bytes(10, Ecc::M), 213);
    assert_eq!(capacity_bytes(40, Ecc::M), 2331);
    assert_eq!(capacity_bytes(40, Ecc::Q), 1663);
    assert_eq!(capacity_bytes(40, Ecc::H), 1273);
}
