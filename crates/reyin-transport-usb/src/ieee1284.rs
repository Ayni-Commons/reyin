/// Decode a USB Printer Class `GET_DEVICE_ID` response.
///
/// The two-byte big-endian length includes the length field itself. The returned
/// string retains the semicolon-delimited IEEE-1284 fields and excludes trailing
/// NUL bytes and padding. Invalid lengths and non-UTF-8 identifiers return `None`.
pub fn parse_ieee1284(bytes: &[u8]) -> Option<String> {
    let declared = usize::from(u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]));
    if declared < 2 || declared > bytes.len() {
        return None;
    }
    let id = std::str::from_utf8(&bytes[2..declared])
        .ok()?
        .trim_end_matches('\0')
        .trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// Return an IEEE-1284 value by long or short key, case-insensitively.
///
/// Both `MODEL`/`MDL` and `COMMAND SET`/`CMD` forms are supported. Keys and
/// values are separated by the first colon; fields end at a semicolon.
pub fn ieee1284_field<'a>(id: &'a str, long: &str, short: &str) -> Option<&'a str> {
    id.split(';').find_map(|field| {
        let (key, value) = field.split_once(':')?;
        let key = key.trim();
        (key.eq_ignore_ascii_case(long) || key.eq_ignore_ascii_case(short)).then(|| value.trim())
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_length_and_fields() {
        let id = b"MFG:Zebra;MDL:ZD421;COMMAND SET:ZPL,EPL;";
        let mut response = vec![0, (id.len() + 2) as u8];
        response.extend_from_slice(id);
        response.extend_from_slice(&[0, 0]);
        let parsed = parse_ieee1284(&response).unwrap();
        assert_eq!(
            ieee1284_field(&parsed, "MANUFACTURER", "MFG"),
            Some("Zebra")
        );
        assert_eq!(ieee1284_field(&parsed, "MODEL", "MDL"), Some("ZD421"));
        assert_eq!(
            ieee1284_field(&parsed, "COMMAND SET", "CMD"),
            Some("ZPL,EPL")
        );
    }

    #[test]
    fn rejects_malformed_lengths_and_utf8() {
        assert_eq!(parse_ieee1284(&[]), None);
        assert_eq!(parse_ieee1284(&[0, 1]), None);
        assert_eq!(parse_ieee1284(&[0, 4, b'A']), None);
        assert_eq!(parse_ieee1284(&[0, 3, 0xff]), None);
    }
}
