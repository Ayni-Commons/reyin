//! Bounded IPP/1.1 and IPP/2.0 message codec.
//!
//! The parser reads only the header, attribute groups and end-of-attributes tag
//! from a bounded buffer; the offset of the remaining document bytes is
//! returned so the server can stream them to core without buffering.
#![forbid(unsafe_code)]

/// Maximum bytes in the attribute section (after the 8-byte header).
pub const MAX_ATTRIBUTE_BYTES: usize = 64 * 1024;
/// Maximum attribute count across all groups.
pub const MAX_ATTRIBUTES: usize = 4096;
/// Maximum collection nesting.
pub const MAX_COLLECTION_DEPTH: usize = 8;
/// Maximum bytes in one attribute value.
pub const MAX_VALUE_BYTES: usize = 32 * 1024;
/// Maximum bytes in one attribute name.
pub const MAX_NAME_BYTES: usize = 255;
/// Maximum groups in one message.
pub const MAX_GROUPS: usize = 16;
/// Maximum value nodes (values plus collection members) in one message.
pub const MAX_VALUES: usize = 8192;

/// Delimiter tag values (RFC 8010 section 3.5.1).
pub mod delimiter {
    /// operation-attributes-tag.
    pub const OPERATION: u8 = 0x01;
    /// job-attributes-tag.
    pub const JOB: u8 = 0x02;
    /// end-of-attributes-tag.
    pub const END: u8 = 0x03;
    /// printer-attributes-tag.
    pub const PRINTER: u8 = 0x04;
    /// unsupported-attributes-tag.
    pub const UNSUPPORTED: u8 = 0x05;
    /// subscription-attributes-tag.
    pub const SUBSCRIPTION: u8 = 0x06;
    /// event-notification-attributes-tag.
    pub const EVENT_NOTIFICATION: u8 = 0x07;
}

/// Value tags used by Reyin (RFC 8010 section 3.5.2).
pub mod value_tag {
    /// unsupported.
    pub const UNSUPPORTED: u8 = 0x10;
    /// unknown.
    pub const UNKNOWN: u8 = 0x12;
    /// no-value.
    pub const NO_VALUE: u8 = 0x13;
    /// integer.
    pub const INTEGER: u8 = 0x21;
    /// boolean.
    pub const BOOLEAN: u8 = 0x22;
    /// enum.
    pub const ENUM: u8 = 0x23;
    /// octetString.
    pub const OCTET_STRING: u8 = 0x30;
    /// dateTime (RFC 2579, 11 bytes).
    pub const DATE_TIME: u8 = 0x31;
    /// resolution.
    pub const RESOLUTION: u8 = 0x32;
    /// rangeOfInteger.
    pub const RANGE_OF_INTEGER: u8 = 0x33;
    /// begCollection.
    pub const BEG_COLLECTION: u8 = 0x34;
    /// textWithLanguage.
    pub const TEXT_WITH_LANGUAGE: u8 = 0x35;
    /// nameWithLanguage.
    pub const NAME_WITH_LANGUAGE: u8 = 0x36;
    /// endCollection.
    pub const END_COLLECTION: u8 = 0x37;
    /// textWithoutLanguage.
    pub const TEXT_WITHOUT_LANGUAGE: u8 = 0x41;
    /// nameWithoutLanguage.
    pub const NAME_WITHOUT_LANGUAGE: u8 = 0x42;
    /// keyword.
    pub const KEYWORD: u8 = 0x44;
    /// uri.
    pub const URI: u8 = 0x45;
    /// uriScheme.
    pub const URI_SCHEME: u8 = 0x46;
    /// charset.
    pub const CHARSET: u8 = 0x47;
    /// naturalLanguage.
    pub const NATURAL_LANGUAGE: u8 = 0x48;
    /// mimeMediaType.
    pub const MIME_MEDIA_TYPE: u8 = 0x49;
    /// memberAttrName (inside a collection).
    pub const MEMBER_ATTR_NAME: u8 = 0x4A;
}

/// IPP version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// IPP/1.1.
    V1_1,
    /// IPP/2.0.
    V2_0,
}
impl Version {
    /// Parse a version from its two bytes.
    pub fn from_bytes(major: u8, minor: u8) -> Result<Self, ParseError> {
        match (major, minor) {
            // RFC 8011 4.1.8: accept any minor version of a supported major.
            (1, _) => Ok(Self::V1_1),
            (2, _) => Ok(Self::V2_0),
            _ => Err(ParseError::UnsupportedVersion(major, minor)),
        }
    }
    fn bytes(self) -> (u8, u8) {
        match self {
            Self::V1_1 => (1, 1),
            Self::V2_0 => (2, 0),
        }
    }
}

/// Attribute group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// operation-attributes.
    Operation,
    /// job-attributes.
    Job,
    /// printer-attributes.
    Printer,
    /// unsupported-attributes.
    Unsupported,
    /// subscription-attributes.
    Subscription,
    /// event-notification-attributes.
    EventNotification,
}
impl Group {
    fn from_delimiter(tag: u8) -> Option<Self> {
        match tag {
            delimiter::OPERATION => Some(Self::Operation),
            delimiter::JOB => Some(Self::Job),
            delimiter::PRINTER => Some(Self::Printer),
            delimiter::UNSUPPORTED => Some(Self::Unsupported),
            delimiter::SUBSCRIPTION => Some(Self::Subscription),
            delimiter::EVENT_NOTIFICATION => Some(Self::EventNotification),
            _ => None,
        }
    }
    fn delimiter(self) -> u8 {
        match self {
            Self::Operation => delimiter::OPERATION,
            Self::Job => delimiter::JOB,
            Self::Printer => delimiter::PRINTER,
            Self::Unsupported => delimiter::UNSUPPORTED,
            Self::Subscription => delimiter::SUBSCRIPTION,
            Self::EventNotification => delimiter::EVENT_NOTIFICATION,
        }
    }
}

/// One IPP attribute value (typed; no untagged byte strings escape the codec).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// unsupported (out-of-band).
    Unsupported,
    /// unknown (out-of-band).
    Unknown,
    /// no-value (out-of-band).
    NoValue,
    /// integer.
    Integer(i32),
    /// boolean.
    Boolean(bool),
    /// enum.
    Enum(i32),
    /// octetString.
    OctetString(Vec<u8>),
    /// dateTime, 11 RFC 2579 bytes.
    DateTime([u8; 11]),
    /// resolution.
    Resolution {
        /// Horizontal resolution.
        x: i32,
        /// Vertical resolution.
        y: i32,
        /// Units (3 = dots per inch).
        units: u8,
    },
    /// rangeOfInteger.
    RangeOfInteger {
        /// Inclusive lower bound.
        low: i32,
        /// Inclusive upper bound.
        high: i32,
    },
    /// textWithLanguage.
    TextWithLanguage {
        /// RFC 3066 language tag.
        language: String,
        /// Text value.
        text: String,
    },
    /// nameWithLanguage.
    NameWithLanguage {
        /// RFC 3066 language tag.
        language: String,
        /// Name value.
        text: String,
    },
    /// textWithoutLanguage.
    TextWithoutLanguage(String),
    /// nameWithoutLanguage.
    NameWithoutLanguage(String),
    /// keyword.
    Keyword(String),
    /// uri.
    Uri(String),
    /// uriScheme.
    UriScheme(String),
    /// charset.
    Charset(String),
    /// naturalLanguage.
    NaturalLanguage(String),
    /// mimeMediaType.
    MimeMediaType(String),
    /// A collection of member attributes (bounded depth).
    Collection(Vec<(String, Value)>),
}
impl Value {
    /// The wire tag this value encodes to.
    pub fn tag(&self) -> u8 {
        match self {
            Self::Unsupported => value_tag::UNSUPPORTED,
            Self::Unknown => value_tag::UNKNOWN,
            Self::NoValue => value_tag::NO_VALUE,
            Self::Integer(_) => value_tag::INTEGER,
            Self::Boolean(_) => value_tag::BOOLEAN,
            Self::Enum(_) => value_tag::ENUM,
            Self::OctetString(_) => value_tag::OCTET_STRING,
            Self::DateTime(_) => value_tag::DATE_TIME,
            Self::Resolution { .. } => value_tag::RESOLUTION,
            Self::RangeOfInteger { .. } => value_tag::RANGE_OF_INTEGER,
            Self::TextWithLanguage { .. } => value_tag::TEXT_WITH_LANGUAGE,
            Self::NameWithLanguage { .. } => value_tag::NAME_WITH_LANGUAGE,
            Self::TextWithoutLanguage(_) => value_tag::TEXT_WITHOUT_LANGUAGE,
            Self::NameWithoutLanguage(_) => value_tag::NAME_WITHOUT_LANGUAGE,
            Self::Keyword(_) => value_tag::KEYWORD,
            Self::Uri(_) => value_tag::URI,
            Self::UriScheme(_) => value_tag::URI_SCHEME,
            Self::Charset(_) => value_tag::CHARSET,
            Self::NaturalLanguage(_) => value_tag::NATURAL_LANGUAGE,
            Self::MimeMediaType(_) => value_tag::MIME_MEDIA_TYPE,
            Self::Collection(_) => value_tag::BEG_COLLECTION,
        }
    }
}

/// One attribute: a name and one or more values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    /// Attribute name.
    pub name: String,
    /// Attribute values in wire order.
    pub values: Vec<Value>,
}

/// A parsed request header/attribute section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Protocol version.
    pub version: Version,
    /// Operation id.
    pub operation: u16,
    /// Request id, echoed in the response.
    pub request_id: u32,
    /// Attribute groups in wire order.
    pub groups: Vec<(Group, Vec<Attribute>)>,
    /// Byte offset where the document data begins.
    pub document_offset: usize,
}

/// A response message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// Protocol version.
    pub version: Version,
    /// Status code.
    pub status: u16,
    /// Request id copied from the request.
    pub request_id: u32,
    /// Attribute groups in wire order.
    pub groups: Vec<(Group, Vec<Attribute>)>,
}

/// Codec failure. Each variant maps to an IPP status code for the response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Input ended before the message did.
    Truncated,
    /// Attribute section exceeds its bound.
    TooLarge,
    /// Too many attributes or groups.
    TooMany,
    /// One value exceeds its bound.
    ValueTooLarge,
    /// Attribute or member name exceeds its bound.
    NameTooLong,
    /// Unknown value tag.
    BadValueTag(u8),
    /// Unknown delimiter tag.
    BadGroup(u8),
    /// Unsupported protocol version.
    UnsupportedVersion(u8, u8),
    /// Collection nesting exceeds the bound.
    DepthExceeded,
    /// Malformed collection encoding.
    BadCollection,
    /// Invalid UTF-8 in a text value.
    BadText,
    /// Attribute name length is not zero where it must be.
    BadNameLength,
    /// The message does not start with the required operation attributes.
    BadOperationAttributes,
}
impl ParseError {
    /// Map to the IPP status code returned to the client.
    pub fn status_code(self) -> u16 {
        match self {
            Self::TooLarge | Self::TooMany | Self::ValueTooLarge | Self::NameTooLong => 0x0409,
            Self::UnsupportedVersion(_, _) => 0x0503,
            _ => 0x0400,
        }
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Cursor<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], ParseError> {
        let end = self.pos.checked_add(count).ok_or(ParseError::Truncated)?;
        if end > self.data.len() {
            return Err(ParseError::Truncated);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, ParseError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, ParseError> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }
    fn u32(&mut self) -> Result<u32, ParseError> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
    fn i32(&mut self) -> Result<i32, ParseError> {
        Ok(self.u32()? as i32)
    }
}

/// Parse the header and attribute section of a request.
pub fn parse_request(input: &[u8]) -> Result<Request, ParseError> {
    let mut cursor = Cursor {
        data: input,
        pos: 0,
    };
    let major = cursor.u8()?;
    let minor = cursor.u8()?;
    let version = Version::from_bytes(major, minor)?;
    let operation = cursor.u16()?;
    let request_id = cursor.u32()?;
    let attribute_start = cursor.pos;
    let mut groups: Vec<(Group, Vec<Attribute>)> = Vec::new();
    let mut count = 0usize;
    let mut values = 0usize;
    loop {
        let tag = cursor.u8()?;
        if tag == delimiter::END {
            break;
        }
        let Some(group) = Group::from_delimiter(tag) else {
            return Err(ParseError::BadGroup(tag));
        };
        if groups.len() >= MAX_GROUPS {
            return Err(ParseError::TooMany);
        }
        let attributes = parse_attributes(&mut cursor, attribute_start, &mut count, &mut values)?;
        if cursor.pos.saturating_sub(attribute_start) > MAX_ATTRIBUTE_BYTES {
            return Err(ParseError::TooLarge);
        }
        groups.push((group, attributes));
    }
    let consumed = cursor.pos.saturating_sub(attribute_start);
    if consumed > MAX_ATTRIBUTE_BYTES {
        return Err(ParseError::TooLarge);
    }
    let request = Request {
        version,
        operation,
        request_id,
        groups,
        document_offset: cursor.pos,
    };
    request.validate_operation_attributes()?;
    Ok(request)
}

fn parse_attributes(
    cursor: &mut Cursor<'_>,
    attribute_start: usize,
    count: &mut usize,
    values: &mut usize,
) -> Result<Vec<Attribute>, ParseError> {
    let mut attributes: Vec<Attribute> = Vec::new();
    loop {
        if cursor.pos.saturating_sub(attribute_start) > MAX_ATTRIBUTE_BYTES {
            return Err(ParseError::TooLarge);
        }
        let next = cursor
            .data
            .get(cursor.pos)
            .copied()
            .ok_or(ParseError::Truncated)?;
        if next == delimiter::END || Group::from_delimiter(next).is_some() {
            break;
        }
        let tag = cursor.u8()?;
        if tag == value_tag::MEMBER_ATTR_NAME || tag == value_tag::END_COLLECTION {
            return Err(ParseError::BadCollection);
        }
        let name_len = cursor.u16()? as usize;
        if name_len == 0 {
            let Some(last) = attributes.last_mut() else {
                return Err(ParseError::BadNameLength);
            };
            if last.values.first().map(Value::tag) != Some(tag) {
                return Err(ParseError::BadValueTag(tag));
            }
            last.values.push(parse_value(cursor, tag, 0, values)?);
        } else {
            if name_len > MAX_NAME_BYTES {
                return Err(ParseError::NameTooLong);
            }
            let bytes = cursor.take(name_len)?;
            let name = std::str::from_utf8(bytes)
                .map(str::to_owned)
                .map_err(|_| ParseError::BadText)?;
            let value = parse_value(cursor, tag, 0, values)?;
            *count = count.checked_add(1).ok_or(ParseError::TooMany)?;
            if *count > MAX_ATTRIBUTES {
                return Err(ParseError::TooMany);
            }
            attributes.push(Attribute {
                name,
                values: vec![value],
            });
        }
    }
    Ok(attributes)
}

fn read_string(cursor: &mut Cursor<'_>) -> Result<String, ParseError> {
    let len = cursor.u16()? as usize;
    if len > MAX_VALUE_BYTES {
        return Err(ParseError::ValueTooLarge);
    }
    read_text(cursor, len)
}

fn read_text(cursor: &mut Cursor<'_>, len: usize) -> Result<String, ParseError> {
    let bytes = cursor.take(len)?;
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| ParseError::BadText)
}

fn parse_value(
    cursor: &mut Cursor<'_>,
    tag: u8,
    depth: usize,
    values: &mut usize,
) -> Result<Value, ParseError> {
    *values = (*values).checked_add(1).ok_or(ParseError::TooMany)?;
    if *values > MAX_VALUES {
        return Err(ParseError::TooMany);
    }
    let len = cursor.u16()? as usize;
    if len > MAX_VALUE_BYTES {
        return Err(ParseError::ValueTooLarge);
    }
    match tag {
        value_tag::UNSUPPORTED => {
            cursor.take(len)?;
            if len != 0 {
                return Err(ParseError::BadValueTag(tag));
            }
            Ok(Value::Unsupported)
        }
        value_tag::UNKNOWN => {
            cursor.take(len)?;
            if len != 0 {
                return Err(ParseError::BadValueTag(tag));
            }
            Ok(Value::Unknown)
        }
        value_tag::NO_VALUE => {
            cursor.take(len)?;
            if len != 0 {
                return Err(ParseError::BadValueTag(tag));
            }
            Ok(Value::NoValue)
        }
        value_tag::INTEGER | value_tag::ENUM => {
            if len != 4 {
                return Err(ParseError::BadValueTag(tag));
            }
            let value = cursor.i32()?;
            Ok(if tag == value_tag::INTEGER {
                Value::Integer(value)
            } else {
                Value::Enum(value)
            })
        }
        value_tag::BOOLEAN => {
            if len != 1 {
                return Err(ParseError::BadValueTag(tag));
            }
            match cursor.u8()? {
                0 => Ok(Value::Boolean(false)),
                1 => Ok(Value::Boolean(true)),
                _ => Err(ParseError::BadValueTag(tag)),
            }
        }
        value_tag::OCTET_STRING => Ok(Value::OctetString(cursor.take(len)?.to_vec())),
        value_tag::DATE_TIME => {
            if len != 11 {
                return Err(ParseError::BadValueTag(tag));
            }
            let mut bytes = [0u8; 11];
            bytes.copy_from_slice(cursor.take(11)?);
            Ok(Value::DateTime(bytes))
        }
        value_tag::RESOLUTION => {
            if len != 9 {
                return Err(ParseError::BadValueTag(tag));
            }
            Ok(Value::Resolution {
                x: cursor.i32()?,
                y: cursor.i32()?,
                units: cursor.u8()?,
            })
        }
        value_tag::RANGE_OF_INTEGER => {
            if len != 8 {
                return Err(ParseError::BadValueTag(tag));
            }
            Ok(Value::RangeOfInteger {
                low: cursor.i32()?,
                high: cursor.i32()?,
            })
        }
        value_tag::TEXT_WITH_LANGUAGE | value_tag::NAME_WITH_LANGUAGE => {
            let language = read_string(cursor)?;
            let text = read_string(cursor)?;
            let consumed = language.len() + text.len() + 4;
            if consumed != len {
                return Err(ParseError::BadValueTag(tag));
            }
            Ok(if tag == value_tag::TEXT_WITH_LANGUAGE {
                Value::TextWithLanguage { language, text }
            } else {
                Value::NameWithLanguage { language, text }
            })
        }
        value_tag::TEXT_WITHOUT_LANGUAGE => Ok(Value::TextWithoutLanguage(read_text(cursor, len)?)),
        value_tag::NAME_WITHOUT_LANGUAGE => Ok(Value::NameWithoutLanguage(read_text(cursor, len)?)),
        value_tag::KEYWORD => Ok(Value::Keyword(read_text(cursor, len)?)),
        value_tag::URI => Ok(Value::Uri(read_text(cursor, len)?)),
        value_tag::URI_SCHEME => Ok(Value::UriScheme(read_text(cursor, len)?)),
        value_tag::CHARSET => Ok(Value::Charset(read_text(cursor, len)?)),
        value_tag::NATURAL_LANGUAGE => Ok(Value::NaturalLanguage(read_text(cursor, len)?)),
        value_tag::MIME_MEDIA_TYPE => Ok(Value::MimeMediaType(read_text(cursor, len)?)),
        value_tag::BEG_COLLECTION => {
            if depth >= MAX_COLLECTION_DEPTH {
                return Err(ParseError::DepthExceeded);
            }
            if len != 0 {
                return Err(ParseError::BadCollection);
            }
            parse_collection(cursor, depth + 1, values)
        }
        other => Err(ParseError::BadValueTag(other)),
    }
}

fn parse_collection(
    cursor: &mut Cursor<'_>,
    depth: usize,
    values: &mut usize,
) -> Result<Value, ParseError> {
    let mut members = Vec::new();
    loop {
        let tag = cursor.u8()?;
        match tag {
            value_tag::END_COLLECTION => {
                let name_len = cursor.u16()?;
                let value_len = cursor.u16()?;
                if name_len != 0 || value_len != 0 {
                    return Err(ParseError::BadCollection);
                }
                return Ok(Value::Collection(members));
            }
            value_tag::MEMBER_ATTR_NAME => {
                let name_len = cursor.u16()?;
                if name_len != 0 {
                    return Err(ParseError::BadCollection);
                }
                let value_len = cursor.u16()? as usize;
                if value_len > MAX_NAME_BYTES {
                    return Err(ParseError::NameTooLong);
                }
                let name = cursor.take(value_len)?;
                let name = std::str::from_utf8(name)
                    .map(str::to_owned)
                    .map_err(|_| ParseError::BadText)?;
                let value_tag = cursor.u8()?;
                if value_tag == value_tag::END_COLLECTION
                    || value_tag == value_tag::MEMBER_ATTR_NAME
                {
                    return Err(ParseError::BadCollection);
                }
                let value_name_len = cursor.u16()?;
                if value_name_len != 0 {
                    return Err(ParseError::BadCollection);
                }
                let value = parse_value(cursor, value_tag, depth, values)?;
                members.push((name, value));
                if members.len() > MAX_ATTRIBUTES {
                    return Err(ParseError::TooMany);
                }
            }
            other => return Err(ParseError::BadValueTag(other)),
        }
    }
}

impl Request {
    /// Enforce RFC 8010 section 4.1.4: the first group is operation attributes
    /// and the first two attributes are attributes-charset and
    /// attributes-natural-language.
    pub fn validate_operation_attributes(&self) -> Result<(), ParseError> {
        let Some((Group::Operation, attributes)) = self.groups.first() else {
            return Err(ParseError::BadOperationAttributes);
        };
        let charset = attributes
            .first()
            .ok_or(ParseError::BadOperationAttributes)?;
        if charset.name != "attributes-charset"
            || !matches!(charset.values.as_slice(), [Value::Charset(value)] if value.eq_ignore_ascii_case("utf-8"))
        {
            return Err(ParseError::BadOperationAttributes);
        }
        let language = attributes
            .get(1)
            .ok_or(ParseError::BadOperationAttributes)?;
        if language.name != "attributes-natural-language"
            || !matches!(language.values.as_slice(), [Value::NaturalLanguage(_)])
        {
            return Err(ParseError::BadOperationAttributes);
        }
        let has_target = attributes.iter().any(|attribute| {
            (attribute.name == "printer-uri" || attribute.name == "job-uri")
                && matches!(attribute.values.first(), Some(Value::Uri(_)))
        });
        if !has_target {
            return Err(ParseError::BadOperationAttributes);
        }
        Ok(())
    }
}

fn write_name(out: &mut Vec<u8>, name: &str) -> Result<(), ParseError> {
    if name.len() > MAX_NAME_BYTES {
        return Err(ParseError::NameTooLong);
    }
    let len = u16::try_from(name.len()).map_err(|_| ParseError::NameTooLong)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(name.as_bytes());
    Ok(())
}

fn write_string(out: &mut Vec<u8>, text: &str) -> Result<(), ParseError> {
    let len = u16::try_from(text.len()).map_err(|_| ParseError::ValueTooLarge)?;
    if text.len() > MAX_VALUE_BYTES {
        return Err(ParseError::ValueTooLarge);
    }
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

fn write_value(out: &mut Vec<u8>, value: &Value, depth: usize) -> Result<(), ParseError> {
    match value {
        Value::Unsupported | Value::Unknown | Value::NoValue => {
            out.extend_from_slice(&0u16.to_be_bytes());
        }
        Value::Integer(value) | Value::Enum(value) => {
            out.extend_from_slice(&4u16.to_be_bytes());
            out.extend_from_slice(&value.to_be_bytes());
        }
        Value::Boolean(value) => {
            out.extend_from_slice(&1u16.to_be_bytes());
            out.push(u8::from(*value));
        }
        Value::OctetString(bytes) => {
            if bytes.len() > MAX_VALUE_BYTES {
                return Err(ParseError::ValueTooLarge);
            }
            let len = u16::try_from(bytes.len()).map_err(|_| ParseError::ValueTooLarge)?;
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(bytes);
        }
        Value::DateTime(bytes) => {
            out.extend_from_slice(&11u16.to_be_bytes());
            out.extend_from_slice(bytes);
        }
        Value::Resolution { x, y, units } => {
            out.extend_from_slice(&9u16.to_be_bytes());
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
            out.push(*units);
        }
        Value::RangeOfInteger { low, high } => {
            out.extend_from_slice(&8u16.to_be_bytes());
            out.extend_from_slice(&low.to_be_bytes());
            out.extend_from_slice(&high.to_be_bytes());
        }
        Value::TextWithLanguage { language, text } => {
            let len = language
                .len()
                .checked_add(text.len())
                .and_then(|n| n.checked_add(4))
                .ok_or(ParseError::ValueTooLarge)?;
            let len = u16::try_from(len).map_err(|_| ParseError::ValueTooLarge)?;
            out.extend_from_slice(&len.to_be_bytes());
            write_string(out, language)?;
            write_string(out, text)?;
        }
        Value::NameWithLanguage { language, text } => {
            let len = language
                .len()
                .checked_add(text.len())
                .and_then(|n| n.checked_add(4))
                .ok_or(ParseError::ValueTooLarge)?;
            let len = u16::try_from(len).map_err(|_| ParseError::ValueTooLarge)?;
            out.extend_from_slice(&len.to_be_bytes());
            write_string(out, language)?;
            write_string(out, text)?;
        }
        Value::TextWithoutLanguage(text)
        | Value::NameWithoutLanguage(text)
        | Value::Keyword(text)
        | Value::Uri(text)
        | Value::UriScheme(text)
        | Value::Charset(text)
        | Value::NaturalLanguage(text)
        | Value::MimeMediaType(text) => write_string(out, text)?,
        Value::Collection(members) => {
            if depth >= MAX_COLLECTION_DEPTH {
                return Err(ParseError::DepthExceeded);
            }
            out.extend_from_slice(&0u16.to_be_bytes());
            for (name, member) in members {
                out.push(value_tag::MEMBER_ATTR_NAME);
                out.extend_from_slice(&0u16.to_be_bytes());
                let len = u16::try_from(name.len()).map_err(|_| ParseError::NameTooLong)?;
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(name.as_bytes());
                out.push(member.tag());
                out.extend_from_slice(&0u16.to_be_bytes());
                write_value(out, member, depth + 1)?;
            }
            out.push(value_tag::END_COLLECTION);
            out.extend_from_slice(&0u16.to_be_bytes());
            out.extend_from_slice(&0u16.to_be_bytes());
        }
    }
    Ok(())
}

fn write_attributes(out: &mut Vec<u8>, attributes: &[Attribute]) -> Result<(), ParseError> {
    for attribute in attributes {
        if attribute.name.is_empty() || attribute.name.len() > MAX_NAME_BYTES {
            return Err(ParseError::NameTooLong);
        }
        let Some((first, rest)) = attribute.values.split_first() else {
            return Err(ParseError::BadValueTag(0));
        };
        out.push(first.tag());
        write_name(out, &attribute.name)?;
        write_value(out, first, 0)?;
        for value in rest {
            if value.tag() != first.tag() {
                return Err(ParseError::BadValueTag(value.tag()));
            }
            out.push(value.tag());
            out.extend_from_slice(&0u16.to_be_bytes());
            write_value(out, value, 0)?;
        }
    }
    Ok(())
}

fn write_groups(out: &mut Vec<u8>, groups: &[(Group, Vec<Attribute>)]) -> Result<(), ParseError> {
    let mut total = 0usize;
    for (group, attributes) in groups {
        out.push(group.delimiter());
        let before = out.len();
        write_attributes(out, attributes)?;
        total = total
            .checked_add(out.len() - before)
            .ok_or(ParseError::TooLarge)?;
        if total > MAX_ATTRIBUTE_BYTES {
            return Err(ParseError::TooLarge);
        }
    }
    out.push(delimiter::END);
    Ok(())
}

/// Encode a request. The caller appends document data after the returned bytes.
pub fn encode_request(request: &Request) -> Result<Vec<u8>, ParseError> {
    let mut out = Vec::new();
    let (major, minor) = request.version.bytes();
    out.push(major);
    out.push(minor);
    out.extend_from_slice(&request.operation.to_be_bytes());
    out.extend_from_slice(&request.request_id.to_be_bytes());
    write_groups(&mut out, &request.groups)?;
    Ok(out)
}

/// Encode a response (no document data is allowed in IPP responses).
pub fn encode_response(response: &Response) -> Result<Vec<u8>, ParseError> {
    let mut out = Vec::new();
    let (major, minor) = response.version.bytes();
    out.push(major);
    out.push(minor);
    out.extend_from_slice(&response.status.to_be_bytes());
    out.extend_from_slice(&response.request_id.to_be_bytes());
    write_groups(&mut out, &response.groups)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn operation(attributes: Vec<Attribute>) -> Vec<(Group, Vec<Attribute>)> {
        let charset = Attribute {
            name: "attributes-charset".into(),
            values: vec![Value::Charset("utf-8".into())],
        };
        let language = Attribute {
            name: "attributes-natural-language".into(),
            values: vec![Value::NaturalLanguage("en".into())],
        };
        let mut all = vec![charset, language];
        if !attributes
            .iter()
            .any(|attribute| attribute.name == "printer-uri" || attribute.name == "job-uri")
        {
            all.push(Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            });
        }
        all.extend(attributes);
        vec![(Group::Operation, all)]
    }

    #[test]
    fn request_roundtrip_preserves_attributes_and_document_offset() {
        let mut groups = operation(vec![
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print/zpl".into())],
            },
            Attribute {
                name: "requesting-user-name".into(),
                values: vec![Value::NameWithoutLanguage("alice".into())],
            },
            Attribute {
                name: "copies".into(),
                values: vec![Value::Integer(2), Value::Integer(3)],
            },
            Attribute {
                name: "requested-attributes".into(),
                values: vec![
                    Value::Keyword("all".into()),
                    Value::Keyword("job-template".into()),
                ],
            },
        ]);
        groups.push((
            Group::Job,
            vec![Attribute {
                name: "job-name".into(),
                values: vec![Value::NameWithoutLanguage("test".into())],
            }],
        ));
        let request = Request {
            version: Version::V2_0,
            operation: 0x0002,
            request_id: 42,
            groups,
            document_offset: 0,
        };
        let mut encoded = encode_request(&request).unwrap();
        let offset = encoded.len();
        encoded.extend_from_slice(b"document-bytes");
        let parsed = parse_request(&encoded);
        assert!(
            parsed.is_ok(),
            "bytes={:02x?} err={:?}",
            encoded,
            parsed.as_ref().err()
        );
        let parsed = parsed.unwrap();
        assert_eq!(parsed.version, Version::V2_0);
        assert_eq!(parsed.operation, 0x0002);
        assert_eq!(parsed.request_id, 42);
        assert_eq!(parsed.groups, request.groups);
        assert_eq!(parsed.document_offset, offset);
        assert_eq!(&encoded[parsed.document_offset..], b"document-bytes");
    }

    #[test]
    fn collection_roundtrip_and_depth_bound() {
        let nested = Value::Collection(vec![(
            "media-size".into(),
            Value::Collection(vec![("x-dimension".into(), Value::Integer(4000))]),
        )]);
        let groups = operation(vec![Attribute {
            name: "media-col".into(),
            values: vec![nested.clone()],
        }]);
        let request = Request {
            version: Version::V1_1,
            operation: 0x0002,
            request_id: 1,
            groups,
            document_offset: 0,
        };
        let encoded = encode_request(&request).unwrap();
        assert_eq!(parse_request(&encoded).unwrap().groups, request.groups);

        // Nine nested collections exceed MAX_COLLECTION_DEPTH.
        let mut value = Value::Integer(1);
        for _ in 0..9 {
            value = Value::Collection(vec![("m".into(), value)]);
        }
        let request = Request {
            version: Version::V1_1,
            operation: 0x0002,
            request_id: 1,
            groups: operation(vec![Attribute {
                name: "deep".into(),
                values: vec![value],
            }]),
            document_offset: 0,
        };
        assert_eq!(encode_request(&request), Err(ParseError::DepthExceeded));
    }

    #[test]
    fn a_target_uri_is_required() {
        let groups = vec![(
            Group::Operation,
            vec![
                Attribute {
                    name: "attributes-charset".into(),
                    values: vec![Value::Charset("utf-8".into())],
                },
                Attribute {
                    name: "attributes-natural-language".into(),
                    values: vec![Value::NaturalLanguage("en".into())],
                },
            ],
        )];
        let request = Request {
            version: Version::V2_0,
            operation: 0x0002,
            request_id: 1,
            groups,
            document_offset: 0,
        };
        assert!(matches!(
            request.validate_operation_attributes(),
            Err(ParseError::BadOperationAttributes)
        ));
    }

    #[test]
    fn typed_values_roundtrip() {
        let groups = operation(vec![Attribute {
            name: "values".into(),
            values: vec![
                Value::Boolean(true),
                Value::Enum(3),
                Value::OctetString(vec![1, 2, 3]),
                Value::DateTime([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
                Value::Resolution {
                    x: 300,
                    y: 300,
                    units: 3,
                },
                Value::RangeOfInteger { low: 1, high: 9 },
                Value::TextWithoutLanguage("text".into()),
                Value::TextWithLanguage {
                    language: "en".into(),
                    text: "text".into(),
                },
                Value::NameWithLanguage {
                    language: "en".into(),
                    text: "name".into(),
                },
                Value::UriScheme("ipp".into()),
                Value::MimeMediaType("application/ipp".into()),
                Value::NoValue,
                Value::Unknown,
                Value::Unsupported,
            ],
        }]);
        // Multi-valued attributes must share one tag on the wire; split here.
        let mut encoded = Vec::new();
        let charset = Attribute {
            name: "attributes-charset".into(),
            values: vec![Value::Charset("utf-8".into())],
        };
        let language = Attribute {
            name: "attributes-natural-language".into(),
            values: vec![Value::NaturalLanguage("en".into())],
        };
        let request = Request {
            version: Version::V2_0,
            operation: 0x000B,
            request_id: 7,
            groups: vec![(Group::Operation, vec![charset, language])],
            document_offset: 0,
        };
        encoded.extend(encode_request(&request).unwrap());
        // Each tag must be encoded in its own attribute to keep names unique.
        let tags: Vec<Value> = groups[0].1[2].values.clone();
        for (index, value) in tags.into_iter().enumerate() {
            let single = Request {
                version: Version::V2_0,
                operation: 0x0002,
                request_id: 1,
                groups: operation(vec![Attribute {
                    name: format!("value-{index}"),
                    values: vec![value],
                }]),
                document_offset: 0,
            };
            let bytes = encode_request(&single).unwrap();
            assert_eq!(parse_request(&bytes).unwrap().groups, single.groups);
        }
    }

    #[test]
    fn limits_reject_before_unbounded_work() {
        let mut request = Request {
            version: Version::V2_0,
            operation: 0x0002,
            request_id: 1,
            groups: operation(vec![Attribute {
                name: "big".into(),
                values: vec![Value::OctetString(vec![0; MAX_VALUE_BYTES + 1])],
            }]),
            document_offset: 0,
        };
        assert_eq!(encode_request(&request), Err(ParseError::ValueTooLarge));
        request.groups = operation(vec![Attribute {
            name: "x".repeat(MAX_NAME_BYTES + 1),
            values: vec![Value::NoValue],
        }]);
        assert_eq!(encode_request(&request), Err(ParseError::NameTooLong));

        let mut encoded = encode_request(&Request {
            version: Version::V2_0,
            operation: 0x0002,
            request_id: 1,
            groups: operation(vec![]),
            document_offset: 0,
        })
        .unwrap();
        encoded[0] = 9;
        assert_eq!(
            parse_request(&encoded),
            Err(ParseError::UnsupportedVersion(9, 0))
        );

        let truncated = [2u8, 0, 0];
        assert_eq!(parse_request(&truncated), Err(ParseError::Truncated));
    }

    #[test]
    fn required_operation_attributes_are_enforced() {
        let groups = vec![(
            Group::Operation,
            vec![Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://x".into())],
            }],
        )];
        let request = Request {
            version: Version::V2_0,
            operation: 2,
            request_id: 1,
            groups,
            document_offset: 0,
        };
        let bytes = encode_request(&request).unwrap();
        assert_eq!(
            parse_request(&bytes),
            Err(ParseError::BadOperationAttributes)
        );
    }

    #[test]
    fn error_status_codes_are_fixed() {
        assert_eq!(ParseError::TooLarge.status_code(), 0x0409);
        assert_eq!(ParseError::TooMany.status_code(), 0x0409);
        assert_eq!(ParseError::UnsupportedVersion(3, 0).status_code(), 0x0503);
        assert_eq!(ParseError::BadValueTag(0x99).status_code(), 0x0400);
    }

    #[test]
    fn response_roundtrip_and_group_sequence() {
        let response = Response {
            version: Version::V2_0,
            status: 0x0000,
            request_id: 9,
            groups: vec![(
                Group::Operation,
                vec![Attribute {
                    name: "attributes-charset".into(),
                    values: vec![Value::Charset("utf-8".into())],
                }],
            )],
        };
        let bytes = encode_response(&response).unwrap();
        let mut cursor = Cursor {
            data: &bytes,
            pos: 0,
        };
        assert_eq!(cursor.u8().unwrap(), 2);
        assert_eq!(cursor.u8().unwrap(), 0);
        assert_eq!(cursor.u16().unwrap(), 0x0000);
        assert_eq!(cursor.u32().unwrap(), 9);
        assert_eq!(cursor.u8().unwrap(), delimiter::OPERATION);
        assert_eq!(bytes.last().copied(), Some(delimiter::END));
    }
    #[test]
    fn repeated_values_are_bounded_before_allocation() {
        let mut body = Vec::new();
        body.extend_from_slice(&[2, 0]);
        body.extend_from_slice(&0x0002u16.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
        body.push(delimiter::OPERATION);
        let mut attribute = |tag: u8, name: &[u8], value: &[u8]| {
            body.push(tag);
            body.extend_from_slice(&(name.len() as u16).to_be_bytes());
            body.extend_from_slice(name);
            body.extend_from_slice(&(value.len() as u16).to_be_bytes());
            body.extend_from_slice(value);
        };
        attribute(value_tag::CHARSET, b"attributes-charset", b"utf-8");
        attribute(
            value_tag::NATURAL_LANGUAGE,
            b"attributes-natural-language",
            b"en",
        );
        for _ in 0..(MAX_VALUES + 1) {
            body.push(value_tag::NATURAL_LANGUAGE);
            body.extend_from_slice(&0u16.to_be_bytes());
            body.extend_from_slice(&0u16.to_be_bytes());
        }
        body.push(delimiter::END);
        assert!(matches!(
            crate::codec::parse_request(&body),
            Err(ParseError::TooMany)
        ));
    }
}
