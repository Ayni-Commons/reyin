//! The allowlist walker (F1-112 to F1-114, F1-160 to F1-163).
//!
//! It sits on [`XmlReader`] and turns its events into steps that only mention
//! allowed elements. Everything outside the table of [`allow`](super::allow) is
//! an error, never a skip; the one exception is an element ignored by name,
//! which is consumed as an opaque subtree (nothing inside it is matched,
//! counted or interpreted, F1-161). Text is returned only for the elements the
//! table marks as text elements; anywhere else it must be XML whitespace.

use std::io::Read;

use super::allow::{FORBIDDEN_MC, OPAQUE_EXT_ELEMENTS, Part, Spec, find, root_name};
use super::xml::{Attr, Ev, MAX_ATTR_VALUE, Ns, XmlReader, is_s};
use crate::error::{DataError, codes};
use crate::table::{Format, LimitKind};

/// What the walker found.
#[derive(Copy, Clone, Debug)]
pub(super) enum Step {
    /// An allowed element opened; its attributes were checked, read them from the reader.
    Open(&'static Spec),
    /// The element closed.
    Close(&'static Spec),
    /// Text inside a text element (read it from the reader).
    Text,
    /// The end of the part.
    Done,
}

pub(super) struct Walker {
    part: Part,
    stack: Vec<&'static Spec>,
    opaque: usize,
    key: String,
}

fn bad(code: &'static str, what: &'static str, local: &str, part: &str) -> DataError {
    DataError::format(code, what, Some(&format!("<{local}> in {part}")), None)
}

impl Walker {
    pub(super) fn new(part: Part) -> Self {
        Self {
            part,
            stack: Vec::new(),
            opaque: 0,
            key: String::new(),
        }
    }

    /// The element currently open (the innermost allowed one).
    pub(super) fn top(&self) -> Option<&'static Spec> {
        self.stack.last().copied()
    }

    fn check_forbidden(attrs: &[Attr], local: &str, part: &str) -> Result<(), DataError> {
        for a in attrs {
            if matches!(a.ns, Ns::Ext(super::xml::Ext::Mc))
                && FORBIDDEN_MC.contains(&a.local.as_str())
            {
                return Err(bad(
                    codes::XLSX_UNSUPPORTED_ATTRIBUTE,
                    "an mc attribute that must be understood is not supported",
                    local,
                    part,
                ));
            }
        }
        Ok(())
    }

    fn check_attrs(
        &mut self,
        spec: &'static Spec,
        attrs: &[Attr],
        local: &str,
        part: &str,
    ) -> Result<(), DataError> {
        for a in attrs {
            if a.value.len() > MAX_ATTR_VALUE {
                return Err(DataError::TooLarge {
                    what: LimitKind::XmlAttrs,
                    limit: MAX_ATTR_VALUE as u64,
                    format: Some(Format::Xlsx),
                    row_no: None,
                });
            }
            self.key.clear();
            match a.ns {
                Ns::None => self.key.push_str(&a.local),
                Ns::DocRels => {
                    self.key.push_str("r:");
                    self.key.push_str(&a.local);
                }
                Ns::Xml => {
                    if a.local == "space"
                        && spec.text
                        && matches!(a.value.as_str(), "preserve" | "default")
                    {
                        continue;
                    }
                    return Err(bad(
                        codes::XLSX_UNSUPPORTED_ATTRIBUTE,
                        "an attribute outside the allowlist",
                        local,
                        part,
                    ));
                }
                Ns::Ext(k) => {
                    self.key.push_str(k.prefix());
                    self.key.push(':');
                    self.key.push_str(&a.local);
                }
                _ => {
                    return Err(bad(
                        codes::XLSX_UNSUPPORTED_ATTRIBUTE,
                        "an attribute outside the allowlist",
                        local,
                        part,
                    ));
                }
            }
            let k = self.key.as_str();
            if !(spec.read.contains(&k) || spec.ignored.contains(&k)) {
                return Err(bad(
                    codes::XLSX_UNSUPPORTED_ATTRIBUTE,
                    "an attribute outside the allowlist",
                    local,
                    part,
                ));
            }
        }
        Ok(())
    }

    /// The next step of the part.
    pub(super) fn next<R: Read>(&mut self, rd: &mut XmlReader<'_, R>) -> Result<Step, DataError> {
        loop {
            match rd.next()? {
                Ev::Eof => return Ok(Step::Done),
                Ev::Text => {
                    if self.opaque > 0 {
                        continue;
                    }
                    let Some(top) = self.top() else { continue };
                    if top.text {
                        return Ok(Step::Text);
                    }
                    if rd.text_has_cdata() || !rd.text().bytes().all(is_s) {
                        return Err(bad(
                            codes::XLSX_TEXT,
                            "text where the allowlist allows none",
                            top.name,
                            rd.part(),
                        ));
                    }
                }
                Ev::End => {
                    if self.opaque > 0 {
                        self.opaque -= 1;
                        continue;
                    }
                    if let Some(s) = self.stack.pop() {
                        return Ok(Step::Close(s));
                    }
                }
                Ev::Start => {
                    let part_label = rd.part();
                    let e = rd.element();
                    let (ns, local, attrs) =
                        (e.ns.unwrap_or(Ns::None), e.local.as_str(), e.attrs());
                    // `mc:MustUnderstand` and friends are refused everywhere.
                    Self::check_forbidden(attrs, local, part_label)?;
                    if self.opaque > 0 {
                        self.opaque += 1;
                        continue;
                    }
                    let spec: Option<&'static Spec> = match self.top() {
                        None => {
                            let root = root_name(self.part);
                            let found = find(local, ns).filter(|_| local == root);
                            if found.is_none() {
                                return Err(bad(
                                    codes::XLSX_UNSUPPORTED_ELEMENT,
                                    "the root element is not the expected one",
                                    local,
                                    part_label,
                                ));
                            }
                            found
                        }
                        Some(parent) => match ns {
                            Ns::Ext(k) => {
                                let key = format!("{}:{}", k.prefix(), local);
                                if parent.children.contains(&key.as_str())
                                    && OPAQUE_EXT_ELEMENTS.contains(&key.as_str())
                                {
                                    None
                                } else {
                                    return Err(bad(
                                        codes::XLSX_UNSUPPORTED_ELEMENT,
                                        "an element outside the allowlist",
                                        local,
                                        part_label,
                                    ));
                                }
                            }
                            _ => {
                                let found =
                                    find(local, ns).filter(|_| parent.children.contains(&local));
                                if found.is_none() {
                                    return Err(bad(
                                        codes::XLSX_UNSUPPORTED_ELEMENT,
                                        "an element outside the allowlist",
                                        local,
                                        part_label,
                                    ));
                                }
                                found
                            }
                        },
                    };
                    match spec {
                        // An ignored extension element: opaque.
                        None => self.opaque = 1,
                        Some(s) if s.opaque => self.opaque = 1,
                        Some(s) => {
                            self.check_attrs(s, attrs, local, part_label)?;
                            self.stack.push(s);
                            return Ok(Step::Open(s));
                        }
                    }
                }
            }
        }
    }
}
