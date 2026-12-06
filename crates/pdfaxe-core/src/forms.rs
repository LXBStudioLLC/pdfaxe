//! Interactive forms (AcroForm): list the fields, fill them in, flatten them.
//!
//! Filling a field writes its value *and* redraws what it looks like. The
//! look matters: a PDF stores a field's value and its picture separately,
//! and a viewer that trusts the picture (most do, PDFAxe's own renderer
//! included) keeps showing the old one unless it is regenerated.
//!
//! What is handled: text fields (single line, multi-line, comb, password),
//! check boxes, radio groups, drop-downs and list boxes; inherited field
//! attributes; rotated widgets; text the field's own font cannot encode (a
//! matching system font is subset-embedded, as for text edits).
//!
//! What is not, and is stated rather than hidden:
//! - Form scripts do not run: calculated totals, formatting and validation
//!   written in JavaScript stay as they are.
//! - XFA forms: the XFA layer is dropped when a field is filled, so viewers
//!   show the AcroForm values just written instead of a stale XFA copy.
//! - Signature fields are listed but never signed, and push buttons hold no
//!   value.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use lopdf::content::Content;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};

use crate::fonts::{embed_replacement, FontHints};
use crate::metrics::{advance, widths_for_font, AdvanceState, GlyphWidths};
use crate::overlay::{
    add_page_resource, draw_on_page, fmt, free_resource_name, hex_token, name_token, num, numbers, rect,
    resolve,
};
use crate::text::{codec_for_font, FontCodec};

const FF_READ_ONLY: i64 = 1;
const FF_REQUIRED: i64 = 1 << 1;
const FF_MULTILINE: i64 = 1 << 12;
const FF_PASSWORD: i64 = 1 << 13;
const FF_RADIO: i64 = 1 << 15;
const FF_PUSH_BUTTON: i64 = 1 << 16;
const FF_COMBO: i64 = 1 << 17;
const FF_EDIT: i64 = 1 << 18;
const FF_MULTI_SELECT: i64 = 1 << 21;
const FF_COMB: i64 = 1 << 24;

/// Annotation flags: hidden, and "do not show on screen".
const ANNOT_HIDDEN: i64 = 1 << 1;
const ANNOT_NO_VIEW: i64 = 1 << 5;

/// The name of the "not selected" state of a check box or radio button.
pub const OFF: &str = "Off";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Checkbox,
    /// A group of radio buttons: one value, one widget per choice.
    Radio,
    Dropdown,
    ListBox,
    /// A push button. It holds no value.
    Button,
    /// A signature field. Listed, never signed.
    Signature,
}

/// One place a field appears on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldWidget {
    /// 1-based page number; 0 when the widget is on no page.
    pub page: u32,
    /// In page user space: left, bottom, right, top.
    pub rect: [f32; 4],
    /// For check boxes and radio buttons: the value this widget stands for.
    pub choice: Option<String>,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormField {
    /// Fully qualified name ("applicant.name").
    pub name: String,
    /// The form author's description of the field, when there is one.
    pub label: Option<String>,
    pub kind: FieldKind,
    /// Text of a text field; the chosen option of a drop-down, list or radio
    /// group (several, one per line, for a multi-select list); the checked
    /// state's name or [`OFF`] for a check box.
    pub value: String,
    /// What a drop-down, list, radio group or check box can be set to.
    pub options: Vec<String>,
    pub read_only: bool,
    pub required: bool,
    pub multiline: bool,
    pub password: bool,
    /// Longest text the field accepts, in characters.
    pub max_len: Option<usize>,
    /// A drop-down that also accepts text that is not one of its options.
    pub editable: bool,
    pub multi_select: bool,
    pub widgets: Vec<FieldWidget>,
}

impl FormField {
    /// Whether [`set_field`] can change this field.
    pub fn fillable(&self) -> bool {
        !self.read_only && !matches!(self.kind, FieldKind::Button | FieldKind::Signature)
    }
}

// ----------------------------------------------------------- text strings

/// A PDF text string (PDFDocEncoding, or UTF-16 / UTF-8 with a byte-order
/// mark) as a Rust string.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else {
        bytes.iter().map(|&b| pdfdoc_char(b)).collect()
    }
}

fn pdfdoc_char(b: u8) -> char {
    const LOW: [char; 8] =
        ['\u{2D8}', '\u{2C7}', '\u{2C6}', '\u{2D9}', '\u{2DD}', '\u{2DB}', '\u{2DA}', '\u{2DC}'];
    const HIGH: [char; 31] = [
        '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚', '™', 'ﬁ',
        'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž',
    ];
    match b {
        0x18..=0x1F => LOW[(b - 0x18) as usize],
        0x80..=0x9E => HIGH[(b - 0x80) as usize],
        0xA0 => '€',
        _ => b as char,
    }
}

/// A Rust string as a PDF text string: plain bytes while it is ASCII (the
/// same in PDFDocEncoding), UTF-16 with a byte-order mark otherwise.
pub(crate) fn encode_text(text: &str) -> Vec<u8> {
    if text.chars().all(|c| matches!(c, ' '..='~' | '\n' | '\r' | '\t')) {
        return text.as_bytes().to_vec();
    }
    let mut out = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn text_of(doc: &Document, obj: &Object) -> Option<String> {
    match resolve(doc, obj) {
        Object::String(bytes, _) => Some(decode_text(bytes)),
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        Object::Stream(stream) => stream.get_plain_content().ok().map(|bytes| decode_text(&bytes)),
        _ => None,
    }
}

fn text_object(text: &str) -> Object {
    let bytes = encode_text(text);
    let format =
        if bytes.starts_with(&[0xFE, 0xFF]) { StringFormat::Hexadecimal } else { StringFormat::Literal };
    Object::String(bytes, format)
}

// ------------------------------------------------------------ field tree

/// Attributes a field takes from its ancestors when it has none of its own.
#[derive(Clone, Default)]
struct Inherited {
    ft: Option<Vec<u8>>,
    ff: Option<i64>,
    v: Option<Object>,
    da: Option<Vec<u8>>,
    q: Option<i64>,
    max_len: Option<i64>,
    opt: Option<Object>,
}

/// A terminal field: the dictionary that owns the value, and its widgets.
struct Node {
    id: ObjectId,
    name: String,
    label: Option<String>,
    inh: Inherited,
    /// Widget annotations, in /Kids order (the field itself when the two
    /// are merged into one dictionary).
    widgets: Vec<ObjectId>,
}

impl Node {
    fn flags(&self) -> i64 {
        self.inh.ff.unwrap_or(0)
    }

    fn kind(&self) -> Option<FieldKind> {
        let ff = self.flags();
        Some(match self.inh.ft.as_deref()? {
            b"Tx" => FieldKind::Text,
            b"Btn" if ff & FF_PUSH_BUTTON != 0 => FieldKind::Button,
            b"Btn" if ff & FF_RADIO != 0 => FieldKind::Radio,
            b"Btn" => FieldKind::Checkbox,
            b"Ch" if ff & FF_COMBO != 0 => FieldKind::Dropdown,
            b"Ch" => FieldKind::ListBox,
            b"Sig" => FieldKind::Signature,
            _ => return None,
        })
    }
}

fn acroform(doc: &Document) -> Option<Dictionary> {
    let catalog = doc.catalog().ok()?;
    resolve(doc, catalog.get(b"AcroForm").ok()?).as_dict().ok().cloned()
}

/// Run `change` on the AcroForm dictionary, wherever it lives.
fn with_acroform(doc: &mut Document, change: impl FnOnce(&mut Dictionary)) {
    let target = doc.catalog().ok().and_then(|c| c.get(b"AcroForm").ok().cloned());
    match target {
        Some(Object::Reference(id)) => {
            if let Ok(dict) = doc.get_object_mut(id).and_then(|o| o.as_dict_mut()) {
                change(dict);
            }
        }
        Some(Object::Dictionary(_)) => {
            if let Ok(Object::Dictionary(dict)) = doc.catalog_mut().and_then(|c| c.get_mut(b"AcroForm")) {
                change(dict);
            }
        }
        _ => {}
    }
}

fn references(doc: &Document, obj: &Object) -> Vec<ObjectId> {
    match resolve(doc, obj) {
        Object::Array(items) => items.iter().filter_map(|o| o.as_reference().ok()).collect(),
        _ => Vec::new(),
    }
}

fn collect(doc: &Document) -> Vec<Node> {
    let Some(acro) = acroform(doc) else { return Vec::new() };
    let roots = acro.get(b"Fields").map(|f| references(doc, f)).unwrap_or_default();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for id in roots {
        walk(doc, id, Inherited::default(), "", 0, &mut seen, &mut out);
    }
    out
}

fn walk(
    doc: &Document,
    id: ObjectId,
    mut inh: Inherited,
    prefix: &str,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
    out: &mut Vec<Node>,
) {
    if depth > 32 || !seen.insert(id) {
        return;
    }
    let Ok(dict) = doc.get_dictionary(id) else { return };
    if let Ok(ft) = dict.get(b"FT").map(|o| resolve(doc, o)).and_then(Object::as_name) {
        inh.ft = Some(ft.to_vec());
    }
    if let Ok(ff) = dict.get(b"Ff").map(|o| resolve(doc, o)).and_then(Object::as_i64) {
        inh.ff = Some(ff);
    }
    if let Ok(v) = dict.get(b"V") {
        inh.v = Some(resolve(doc, v).clone());
    }
    if let Ok(Object::String(da, _)) = dict.get(b"DA").map(|o| resolve(doc, o)) {
        inh.da = Some(da.clone());
    }
    if let Ok(q) = dict.get(b"Q").map(|o| resolve(doc, o)).and_then(Object::as_i64) {
        inh.q = Some(q);
    }
    if let Ok(n) = dict.get(b"MaxLen").map(|o| resolve(doc, o)).and_then(Object::as_i64) {
        inh.max_len = Some(n);
    }
    if let Ok(opt) = dict.get(b"Opt") {
        inh.opt = Some(resolve(doc, opt).clone());
    }
    let partial = dict.get(b"T").ok().and_then(|t| text_of(doc, t));
    let name = match (&partial, prefix.is_empty()) {
        (Some(t), true) => t.clone(),
        (Some(t), false) => format!("{prefix}.{t}"),
        (None, _) => prefix.to_owned(),
    };
    let kids = dict.get(b"Kids").map(|k| references(doc, k)).unwrap_or_default();
    let is_field = |kid: &ObjectId| doc.get_dictionary(*kid).is_ok_and(|d| d.has(b"T"));
    if kids.iter().any(is_field) {
        for kid in kids.into_iter().filter(|k| is_field(k)) {
            walk(doc, kid, inh.clone(), &name, depth + 1, seen, out);
        }
        return;
    }
    if inh.ft.is_none() || name.is_empty() {
        return;
    }
    let widgets = if kids.is_empty() { vec![id] } else { kids };
    let label = dict.get(b"TU").ok().and_then(|t| text_of(doc, t)).filter(|t| !t.trim().is_empty());
    out.push(Node { id, name, label, inh, widgets });
}

/// Which page each annotation sits on.
fn annotation_pages(doc: &Document) -> HashMap<ObjectId, u32> {
    let mut map = HashMap::new();
    for (number, page_id) in doc.get_pages() {
        let Ok(page) = doc.get_dictionary(page_id) else { continue };
        let Ok(annots) = page.get(b"Annots") else { continue };
        for id in references(doc, annots) {
            map.entry(id).or_insert(number);
        }
    }
    map
}

/// The "on" states a widget's normal appearance offers (everything but Off).
fn on_states(doc: &Document, widget: &Dictionary) -> Vec<String> {
    let Some(ap) = widget.get(b"AP").ok().map(|o| resolve(doc, o)).and_then(|o| o.as_dict().ok()) else {
        return Vec::new();
    };
    let Some(Object::Dictionary(states)) = ap.get(b"N").ok().map(|o| resolve(doc, o)) else {
        return Vec::new();
    };
    states.iter().map(|(k, _)| String::from_utf8_lossy(k).into_owned()).filter(|k| k != OFF).collect()
}

/// Options of a choice field as (export value, shown text).
fn choice_options(doc: &Document, opt: Option<&Object>) -> Vec<(String, String)> {
    let Some(Object::Array(items)) = opt.map(|o| resolve(doc, o)) else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| match resolve(doc, item) {
            Object::Array(pair) if pair.len() >= 2 => {
                Some((text_of(doc, &pair[0])?, text_of(doc, &pair[1])?))
            }
            other => text_of(doc, other).map(|t| (t.clone(), t)),
        })
        .collect()
}

/// The state name given to a button that has no picture of being "on" yet.
/// Buttons of a radio group need different ones, or they would all turn on
/// together; their position in the group is the usual choice.
fn default_state(radio: bool, index: usize) -> String {
    if radio {
        index.to_string()
    } else {
        "Yes".to_owned()
    }
}

/// What each widget of a check box or radio group stands for: its
/// appearance state, and the name users know it by (the export value from
/// /Opt when the form has one, else the state name).
fn button_choices(doc: &Document, node: &Node) -> Vec<(Option<String>, String)> {
    let radio = node.kind() == Some(FieldKind::Radio);
    let exports: Vec<Option<String>> = match node.inh.opt.as_ref().map(|o| resolve(doc, o)) {
        Some(Object::Array(items)) => items.iter().map(|o| text_of(doc, o)).collect(),
        _ => Vec::new(),
    };
    node.widgets
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let state = doc.get_dictionary(*id).ok().and_then(|w| on_states(doc, w).into_iter().next());
            let label = exports
                .get(i)
                .cloned()
                .flatten()
                .or_else(|| state.clone())
                .unwrap_or_else(|| default_state(radio, i));
            (state, label)
        })
        .collect()
}

fn describe(doc: &Document, node: &Node, pages: &HashMap<ObjectId, u32>) -> Option<FormField> {
    let kind = node.kind()?;
    let ff = node.flags();
    let choices = if matches!(kind, FieldKind::Checkbox | FieldKind::Radio) {
        button_choices(doc, node)
    } else {
        Vec::new()
    };
    let widgets = node
        .widgets
        .iter()
        .enumerate()
        .filter_map(|(i, id)| {
            let dict = doc.get_dictionary(*id).ok()?;
            let flags = dict.get(b"F").ok().and_then(|o| resolve(doc, o).as_i64().ok()).unwrap_or(0);
            Some(FieldWidget {
                page: pages.get(id).copied().unwrap_or(0),
                rect: rect(doc, dict, b"Rect")?,
                choice: choices.get(i).map(|(_, label)| label.clone()),
                hidden: flags & (ANNOT_HIDDEN | ANNOT_NO_VIEW) != 0,
            })
        })
        .collect();

    let (value, options) = match kind {
        FieldKind::Text => {
            (node.inh.v.as_ref().and_then(|v| text_of(doc, v)).unwrap_or_default(), Vec::new())
        }
        FieldKind::Checkbox | FieldKind::Radio => {
            let state = node.inh.v.as_ref().and_then(|v| text_of(doc, v)).unwrap_or_else(|| OFF.to_owned());
            let value = choices
                .iter()
                .find(|(s, _)| s.as_deref() == Some(state.as_str()))
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| if state.is_empty() { OFF.to_owned() } else { state });
            let mut options: Vec<String> = Vec::new();
            for (_, label) in &choices {
                if !options.contains(label) {
                    options.push(label.clone());
                }
            }
            (value, options)
        }
        FieldKind::Dropdown | FieldKind::ListBox => {
            let options = choice_options(doc, node.inh.opt.as_ref());
            let shown = |export: String| {
                options.iter().find(|(e, _)| *e == export).map(|(_, d)| d.clone()).unwrap_or(export)
            };
            let value = match node.inh.v.as_ref() {
                Some(Object::Array(items)) => {
                    items.iter().filter_map(|o| text_of(doc, o)).map(shown).collect::<Vec<_>>().join("\n")
                }
                Some(other) => text_of(doc, other).map(shown).unwrap_or_default(),
                None => String::new(),
            };
            (value, options.iter().map(|(_, d)| d.clone()).collect())
        }
        FieldKind::Button => (String::new(), Vec::new()),
        FieldKind::Signature => {
            (if node.inh.v.is_some() { "signed".to_owned() } else { String::new() }, Vec::new())
        }
    };

    Some(FormField {
        name: node.name.clone(),
        label: node.label.clone(),
        kind,
        value,
        options,
        read_only: ff & FF_READ_ONLY != 0,
        required: ff & FF_REQUIRED != 0,
        multiline: kind == FieldKind::Text && ff & FF_MULTILINE != 0,
        password: kind == FieldKind::Text && ff & FF_PASSWORD != 0,
        max_len: node.inh.max_len.filter(|n| *n > 0 && kind == FieldKind::Text).map(|n| n as usize),
        editable: kind == FieldKind::Dropdown && ff & FF_EDIT != 0,
        multi_select: kind == FieldKind::ListBox && ff & FF_MULTI_SELECT != 0,
        widgets,
    })
}

/// Every field of the document's form, in the order the form lists them.
/// Empty when the document has no form.
///
/// Fields that share a name are one field shown in several places (that is
/// what the format means by it, and how radio groups are sometimes built),
/// so they are listed once, with all their widgets.
pub fn form_fields(doc: &Document) -> Vec<FormField> {
    let pages = annotation_pages(doc);
    let mut out: Vec<FormField> = Vec::new();
    for field in collect(doc).iter().filter_map(|node| describe(doc, node, &pages)) {
        match out.iter_mut().find(|f| f.name == field.name && f.kind == field.kind) {
            Some(first) => {
                let unset = first.value.is_empty() || first.value == OFF;
                if unset && !field.value.is_empty() {
                    first.value = field.value;
                }
                for option in field.options {
                    if !first.options.contains(&option) {
                        first.options.push(option);
                    }
                }
                first.widgets.extend(field.widgets);
                first.read_only &= field.read_only;
                first.required |= field.required;
            }
            None => out.push(field),
        }
    }
    out
}

/// How many signature fields of the document have been signed. Any change
/// saved from a signed document leaves those signatures invalid.
pub fn signature_count(doc: &Document) -> usize {
    collect(doc).iter().filter(|n| n.kind() == Some(FieldKind::Signature) && n.inh.v.is_some()).count()
}

/// Whether the form also carries an XFA layer (dropped when a field is set).
pub fn has_xfa(doc: &Document) -> bool {
    acroform(doc).is_some_and(|a| a.has(b"XFA"))
}

// ---------------------------------------------------------------- filling

/// Set one field by its fully qualified name and redraw how it looks.
///
/// - Text: the text itself (line breaks only survive in multi-line fields).
/// - Check box: `Off` / empty / `false` / `no` / `0` to clear; the box's own
///   state name, or `on` / `true` / `yes` / `1` / `x`, to tick.
/// - Radio group, drop-down, list: one of [`FormField::options`] (a
///   multi-select list takes several, one per line); empty clears.
///
/// Read-only fields, push buttons and signature fields are refused. On an
/// error the document may hold a partial change - callers that need
/// all-or-nothing work on a copy.
pub fn set_field(doc: &mut Document, name: &str, value: &str) -> Result<()> {
    let nodes: Vec<Node> = collect(doc).into_iter().filter(|n| n.name == name).collect();
    if nodes.is_empty() {
        bail!("this form has no field named \"{name}\"");
    }
    // A value that is nobody's choice is an error; a value that is one
    // same-named button's choice switches the others off.
    let mut known: Vec<String> = Vec::new();
    let mut somebody_takes_it = false;
    let mut any_button = false;
    for node in &nodes {
        if let Some(kind @ (FieldKind::Checkbox | FieldKind::Radio)) = node.kind() {
            any_button = true;
            let choices = button_choices(doc, node);
            somebody_takes_it |= !matches!(pick_button(&choices, kind, value), ButtonPick::Unknown);
            for (_, label) in choices {
                if !known.contains(&label) {
                    known.push(label);
                }
            }
        }
    }
    if any_button && !somebody_takes_it {
        bail!(
            "\"{}\" is not a choice of the field \"{name}\" (it takes: {}, or Off)",
            value.trim(),
            known.join(", ")
        );
    }
    for node in &nodes {
        let Some(kind) = node.kind() else { continue };
        if node.flags() & FF_READ_ONLY != 0 {
            bail!("the field \"{name}\" is read-only");
        }
        match kind {
            FieldKind::Text => set_text(doc, node, value)?,
            FieldKind::Checkbox | FieldKind::Radio => set_button(doc, node, kind, value)?,
            FieldKind::Dropdown | FieldKind::ListBox => set_choice(doc, node, kind, value)?,
            FieldKind::Button => bail!("\"{name}\" is a push button; it holds no value"),
            FieldKind::Signature => bail!("\"{name}\" is a signature field; PDFAxe does not sign documents"),
        }
    }
    // A stale XFA copy of the form would win over what was just written.
    with_acroform(doc, |acro| {
        acro.remove(b"XFA");
    });
    Ok(())
}

/// Set several fields; stops at the first one that fails. Returns how many
/// were set.
pub fn fill_form(doc: &mut Document, values: &[(String, String)]) -> Result<usize> {
    for (name, value) in values {
        set_field(doc, name, value)?;
    }
    Ok(values.len())
}

fn field_dict_mut(doc: &mut Document, id: ObjectId) -> Result<&mut Dictionary> {
    doc.get_object_mut(id).and_then(|o| o.as_dict_mut()).map_err(|e| anyhow!("form field unavailable: {e}"))
}

fn set_text(doc: &mut Document, node: &Node, value: &str) -> Result<()> {
    let ff = node.flags();
    let mut text: String = value.replace("\r\n", "\n").replace('\r', "\n").replace('\t', " ");
    if ff & FF_MULTILINE == 0 {
        text = text.replace('\n', " ");
    }
    text.retain(|c| c == '\n' || !c.is_control());
    let max = node.inh.max_len.filter(|n| *n > 0).map(|n| n as usize);
    if let Some(max) = max {
        let len = text.chars().count();
        if len > max {
            bail!("the field \"{}\" holds at most {max} characters ({len} given)", node.name);
        }
    }
    let shown = if ff & FF_PASSWORD != 0 { "*".repeat(text.chars().count()) } else { text.clone() };
    let style = TextStyle {
        quad: node.inh.q.unwrap_or(0),
        multiline: ff & FF_MULTILINE != 0,
        comb: max.filter(|_| ff & FF_COMB != 0 && ff & FF_MULTILINE == 0),
    };
    for &widget in &node.widgets {
        write_appearance(doc, node, widget, &Shown::Text(&shown, style))?;
    }
    let field = field_dict_mut(doc, node.id)?;
    field.set("V", text_object(&text));
    field.remove(b"RV");
    Ok(())
}

/// What a value means to one check box or radio group.
enum ButtonPick {
    Clear,
    /// The widget (by position) that stands for the value.
    Widget(usize),
    Unknown,
}

fn pick_button(choices: &[(Option<String>, String)], kind: FieldKind, value: &str) -> ButtonPick {
    let wanted = value.trim();
    let lower = wanted.to_ascii_lowercase();
    if wanted.is_empty() || ["off", "false", "no", "0", "unchecked"].contains(&lower.as_str()) {
        return ButtonPick::Clear;
    }
    choices
        .iter()
        .position(|(_, label)| label == wanted)
        .or_else(|| choices.iter().position(|(state, _)| state.as_deref() == Some(wanted)))
        .or_else(|| choices.iter().position(|(_, label)| label.eq_ignore_ascii_case(wanted)))
        .or_else(|| {
            let tick = ["on", "true", "yes", "1", "x", "checked"].contains(&lower.as_str());
            (kind == FieldKind::Checkbox && tick && !choices.is_empty()).then_some(0)
        })
        .map_or(ButtonPick::Unknown, ButtonPick::Widget)
}

/// Set one check box or radio group. A value that belongs to a same-named
/// sibling rather than to this node switches this one off.
fn set_button(doc: &mut Document, node: &Node, kind: FieldKind, value: &str) -> Result<()> {
    let choices = button_choices(doc, node);
    let chosen: Option<usize> = match pick_button(&choices, kind, value) {
        ButtonPick::Widget(i) => Some(i),
        ButtonPick::Clear | ButtonPick::Unknown => None,
    };
    let radio = kind == FieldKind::Radio;
    let state: Option<String> =
        chosen.map(|i| choices[i].0.clone().unwrap_or_else(|| default_state(radio, i)));

    for (i, &widget) in node.widgets.iter().enumerate() {
        // Widgets that share the chosen state are one choice shown twice.
        let on = chosen == Some(i) || (choices[i].0.is_some() && choices[i].0 == state);
        if on && choices[i].0.is_none() {
            draw_default_button(doc, widget, state.as_deref().unwrap_or("Yes"), radio)?;
        }
        let name = if on { state.as_deref().unwrap_or(OFF) } else { OFF };
        field_dict_mut(doc, widget)?.set("AS", Object::Name(name.as_bytes().to_vec()));
    }
    let v = state.as_deref().unwrap_or(OFF).as_bytes().to_vec();
    field_dict_mut(doc, node.id)?.set("V", Object::Name(v));
    Ok(())
}

fn set_choice(doc: &mut Document, node: &Node, kind: FieldKind, value: &str) -> Result<()> {
    let ff = node.flags();
    let options = choice_options(doc, node.inh.opt.as_ref());
    let wanted: Vec<&str> = if kind == FieldKind::ListBox && ff & FF_MULTI_SELECT != 0 {
        value.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
    } else if value.trim().is_empty() {
        Vec::new()
    } else {
        vec![value.trim()]
    };
    let free_text = kind == FieldKind::Dropdown && ff & FF_EDIT != 0;
    // (export value, shown text, index in the options)
    let mut picked: Vec<(String, String, Option<usize>)> = Vec::new();
    for want in wanted {
        let found = options
            .iter()
            .position(|(_, shown)| shown == want)
            .or_else(|| options.iter().position(|(export, _)| export == want))
            .or_else(|| options.iter().position(|(_, shown)| shown.eq_ignore_ascii_case(want)));
        match found {
            Some(i) => picked.push((options[i].0.clone(), options[i].1.clone(), Some(i))),
            None if free_text => picked.push((want.to_owned(), want.to_owned(), None)),
            None => {
                let known: Vec<&str> = options.iter().map(|(_, shown)| shown.as_str()).collect();
                bail!(
                    "\"{want}\" is not an option of the field \"{}\" (it offers: {})",
                    node.name,
                    known.join(", ")
                );
            }
        }
    }

    let mut indices: Vec<usize> = picked.iter().filter_map(|p| p.2).collect();
    indices.sort_unstable();
    indices.dedup();
    let shown_text = picked.first().map(|p| p.1.clone()).unwrap_or_default();
    for &widget in &node.widgets {
        let shown = if kind == FieldKind::ListBox {
            Shown::List { options: options.iter().map(|(_, s)| s.as_str()).collect(), selected: &indices }
        } else {
            Shown::Text(
                &shown_text,
                TextStyle { quad: node.inh.q.unwrap_or(0), multiline: false, comb: None },
            )
        };
        write_appearance(doc, node, widget, &shown)?;
    }

    let field = field_dict_mut(doc, node.id)?;
    match picked.len() {
        0 => {
            field.remove(b"V");
        }
        1 => field.set("V", text_object(&picked[0].0)),
        _ => field.set("V", Object::Array(picked.iter().map(|p| text_object(&p.0)).collect())),
    }
    if indices.is_empty() || indices.len() != picked.len() {
        field.remove(b"I");
    } else {
        field.set("I", Object::Array(indices.iter().map(|i| Object::Integer(*i as i64)).collect()));
    }
    Ok(())
}

// ------------------------------------------------------------ appearance

#[derive(Clone, Copy)]
struct TextStyle {
    /// 0 left, 1 centred, 2 right.
    quad: i64,
    multiline: bool,
    /// Number of equal cells the characters are spread over.
    comb: Option<usize>,
}

/// What a text-like widget should show.
enum Shown<'a> {
    Text(&'a str, TextStyle),
    /// A list box: every option, the selected ones highlighted.
    List {
        options: Vec<&'a str>,
        selected: &'a [usize],
    },
}

/// The default appearance string: which font, what size, what colour.
struct DefaultAppearance {
    font: Vec<u8>,
    /// 0 means "pick a size that fits".
    size: f32,
    /// A colour-setting operator with its operands ("0 0 0 rg").
    colour: String,
}

fn parse_da(da: &[u8]) -> DefaultAppearance {
    let tokens: Vec<&[u8]> =
        da.split(|b| b.is_ascii_whitespace() || *b == 0).filter(|t| !t.is_empty()).collect();
    let mut out = DefaultAppearance { font: b"Helv".to_vec(), size: 0.0, colour: "0 g".to_owned() };
    let number =
        |t: &[u8]| std::str::from_utf8(t).ok().and_then(|s| s.parse::<f32>().ok()).filter(|v| v.is_finite());
    for (i, token) in tokens.iter().enumerate() {
        let operands = |n: usize| -> Option<Vec<f32>> {
            if i < n {
                return None;
            }
            tokens[i - n..i].iter().map(|t| number(t)).collect()
        };
        match *token {
            b"Tf" if i >= 2 => {
                if let (Some(name), Some(size)) = (tokens[i - 2].strip_prefix(b"/"), number(tokens[i - 1])) {
                    out.font = unescape_name(name);
                    out.size = size.abs();
                }
            }
            b"g" | b"rg" | b"k" => {
                let n = match *token {
                    b"g" => 1,
                    b"rg" => 3,
                    _ => 4,
                };
                if let Some(values) = operands(n) {
                    let values: Vec<String> = values.iter().map(|v| fmt(*v)).collect();
                    out.colour = format!("{} {}", values.join(" "), String::from_utf8_lossy(token));
                }
            }
            _ => {}
        }
    }
    out
}

fn unescape_name(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
        if raw[i] == b'#'
            && raw.len() >= i + 3
            && let (Some(hi), Some(lo)) = (hex(raw[i + 1]), hex(raw[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

/// A font ready to write text with: how to encode it, how wide it comes out.
struct TextFont {
    resource: Vec<u8>,
    object: Object,
    encoder: Encoder,
    widths: Option<GlyphWidths>,
}

enum Encoder {
    Simple(FontCodec),
    /// An embedded stand-in: char -> two-byte code.
    Cid(HashMap<char, u16>),
}

impl TextFont {
    fn encode(&self, text: &str) -> Vec<u8> {
        match &self.encoder {
            Encoder::Simple(codec) => codec.encode(text).unwrap_or_default(),
            Encoder::Cid(map) => {
                text.chars().flat_map(|c| map.get(&c).copied().unwrap_or(0).to_be_bytes()).collect()
            }
        }
    }

    fn width(&self, text: &str, size: f32) -> f32 {
        let bytes = self.encode(text);
        let state = AdvanceState { font_size: size, ..Default::default() };
        self.widths
            .as_ref()
            .and_then(|w| advance(w, &bytes, &state))
            .unwrap_or_else(|| text.chars().count() as f32 * size * 0.5)
    }
}

fn font_dict_hints(doc: &Document, font: &Dictionary) -> (String, FontHints) {
    let base = font
        .get(b"BaseFont")
        .ok()
        .and_then(|o| resolve(doc, o).as_name().ok())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .unwrap_or_else(|| "Helvetica".to_owned());
    let mut hints = FontHints::default();
    if let Some(desc) =
        font.get(b"FontDescriptor").ok().map(|o| resolve(doc, o)).and_then(|o| o.as_dict().ok())
        && let Some(flags) = desc.get(b"Flags").ok().and_then(|f| resolve(doc, f).as_i64().ok())
    {
        hints.fixed = flags & 1 != 0;
        hints.serif = flags & 2 != 0;
        hints.italic = flags & 64 != 0;
    }
    let lower = base.to_ascii_lowercase();
    hints.bold |= lower.contains("bold");
    hints.italic |= lower.contains("italic") || lower.contains("oblique");
    hints.fixed |= lower.contains("courier");
    hints.serif |= lower.contains("times");
    (base, hints)
}

fn fonts_of(doc: &Document, resources: &Object) -> Option<Dictionary> {
    let resources = resolve(doc, resources).as_dict().ok()?;
    resolve(doc, resources.get(b"Font").ok()?).as_dict().ok().cloned()
}

/// The font the default appearance names: from the form's shared resources,
/// else from the widget's current appearance.
fn find_font(doc: &Document, acro: &Dictionary, current: Option<&Stream>, name: &[u8]) -> Option<Object> {
    acro.get(b"DR")
        .ok()
        .and_then(|dr| fonts_of(doc, dr))
        .and_then(|fonts| fonts.get(name).ok().cloned())
        .or_else(|| {
            let resources = current?.dict.get(b"Resources").ok()?;
            fonts_of(doc, resources)?.get(name).ok().cloned()
        })
}

/// A font that can write `sample`: the field's own when it can encode every
/// character, otherwise a system font embedded as a subset.
fn text_font(
    doc: &mut Document,
    acro: &Dictionary,
    current: Option<&Stream>,
    da_font: &[u8],
    sample: &str,
) -> Result<TextFont> {
    let chars: BTreeSet<char> = sample.chars().filter(|c| !c.is_control()).collect();
    let all: String = chars.iter().collect();
    let mut identity = ("Helvetica".to_owned(), FontHints::default());

    match find_font(doc, acro, current, da_font) {
        Some(object) => {
            if let Ok(dict) = resolve(doc, &object).as_dict().cloned() {
                identity = font_dict_hints(doc, &dict);
                let codec = codec_for_font(doc, &dict);
                if codec.encode(&all).is_some() {
                    let widths = widths_for_font(doc, &dict);
                    return Ok(TextFont {
                        resource: da_font.to_vec(),
                        object,
                        encoder: Encoder::Simple(codec),
                        widths,
                    });
                }
            }
        }
        None => {
            // The form names a font it does not carry. Helvetica is what a
            // viewer falls back to; supply it under the name the form uses.
            let helvetica = dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            };
            let codec = codec_for_font(doc, &helvetica);
            if codec.encode(&all).is_some() {
                let widths = widths_for_font(doc, &helvetica);
                let id = doc.add_object(helvetica);
                return Ok(TextFont {
                    resource: da_font.to_vec(),
                    object: Object::Reference(id),
                    encoder: Encoder::Simple(codec),
                    widths,
                });
            }
        }
    }

    let embedded = embed_replacement(doc, &identity.0, identity.1, &chars).map_err(|e| {
        anyhow!("the field's font cannot show that text, and no installed font could stand in ({e})")
    })?;
    let widths = doc.get_dictionary(embedded.font_id).ok().cloned().and_then(|d| widths_for_font(doc, &d));
    Ok(TextFont {
        resource: format!("PAXF{}", embedded.font_id.0).into_bytes(),
        object: Object::Reference(embedded.font_id),
        encoder: Encoder::Cid(embedded.encode),
        widths,
    })
}

/// How a widget is drawn apart from its text.
struct Look {
    rect: [f32; 4],
    /// Counter-clockwise quarter turns of the content inside the rectangle.
    rotation: i64,
    border: f32,
    background: Vec<f32>,
    border_colour: Vec<f32>,
}

fn look(doc: &Document, widget: &Dictionary) -> Result<Look> {
    let rect =
        rect(doc, widget, b"Rect").ok_or_else(|| anyhow!("a form field has no rectangle to draw in"))?;
    let mk = widget.get(b"MK").ok().map(|o| resolve(doc, o)).and_then(|o| o.as_dict().ok());
    let colour = |key: &[u8]| {
        mk.and_then(|m| m.get(key).ok())
            .map(|o| numbers(doc, o))
            .filter(|c| matches!(c.len(), 1 | 3 | 4))
            .unwrap_or_default()
    };
    let rotation = mk
        .and_then(|m| m.get(b"R").ok())
        .and_then(|o| num(resolve(doc, o)))
        .map(|r| ((r / 90.0).round() as i64).rem_euclid(4) * 90)
        .unwrap_or(0);
    let border_colour = colour(b"BC");
    let style_width = widget
        .get(b"BS")
        .ok()
        .map(|o| resolve(doc, o))
        .and_then(|o| o.as_dict().ok())
        .and_then(|bs| bs.get(b"W").ok())
        .and_then(|w| num(resolve(doc, w)));
    let array_width = widget.get(b"Border").ok().map(|o| numbers(doc, o)).and_then(|b| b.get(2).copied());
    let border = style_width
        .or(array_width)
        .unwrap_or(if border_colour.is_empty() { 0.0 } else { 1.0 })
        .clamp(0.0, 12.0);
    Ok(Look { rect, rotation, border, background: colour(b"BG"), border_colour })
}

fn colour_op(values: &[f32], stroke: bool) -> Option<String> {
    let op = match (values.len(), stroke) {
        (1, false) => "g",
        (1, true) => "G",
        (3, false) => "rg",
        (3, true) => "RG",
        (4, false) => "k",
        (4, true) => "K",
        _ => return None,
    };
    Some(format!("{} {op}", values.iter().map(|v| fmt(*v)).collect::<Vec<_>>().join(" ")))
}

/// Background and border of a widget drawn from scratch, in a `w` × `h` box.
fn frame_ops(look: &Look, w: f32, h: f32) -> String {
    let mut out = String::new();
    if let Some(fill) = colour_op(&look.background, false) {
        out.push_str(&format!("q\n{fill}\n0 0 {} {} re\nf\nQ\n", fmt(w), fmt(h)));
    }
    if look.border > 0.0
        && let Some(stroke) = colour_op(&look.border_colour, true)
    {
        let half = look.border / 2.0;
        out.push_str(&format!(
            "q\n{stroke}\n{} w\n{} {} {} {} re\nS\nQ\n",
            fmt(look.border),
            fmt(half),
            fmt(half),
            fmt(w - look.border),
            fmt(h - look.border)
        ));
    }
    out
}

/// The matrix that turns a `w` × `h` appearance by `rotation` degrees
/// counter-clockwise so it fills the widget's rectangle.
fn rotation_matrix(rotation: i64, w: f32, h: f32) -> Option<Vec<Object>> {
    let m: [f32; 6] = match rotation {
        90 => [0.0, 1.0, -1.0, 0.0, h, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0, w, h],
        270 => [0.0, -1.0, 1.0, 0.0, 0.0, w],
        _ => return None,
    };
    Some(m.iter().map(|v| Object::Real(f64::from(*v))).collect())
}

/// Break `text` into lines no wider than `width`, keeping explicit breaks.
fn wrap(font: &TextFont, text: &str, size: f32, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if line.is_empty() || font.width(&candidate, size) <= width {
                line = candidate;
            } else {
                lines.push(std::mem::take(&mut line));
                line = word.to_owned();
            }
            // A single word wider than the field is broken where it must be.
            while font.width(&line, size) > width && line.chars().count() > 1 {
                let mut head = String::new();
                for ch in line.chars() {
                    let mut longer = head.clone();
                    longer.push(ch);
                    if !head.is_empty() && font.width(&longer, size) > width {
                        break;
                    }
                    head = longer;
                }
                let rest: String = line.chars().skip(head.chars().count()).collect();
                lines.push(head);
                line = rest;
            }
        }
        lines.push(line);
    }
    lines
}

/// Where text may go inside an appearance: the box, and its border width.
struct Area {
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    border: f32,
}

/// The marked-content block that holds a text field's text.
fn text_block(font: &TextFont, da: &DefaultAppearance, area: &Area, text: &str, style: TextStyle) -> String {
    let pad = area.border.max(1.0) + 1.0;
    let inner_w = (area.w - 2.0 * pad).max(1.0);
    let inner_h = (area.h - 2.0 * area.border).max(1.0);
    let mut size = da.size;
    let mut lines: Vec<String>;
    if style.multiline {
        if size <= 0.0 {
            size = 12.0;
            // Shrink until the text fits, within reason.
            while size > 6.0 && wrap(font, text, size, inner_w).len() as f32 * size * 1.15 > inner_h {
                size -= 0.5;
            }
        }
        lines = wrap(font, text, size, inner_w);
    } else {
        if size <= 0.0 {
            let by_height = inner_h / 1.25;
            let by_width =
                if style.comb.is_some() { f32::MAX } else { inner_w / font.width(text, 1.0).max(0.001) };
            size = by_height.min(by_width).clamp(4.0, 36.0);
        }
        lines = vec![text.to_owned()];
    }
    lines.retain(|l| !l.is_empty() || style.multiline);

    let mut out = String::from("/Tx BMC\nq\n");
    out.push_str(&format!(
        "{} {} {} {} re\nW\nn\n",
        fmt(area.x0 + area.border),
        fmt(area.y0 + area.border),
        fmt((area.w - 2.0 * area.border).max(0.0)),
        fmt((area.h - 2.0 * area.border).max(0.0))
    ));
    out.push_str(&format!("BT\n{}\n{} {} Tf\n", da.colour, name_token(&font.resource), fmt(size)));
    let place = |out: &mut String, x: f32, y: f32, piece: &str| {
        out.push_str(&format!("1 0 0 1 {} {} Tm\n{} Tj\n", fmt(x), fmt(y), hex_token(&font.encode(piece))));
    };
    let aligned = |line: &str| match style.quad {
        1 => area.x0 + (area.w - font.width(line, size)) / 2.0,
        2 => area.x0 + area.w - pad - font.width(line, size),
        _ => area.x0 + pad,
    };

    if let (Some(cells), false) = (style.comb, style.multiline) {
        let cell = area.w / cells.max(1) as f32;
        let baseline = area.y0 + (area.h - size * 0.72) / 2.0;
        for (i, ch) in text.chars().take(cells).enumerate() {
            let piece = ch.to_string();
            let x = area.x0 + i as f32 * cell + (cell - font.width(&piece, size)) / 2.0;
            place(&mut out, x, baseline, &piece);
        }
    } else if style.multiline {
        let leading = size * 1.15;
        let mut baseline = area.y0 + area.h - pad - size * 0.85;
        for line in &lines {
            if !line.is_empty() {
                place(&mut out, aligned(line), baseline, line);
            }
            baseline -= leading;
        }
    } else if let Some(line) = lines.first() {
        let baseline = (area.y0 + (area.h - size * 0.72) / 2.0).max(area.y0 + area.border);
        place(&mut out, aligned(line), baseline, line);
    }
    out.push_str("ET\nQ\nEMC\n");
    out
}

/// The marked-content block of a list box: its options, selected rows
/// highlighted, scrolled so the first selected row is visible.
fn list_block(
    font: &TextFont,
    da: &DefaultAppearance,
    area: &Area,
    options: &[&str],
    selected: &[usize],
) -> String {
    let size = if da.size > 0.0 { da.size } else { 12.0 };
    let leading = size * 1.2;
    let pad = area.border.max(1.0) + 1.0;
    let visible = (((area.h - 2.0 * area.border) / leading).floor() as usize).max(1);
    let first = selected.first().copied().unwrap_or(0);
    let top = if first >= visible { (first + 1).saturating_sub(visible) } else { 0 };

    let mut out = String::from("/Tx BMC\nq\n");
    out.push_str(&format!(
        "{} {} {} {} re\nW\nn\n",
        fmt(area.x0 + area.border),
        fmt(area.y0 + area.border),
        fmt((area.w - 2.0 * area.border).max(0.0)),
        fmt((area.h - 2.0 * area.border).max(0.0))
    ));
    let row_top = |row: usize| area.y0 + area.h - area.border - (row - top) as f32 * leading;
    for &row in selected.iter().filter(|r| **r >= top && **r < top + visible) {
        out.push_str(&format!(
            "0.6 0.757 0.855 rg\n{} {} {} {} re\nf\n",
            fmt(area.x0 + area.border),
            fmt(row_top(row) - leading),
            fmt((area.w - 2.0 * area.border).max(0.0)),
            fmt(leading)
        ));
    }
    out.push_str(&format!("BT\n{}\n{} {} Tf\n", da.colour, name_token(&font.resource), fmt(size)));
    for (row, option) in options.iter().enumerate().skip(top).take(visible) {
        if option.is_empty() {
            continue;
        }
        let baseline = row_top(row) - leading + (leading - size * 0.72) / 2.0;
        out.push_str(&format!(
            "1 0 0 1 {} {} Tm\n{} Tj\n",
            fmt(area.x0 + pad),
            fmt(baseline),
            hex_token(&font.encode(option))
        ));
    }
    out.push_str("ET\nQ\nEMC\n");
    out
}

/// A widget's current normal appearance, when it is a single stream.
fn normal_appearance(doc: &Document, widget: &Dictionary) -> Option<Stream> {
    let ap = resolve(doc, widget.get(b"AP").ok()?).as_dict().ok()?;
    match resolve(doc, ap.get(b"N").ok()?) {
        Object::Stream(stream) => Some(stream.clone()),
        _ => None,
    }
}

/// Split an existing appearance around its `/Tx BMC … EMC` block, so the
/// form author's background and border survive a refill.
fn split_around_text(stream: &Stream) -> Option<(Vec<u8>, Vec<u8>)> {
    let content = Content::decode(&stream.get_plain_content().ok()?).ok()?;
    let ops = content.operations;
    let start = ops.iter().position(|op| {
        op.operator == "BMC" && op.operands.first().and_then(|o| o.as_name().ok()) == Some(b"Tx".as_slice())
    })?;
    let mut depth = 0usize;
    let mut end = None;
    for (i, op) in ops.iter().enumerate().skip(start) {
        match op.operator.as_str() {
            "BMC" | "BDC" => depth += 1,
            "EMC" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let before = Content { operations: ops[..start].to_vec() }.encode().ok()?;
    let after = Content { operations: ops[end + 1..].to_vec() }.encode().ok()?;
    Some((before, after))
}

/// Redraw one widget of a text-like field (text, drop-down, list box).
fn write_appearance(doc: &mut Document, node: &Node, widget_id: ObjectId, shown: &Shown) -> Result<()> {
    let widget = doc.get_dictionary(widget_id).map_err(|e| anyhow!("form field unavailable: {e}"))?.clone();
    let look = look(doc, &widget)?;
    let acro = acroform(doc).unwrap_or_default();
    let da_bytes = node
        .inh
        .da
        .clone()
        .or_else(|| match acro.get(b"DA").ok().map(|o| resolve(doc, o)) {
            Some(Object::String(bytes, _)) => Some(bytes.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let da = parse_da(&da_bytes);
    let current = normal_appearance(doc, &widget);

    let sample: String = match shown {
        Shown::Text(text, _) => (*text).to_owned(),
        Shown::List { options, .. } => options.concat(),
    };
    let needs_font = sample.chars().any(|c| !c.is_control());
    let font =
        if needs_font { Some(text_font(doc, &acro, current.as_ref(), &da.font, &sample)?) } else { None };

    // Keep the existing frame (and its coordinate system) when there is one
    // to keep; otherwise draw background and border from the widget's own
    // description.
    let kept = current.as_ref().and_then(|stream| {
        let bbox = rect(doc, &stream.dict, b"BBox")?;
        let (before, after) = split_around_text(stream)?;
        Some((bbox, before, after))
    });
    let (rect_w, rect_h) = (look.rect[2] - look.rect[0], look.rect[3] - look.rect[1]);
    let turned = look.rotation == 90 || look.rotation == 270;
    let (area, mut content, after, bbox, matrix) = match kept {
        Some((bbox, before, after)) => {
            let area = Area {
                x0: bbox[0],
                y0: bbox[1],
                w: bbox[2] - bbox[0],
                h: bbox[3] - bbox[1],
                border: look.border,
            };
            let matrix = current.as_ref().and_then(|s| s.dict.get(b"Matrix").ok().cloned());
            (area, before, after, bbox, matrix)
        }
        None => {
            let (w, h) = if turned { (rect_h, rect_w) } else { (rect_w, rect_h) };
            let area = Area { x0: 0.0, y0: 0.0, w, h, border: look.border };
            let matrix = rotation_matrix(look.rotation, w, h).map(Object::Array);
            (area, frame_ops(&look, w, h).into_bytes(), Vec::new(), [0.0, 0.0, w, h], matrix)
        }
    };

    let block = match (&font, shown) {
        (None, _) => "/Tx BMC\nEMC\n".to_owned(),
        (Some(font), Shown::Text(text, style)) => text_block(font, &da, &area, text, *style),
        (Some(font), Shown::List { options, selected }) => list_block(font, &da, &area, options, selected),
    };
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    content.extend_from_slice(block.as_bytes());
    content.extend_from_slice(&after);

    let mut resources = current
        .as_ref()
        .and_then(|s| s.dict.get(b"Resources").ok())
        .and_then(|o| resolve(doc, o).as_dict().ok().cloned())
        .unwrap_or_default();
    if let Some(font) = &font {
        let mut fonts = resources
            .get(b"Font")
            .ok()
            .and_then(|o| resolve(doc, o).as_dict().ok().cloned())
            .unwrap_or_default();
        fonts.set(font.resource.clone(), font.object.clone());
        resources.set("Font", Object::Dictionary(fonts));
    }
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => Object::Array(bbox.iter().map(|v| Object::Real(f64::from(*v))).collect()),
        "Resources" => Object::Dictionary(resources),
    };
    if let Some(matrix) = matrix {
        dict.set("Matrix", matrix);
    }
    let stream_id = doc.add_object(Stream::new(dict, content));

    let mut ap =
        widget.get(b"AP").ok().and_then(|o| resolve(doc, o).as_dict().ok().cloned()).unwrap_or_default();
    ap.set("N", Object::Reference(stream_id));
    field_dict_mut(doc, widget_id)?.set("AP", Object::Dictionary(ap));
    Ok(())
}

/// Give a check box or radio button that has no picture of its "on" state a
/// plain one: a tick, or a dot.
fn draw_default_button(doc: &mut Document, widget_id: ObjectId, state: &str, radio: bool) -> Result<()> {
    let widget = doc.get_dictionary(widget_id).map_err(|e| anyhow!("form field unavailable: {e}"))?.clone();
    let look = look(doc, &widget)?;
    let (w, h) = (look.rect[2] - look.rect[0], look.rect[3] - look.rect[1]);
    let frame = frame_ops(&look, w, h);
    let (cx, cy, s) = (w / 2.0, h / 2.0, w.min(h));
    let mark = if radio {
        // A filled circle from four Bézier arcs.
        let r = s * 0.25;
        let k = r * 0.5523;
        format!(
            "q\n0 g\n{} {} m\n{} {} {} {} {} {} c\n{} {} {} {} {} {} c\n{} {} {} {} {} {} c\n{} {} {} {} {} {} c\nf\nQ\n",
            fmt(cx + r), fmt(cy),
            fmt(cx + r), fmt(cy + k), fmt(cx + k), fmt(cy + r), fmt(cx), fmt(cy + r),
            fmt(cx - k), fmt(cy + r), fmt(cx - r), fmt(cy + k), fmt(cx - r), fmt(cy),
            fmt(cx - r), fmt(cy - k), fmt(cx - k), fmt(cy - r), fmt(cx), fmt(cy - r),
            fmt(cx + k), fmt(cy - r), fmt(cx + r), fmt(cy - k), fmt(cx + r), fmt(cy),
        )
    } else {
        format!(
            "q\n0 G\n{} w\n1 J\n1 j\n{} {} m\n{} {} l\n{} {} l\nS\nQ\n",
            fmt((s * 0.09).max(0.8)),
            fmt(cx - s * 0.30),
            fmt(cy - s * 0.02),
            fmt(cx - s * 0.10),
            fmt(cy - s * 0.22),
            fmt(cx + s * 0.32),
            fmt(cy + s * 0.24),
        )
    };
    let bbox = Object::Array([0.0, 0.0, w, h].iter().map(|v| Object::Real(f64::from(*v))).collect());
    let form = |content: String| {
        Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "FormType" => 1, "BBox" => bbox.clone() },
            content.into_bytes(),
        )
    };
    let on_id = doc.add_object(form(format!("{frame}{mark}")));
    let off_id = doc.add_object(form(frame));
    let mut states = Dictionary::new();
    states.set(state.as_bytes().to_vec(), Object::Reference(on_id));
    states.set(OFF, Object::Reference(off_id));
    let mut ap =
        widget.get(b"AP").ok().and_then(|o| resolve(doc, o).as_dict().ok().cloned()).unwrap_or_default();
    ap.set("N", Object::Dictionary(states));
    field_dict_mut(doc, widget_id)?.set("AP", Object::Dictionary(ap));
    Ok(())
}

// -------------------------------------------------------------- flatten

/// Make the form part of the page: every field's current look is drawn into
/// the page content, and the fields themselves are removed, so nothing can
/// be filled in or changed afterwards. Returns how many widgets were drawn.
pub fn flatten_form(doc: &mut Document) -> Result<usize> {
    let mut drawn = 0usize;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for page_id in pages {
        let annots = match doc.get_dictionary(page_id).ok().and_then(|p| p.get(b"Annots").ok().cloned()) {
            Some(annots) => references(doc, &annots),
            None => continue,
        };
        let mut kept: Vec<Object> = Vec::new();
        let mut drawing = String::new();
        for annot_id in annots {
            let Ok(annot) = doc.get_dictionary(annot_id).cloned() else {
                kept.push(Object::Reference(annot_id));
                continue;
            };
            let is_widget =
                annot.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Widget".as_slice());
            if !is_widget {
                kept.push(Object::Reference(annot_id));
                continue;
            }
            let flags = annot.get(b"F").ok().and_then(|o| resolve(doc, o).as_i64().ok()).unwrap_or(0);
            if flags & (ANNOT_HIDDEN | ANNOT_NO_VIEW) != 0 {
                continue;
            }
            let Some((stream_ref, placement)) = widget_placement(doc, &annot) else { continue };
            let name = free_resource_name(doc, page_id, "XObject", "PAXFm");
            add_page_resource(doc, page_id, "XObject", &name, stream_ref)?;
            let numbers: Vec<String> = placement.iter().map(|v| fmt(*v)).collect();
            drawing.push_str(&format!("q\n{} cm\n{} Do\nQ\n", numbers.join(" "), name_token(&name)));
            drawn += 1;
        }
        if !drawing.is_empty() {
            draw_on_page(doc, page_id, drawing.as_bytes())?;
        }
        let page = doc
            .get_object_mut(page_id)
            .and_then(|o| o.as_dict_mut())
            .map_err(|e| anyhow!("page unavailable: {e}"))?;
        if kept.is_empty() {
            page.remove(b"Annots");
        } else {
            page.set("Annots", Object::Array(kept));
        }
    }
    if let Ok(catalog) = doc.catalog_mut() {
        catalog.remove(b"AcroForm");
    }
    Ok(drawn)
}

/// The appearance stream a widget currently shows, and the matrix that
/// places it in the widget's rectangle (PDF 32000-1, algorithm 8.1).
fn widget_placement(doc: &Document, annot: &Dictionary) -> Option<(Object, [f32; 6])> {
    let target = rect(doc, annot, b"Rect")?;
    let ap = resolve(doc, annot.get(b"AP").ok()?).as_dict().ok()?;
    let normal = ap.get(b"N").ok()?;
    let stream_ref: Object = match resolve(doc, normal) {
        Object::Stream(_) => normal.clone(),
        Object::Dictionary(states) => {
            let state = annot.get(b"AS").ok().and_then(|o| resolve(doc, o).as_name().ok())?;
            states.get(state).ok()?.clone()
        }
        _ => return None,
    };
    // A form XObject has to be an indirect object to be named in resources.
    stream_ref.as_reference().ok()?;
    let Object::Stream(stream) = resolve(doc, &stream_ref) else { return None };
    let bbox = rect(doc, &stream.dict, b"BBox")?;
    let m = stream.dict.get(b"Matrix").ok().map(|o| numbers(doc, o)).filter(|m| m.len() == 6);
    let m = m.unwrap_or_else(|| vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let corners = [(bbox[0], bbox[1]), (bbox[2], bbox[1]), (bbox[0], bbox[3]), (bbox[2], bbox[3])];
    let moved: Vec<(f32, f32)> =
        corners.iter().map(|(x, y)| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])).collect();
    let min_x = moved.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
    let max_x = moved.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
    let min_y = moved.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
    let max_y = moved.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
    if max_x - min_x < 0.001 || max_y - min_y < 0.001 {
        return None;
    }
    let sx = (target[2] - target[0]) / (max_x - min_x);
    let sy = (target[3] - target[1]) / (max_y - min_y);
    Some((stream_ref, [sx, 0.0, 0.0, sy, target[0] - min_x * sx, target[1] - min_y * sy]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{assemble, load, PageSel};
    use crate::render::render_page_rgba;
    use std::path::PathBuf;

    fn form() -> Document {
        load(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sample-form.pdf")).unwrap()
    }

    fn field(doc: &Document, name: &str) -> FormField {
        form_fields(doc).into_iter().find(|f| f.name == name).unwrap_or_else(|| panic!("no field {name}"))
    }

    fn saved(doc: &mut Document) -> (Document, Vec<u8>) {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        (Document::load_mem(&bytes).unwrap(), bytes)
    }

    /// How much of a widget's rectangle is not white paper once rendered.
    fn ink(bytes: &[u8], widget: &FieldWidget) -> usize {
        let page = render_page_rgba(bytes, widget.page, 1200).unwrap();
        let scale = page.width as f32 / page.point_width;
        let [x0, y0, x1, y1] = widget.rect;
        // Stay inside the border.
        let (left, right) = (((x0 + 3.0) * scale) as u32, ((x1 - 3.0) * scale) as u32);
        let (top, bottom) = (
            ((page.point_height - y1 + 3.0) * scale) as u32,
            ((page.point_height - y0 - 3.0) * scale) as u32,
        );
        let mut count = 0;
        for y in top..bottom.min(page.height) {
            for x in left..right.min(page.width) {
                let i = ((y * page.width + x) * 4) as usize;
                if page.pixels[i] < 200 || page.pixels[i + 1] < 200 || page.pixels[i + 2] < 200 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn text_strings_round_trip_in_both_encodings() {
        assert_eq!(encode_text("plain"), b"plain");
        assert_eq!(decode_text(&encode_text("Zoë — Ω")), "Zoë — Ω");
        assert_eq!(decode_text(&[0x8D, b'q', 0x8E]), "“q”");
        assert_eq!(decode_text(&[0xFF, 0xFE, b'h', 0, b'i', 0]), "hi");
    }

    #[test]
    fn the_default_appearance_is_read_in_either_order() {
        let da = parse_da(b"0 0 0 rg\n/Helvetica 18 Tf");
        assert_eq!(
            (da.font.as_slice(), da.size, da.colour.as_str()),
            (b"Helvetica".as_slice(), 18.0, "0 0 0 rg")
        );
        let da = parse_da(b"/He#6Cv 0 Tf 0.5 g");
        assert_eq!((da.font.as_slice(), da.size, da.colour.as_str()), (b"Helv".as_slice(), 0.0, "0.5 g"));
        let da = parse_da(b"");
        assert_eq!((da.font.as_slice(), da.size, da.colour.as_str()), (b"Helv".as_slice(), 0.0, "0 g"));
    }

    #[test]
    fn lists_the_fields_of_the_fixture() {
        let doc = form();
        let fields = form_fields(&doc);
        let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["applicant.name", "applicant.agrees", "applicant.color"]);

        let name = &fields[0];
        assert_eq!((name.kind, name.value.as_str(), name.fillable()), (FieldKind::Text, "", true));
        assert_eq!(name.widgets.len(), 1);
        assert_eq!(name.widgets[0].page, 1);
        assert!(name.widgets[0].rect[2] > name.widgets[0].rect[0]);

        let agrees = &fields[1];
        assert_eq!((agrees.kind, agrees.value.as_str()), (FieldKind::Checkbox, OFF));
        assert_eq!(agrees.options, ["Yes"]);

        let color = &fields[2];
        assert_eq!(color.kind, FieldKind::Dropdown);
        assert!(color.options.iter().any(|o| o == "Red") && color.options.iter().any(|o| o == "Green"));
        assert!(form_fields(
            &load(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sample-a.pdf")).unwrap()
        )
        .is_empty());
    }

    #[test]
    fn filling_text_changes_the_value_and_what_the_page_shows() {
        let mut doc = form();
        let widget = field(&doc, "applicant.name").widgets[0].clone();
        let (_, before) = saved(&mut doc);
        let empty = ink(&before, &widget);

        set_field(&mut doc, "applicant.name", "Ada Lovelace").unwrap();
        let (reloaded, after) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.name").value, "Ada Lovelace");
        assert!(
            ink(&after, &widget) > empty + 200,
            "the name is drawn in the field: {} vs {empty}",
            ink(&after, &widget)
        );

        // Emptying it again takes the ink away.
        set_field(&mut doc, "applicant.name", "").unwrap();
        let (reloaded, cleared) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.name").value, "");
        assert!(ink(&cleared, &widget) <= empty + 5);
    }

    #[test]
    fn text_outside_the_fields_font_gets_an_embedded_stand_in() {
        let text = "Zoë Ωmega → 東京";
        let chars: BTreeSet<char> = text.chars().collect();
        if embed_replacement(&mut Document::with_version("1.7"), "Helvetica", FontHints::default(), &chars)
            .is_err()
        {
            eprintln!("skipping: no system font covers {text:?}");
            return;
        }
        let mut doc = form();
        let widget = field(&doc, "applicant.name").widgets[0].clone();
        set_field(&mut doc, "applicant.name", text).unwrap();
        let (reloaded, bytes) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.name").value, text);
        assert!(ink(&bytes, &widget) > 200);
    }

    #[test]
    fn ticking_and_clearing_a_check_box() {
        let mut doc = form();
        let widget = field(&doc, "applicant.agrees").widgets[0].clone();
        let (_, before) = saved(&mut doc);
        let unticked = ink(&before, &widget);

        for word in ["Yes", "true", "x", "on"] {
            let mut doc = form();
            set_field(&mut doc, "applicant.agrees", word).unwrap();
            assert_eq!(field(&doc, "applicant.agrees").value, "Yes", "{word}");
        }
        set_field(&mut doc, "applicant.agrees", "yes").unwrap();
        let (reloaded, ticked) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.agrees").value, "Yes");
        assert!(ink(&ticked, &widget) > unticked + 20, "the tick shows");

        set_field(&mut doc, "applicant.agrees", "Off").unwrap();
        let (reloaded, cleared) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.agrees").value, OFF);
        assert_eq!(ink(&cleared, &widget), unticked);
        assert!(set_field(&mut doc, "applicant.agrees", "maybe").is_err());
    }

    #[test]
    fn a_drop_down_takes_its_options_and_nothing_else() {
        let mut doc = form();
        let widget = field(&doc, "applicant.color").widgets[0].clone();
        set_field(&mut doc, "applicant.color", "green").unwrap();
        let (reloaded, bytes) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.color").value, "Green");
        assert!(ink(&bytes, &widget) > 100);

        let err = set_field(&mut doc, "applicant.color", "Mauve").unwrap_err();
        assert!(format!("{err:#}").contains("Red"), "the error lists what is on offer: {err:#}");
        assert_eq!(field(&doc, "applicant.color").value, "Green", "a refused value changes nothing");

        set_field(&mut doc, "applicant.color", "").unwrap();
        assert_eq!(field(&doc, "applicant.color").value, "");
    }

    #[test]
    fn refusals_are_specific() {
        let mut doc = form();
        let err = set_field(&mut doc, "applicant.nmae", "x").unwrap_err();
        assert!(format!("{err:#}").contains("no field named"));

        // Make the name field read-only with room for five characters.
        let id = collect(&doc).into_iter().find(|n| n.name == "applicant.name").unwrap().id;
        doc.get_object_mut(id).unwrap().as_dict_mut().unwrap().set("MaxLen", 5);
        let err = set_field(&mut doc, "applicant.name", "too long").unwrap_err();
        assert!(format!("{err:#}").contains("at most 5"), "{err:#}");
        set_field(&mut doc, "applicant.name", "five!").unwrap();

        doc.get_object_mut(id).unwrap().as_dict_mut().unwrap().set("Ff", FF_READ_ONLY);
        assert!(field(&doc, "applicant.name").read_only);
        let err = set_field(&mut doc, "applicant.name", "x").unwrap_err();
        assert!(format!("{err:#}").contains("read-only"), "{err:#}");
        assert_eq!(field(&doc, "applicant.name").value, "five!");
    }

    #[test]
    fn multi_line_text_wraps_and_a_fresh_appearance_draws_its_own_frame() {
        let mut doc = form();
        let node = collect(&doc).into_iter().find(|n| n.name == "applicant.name").unwrap();
        let widget_id = node.widgets[0];
        {
            let field = doc.get_object_mut(node.id).unwrap().as_dict_mut().unwrap();
            field.set("Ff", FF_MULTILINE);
            field.set("DA", Object::string_literal("/Helvetica 0 Tf 0 g"));
        }
        {
            // Tall enough for a few lines, and no appearance to start from.
            let widget = doc.get_object_mut(widget_id).unwrap().as_dict_mut().unwrap();
            widget.set("Rect", vec![40.into(), 600.into(), 240.into(), 724.into()]);
            widget.remove(b"AP");
        }
        let text =
            "The quick brown fox jumps over the lazy dog and keeps going for a while.\nSecond paragraph.";
        set_field(&mut doc, "applicant.name", text).unwrap();
        let widget = doc.get_dictionary(widget_id).unwrap().clone();
        let stream = normal_appearance(&doc, &widget).expect("an appearance was generated");
        let content = String::from_utf8_lossy(&stream.content).into_owned();
        assert!(content.matches(" Tj").count() >= 3, "wrapped onto several lines:\n{content}");
        assert!(content.contains(" re\nf"), "the white background from the widget's description is drawn");
        let (reloaded, bytes) = saved(&mut doc);
        assert_eq!(field(&reloaded, "applicant.name").value, text);
        assert!(ink(&bytes, &field(&reloaded, "applicant.name").widgets[0]) > 500);
    }

    #[test]
    fn a_radio_group_selects_one_button_and_draws_missing_pictures() {
        // Two radio buttons with no appearance streams at all.
        let mut doc = form();
        let page_id = doc.get_pages()[&1];
        let group_id = doc.new_object_id();
        let mut kids = Vec::new();
        for (i, y) in [(0, 520), (1, 490)] {
            let kid = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "Parent" => group_id,
                "Rect" => vec![40.into(), y.into(), 58.into(), (y + 18).into()],
                "F" => 4,
                "MK" => dictionary! { "BC" => vec![0.into(), 0.into(), 0.into()] },
                "P" => page_id,
            });
            let _ = i;
            kids.push(kid);
        }
        doc.objects.insert(
            group_id,
            Object::Dictionary(dictionary! {
                "T" => Object::string_literal("plan"),
                "FT" => "Btn",
                "Ff" => FF_RADIO,
                "Opt" => vec![Object::string_literal("Basic"), Object::string_literal("Pro")],
                "Kids" => kids.iter().map(|k| Object::Reference(*k)).collect::<Vec<_>>(),
            }),
        );
        with_acroform(&mut doc, |acro| {
            if let Ok(Object::Array(fields)) = acro.get_mut(b"Fields") {
                fields.push(Object::Reference(group_id));
            }
        });
        let page = doc.get_object_mut(page_id).unwrap().as_dict_mut().unwrap();
        if let Ok(Object::Array(annots)) = page.get_mut(b"Annots") {
            annots.extend(kids.iter().map(|k| Object::Reference(*k)));
        } else {
            panic!("the fixture page lists its annotations inline");
        }

        let plan = field(&doc, "plan");
        assert_eq!((plan.kind, plan.value.as_str()), (FieldKind::Radio, OFF));
        assert_eq!(plan.options, ["Basic", "Pro"]);

        set_field(&mut doc, "plan", "Pro").unwrap();
        let (reloaded, bytes) = saved(&mut doc);
        let plan = field(&reloaded, "plan");
        assert_eq!(plan.value, "Pro");
        let (basic, pro) = (ink(&bytes, &plan.widgets[0]), ink(&bytes, &plan.widgets[1]));
        assert!(pro > basic + 20, "only the chosen button is filled in: {basic} vs {pro}");

        set_field(&mut doc, "plan", "Basic").unwrap();
        let (reloaded, bytes) = saved(&mut doc);
        let plan = field(&reloaded, "plan");
        assert_eq!(plan.value, "Basic");
        assert!(ink(&bytes, &plan.widgets[0]) > ink(&bytes, &plan.widgets[1]) + 20);
        assert!(set_field(&mut doc, "plan", "Enterprise").is_err());
    }

    #[test]
    fn same_named_buttons_are_one_group() {
        // Some producers build a radio group as separate fields that share
        // a name, one button each.
        let mut doc = form();
        let page_id = doc.get_pages()[&1];
        let mut ids = Vec::new();
        for (state, y) in [("North", 520), ("South", 490)] {
            let picture = |content: &str| {
                Stream::new(
                    dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 18.into(), 18.into()] },
                    content.as_bytes().to_vec(),
                )
            };
            let on = doc.add_object(picture("0 g 4 4 10 10 re f"));
            let off = doc.add_object(picture(""));
            let mut states = Dictionary::new();
            states.set(state, Object::Reference(on));
            states.set(OFF, Object::Reference(off));
            ids.push(doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "T" => Object::string_literal("heading"),
                "FT" => "Btn",
                "Ff" => FF_RADIO,
                "AS" => OFF,
                "Rect" => vec![40.into(), y.into(), 58.into(), (y + 18).into()],
                "AP" => dictionary! { "N" => Object::Dictionary(states) },
            }));
        }
        with_acroform(&mut doc, |acro| {
            if let Ok(Object::Array(fields)) = acro.get_mut(b"Fields") {
                fields.extend(ids.iter().map(|id| Object::Reference(*id)));
            }
        });
        if let Ok(Object::Array(annots)) =
            doc.get_object_mut(page_id).unwrap().as_dict_mut().unwrap().get_mut(b"Annots")
        {
            annots.extend(ids.iter().map(|id| Object::Reference(*id)));
        }

        let heading = field(&doc, "heading");
        assert_eq!(heading.options, ["North", "South"]);
        assert_eq!((heading.widgets.len(), heading.value.as_str()), (2, OFF));

        let state = |doc: &Document, i: usize| {
            String::from_utf8_lossy(
                doc.get_dictionary(ids[i]).unwrap().get(b"AS").unwrap().as_name().unwrap(),
            )
            .into_owned()
        };
        set_field(&mut doc, "heading", "South").unwrap();
        assert_eq!(field(&doc, "heading").value, "South");
        assert_eq!((state(&doc, 0), state(&doc, 1)), (OFF.to_owned(), "South".to_owned()));
        set_field(&mut doc, "heading", "North").unwrap();
        assert_eq!(field(&doc, "heading").value, "North");
        assert_eq!((state(&doc, 0), state(&doc, 1)), ("North".to_owned(), OFF.to_owned()));
        let err = set_field(&mut doc, "heading", "East").unwrap_err();
        assert!(format!("{err:#}").contains("North, South"), "{err:#}");
        assert_eq!(signature_count(&doc), 0);
    }

    /// The fixture with an invisible field added: on no page's annotation
    /// list, naming page 1 with /P - how invisible signatures are stored.
    fn with_invisible_field() -> Document {
        let mut doc = form();
        let page_id = doc.get_pages()[&1];
        let id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "T" => Object::string_literal("unseen"),
            "FT" => "Tx",
            "V" => Object::string_literal("kept quietly"),
            "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            "P" => Object::Reference(page_id),
        });
        with_acroform(&mut doc, |acro| {
            if let Ok(Object::Array(fields)) = acro.get_mut(b"Fields") {
                fields.push(Object::Reference(id));
            }
        });
        doc
    }

    #[test]
    fn a_field_on_no_page_is_kept_by_a_save_and_goes_with_its_page() {
        let doc = with_invisible_field();
        let pages = doc.get_pages().len() as u32;
        assert_eq!(field(&doc, "unseen").value, "kept quietly");

        let whole = assemble(vec![(doc.clone(), (1..=pages).map(PageSel::plain).collect())]).unwrap();
        assert_eq!(field(&whole, "unseen").value, "kept quietly", "saving does not lose it");

        // Leave its page out and it goes too.
        let mut two = with_invisible_field();
        let extra = two.get_pages()[&1];
        let copy = two.get_object(extra).unwrap().clone();
        let second = two.add_object(copy);
        let pages_id = two.get_dictionary(extra).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
        if let Ok(tree) = two.get_dictionary_mut(pages_id) {
            if let Ok(Object::Array(kids)) = tree.get_mut(b"Kids") {
                kids.push(Object::Reference(second));
            }
            tree.set("Count", 2);
        }
        if let Ok(page) = two.get_dictionary_mut(second) {
            page.remove(b"Annots");
        }
        assert_eq!(two.get_pages().len(), 2);
        let without = assemble(vec![(two, vec![PageSel::plain(2)])]).unwrap();
        assert!(form_fields(&without).is_empty(), "{:?}", form_fields(&without));
    }

    #[test]
    fn redacting_a_page_takes_its_invisible_fields_too() {
        use crate::redact::{redact_pages, RedactOpts, RedactRect};
        let mut doc = with_invisible_field();
        let opts = RedactOpts { dpi: 100.0, strip_metadata: false, prune_bookmarks: false };
        redact_pages(&mut doc, &[(1, vec![RedactRect { x: 10.0, y: 10.0, w: 20.0, h: 20.0 }])], &opts)
            .unwrap();
        assert!(form_fields(&doc).is_empty());
        let (_, bytes) = saved(&mut doc);
        assert!(!bytes.windows(12).any(|w| w == b"kept quietly"), "the value is out of the file");
    }

    #[test]
    fn values_survive_the_save_path_and_flattening_freezes_them() {
        let mut doc = form();
        set_field(&mut doc, "applicant.name", "Grace Hopper").unwrap();
        set_field(&mut doc, "applicant.agrees", "Yes").unwrap();
        set_field(&mut doc, "applicant.color", "Red").unwrap();

        // Save goes through `assemble`.
        let pages = doc.get_pages().len() as u32;
        let mut out = assemble(vec![(doc.clone(), (1..=pages).map(PageSel::plain).collect())]).unwrap();
        let (reloaded, _) = saved(&mut out);
        assert_eq!(field(&reloaded, "applicant.name").value, "Grace Hopper");
        assert_eq!(field(&reloaded, "applicant.agrees").value, "Yes");
        assert_eq!(field(&reloaded, "applicant.color").value, "Red");

        let widgets: Vec<FieldWidget> = form_fields(&doc).into_iter().flat_map(|f| f.widgets).collect();
        let (_, filled) = saved(&mut doc);
        let drawn = flatten_form(&mut doc).unwrap();
        assert_eq!(drawn, 3);
        let (flat, bytes) = saved(&mut doc);
        assert!(form_fields(&flat).is_empty(), "no fields are left to change");
        assert!(flat.catalog().unwrap().get(b"AcroForm").is_err());
        for widget in &widgets {
            let (was, now) = (ink(&filled, widget), ink(&bytes, widget));
            assert!(now.abs_diff(was) <= was / 20 + 4, "the page looks the same: {was} vs {now}");
        }
        let text: String = crate::text::text_runs(&flat, 1).unwrap().iter().map(|r| r.text.clone()).collect();
        assert!(text.contains("Grace Hopper"), "the value is now page text: {text}");
    }
}
