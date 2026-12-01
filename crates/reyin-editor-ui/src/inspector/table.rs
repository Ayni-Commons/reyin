//! Table fields: rows, columns, column widths, borders, the cell text grid and
//! the style of the cell selected in the grid.

use dioxus::prelude::*;
use reyin_editor_core::{Editor, ElementProps, MAX_TABLE_SIDE};
use reyin_model::label::{Element as LabelElement, HAlign, TableCell, TextFit, TextStyle, VAlign};
use reyin_model::units::Um;

use crate::fold::Fold;
use crate::inspector::fields::NumberField;
use crate::props_panel::{change_props, try_change_props};

/// A new row after row `after` (the same number of cells as columns).
pub(crate) fn add_row(columns: &[Um], rows: &mut Vec<Vec<TableCell>>, after: usize) {
    if rows.len() >= MAX_TABLE_SIDE {
        return;
    }
    let at = (after + 1).min(rows.len());
    rows.insert(at, vec![blank_cell(); columns.len()]);
}

/// A new column after column `after`, as wide as that one.
pub(crate) fn add_column(columns: &mut Vec<Um>, rows: &mut [Vec<TableCell>], after: usize) {
    if columns.len() >= MAX_TABLE_SIDE {
        return;
    }
    let at = (after + 1).min(columns.len());
    let width = columns.get(after).copied().unwrap_or(Um(10_000));
    columns.insert(at, width);
    for r in rows.iter_mut() {
        r.insert(at.min(r.len()), blank_cell());
    }
}

/// Remove row `at`; the last row stays.
pub(crate) fn remove_row(rows: &mut Vec<Vec<TableCell>>, at: usize) {
    if rows.len() > 1 && at < rows.len() {
        rows.remove(at);
    }
}

/// Remove column `at`; the last column stays.
pub(crate) fn remove_column(columns: &mut Vec<Um>, rows: &mut [Vec<TableCell>], at: usize) {
    if columns.len() > 1 && at < columns.len() {
        columns.remove(at);
        for r in rows.iter_mut() {
            if at < r.len() {
                r.remove(at);
            }
        }
    }
}

fn blank_cell() -> TableCell {
    TableCell {
        text: String::new(),
        style: TextStyle::default(),
        valign: VAlign::default(),
        fit: TextFit::default(),
        invert: false,
    }
}

/// A header is the first row with the header's existing printable styling.
pub(crate) fn has_header(rows: &[Vec<TableCell>]) -> bool {
    rows.first().is_some_and(|row| {
        !row.is_empty()
            && row
                .iter()
                .all(|cell| cell.style.weight >= 700 && cell.invert)
    })
}

/// Add a bold, inverted header while preserving all existing data rows.
pub(crate) fn add_header(columns: &[Um], rows: &mut Vec<Vec<TableCell>>) {
    if rows.len() >= MAX_TABLE_SIDE || columns.is_empty() || has_header(rows) {
        return;
    }
    let mut cell = blank_cell();
    cell.style.weight = 700;
    cell.invert = true;
    rows.insert(0, vec![cell; columns.len()]);
}

/// Put a variable reference in the first available data cell. Existing cell
/// content and a styled header stay intact.
pub(crate) fn add_variable(columns: &[Um], rows: &mut Vec<Vec<TableCell>>, key: &str) -> bool {
    let header = usize::from(has_header(rows));
    if let Some(cell) = rows
        .iter_mut()
        .skip(header)
        .flatten()
        .find(|cell| cell.text.is_empty())
    {
        cell.text = format!("{{{{{key}}}}}");
        return true;
    }
    if columns.is_empty() || rows.len() >= MAX_TABLE_SIDE {
        return false;
    }
    let mut row = vec![blank_cell(); columns.len()];
    row[0].text = format!("{{{{{key}}}}}");
    rows.push(row);
    true
}

fn align_key(a: HAlign) -> &'static str {
    match a {
        HAlign::Left => "left",
        HAlign::Center => "center",
        HAlign::Right => "right",
        HAlign::Justify => "justify",
    }
}

fn align_from(v: &str) -> HAlign {
    match v {
        "center" => HAlign::Center,
        "right" => HAlign::Right,
        "justify" => HAlign::Justify,
        _ => HAlign::Left,
    }
}

fn valign_key(a: VAlign) -> &'static str {
    match a {
        VAlign::Top => "top",
        VAlign::Middle => "middle",
        VAlign::Bottom => "bottom",
    }
}

fn valign_from(v: &str) -> VAlign {
    match v {
        "middle" => VAlign::Middle,
        "bottom" => VAlign::Bottom,
        _ => VAlign::Top,
    }
}

fn fit_key(f: TextFit) -> &'static str {
    match f {
        TextFit::None => "none",
        TextFit::Shrink => "shrink",
        TextFit::Wrap => "wrap",
        TextFit::Clip => "clip",
    }
}

fn fit_from(v: &str) -> TextFit {
    match v {
        "shrink" => TextFit::Shrink,
        "wrap" => TextFit::Wrap,
        "clip" => TextFit::Clip,
        _ => TextFit::None,
    }
}

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, t)| ((*v).to_string(), (*t).to_string()))
        .collect()
}

/// Edit the cell at (`row`, `col`) as one undo step and report on the pane note.
fn edit_cell<F: FnOnce(&mut TableCell)>(
    editor: Signal<Editor>,
    mut note: Signal<String>,
    index: usize,
    row: usize,
    col: usize,
    change: F,
) {
    let result = try_edit_cell(editor, index, row, col, change);
    crate::props_panel::report(&mut note, result);
}

/// Edit a cell as one undo step and return the result (for text-field callbacks).
fn try_edit_cell<F: FnOnce(&mut TableCell)>(
    editor: Signal<Editor>,
    index: usize,
    row: usize,
    col: usize,
    change: F,
) -> Result<(), String> {
    try_change_props(editor, index, None, false, |p| {
        if let ElementProps::Table { rows, .. } = p
            && let Some(cell) = rows.get_mut(row).and_then(|r| r.get_mut(col))
        {
            change(cell);
        }
    })
}

/// Table fields for the element at `index`.
#[component]
pub(crate) fn TableSettings(editor: Signal<Editor>, index: usize, note: Signal<String>) -> Element {
    let (columns, rows, borders) = {
        let ed = editor.read();
        match ed.document().elements.get(index) {
            Some(LabelElement::Table(t)) => (t.columns.clone(), t.rows.clone(), t.borders),
            _ => return rsx! {},
        }
    };
    let n_cols = columns.len();
    let n_rows = rows.len();
    let max = MAX_TABLE_SIDE as f64;
    let rows_out = rows.clone();
    let columns_out = columns.clone();
    let mut selected_cell = use_signal(|| (0usize, 0usize));
    let (cell_row, cell_col) = selected_cell();
    let cell_row = cell_row.min(n_rows.saturating_sub(1));
    let cell_col = cell_col.min(n_cols.saturating_sub(1));
    let selected_style = rows
        .get(cell_row)
        .and_then(|r| r.get(cell_col))
        .map(|c| c.style.clone())
        .unwrap_or_default();
    let selected_valign = rows
        .get(cell_row)
        .and_then(|r| r.get(cell_col))
        .map(|c| c.valign)
        .unwrap_or_default();
    let selected_fit = rows
        .get(cell_row)
        .and_then(|r| r.get(cell_col))
        .map(|c| c.fit)
        .unwrap_or_default();
    let selected_invert = rows
        .get(cell_row)
        .and_then(|r| r.get(cell_col))
        .map(|c| c.invert)
        .unwrap_or(false);
    let style_for = selected_style.clone();
    rsx! {
        Fold { id: "insp-table", title: "Cells", class: "edit",
            div { class: "table-grid",
                for (r, row) in rows_out.iter().enumerate() {
                    div { class: "table-row", key: "{r}",
                        for (c, cell) in row.iter().enumerate() {
                            input {
                                key: "{r}-{c}-{cell.text}",
                                r#type: "text",
                                "aria-label": "Row {r + 1}, column {c + 1}",
                                class: if (r, c) == (cell_row, cell_col) { "table-cell selected" } else { "table-cell" },
                                value: "{cell.text}",
                                onclick: move |_| selected_cell.set((r, c)),
                                onfocus: move |_| selected_cell.set((r, c)),
                                onchange: move |e| {
                                    let text = e.value();
                                    edit_cell(editor, note, index, r, c, |cell_data| cell_data.text = text.clone());
                                },
                            }
                        }
                    }
                }
            }
            div { class: "insp-arrange-row", role: "group", "aria-label": "Rows and columns",
                button { r#type: "button", id: "insp-table-add-row", disabled: n_rows >= MAX_TABLE_SIDE,
                    onclick: move |_| change_props(editor, note, index, None, false, |p| {
                        if let ElementProps::Table { columns, rows, .. } = p {
                            add_row(columns, rows, cell_row);
                        }
                    }),
                    "+ Row" }
                button { r#type: "button", id: "insp-table-add-column", disabled: n_cols >= MAX_TABLE_SIDE,
                    onclick: move |_| change_props(editor, note, index, None, false, |p| {
                        if let ElementProps::Table { columns, rows, .. } = p {
                            add_column(columns, rows, cell_col);
                        }
                    }),
                    "+ Column" }
                button { r#type: "button", id: "insp-table-remove-row", class: "danger", disabled: n_rows <= 1,
                    onclick: move |_| change_props(editor, note, index, None, false, |p| {
                        if let ElementProps::Table { rows, .. } = p {
                            remove_row(rows, cell_row);
                        }
                    }),
                    "Remove row" }
                button { r#type: "button", id: "insp-table-remove-column", class: "danger", disabled: n_cols <= 1,
                    onclick: move |_| change_props(editor, note, index, None, false, |p| {
                        if let ElementProps::Table { columns, rows, .. } = p {
                            remove_column(columns, rows, cell_col);
                        }
                    }),
                    "Remove column" }
            }
            details { class: "insp-cell-style",
            summary { "Cell {cell_row + 1}, {cell_col + 1} style" }
            div { class: "insp-grid2",
                crate::inspector::fields::SelectField {
                    id: "insp-table-cell-font",
                    label: "Font",
                    value: style_for.font.clone().unwrap_or_default().trim().to_string(),
                    options: crate::text_style::font_options(style_for.font.as_deref().unwrap_or("")),
                    on_select: move |v: String| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.style.font = Some(v.trim().to_string()).filter(|s| !s.is_empty());
                    }),
                }
                NumberField {
                    id: "insp-table-cell-size",
                    label: "Text size",
                    value: Some(f64::from(style_for.size_pt)),
                    step: 1.0,
                    min: 1.0,
                    max: 720.0,
                    unit: "pt",
                    on_value: move |v: f64| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.style.size_pt = v as f32;
                    }),
                }
                crate::inspector::fields::SelectField {
                    id: "insp-table-cell-align",
                    label: "Align",
                    value: align_key(style_for.align).to_string(),
                    options: opts(&[("left", "Left"), ("center", "Centre"), ("right", "Right"), ("justify", "Justify")]),
                    on_select: move |v: String| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.style.align = align_from(&v);
                    }),
                }
                crate::inspector::fields::SelectField {
                    id: "insp-table-cell-valign",
                    label: "Vertical align",
                    value: valign_key(selected_valign).to_string(),
                    options: opts(&[("top", "Top"), ("middle", "Middle"), ("bottom", "Bottom")]),
                    on_select: move |v: String| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.valign = valign_from(&v);
                    }),
                }
                crate::inspector::fields::SelectField {
                    id: "insp-table-cell-fit",
                    label: "When too long",
                    value: fit_key(selected_fit).to_string(),
                    options: opts(&[("none", "Leave as is"), ("shrink", "Shrink to fit"), ("wrap", "Wrap lines"), ("clip", "Cut off")]),
                    on_select: move |v: String| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.fit = fit_from(&v);
                    }),
                }
            }
            div { class: "insp-row",
                crate::inspector::fields::CheckField {
                    id: "insp-table-cell-bold",
                    label: "Bold",
                    checked: style_for.weight >= reyin_editor_core::text_runs::BOLD_WEIGHT,
                    on_toggle: move |c: bool| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.style.weight = if c { 700 } else { 400 };
                    }),
                }
                crate::inspector::fields::CheckField {
                    id: "insp-table-cell-invert",
                    label: "White on black",
                    checked: selected_invert,
                    on_toggle: move |c: bool| edit_cell(editor, note, index, cell_row, cell_col, |cell| {
                        cell.invert = c;
                    }),
                }
            }
            }
        }
        Fold { id: "insp-table-look", title: "Look", class: "edit",
            div { class: "insp-grid2",
                NumberField {
                    id: "insp-table-rows",
                    label: "Rows",
                    value: Some(n_rows as f64),
                    step: 1.0,
                    min: 1.0,
                    max,
                    hint: "1 to 40.",
                    on_value: move |v: f64| change_props(editor, note, index, None, false, |p| {
                        if let ElementProps::Table { columns, rows, .. } = p {
                            let n = (v.round() as usize).clamp(1, MAX_TABLE_SIDE);
                            rows.truncate(n);
                            while rows.len() < n {
                                rows.push(vec![blank_cell(); columns.len()]);
                            }
                        }
                    }),
                }
                NumberField {
                    id: "insp-table-columns",
                    label: "Columns",
                    value: Some(n_cols as f64),
                    step: 1.0,
                    min: 1.0,
                    max,
                    hint: "1 to 40.",
                    on_value: move |v: f64| change_props(editor, note, index, None, false, |p| {
                        if let ElementProps::Table { columns, rows, .. } = p {
                            let n = (v.round() as usize).clamp(1, MAX_TABLE_SIDE);
                            let avg = (columns.iter().map(|c| i64::from(c.0)).sum::<i64>()
                                / columns.len().max(1) as i64)
                                .max(1000) as i32;
                            columns.truncate(n);
                            while columns.len() < n {
                                columns.push(Um(avg));
                            }
                            for r in rows.iter_mut() {
                                r.truncate(n);
                                while r.len() < n {
                                    r.push(blank_cell());
                                }
                            }
                        }
                    }),
                }
            }
            crate::inspector::fields::CheckField {
                id: "insp-table-borders",
                label: "Draw borders",
                checked: borders,
                on_toggle: move |c: bool| change_props(editor, note, index, None, false, |p| {
                    if let ElementProps::Table { borders, .. } = p { *borders = c }
                }),
            }
            p { class: "field-hint", "Column widths in millimetres (the table frame sets the overall width)." }
            div { class: "insp-grid2",
                for (c, column) in columns_out.iter().enumerate() {
                    NumberField {
                        id: format!("insp-table-column-{c}"),
                        label: format!("Column {} width", c + 1),
                        value: Some(f64::from(column.0) / 1000.0),
                        step: 0.5,
                        min: 0.1,
                        max: 2000.0,
                        unit: "mm",
                        on_value: move |v: f64| change_props(editor, note, index, None, false, |p| {
                            if let ElementProps::Table { columns, .. } = p
                                && let Some(width) = columns.get_mut(c)
                            {
                                *width = crate::inspector::fields::mm_to_um(v);
                            }
                        }),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_table_edits_keep_the_header_and_existing_data() {
        let columns = [Um(10_000), Um(10_000)];
        let mut first = blank_cell();
        first.text = "Existing data".into();
        let mut rows = vec![vec![first, blank_cell()]];

        add_header(&columns, &mut rows);
        add_header(&columns, &mut rows);
        assert!(has_header(&rows));
        assert_eq!(rows.len(), 2);
        assert!(add_variable(&columns, &mut rows, "lot"));
        assert_eq!(rows[0][0].text, "");
        assert_eq!(rows[1][0].text, "Existing data");
        assert_eq!(rows[1][1].text, "{{lot}}");

        assert!(add_variable(&columns, &mut rows, "serial"));
        assert_eq!(rows[2][0].text, "{{serial}}");
        remove_row(&mut rows, 2);
        assert_eq!(rows.len(), 2);
        assert!(has_header(&rows));

        rows.resize(MAX_TABLE_SIDE, rows[1].clone());
        assert!(!add_variable(&columns, &mut rows, "capacity"));
        assert_eq!(rows.len(), MAX_TABLE_SIDE);
    }
}
