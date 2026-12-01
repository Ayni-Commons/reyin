//! Strict reading of a pack file (LP1 sections 3 and 12).
//!
//! A pack is semi-trusted input, like a mapping preset: it is read by the same
//! strict JSON reader and validated field by field. The order of the checks is
//! fixed: size, UTF-8 and JSON syntax, `format`, `version`, then one pass over
//! every string (key material LP-828, forbidden characters, string count), and
//! only then the schema. A file of a newer version is never read further.

use std::collections::{BTreeMap, HashSet};

use crate::error::PresetError;
use crate::mapping::ColumnBinding;
use crate::pack::error::{PackError, codes};
use crate::pack::keymat::key_material_shape;
use crate::pack::model::*;
use crate::preset::{
    Bounds, MAX_IGNORE_TEXT, MAX_NAME, MAX_TEMPLATE_ID, arr_of, at, bounded, check_bindings,
    check_text, child, get, is_forbidden, members, read_binding, read_column, read_signature,
    read_source, required, str_of, timestamp, valid_id, valid_key, valid_sha256,
};
use crate::preset_json::{self as json, Json};

/// Nesting bound of the JSON text: the file, `members`, a member and `include`
/// take four levels, and a condition of depth 8 takes up to two per level.
pub(crate) const MAX_JSON_DEPTH: usize = 24;

const MAX_DESCRIPTION: usize = 500;
const MAX_MEMBER_ID: usize = 32;
const MAX_PROMPT_LABEL: usize = 120;

const TOP_FIELDS: [&str; 12] = [
    "format",
    "version",
    "id",
    "name",
    "description",
    "created",
    "updated",
    "source",
    "data",
    "members",
    "signature",
    "ignore",
];
const MEMBER_FIELDS: [&str; 11] = [
    "id",
    "title",
    "required",
    "template",
    "printerRole",
    "repeat",
    "include",
    "copies",
    "columns",
    "prompts",
    "constants",
];

/// Map a shared reader error to its `E-PACK-*` code (the prefix rule of LP1 section 3).
pub(crate) fn conv(e: PresetError) -> PackError {
    use crate::error::codes as p;
    let PresetError::Rejected {
        code,
        pointer,
        detail,
    } = e;
    let mapped: &'static str = match code {
        c if c.starts_with("E-PACK-") => c,
        p::PRESET_SYNTAX => codes::SYNTAX,
        p::PRESET_TOO_LARGE | p::PRESET_LIMIT => codes::TOO_LARGE,
        p::PRESET_FORMAT => codes::FORMAT,
        p::PRESET_VERSION_MISSING => codes::VERSION,
        p::PRESET_VERSION_NEWER => codes::VERSION_NEWER,
        p::PRESET_FIELD_UNKNOWN => codes::FIELD_UNKNOWN,
        p::PRESET_FIELD_MISSING => codes::FIELD_MISSING,
        p::PRESET_ID => codes::ID,
        p::PRESET_TIME => codes::TIMESTAMP,
        p::PRESET_KEY => codes::KEY,
        p::PRESET_COLUMN => codes::COLUMN,
        p::PRESET_KIND | p::PRESET_CHARSET => codes::KIND,
        p::PRESET_LOCALE => codes::LOCALE,
        p::PRESET_SOURCE => codes::SOURCE,
        p::PRESET_TEXT => codes::STRING,
        p::PRESET_ALIAS_DUPLICATE => codes::ALIAS_DUPLICATE,
        p::PRESET_SIGNATURE_MISMATCH => codes::SIGNATURE_MISMATCH,
        p::PRESET_EXISTS => codes::ID_CLASH,
        p::PRESET_IO => codes::IO,
        _ => codes::FIELD_TYPE,
    };
    PackError::Rejected {
        code: mapped,
        pointer,
        detail,
    }
}

fn err(code: &'static str, ptr: &str, detail: &'static str) -> PackError {
    PackError::new(code, ptr, detail)
}

// ---- the pass over every string -------------------------------------------

struct Scan {
    strings: usize,
}

fn scan_string(s: &str, ptr: &str, scan: &mut Scan, count: bool) -> Result<(), PackError> {
    if count {
        scan.strings += 1;
        if scan.strings > MAX_STRINGS {
            return Err(err(
                codes::TOO_LARGE,
                "",
                "more than 16384 strings in the file",
            ));
        }
    }
    // Key material first: a multi-line key holds line feeds, which are also
    // forbidden characters, and it must be reported as key material.
    if key_material_shape(s).is_some() {
        return Err(err(
            codes::KEY_MATERIAL,
            ptr,
            "a string looks like key material; a pack never holds a key",
        ));
    }
    if s.chars().any(is_forbidden) {
        return Err(err(
            codes::STRING,
            ptr,
            "control, bidirectional or zero-width character in a string",
        ));
    }
    Ok(())
}

fn scan_tree(v: &Json, ptr: &str, scan: &mut Scan) -> Result<(), PackError> {
    match v {
        Json::Str(s) => scan_string(s, ptr, scan, true),
        Json::Arr(a) => {
            for (i, x) in a.iter().enumerate() {
                scan_tree(x, &at(ptr, i), scan)?;
            }
            Ok(())
        }
        Json::Obj(m) => {
            for (k, x) in m {
                let p = child(ptr, k);
                scan_string(k, &p, scan, false)?;
                scan_tree(x, &p, scan)?;
            }
            Ok(())
        }
        // A number that is not a plain integer is a syntax problem wherever it is (row 1).
        Json::Float | Json::Big { .. } => Err(err(
            codes::SYNTAX,
            ptr,
            "a number is not a whole number that fits 64 bits",
        )),
        _ => Ok(()),
    }
}

// ---- small readers ---------------------------------------------------------

fn valid_member_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_MEMBER_ID
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn bool_of(v: &Json, ptr: &str) -> Result<bool, PackError> {
    match v {
        Json::Bool(b) => Ok(*b),
        _ => Err(err(codes::FIELD_TYPE, ptr, "expected a boolean")),
    }
}

fn text_bounds(min: usize, max: usize) -> Bounds {
    Bounds {
        min,
        max,
        min_code: codes::FIELD_TYPE,
        max_code: codes::FIELD_TYPE,
    }
}

fn read_template(v: &Json, ptr: &str) -> Result<MemberTemplate, PackError> {
    if !matches!(v, Json::Obj(_)) {
        return Err(err(codes::TEMPLATE, ptr, "template is not an object"));
    }
    let m = members(v, ptr, &["id", "variablesDigest"], false).map_err(conv)?;
    let bad = |p: &str, d: &'static str| err(codes::TEMPLATE, p, d);
    let Some(idv) = get(m, "id") else {
        return Err(bad(&child(ptr, "id"), "template id is missing"));
    };
    let pid = child(ptr, "id");
    let Json::Str(id) = idv else {
        return Err(bad(&pid, "template id is not a string"));
    };
    let n = id.chars().take(MAX_TEMPLATE_ID + 1).count();
    if n == 0 || n > MAX_TEMPLATE_ID {
        return Err(bad(
            &pid,
            "template id is empty or longer than 128 characters",
        ));
    }
    check_text(id, &pid).map_err(conv)?;
    let digest = match get(m, "variablesDigest") {
        None => None,
        Some(d) => {
            let p = child(ptr, "variablesDigest");
            match d {
                Json::Str(s) if valid_sha256(s) => Some(s.clone()),
                _ => return Err(bad(&p, "not sha256: plus 64 lower hex digits")),
            }
        }
    };
    Ok(MemberTemplate::new(id.clone(), digest))
}

fn read_copies(v: &Json, ptr: &str) -> Result<CopiesRule, PackError> {
    let bad = |p: &str, d: &'static str| err(codes::COPIES, p, d);
    let Json::Obj(_) = v else {
        return Err(bad(ptr, "copies is not an object"));
    };
    let m = members(v, ptr, &["const", "column", "default", "max"], false).map_err(conv)?;
    let int_in = |name: &str, lo: i64, hi: i64| -> Result<Option<u32>, PackError> {
        let Some(x) = get(m, name) else {
            return Ok(None);
        };
        let p = child(ptr, name);
        match x {
            Json::Int(n) if (lo..=hi).contains(n) => Ok(u32::try_from(*n).ok()),
            _ => Err(bad(&p, "value is not a whole number in range")),
        }
    };
    match (get(m, "const"), get(m, "column")) {
        (Some(_), Some(_)) => Err(bad(ptr, "copies has both const and column")),
        (None, None) => Err(bad(ptr, "copies has neither const nor column")),
        (Some(_), None) => {
            if get(m, "default").is_some() || get(m, "max").is_some() {
                return Err(bad(ptr, "default and max belong to a column rule"));
            }
            let n = int_in("const", 1, i64::from(MAX_COPIES))?;
            Ok(CopiesRule::Const(n.unwrap_or(1)))
        }
        (None, Some(c)) => {
            let column = read_column(c, &child(ptr, "column")).map_err(conv)?;
            let default = int_in("default", 0, i64::from(MAX_COPIES))?;
            let max = int_in("max", 1, i64::from(MAX_COPIES))?.unwrap_or(MAX_COPIES);
            if default.is_some_and(|d| d > max) {
                return Err(bad(&child(ptr, "default"), "default is above max"));
            }
            Ok(CopiesRule::Column {
                column,
                default,
                max,
            })
        }
    }
}

fn read_prompts(
    v: &Json,
    ptr: &str,
    columns: &HashSet<&str>,
    constants: &BTreeMap<String, ConstValue>,
) -> Result<Vec<Prompt>, PackError> {
    let bad = |p: &str, d: &'static str| err(codes::PROMPT, p, d);
    let Json::Arr(list) = v else {
        return Err(bad(ptr, "prompts is not an array"));
    };
    if list.len() > MAX_PROMPTS {
        return Err(bad(ptr, "more than 8 prompts"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(list.len());
    for (i, item) in list.iter().enumerate() {
        let pi = at(ptr, i);
        let m = members(item, &pi, &["key", "label"], false).map_err(conv)?;
        let pk = child(&pi, "key");
        let key = match get(m, "key") {
            Some(Json::Str(k)) if valid_key(k) => k,
            _ => return Err(bad(&pk, "prompt key is blank or not a variable key")),
        };
        if !seen.insert(key.as_str()) {
            return Err(bad(&pk, "duplicate prompt key"));
        }
        if columns.contains(key.as_str()) || constants.contains_key(key.as_str()) {
            return Err(bad(&pk, "a prompt key is also a column or a constant"));
        }
        let pl = child(&pi, "label");
        let label = match get(m, "label") {
            Some(Json::Str(l)) => l,
            _ => return Err(bad(&pl, "prompt label is missing")),
        };
        let n = label.chars().take(MAX_PROMPT_LABEL + 1).count();
        if n == 0 || n > MAX_PROMPT_LABEL || label.trim().is_empty() {
            return Err(bad(
                &pl,
                "prompt label is blank or longer than 120 characters",
            ));
        }
        check_text(label, &pl).map_err(conv)?;
        out.push(Prompt::new(key.clone(), label.clone()));
    }
    Ok(out)
}

fn read_constants(v: &Json, ptr: &str) -> Result<BTreeMap<String, ConstValue>, PackError> {
    let bad = |p: &str, d: &'static str| err(codes::CONST, p, d);
    let Json::Obj(m) = v else {
        return Err(bad(ptr, "constants is not an object"));
    };
    if m.len() > MAX_CONSTANTS {
        return Err(bad(ptr, "more than 64 constants"));
    }
    let mut out = BTreeMap::new();
    for (k, x) in m {
        let p = child(ptr, k);
        if !valid_key(k) {
            return Err(bad(&p, "constant key is not a variable key"));
        }
        let value = match x {
            Json::Str(s) => {
                if s.chars().take(MAX_CONST_CHARS + 1).count() > MAX_CONST_CHARS {
                    return Err(bad(&p, "constant string is longer than 256 characters"));
                }
                check_text(s, &p).map_err(conv)?;
                ConstValue::Text(s.clone())
            }
            Json::Int(n) => ConstValue::Int(*n),
            Json::Bool(b) => ConstValue::Bool(*b),
            _ => return Err(bad(&p, "a constant is a string, an integer or a boolean")),
        };
        out.insert(k.clone(), value);
    }
    Ok(out)
}

// ---- conditions -------------------------------------------------------------

fn read_scalar(v: &Json, ptr: &str) -> Result<Scalar, PackError> {
    match v {
        Json::Str(s) => Ok(Scalar::Text(s.clone())),
        Json::Int(n) => Ok(Scalar::Int(*n)),
        Json::Bool(b) => Ok(Scalar::Bool(*b)),
        _ => Err(err(
            codes::INCLUDE,
            ptr,
            "an operand is a string, an integer or a boolean",
        )),
    }
}

fn read_path(v: &Json, ptr: &str, bound: &HashSet<&str>) -> Result<String, PackError> {
    let bad = |d: &'static str| err(codes::INCLUDE, ptr, d);
    let Json::Str(s) = v else {
        return Err(bad("a path is a string"));
    };
    let mut parts = s.split('.');
    let (Some("value"), Some(key), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(bad("a path is exactly value.<key>"));
    };
    if !valid_key(key) {
        return Err(bad("the path key is not a variable key"));
    }
    if !bound.contains(key) {
        return Err(bad(
            "the path names a key that is neither a column nor a constant",
        ));
    }
    Ok(key.to_owned())
}

struct CondCtx<'a> {
    bound: &'a HashSet<&'a str>,
    nodes: usize,
    /// A member that has no row to read (shape `rows`, repeat `once`).
    no_cells: bool,
}

fn read_cond(
    v: &Json,
    ptr: &str,
    depth: usize,
    cx: &mut CondCtx<'_>,
) -> Result<PackCondition, PackError> {
    let bad = |p: &str, d: &'static str| err(codes::INCLUDE, p, d);
    cx.nodes += 1;
    if cx.nodes > MAX_COND_NODES {
        return Err(bad(ptr, "more than 64 condition nodes"));
    }
    if depth > MAX_COND_DEPTH {
        return Err(bad(ptr, "condition nesting is deeper than 8"));
    }
    let Json::Obj(m) = v else {
        return Err(bad(ptr, "a condition is an object"));
    };
    let keys: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
    let single = |name: &str| -> Option<&Json> {
        (keys.len() == 1 && keys[0] == name)
            .then(|| get(m, name))
            .flatten()
    };
    if keys.contains(&"op") {
        let ok = keys.len() == 3 && keys.contains(&"path") && keys.contains(&"value");
        if !ok {
            return Err(bad(ptr, "a comparison has exactly op, path and value"));
        }
        let po = child(ptr, "op");
        let op = match get(m, "op") {
            Some(Json::Str(s)) => CmpOp::parse(s),
            _ => None,
        }
        .ok_or_else(|| bad(&po, "unknown operator"))?;
        let key = read_path(
            get(m, "path").unwrap_or(&Json::Null),
            &child(ptr, "path"),
            cx.bound,
        )?;
        let pv = child(ptr, "value");
        let value = get(m, "value").unwrap_or(&Json::Null);
        let operand = match (op, value) {
            (CmpOp::In, Json::Arr(items)) => {
                if items.len() > MAX_IN_OPERANDS {
                    return Err(bad(&pv, "more than 64 operands"));
                }
                let mut list = Vec::with_capacity(items.len());
                for (i, it) in items.iter().enumerate() {
                    list.push(read_scalar(it, &at(&pv, i))?);
                }
                Operand::List(list)
            }
            (CmpOp::In, _) => return Err(bad(&pv, "in takes an array")),
            (_, Json::Arr(_)) => return Err(bad(&pv, "only in takes an array")),
            (_, x) => Operand::Scalar(read_scalar(x, &pv)?),
        };
        return Ok(PackCondition::Compare { op, key, operand });
    }
    for name in ["all", "any"] {
        if let Some(list) = single(name) {
            let pl = child(ptr, name);
            let Json::Arr(items) = list else {
                return Err(bad(&pl, "expected an array"));
            };
            if items.is_empty() || items.len() > MAX_COND_ENTRIES {
                return Err(bad(&pl, "all and any take 1 to 16 conditions"));
            }
            let mut out = Vec::with_capacity(items.len());
            for (i, it) in items.iter().enumerate() {
                out.push(read_cond(it, &at(&pl, i), depth + 1, cx)?);
            }
            return Ok(if name == "all" {
                PackCondition::All(out)
            } else {
                PackCondition::Any(out)
            });
        }
    }
    if let Some(c) = single("not") {
        let inner = read_cond(c, &child(ptr, "not"), depth + 1, cx)?;
        return Ok(PackCondition::Not(Box::new(inner)));
    }
    if let Some(p) = single("exists") {
        let key = read_path(p, &child(ptr, "exists"), cx.bound)?;
        return Ok(PackCondition::Exists { key });
    }
    for name in ["nonEmpty", "empty"] {
        if let Some(c) = single(name) {
            if cx.no_cells {
                return Err(bad(
                    &child(ptr, name),
                    "a member with no row has no cell to test",
                ));
            }
            let col = read_column(c, &child(ptr, name)).map_err(conv)?;
            return Ok(if name == "nonEmpty" {
                PackCondition::NonEmpty(col)
            } else {
                PackCondition::Empty(col)
            });
        }
    }
    // Any other key, or several keys: report the first key that is not a node form.
    let first = keys.first().copied().unwrap_or("");
    Err(bad(
        &child(ptr, first),
        "unknown or ambiguous condition key (matches, regex, eval and expr do not exist)",
    ))
}

// ---- members -----------------------------------------------------------------

fn read_binding_with_scope(
    v: &Json,
    ptr: &str,
    shape: Shape,
    repeat: Repeat,
    strings: &mut usize,
) -> Result<MemberBinding, PackError> {
    let Json::Obj(m) = v else {
        return Err(err(codes::FIELD_TYPE, ptr, "expected an object"));
    };
    let mut scope_v = None;
    let mut rest = Vec::with_capacity(m.len());
    for (k, val) in m {
        if k == "scope" {
            scope_v = Some(val);
        } else {
            rest.push((k.clone(), val.clone()));
        }
    }
    let b = read_binding(&Json::Obj(rest), ptr, false, strings).map_err(conv)?;
    let ps = child(ptr, "scope");
    let bad = |d: &'static str| err(codes::SCOPE, &ps, d);
    let scope = match (shape, scope_v) {
        (Shape::Record | Shape::Rows, Some(_)) => {
            return Err(bad("scope is written only in shape grouped"));
        }
        (Shape::Record | Shape::Rows, None) => Scope::Line,
        (Shape::Grouped, None) => {
            if repeat == Repeat::Once {
                Scope::Group
            } else {
                Scope::Line
            }
        }
        (Shape::Grouped, Some(Json::Str(s))) => match s.as_str() {
            "group" => Scope::Group,
            "line" if repeat == Repeat::Once => {
                return Err(bad("a once member cannot read a line scope"));
            }
            "line" => Scope::Line,
            _ => return Err(bad("scope is group or line")),
        },
        (Shape::Grouped, Some(_)) => return Err(bad("scope is group or line")),
    };
    Ok(MemberBinding::new(b, scope))
}

fn read_member(
    v: &Json,
    ptr: &str,
    shape: Shape,
    strings: &mut usize,
) -> Result<PackMember, PackError> {
    let m = members(v, ptr, &MEMBER_FIELDS, false).map_err(conv)?;
    for name in ["id", "title", "template", "repeat", "columns"] {
        required(m, name, ptr).map_err(conv)?;
    }
    let pid = child(ptr, "id");
    let id = match get(m, "id") {
        Some(Json::Str(s)) if valid_member_id(s) => s.clone(),
        _ => {
            return Err(err(
                codes::ID,
                &pid,
                "member id is not [a-z][a-z0-9_]* of at most 32 characters",
            ));
        }
    };
    let title = bounded(
        required(m, "title", ptr).map_err(conv)?,
        &child(ptr, "title"),
        &text_bounds(1, MAX_NAME),
    )
    .map_err(conv)?
    .to_owned();
    let required_flag = match get(m, "required") {
        None => true,
        Some(b) => bool_of(b, &child(ptr, "required"))?,
    };
    let template = read_template(
        required(m, "template", ptr).map_err(conv)?,
        &child(ptr, "template"),
    )?;
    let pr = child(ptr, "printerRole");
    let printer_role = match get(m, "printerRole") {
        None => "default".to_owned(),
        Some(Json::Str(s)) if valid_member_id(s) => s.clone(),
        Some(_) => {
            return Err(err(
                codes::ROLE,
                &pr,
                "role is not [a-z][a-z0-9_]* of at most 32 characters",
            ));
        }
    };
    let prp = child(ptr, "repeat");
    let repeat = match get(m, "repeat") {
        Some(Json::Str(s)) => match s.as_str() {
            "once" => Repeat::Once,
            "perRow" if shape != Shape::Grouped => Repeat::PerRow,
            "perLine" if shape == Shape::Grouped => Repeat::PerLine,
            "perRow" | "perLine" => {
                return Err(err(
                    codes::REPEAT,
                    &prp,
                    "repeat does not fit the data shape",
                ));
            }
            _ => {
                return Err(err(
                    codes::REPEAT,
                    &prp,
                    "repeat is once, perRow or perLine",
                ));
            }
        },
        _ => {
            return Err(err(
                codes::REPEAT,
                &prp,
                "repeat is once, perRow or perLine",
            ));
        }
    };
    let copies = match get(m, "copies") {
        None => CopiesRule::Const(1),
        Some(c) => read_copies(c, &child(ptr, "copies"))?,
    };
    // Bindings.
    let pc = child(ptr, "columns");
    let list = arr_of(required(m, "columns", ptr).map_err(conv)?, &pc).map_err(conv)?;
    if list.len() > MAX_MEMBER_BINDINGS {
        return Err(err(codes::TOO_LARGE, &pc, "more than 512 bindings"));
    }
    let mut columns = Vec::with_capacity(list.len());
    let mut bindings: Vec<ColumnBinding> = Vec::with_capacity(list.len());
    let mut local_strings = list.len();
    for (i, b) in list.iter().enumerate() {
        let mb = read_binding_with_scope(b, &at(&pc, i), shape, repeat, &mut local_strings)?;
        bindings.push(mb.binding.clone());
        columns.push(mb);
    }
    *strings = strings.saturating_add(local_strings);
    check_bindings(&bindings, local_strings, &pc).map_err(conv)?;
    let constants = match get(m, "constants") {
        None => BTreeMap::new(),
        Some(c) => read_constants(c, &child(ptr, "constants"))?,
    };
    let bound_columns: HashSet<&str> = columns.iter().map(|c| c.binding.key.as_str()).collect();
    for k in constants.keys() {
        if bound_columns.contains(k.as_str()) {
            return Err(err(
                codes::CONST,
                &child(&child(ptr, "constants"), k),
                "a key is both a column binding and a constant",
            ));
        }
    }
    let prompts = match get(m, "prompts") {
        None => Vec::new(),
        Some(p) => read_prompts(p, &child(ptr, "prompts"), &bound_columns, &constants)?,
    };
    // LP-004: a `once` member of shape `rows` has no per-row data.
    let no_cells = shape == Shape::Rows && repeat == Repeat::Once;
    if no_cells {
        if !columns.is_empty() {
            return Err(err(
                codes::REPEAT,
                &pc,
                "a once member of shape rows takes constants only",
            ));
        }
        if !matches!(copies, CopiesRule::Const(_)) {
            return Err(err(
                codes::REPEAT,
                &child(ptr, "copies"),
                "a once member of shape rows takes a constant copies rule",
            ));
        }
    }
    let include = match get(m, "include") {
        None => None,
        Some(c) => {
            let mut bound: HashSet<&str> = bound_columns.clone();
            bound.extend(constants.keys().map(String::as_str));
            let mut cx = CondCtx {
                bound: &bound,
                nodes: 0,
                no_cells,
            };
            Some(read_cond(c, &child(ptr, "include"), 1, &mut cx)?)
        }
    };
    Ok(PackMember {
        id,
        title,
        required: required_flag,
        template,
        printer_role,
        repeat,
        include,
        copies,
        columns,
        prompts,
        constants,
    })
}

fn read_data(v: &Json) -> Result<DataSpec, PackError> {
    let ptr = "/data";
    let m = members(v, ptr, &["shape", "groupBy", "order", "onInvalid"], false).map_err(conv)?;
    let bad = |p: &str, d: &'static str| err(codes::GROUP, p, d);
    let ps = child(ptr, "shape");
    let shape = match get(m, "shape") {
        Some(Json::Str(s)) => match s.as_str() {
            "record" => Shape::Record,
            "rows" => Shape::Rows,
            "grouped" => Shape::Grouped,
            _ => return Err(bad(&ps, "shape is record, rows or grouped")),
        },
        _ => return Err(bad(&ps, "shape is record, rows or grouped")),
    };
    let pg = child(ptr, "groupBy");
    let group_by = match (shape, get(m, "groupBy")) {
        (Shape::Grouped, None) => return Err(bad(&pg, "shape grouped needs groupBy")),
        (Shape::Grouped, Some(Json::Arr(items))) => {
            if items.is_empty() || items.len() > MAX_GROUP_COLUMNS {
                return Err(bad(&pg, "groupBy takes 1 to 4 columns"));
            }
            let mut cols = Vec::with_capacity(items.len());
            for (i, it) in items.iter().enumerate() {
                cols.push(read_column(it, &at(&pg, i)).map_err(conv)?);
            }
            cols
        }
        (Shape::Grouped, Some(_)) => return Err(bad(&pg, "groupBy is an array of columns")),
        (_, Some(_)) => return Err(bad(&pg, "groupBy belongs to shape grouped")),
        (_, None) => Vec::new(),
    };
    let po = child(ptr, "order");
    let order = match get(m, "order") {
        None => Order::Member,
        Some(Json::Str(s)) if s == "member" => Order::Member,
        Some(Json::Str(s)) if s == "group" => Order::Group,
        Some(_) => return Err(bad(&po, "order is member or group")),
    };
    let pi = child(ptr, "onInvalid");
    let on_invalid = match get(m, "onInvalid") {
        None => OnInvalid::SkipGroup,
        Some(Json::Str(s)) if s == "skipGroup" => OnInvalid::SkipGroup,
        Some(Json::Str(s)) if s == "skipEntry" => OnInvalid::SkipEntry,
        Some(_) => return Err(bad(&pi, "onInvalid is skipGroup or skipEntry")),
    };
    Ok(DataSpec {
        shape,
        group_by,
        order,
        on_invalid,
    })
}

fn read_pack(root: &Json) -> Result<LabelPack, PackError> {
    let m = members(root, "", &TOP_FIELDS, true).map_err(conv)?;
    for name in [
        "id", "name", "created", "updated", "source", "data", "members",
    ] {
        required(m, name, "").map_err(conv)?;
    }
    let id = str_of(required(m, "id", "").map_err(conv)?, "/id").map_err(conv)?;
    if !valid_id(id) {
        return Err(err(
            codes::ID,
            "/id",
            "id is not [a-z0-9][a-z0-9-]{0,62} or is a reserved device name",
        ));
    }
    let name = bounded(
        required(m, "name", "").map_err(conv)?,
        "/name",
        &text_bounds(1, MAX_NAME),
    )
    .map_err(conv)?;
    let description = get(m, "description")
        .map(|d| {
            bounded(d, "/description", &text_bounds(0, MAX_DESCRIPTION))
                .map(str::to_owned)
                .map_err(conv)
        })
        .transpose()?;
    let created = timestamp(required(m, "created", "").map_err(conv)?, "/created").map_err(conv)?;
    let updated = timestamp(required(m, "updated", "").map_err(conv)?, "/updated").map_err(conv)?;
    if updated < created {
        return Err(err(
            codes::TIMESTAMP,
            "/updated",
            "updated is before created",
        ));
    }
    let source = read_source(required(m, "source", "").map_err(conv)?, "/source").map_err(conv)?;
    let data = read_data(required(m, "data", "").map_err(conv)?)?;
    let list = match required(m, "members", "").map_err(conv)? {
        Json::Arr(a) => a,
        _ => return Err(err(codes::MEMBERS, "/members", "members is an array")),
    };
    if list.is_empty() || list.len() > MAX_MEMBERS {
        return Err(err(
            codes::MEMBERS,
            "/members",
            "a pack has 1 to 16 members",
        ));
    }
    let mut strings = 0usize;
    let mut out = Vec::with_capacity(list.len());
    let mut ids = HashSet::new();
    let mut roles: HashSet<String> = HashSet::new();
    for (i, mv) in list.iter().enumerate() {
        let p = at("/members", i);
        let member = read_member(mv, &p, data.shape, &mut strings)?;
        if !ids.insert(member.id.clone()) {
            return Err(err(codes::ID, &child(&p, "id"), "duplicate member id"));
        }
        roles.insert(member.printer_role.clone());
        if roles.len() > MAX_ROLES {
            return Err(err(
                codes::ROLE,
                &child(&p, "printerRole"),
                "more than 8 printer roles",
            ));
        }
        out.push(member);
    }
    let signature = get(m, "signature")
        .map(|s| read_signature(s, "/signature").map_err(conv))
        .transpose()?;
    let mut ignore = Vec::new();
    if let Some(ig) = get(m, "ignore") {
        // `ignore` is accepted as an F2-012 list: it is not in the top-level
        // table of the pack, so it is read only when the schema names it.
        let items = arr_of(ig, "/ignore").map_err(conv)?;
        for (i, item) in items.iter().enumerate() {
            ignore.push(
                bounded(item, &at("/ignore", i), &text_bounds(0, MAX_IGNORE_TEXT))
                    .map_err(conv)?
                    .to_owned(),
            );
        }
    }
    let mut pack = LabelPack::new(id, name, data, out);
    pack.description = description;
    pack.created = created;
    pack.updated = updated;
    pack.source = source;
    pack.signature = signature;
    pack.ignore = ignore;
    Ok(pack)
}

/// Read a pack file (LP-001). See the module documentation for the order of checks.
pub(crate) fn load(bytes: &[u8]) -> Result<LabelPack, PackError> {
    if bytes.len() > MAX_PACK_BYTES {
        return Err(err(codes::TOO_LARGE, "", "the file is larger than 512 KiB"));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|_| err(codes::SYNTAX, "", "the file is not valid UTF-8"))?;
    let root = json::parse_with_depth(text, MAX_JSON_DEPTH).map_err(|e| {
        PackError::new(
            codes::SYNTAX,
            "",
            format!("{} at byte {}", e.detail, e.offset),
        )
    })?;
    if !matches!(root, Json::Obj(_)) {
        return Err(err(codes::SYNTAX, "", "the top level is not an object"));
    }
    match root.get("format") {
        Some(Json::Str(f)) if f == FORMAT_NAME => {}
        _ => {
            return Err(err(
                codes::FORMAT,
                "/format",
                "format is missing or not reyin-label-pack",
            ));
        }
    }
    match root.get("version") {
        Some(Json::Int(n)) if *n >= 1 => {
            if *n > i64::from(CURRENT_VERSION) {
                return Err(PackError::new(
                    codes::VERSION_NEWER,
                    "/version",
                    format!("file version {n}, this reader supports up to {CURRENT_VERSION}"),
                ));
            }
        }
        Some(Json::Big { negative: false }) => {
            return Err(PackError::new(
                codes::VERSION_NEWER,
                "/version",
                format!(
                    "file version above {}, this reader supports up to {CURRENT_VERSION}",
                    i64::MAX
                ),
            ));
        }
        _ => {
            return Err(err(
                codes::VERSION,
                "/version",
                "version is missing or not a positive integer",
            ));
        }
    }
    scan_tree(&root, "", &mut Scan { strings: 0 })?;
    let pack = read_pack(&root)?;
    // One size rule for parse and save: the canonical form is what is stored.
    if pack.to_bytes().len() > MAX_PACK_BYTES {
        return Err(err(
            codes::TOO_LARGE,
            "",
            "the canonical form is larger than 512 KiB",
        ));
    }
    Ok(pack)
}
