//! Drawing new content on top of an existing page - the shared plumbing of
//! flattened form fields, added text and ink.
//!
//! The page's own content is wrapped in a `q … Q` pair first, so whatever
//! graphics state it leaves behind (a transform, a clip, a colour) cannot
//! displace or hide what is drawn on top.

use anyhow::{anyhow, Result};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

use crate::ops::resolve_inherited;

/// Follow references until something that is not one.
pub(crate) fn resolve<'a>(doc: &'a Document, obj: &'a Object) -> &'a Object {
    let mut current = obj;
    for _ in 0..32 {
        match current {
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(next) => current = next,
                Err(_) => return current,
            },
            _ => return current,
        }
    }
    current
}

pub(crate) fn num(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r as f32),
        _ => None,
    }
}

/// The numbers of an array (following references), skipping anything else.
pub(crate) fn numbers(doc: &Document, obj: &Object) -> Vec<f32> {
    match resolve(doc, obj) {
        Object::Array(items) => items.iter().filter_map(|o| num(resolve(doc, o))).collect(),
        _ => Vec::new(),
    }
}

/// A rectangle entry as `[left, bottom, right, top]`, whichever way round
/// the file wrote its corners.
pub(crate) fn rect(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<[f32; 4]> {
    let n = numbers(doc, dict.get(key).ok()?);
    if n.len() < 4 || n.iter().take(4).any(|v| !v.is_finite()) {
        return None;
    }
    Some([n[0].min(n[2]), n[1].min(n[3]), n[0].max(n[2]), n[1].max(n[3])])
}

/// A number the way content streams like it: no exponent, no trailing zeros.
pub(crate) fn fmt(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// A name token (`/Name`), escaping what a name may not contain literally.
pub(crate) fn name_token(name: &[u8]) -> String {
    let mut out = String::from("/");
    for &b in name {
        let plain = (33..=126).contains(&b) && !b"#()<>[]{}/%".contains(&b);
        if plain {
            out.push(b as char);
        } else {
            out.push_str(&format!("#{b:02X}"));
        }
    }
    out
}

/// A hex string token (`<0A1B>`).
pub(crate) fn hex_token(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2 + 2);
    out.push('<');
    for b in bytes {
        out.push_str(&format!("{b:02X}"));
    }
    out.push('>');
    out
}

/// Give the page its own /Resources (materializing inherited ones) with
/// `value` registered as `name` under `category` ("Font", "XObject",
/// "ExtGState").
pub(crate) fn add_page_resource(
    doc: &mut Document,
    page_id: ObjectId,
    category: &str,
    name: &[u8],
    value: Object,
) -> Result<()> {
    let mut resources = resolve_inherited(doc, page_id, b"Resources")
        .and_then(|o| resolve(doc, &o).as_dict().ok().cloned())
        .unwrap_or_default();
    let mut entries = resources
        .get(category.as_bytes())
        .ok()
        .and_then(|o| resolve(doc, o).as_dict().ok().cloned())
        .unwrap_or_default();
    entries.set(name.to_vec(), value);
    resources.set(category, Object::Dictionary(entries));
    let page = doc
        .get_object_mut(page_id)
        .and_then(|o| o.as_dict_mut())
        .map_err(|e| anyhow!("page dictionary unavailable: {e}"))?;
    page.set("Resources", Object::Dictionary(resources));
    Ok(())
}

/// A resource name under `category` that the page does not use yet.
pub(crate) fn free_resource_name(doc: &Document, page_id: ObjectId, category: &str, stem: &str) -> Vec<u8> {
    let taken: Vec<Vec<u8>> = resolve_inherited(doc, page_id, b"Resources")
        .and_then(|o| resolve(doc, &o).as_dict().ok().cloned())
        .and_then(|res| {
            res.get(category.as_bytes()).ok().and_then(|o| resolve(doc, o).as_dict().ok().cloned())
        })
        .map(|d| d.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();
    (1u32..)
        .map(|n| format!("{stem}{n}").into_bytes())
        .find(|candidate| !taken.contains(candidate))
        .unwrap_or_else(|| stem.as_bytes().to_vec())
}

/// Draw `drawing` (content-stream operators) on top of the page:
/// Contents := [ "q", …original…, "Q" + drawing ].
pub(crate) fn draw_on_page(doc: &mut Document, page_id: ObjectId, drawing: &[u8]) -> Result<()> {
    let original: Vec<Object> = {
        let page = doc.get_dictionary(page_id).map_err(|e| anyhow!("page dictionary unavailable: {e}"))?;
        match page.get(b"Contents") {
            Ok(Object::Reference(id)) => match doc.get_object(*id) {
                Ok(Object::Array(items)) => items.clone(),
                Ok(_) => vec![Object::Reference(*id)],
                Err(_) => Vec::new(),
            },
            Ok(Object::Array(items)) => items.clone(),
            _ => Vec::new(),
        }
    };
    let mut tail = b"\nQ\nq\n".to_vec();
    tail.extend_from_slice(drawing);
    tail.extend_from_slice(b"\nQ\n");
    let open_id = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
    let tail_id = doc.add_object(Stream::new(dictionary! {}, tail));

    let mut contents = Vec::with_capacity(original.len() + 2);
    contents.push(Object::Reference(open_id));
    contents.extend(original);
    contents.push(Object::Reference(tail_id));
    let page = doc
        .get_object_mut(page_id)
        .and_then(|o| o.as_dict_mut())
        .map_err(|e| anyhow!("page dictionary unavailable: {e}"))?;
    page.set("Contents", Object::Array(contents));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_plainly() {
        assert_eq!(fmt(12.0), "12");
        assert_eq!(fmt(0.5), "0.5");
        assert_eq!(fmt(-0.0004), "0");
        assert_eq!(fmt(1.23456), "1.235");
        assert_eq!(fmt(f32::NAN), "0");
    }

    #[test]
    fn names_and_strings_are_escaped() {
        assert_eq!(name_token(b"Helv"), "/Helv");
        assert_eq!(name_token(b"A B#/"), "/A#20B#23#2F");
        assert_eq!(hex_token(&[0, 0x1b, 0xff]), "<001BFF>");
    }
}
