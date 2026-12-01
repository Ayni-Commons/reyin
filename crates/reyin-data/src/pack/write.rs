//! Canonical bytes of a pack (LP-001, LP-601): UTF-8 without BOM, two-space
//! indentation, LF, one trailing LF, keys in schema order, defaults written
//! explicitly, absent optional fields omitted, no `x-` fields. The text is
//! only escaped, never interpreted.

use sha2::{Digest, Sha256};

use crate::mapping::ColumnRef;
use crate::pack::error::PackError;
use crate::pack::model::*;
use crate::pack::parse;
use crate::preset::MigrateCtx;
use crate::preset::{inline_list, object, quote, write_binding, write_column, write_source_fields};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn write_scalar(s: &Scalar) -> String {
    match s {
        Scalar::Text(t) => quote(t),
        Scalar::Int(n) => n.to_string(),
        Scalar::Bool(b) => b.to_string(),
    }
}

fn write_cond(c: &PackCondition) -> String {
    match c {
        PackCondition::All(v) => format!(
            "{{ \"all\": [{}] }}",
            v.iter().map(write_cond).collect::<Vec<_>>().join(", ")
        ),
        PackCondition::Any(v) => format!(
            "{{ \"any\": [{}] }}",
            v.iter().map(write_cond).collect::<Vec<_>>().join(", ")
        ),
        PackCondition::Not(x) => format!("{{ \"not\": {} }}", write_cond(x)),
        PackCondition::Exists { key } => {
            format!("{{ \"exists\": {} }}", quote(&format!("value.{key}")))
        }
        PackCondition::Compare { op, key, operand } => {
            let value = match operand {
                Operand::Scalar(s) => write_scalar(s),
                Operand::List(l) => format!(
                    "[{}]",
                    l.iter().map(write_scalar).collect::<Vec<_>>().join(", ")
                ),
            };
            format!(
                "{{ \"op\": \"{}\", \"path\": {}, \"value\": {} }}",
                op.as_str(),
                quote(&format!("value.{key}")),
                value
            )
        }
        PackCondition::NonEmpty(col) => format!("{{ \"nonEmpty\": {} }}", write_column(col)),
        PackCondition::Empty(col) => format!("{{ \"empty\": {} }}", write_column(col)),
    }
}

fn write_copies(c: &CopiesRule) -> String {
    match c {
        CopiesRule::Const(n) => format!("{{ \"const\": {n} }}"),
        CopiesRule::Column {
            column,
            default,
            max,
        } => {
            let mut f = vec![format!("\"column\": {}", write_column(column))];
            if let Some(d) = default {
                f.push(format!("\"default\": {d}"));
            }
            f.push(format!("\"max\": {max}"));
            format!("{{ {} }}", f.join(", "))
        }
    }
}

fn write_member_binding(b: &MemberBinding, grouped: bool) -> String {
    let s = write_binding(&b.binding);
    if !grouped {
        return s;
    }
    let scope = match b.scope {
        Scope::Group => "group",
        Scope::Line => "line",
    };
    // `write_binding` ends with " }"; the scope is the last field.
    let body = s.strip_suffix(" }").unwrap_or(&s);
    format!("{body}, \"scope\": \"{scope}\" }}")
}

fn write_const(v: &ConstValue) -> String {
    match v {
        ConstValue::Text(t) => quote(t),
        ConstValue::Int(n) => n.to_string(),
        ConstValue::Bool(b) => b.to_string(),
    }
}

fn write_member(m: &PackMember, grouped: bool) -> String {
    let mut f = vec![
        format!("\"id\": {}", quote(&m.id)),
        format!("\"title\": {}", quote(&m.title)),
        format!("\"required\": {}", m.required),
    ];
    let mut t = vec![format!("\"id\": {}", quote(&m.template.id))];
    if let Some(d) = &m.template.variables_digest {
        t.push(format!("\"variablesDigest\": {}", quote(d)));
    }
    f.push(format!("\"template\": {{ {} }}", t.join(", ")));
    f.push(format!("\"printerRole\": {}", quote(&m.printer_role)));
    f.push(format!("\"repeat\": \"{}\"", m.repeat.as_str()));
    if let Some(c) = &m.include {
        f.push(format!("\"include\": {}", write_cond(c)));
    }
    f.push(format!("\"copies\": {}", write_copies(&m.copies)));
    if m.columns.is_empty() {
        f.push("\"columns\": []".to_owned());
    } else {
        let rows: Vec<String> = m
            .columns
            .iter()
            .map(|b| format!("        {}", write_member_binding(b, grouped)))
            .collect();
        f.push(format!("\"columns\": [\n{}\n      ]", rows.join(",\n")));
    }
    if !m.prompts.is_empty() {
        let items: Vec<String> = m
            .prompts
            .iter()
            .map(|p| {
                format!(
                    "{{ \"key\": {}, \"label\": {} }}",
                    quote(&p.key),
                    quote(&p.label)
                )
            })
            .collect();
        f.push(format!("\"prompts\": [{}]", items.join(", ")));
    }
    if !m.constants.is_empty() {
        let items: Vec<String> = m
            .constants
            .iter()
            .map(|(k, v)| format!("{}: {}", quote(k), write_const(v)))
            .collect();
        f.push(format!("\"constants\": {{ {} }}", items.join(", ")));
    }
    object("    ", &f)
}

fn write_cols(cols: &[ColumnRef]) -> String {
    format!(
        "[{}]",
        cols.iter().map(write_column).collect::<Vec<_>>().join(", ")
    )
}

impl LabelPack {
    /// Parse a pack file (version 1) strictly: bounded, no duplicate keys,
    /// unknown fields rejected, every string checked for forbidden characters
    /// and key material (LP-828). A UTF-8 BOM at offset 0 is accepted. Reading
    /// never rewrites a file.
    ///
    /// ```
    /// use reyin_data::pack::LabelPack;
    /// let bytes = br#"{
    ///   "format": "reyin-label-pack",
    ///   "version": 1,
    ///   "id": "one-label",
    ///   "name": "One label",
    ///   "created": "2026-11-18T00:00:00Z",
    ///   "updated": "2026-11-18T00:00:00Z",
    ///   "source": {
    ///     "format": "any",
    ///     "header": "present",
    ///     "skipRows": 0,
    ///     "ragged": "error",
    ///     "hiddenRows": "keep"
    ///   },
    ///   "data": {
    ///     "shape": "rows",
    ///     "order": "member",
    ///     "onInvalid": "skipGroup"
    ///   },
    ///   "members": [
    ///     {
    ///       "id": "label",
    ///       "title": "Label",
    ///       "required": true,
    ///       "template": { "id": "tpl-label" },
    ///       "printerRole": "default",
    ///       "repeat": "perRow",
    ///       "copies": { "const": 1 },
    ///       "columns": [
    ///         { "key": "name", "column": { "by-header": "name" }, "trim": false }
    ///       ]
    ///     }
    ///   ]
    /// }
    /// "#;
    /// let p = LabelPack::parse(bytes)?;
    /// assert_eq!(p.members.len(), 1);
    /// assert_eq!(p.to_bytes(), bytes); // canonical form (LP-001)
    /// # Ok::<(), reyin_data::pack::PackError>(())
    /// ```
    ///
    /// # Errors
    /// An `E-PACK-*` code with the JSON pointer of the offending location.
    pub fn parse(bytes: &[u8]) -> Result<Self, PackError> {
        parse::load(bytes)
    }

    /// Read a pack of any released version, migrating it in memory (LP-601).
    /// Version 1 is the first version, so the chain is empty today: this is
    /// [`parse`](Self::parse). `ctx` is reserved for steps that need an id, a
    /// name or a time that an older file cannot supply. Nothing is invented
    /// and reading never rewrites the file.
    ///
    /// # Errors
    /// As [`parse`](Self::parse).
    pub fn migrate(bytes: &[u8], _ctx: &MigrateCtx) -> Result<Self, PackError> {
        parse::load(bytes)
    }

    /// The canonical file bytes (LP-001). The output of an invalid in-memory
    /// pack is not guaranteed to parse; stores call
    /// [`validate`](Self::validate) first.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let grouped = self.data.shape == Shape::Grouped;
        let mut top = vec![
            format!("\"format\": {}", quote(FORMAT_NAME)),
            format!("\"version\": {CURRENT_VERSION}"),
            format!("\"id\": {}", quote(&self.id)),
            format!("\"name\": {}", quote(&self.name)),
        ];
        if let Some(d) = &self.description {
            top.push(format!("\"description\": {}", quote(d)));
        }
        top.push(format!("\"created\": {}", quote(&self.created)));
        top.push(format!("\"updated\": {}", quote(&self.updated)));
        top.push(format!(
            "\"source\": {}",
            object("  ", &write_source_fields(&self.source))
        ));
        let mut data = vec![format!("\"shape\": \"{}\"", self.data.shape.as_str())];
        if grouped {
            data.push(format!("\"groupBy\": {}", write_cols(&self.data.group_by)));
        }
        data.push(format!(
            "\"order\": \"{}\"",
            if self.data.order == Order::Group {
                "group"
            } else {
                "member"
            }
        ));
        data.push(format!(
            "\"onInvalid\": \"{}\"",
            if self.data.on_invalid == OnInvalid::SkipEntry {
                "skipEntry"
            } else {
                "skipGroup"
            }
        ));
        top.push(format!("\"data\": {}", object("  ", &data)));
        let members: Vec<String> = self
            .members
            .iter()
            .map(|m| format!("    {}", write_member(m, grouped)))
            .collect();
        top.push(format!("\"members\": [\n{}\n  ]", members.join(",\n")));
        if let Some(s) = &self.signature {
            let f = [
                format!("\"columns\": {}", s.columns),
                format!("\"headers\": {}", inline_list(&s.headers)),
                format!("\"fingerprint\": {}", quote(&s.fingerprint)),
            ];
            top.push(format!("\"signature\": {}", object("  ", &f)));
        }
        if !self.ignore.is_empty() {
            top.push(format!("\"ignore\": {}", inline_list(&self.ignore)));
        }
        let mut out = object("", &top);
        out.push('\n');
        out.into_bytes()
    }

    /// The digest of the canonical bytes: `sha256:` and 64 lower hex digits.
    /// Stable for equal packs; the planner builds idempotency keys from it.
    ///
    /// ```
    /// use reyin_data::pack::BuiltinPacks;
    /// let p = &BuiltinPacks::list()[0];
    /// assert!(p.digest().starts_with("sha256:") && p.digest() == p.digest());
    /// ```
    #[must_use]
    pub fn digest(&self) -> String {
        format!("sha256:{}", hex(&Sha256::digest(self.to_bytes())))
    }

    /// Check that this pack would be written as a valid file: it is
    /// serialised canonically and parsed back. Stores run this before every
    /// save, so a file they write always parses.
    ///
    /// # Errors
    /// The `E-PACK-*` code of the first rule it breaks.
    pub fn validate(&self) -> Result<(), PackError> {
        Self::parse(&self.to_bytes()).map(|_| ())
    }
}
