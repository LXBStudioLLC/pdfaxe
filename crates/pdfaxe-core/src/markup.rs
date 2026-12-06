//! Adding to a page: typed text, ink drawn by hand, and pictures.
//!
//! All three are drawn into the page content itself - not left floating as
//! annotations that a viewer may or may not show - so the result looks the
//! same everywhere and survives printing.
//!
//! Positions are in *display space*: points from the bottom-left of the page
//! as the viewer shows it, CropBox and /Rotate applied. What is added reads
//! upright on screen even when the page is stored rotated.
//!
//! Ink is a picture of handwriting. It is not a digital signature: nothing
//! here proves who signed or that the document is unchanged.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use lopdf::{dictionary, Document, Object, ObjectId, Stream};

use crate::fonts::{embed_replacement, FontHints};
use crate::metrics::{advance, std14_widths, AdvanceState};
use crate::ops::{page_view_for, PageView};
use crate::overlay::{add_page_resource, draw_on_page, fmt, free_resource_name, hex_token, name_token};
use crate::text::codec_for_font;

/// Line spacing of added text, as a multiple of its size.
pub const LINE_HEIGHT: f32 = 1.2;

/// Text to the bytes a font wants in a content stream.
type Encode = Box<dyn Fn(&str) -> Vec<u8>>;

fn page_id(doc: &Document, page_no: u32) -> Result<ObjectId> {
    doc.get_pages().get(&page_no).copied().ok_or_else(|| anyhow!("page {page_no} out of range"))
}

/// The user-space matrix `[a b c d e f]` whose x axis runs along the
/// displayed horizontal and whose y axis runs up the screen, with its origin
/// at display point (`dx`, `dy`).
fn upright_at(view: &PageView, dx: f32, dy: f32) -> [f32; 6] {
    let (ox, oy) = view.from_display(dx, dy);
    let (rx, ry) = view.from_display(dx + 1.0, dy);
    let (ux, uy) = view.from_display(dx, dy + 1.0);
    [rx - ox, ry - oy, ux - ox, uy - oy, ox, oy]
}

fn colour(rgb: [f32; 3]) -> String {
    rgb.iter().map(|c| fmt(c.clamp(0.0, 1.0))).collect::<Vec<_>>().join(" ")
}

/// Roughly how much room `text` takes at `size`: width of its longest line
/// and total height, in points. Measured with Helvetica's metrics, which is
/// what [`add_text`] writes with unless it has to substitute a font.
pub fn text_extent(text: &str, size: f32) -> (f32, f32) {
    let widths = std14_widths(b"Helvetica");
    let state = AdvanceState { font_size: size, ..Default::default() };
    let line_width = |line: &str| {
        let bytes: Vec<u8> = line.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'M' }).collect();
        widths
            .as_ref()
            .and_then(|w| advance(w, &bytes, &state))
            .unwrap_or_else(|| line.chars().count() as f32 * size * 0.5)
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let width = lines.iter().map(|l| line_width(l)).fold(0.0, f32::max);
    (width, lines.len() as f32 * size * LINE_HEIGHT)
}

/// Write `text` on a page with its top-left corner at display point `at`.
/// Line breaks in the text start new lines. Returns the name of the system
/// font that was embedded when the text needed characters Helvetica does
/// not have (`None` for plain Latin text, which embeds nothing).
pub fn add_text(
    doc: &mut Document,
    page_no: u32,
    at: (f32, f32),
    text: &str,
    size: f32,
    rgb: [f32; 3],
) -> Result<Option<String>> {
    let page = page_id(doc, page_no)?;
    let text: String = text.replace("\r\n", "\n").replace(['\r', '\t'], " ");
    let text: String = text.chars().filter(|c| *c == '\n' || !c.is_control()).collect();
    if text.trim().is_empty() {
        bail!("there is no text to add");
    }
    if !(size.is_finite() && (1.0..=1000.0).contains(&size)) {
        bail!("text size must be between 1 and 1000 points");
    }

    // Helvetica when it can spell the text; otherwise a system font subset.
    let chars: BTreeSet<char> = text.chars().filter(|c| *c != '\n').collect();
    let all: String = chars.iter().collect();
    let helvetica = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    };
    let codec = codec_for_font(doc, &helvetica);
    let (font_id, encode, stand_in): (ObjectId, Encode, Option<String>) = if codec.encode(&all).is_some() {
        (doc.add_object(helvetica), Box::new(move |s: &str| codec.encode(s).unwrap_or_default()), None)
    } else {
        let embedded = embed_replacement(doc, "Helvetica", FontHints::default(), &chars)
            .map_err(|e| anyhow!("no installed font has every character of that text ({e})"))?;
        let map = embedded.encode;
        (
            embedded.font_id,
            Box::new(move |s: &str| {
                s.chars().flat_map(|c| map.get(&c).copied().unwrap_or(0).to_be_bytes()).collect()
            }),
            Some(embedded.label),
        )
    };
    let font_name = free_resource_name(doc, page, "Font", "PAXT");
    add_page_resource(doc, page, "Font", &font_name, Object::Reference(font_id))?;

    let view = page_view_for(doc, page);
    // First baseline: one ascent below the top edge.
    let m = upright_at(&view, at.0, at.1 - size * 0.8);
    let mut ops = format!(
        "BT\n{} rg\n{} {} Tf\n{} TL\n{} Tm\n",
        colour(rgb),
        name_token(&font_name),
        fmt(size),
        fmt(size * LINE_HEIGHT),
        m.iter().map(|v| fmt(*v)).collect::<Vec<_>>().join(" "),
    );
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            ops.push_str("T*\n");
        }
        if !line.is_empty() {
            ops.push_str(&format!("{} Tj\n", hex_token(&encode(line))));
        }
    }
    ops.push_str("ET");
    draw_on_page(doc, page, ops.as_bytes())?;
    Ok(stand_in)
}

/// Draw freehand strokes on a page: each stroke is the path of the pen,
/// in display points. Strokes are smoothed into curves.
pub fn add_ink(
    doc: &mut Document,
    page_no: u32,
    strokes: &[Vec<(f32, f32)>],
    width: f32,
    rgb: [f32; 3],
) -> Result<()> {
    let page = page_id(doc, page_no)?;
    let strokes: Vec<Vec<(f32, f32)>> = strokes
        .iter()
        .map(|s| s.iter().copied().filter(|(x, y)| x.is_finite() && y.is_finite()).collect::<Vec<_>>())
        .filter(|s: &Vec<(f32, f32)>| !s.is_empty())
        .collect();
    if strokes.is_empty() {
        bail!("there is nothing drawn to add");
    }
    let view = page_view_for(doc, page);
    let user = |p: (f32, f32)| view.from_display(p.0, p.1);
    let mut ops = format!("{} RG\n{} w\n1 J\n1 j\n", colour(rgb), fmt(width.clamp(0.1, 50.0)));
    for stroke in &strokes {
        let (x0, y0) = user(stroke[0]);
        ops.push_str(&format!("{} {} m\n", fmt(x0), fmt(y0)));
        match stroke.len() {
            // A dot: a zero-length line with round caps.
            1 => ops.push_str(&format!("{} {} l\n", fmt(x0), fmt(y0))),
            2 => {
                let (x1, y1) = user(stroke[1]);
                ops.push_str(&format!("{} {} l\n", fmt(x1), fmt(y1)));
            }
            n => {
                // Catmull-Rom through the points, written as Béziers.
                let at = |i: isize| user(stroke[i.clamp(0, n as isize - 1) as usize]);
                for i in 0..n as isize - 1 {
                    let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
                    let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
                    let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
                    ops.push_str(&format!(
                        "{} {} {} {} {} {} c\n",
                        fmt(c1.0),
                        fmt(c1.1),
                        fmt(c2.0),
                        fmt(c2.1),
                        fmt(p2.0),
                        fmt(p2.1)
                    ));
                }
            }
        }
        ops.push_str("S\n");
    }
    draw_on_page(doc, page, ops.as_bytes())
}

/// A decoded picture ready to become an image XObject.
struct Picture {
    width: u32,
    height: u32,
    filter: &'static str,
    colour_space: &'static str,
    data: Vec<u8>,
    /// 8-bit opacity per pixel (zlib-compressed), when the picture has
    /// see-through parts.
    alpha: Option<Vec<u8>>,
}

fn deflate(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes)?;
    Ok(encoder.finish()?)
}

fn load_picture(path: &Path) -> Result<Picture> {
    let bytes = std::fs::read(path).map_err(|e| anyhow!("couldn't read {}: {e}", path.display()))?;
    if let Some((width, height, components)) = crate::images::jpeg_info(&bytes) {
        if width == 0 || height == 0 {
            bail!("{} declares a zero-size JPEG frame", path.display());
        }
        let colour_space = match components {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            4 => "DeviceCMYK",
            n => bail!("unsupported JPEG component count {n} in {}", path.display()),
        };
        return Ok(Picture { width, height, filter: "DCTDecode", colour_space, data: bytes, alpha: None });
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes.as_slice()));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| anyhow!("{} is neither a JPEG nor a readable PNG: {e}", path.display()))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| anyhow!("PNG dimensions overflow in {}", path.display()))?;
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf).map_err(|e| anyhow!("couldn't decode {}: {e}", path.display()))?;
    buf.truncate(info.buffer_size());
    if info.width == 0 || info.height == 0 {
        bail!("{} has no pixels", path.display());
    }
    let (rgb, alpha): (Vec<u8>, Option<Vec<u8>>) = match info.color_type {
        png::ColorType::Rgb => (buf, None),
        png::ColorType::Rgba => (
            buf.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect(),
            Some(buf.as_chunks::<4>().0.iter().map(|p| p[3]).collect()),
        ),
        png::ColorType::Grayscale => (buf.iter().flat_map(|&g| [g, g, g]).collect(), None),
        png::ColorType::GrayscaleAlpha => (
            buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0]]).collect(),
            Some(buf.as_chunks::<2>().0.iter().map(|p| p[1]).collect()),
        ),
        other => bail!("unsupported PNG color type {other:?} in {}", path.display()),
    };
    let alpha = match alpha {
        Some(a) if a.iter().any(|v| *v != 255) => Some(deflate(&a)?),
        _ => None,
    };
    Ok(Picture {
        width: info.width,
        height: info.height,
        filter: "FlateDecode",
        colour_space: "DeviceRGB",
        data: deflate(&rgb)?,
        alpha,
    })
}

/// Pixel size of a PNG or JPEG file, for laying it out before placing it.
pub fn image_size(path: &Path) -> Result<(u32, u32)> {
    let picture = load_picture(path)?;
    Ok((picture.width, picture.height))
}

/// Place a PNG or JPEG on a page, filling the display-space box
/// (`x`, `y`, `w`, `h` - origin at the bottom-left of the box). See-through
/// parts of a PNG stay see-through, so a scanned signature with a
/// transparent background sits on the page like ink.
pub fn add_image(doc: &mut Document, page_no: u32, image: &Path, area: (f32, f32, f32, f32)) -> Result<()> {
    let page = page_id(doc, page_no)?;
    let (x, y, w, h) = area;
    if !(w.is_finite() && h.is_finite() && w > 0.5 && h > 0.5) {
        bail!("the picture needs a box to go in");
    }
    let picture = load_picture(image)?;
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(picture.width),
        "Height" => i64::from(picture.height),
        "ColorSpace" => picture.colour_space,
        "BitsPerComponent" => 8,
        "Filter" => picture.filter,
    };
    if let Some(alpha) = picture.alpha {
        let mask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(picture.width),
                "Height" => i64::from(picture.height),
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                "Filter" => "FlateDecode",
            },
            alpha,
        ));
        dict.set("SMask", Object::Reference(mask));
    }
    // Already compressed: the library must not try again.
    let image_id = doc.add_object(Stream::new(dict, picture.data).with_compression(false));
    let name = free_resource_name(doc, page, "XObject", "PAXIm");
    add_page_resource(doc, page, "XObject", &name, Object::Reference(image_id))?;

    // The image fills the unit square; map that square onto the box.
    let view = page_view_for(doc, page);
    let (ox, oy) = view.from_display(x, y);
    let (rx, ry) = view.from_display(x + w, y);
    let (ux, uy) = view.from_display(x, y + h);
    let m = [rx - ox, ry - oy, ux - ox, uy - oy, ox, oy];
    let ops =
        format!("{} cm\n{} Do", m.iter().map(|v| fmt(*v)).collect::<Vec<_>>().join(" "), name_token(&name));
    draw_on_page(doc, page, ops.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{load, page_view, rotate_pages};
    use crate::render::render_page_rgba;
    use crate::text::text_runs;
    use std::path::PathBuf;

    fn sample() -> Document {
        load(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sample-a.pdf")).unwrap()
    }

    fn rendered(doc: &mut Document, page: u32) -> crate::render::RenderedPage {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        render_page_rgba(&bytes, page, 1000).unwrap()
    }

    /// The pixel at a display-space point.
    fn pixel(page: &crate::render::RenderedPage, dx: f32, dy: f32) -> [u8; 3] {
        let scale = page.width as f32 / page.point_width;
        let (x, y) = ((dx * scale) as u32, ((page.point_height - dy) * scale) as u32);
        let i = ((y.min(page.height - 1) * page.width + x.min(page.width - 1)) * 4) as usize;
        [page.pixels[i], page.pixels[i + 1], page.pixels[i + 2]]
    }

    /// Dark pixels inside a display-space box.
    fn ink(page: &crate::render::RenderedPage, x: f32, y: f32, w: f32, h: f32) -> usize {
        let scale = page.width as f32 / page.point_width;
        let mut n = 0;
        for py in ((page.point_height - y - h) * scale) as u32..((page.point_height - y) * scale) as u32 {
            for px in (x * scale) as u32..((x + w) * scale) as u32 {
                let i = ((py.min(page.height - 1) * page.width + px.min(page.width - 1)) * 4) as usize;
                if page.pixels[i] < 128 && page.pixels[i + 1] < 128 && page.pixels[i + 2] < 128 {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn added_text_lands_where_it_was_put_and_can_be_found() {
        let mut doc = sample();
        // An empty stretch of the fixture page, 300pt up from the bottom.
        let (x, top, size) = (80.0, 300.0, 14.0);
        let before = ink(&rendered(&mut doc, 1), x, top - 40.0, 260.0, 40.0);
        assert_eq!(before, 0, "the spot is empty to begin with");

        let stand_in =
            add_text(&mut doc, 1, (x, top), "Approved by A. Lovelace\nsecond line", size, [0.0, 0.0, 0.0])
                .unwrap();
        assert_eq!(stand_in, None, "plain Latin text embeds no font");

        let runs = text_runs(&doc, 1).unwrap();
        let first =
            runs.iter().find(|r| r.text == "Approved by A. Lovelace").expect("the new text is real text");
        let second = runs.iter().find(|r| r.text == "second line").expect("and so is its second line");
        assert!((first.x - x).abs() < 0.5 && (first.y - (top - size * 0.8)).abs() < 0.5, "{first:?}");
        assert!((first.y - second.y - size * LINE_HEIGHT).abs() < 0.5);
        assert!(ink(&rendered(&mut doc, 1), x, top - 40.0, 260.0, 40.0) > 300);

        let (w, h) = text_extent("Approved by A. Lovelace\nsecond line", size);
        assert!((first.width.unwrap() - w).abs() < 1.0, "the preview box matches what is drawn");
        assert!((h - 2.0 * size * LINE_HEIGHT).abs() < 0.01);
    }

    #[test]
    fn added_text_reads_upright_on_a_rotated_page() {
        let mut doc = sample();
        rotate_pages(&mut doc, &[1], 90).unwrap();
        let view = page_view(&doc, 1).unwrap();
        let (dw, dh) = view.display_size();
        assert!(dw > dh, "the page is now shown landscape");
        // Find an empty spot in display space first.
        let (x, top) = (300.0, 120.0);
        assert_eq!(ink(&rendered(&mut doc, 1), x, top - 30.0, 200.0, 30.0), 0);
        add_text(&mut doc, 1, (x, top), "ROTATED OK", 16.0, [0.0, 0.0, 0.0]).unwrap();
        let page = rendered(&mut doc, 1);
        // Upright text is a wide, short band right of the point it was put at.
        assert!(ink(&page, x, top - 20.0, 120.0, 20.0) > 150);
        assert_eq!(ink(&page, x - 30.0, top - 140.0, 25.0, 110.0), 0, "nothing runs down the page instead");
    }

    #[test]
    fn text_beyond_latin_embeds_a_font_or_says_why_not() {
        let mut doc = sample();
        match add_text(&mut doc, 1, (80.0, 300.0), "Ωmega → 東京", 14.0, [0.0, 0.0, 0.0]) {
            Ok(stand_in) => {
                assert!(stand_in.is_some(), "the caller is told a font was embedded");
                assert!(text_runs(&doc, 1).unwrap().iter().any(|r| r.text == "Ωmega → 東京"));
            }
            Err(e) => assert!(format!("{e:#}").contains("no installed font"), "{e:#}"),
        }
        assert!(add_text(&mut doc, 1, (0.0, 0.0), "  \n ", 12.0, [0.0; 3]).is_err());
        assert!(add_text(&mut doc, 99, (0.0, 0.0), "x", 12.0, [0.0; 3]).is_err());
    }

    #[test]
    fn ink_follows_the_pen() {
        let mut doc = sample();
        // A V shape in an empty part of the page, plus a dot.
        let strokes = vec![
            vec![(100.0, 320.0), (120.0, 290.0), (140.0, 260.0), (160.0, 290.0), (180.0, 320.0)],
            vec![(220.0, 290.0)],
        ];
        add_ink(&mut doc, 1, &strokes, 3.0, [0.0, 0.0, 0.0]).unwrap();
        let page = rendered(&mut doc, 1);
        for point in [(100.0, 320.0), (140.0, 260.0), (180.0, 320.0), (220.0, 290.0)] {
            assert!(pixel(&page, point.0, point.1)[0] < 100, "ink at {point:?}");
        }
        assert!(pixel(&page, 140.0, 315.0)[0] > 200, "the inside of the V is still paper");
        assert!(add_ink(&mut doc, 1, &[], 2.0, [0.0; 3]).is_err());
    }

    #[test]
    fn a_placed_picture_fills_its_box_and_keeps_its_transparency() {
        // A 2x1 PNG: one opaque blue pixel, one fully transparent pixel.
        let path = std::env::temp_dir().join(format!("pdfaxe-markup-{}.png", std::process::id()));
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut encoder = png::Encoder::new(file, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[0, 0, 255, 255, 255, 0, 0, 0]).unwrap();
        }
        assert_eq!(image_size(&path).unwrap(), (2, 1));
        let mut doc = sample();
        add_image(&mut doc, 1, &path, (100.0, 250.0, 200.0, 60.0)).unwrap();
        let _ = std::fs::remove_file(&path);
        let page = rendered(&mut doc, 1);
        let left = pixel(&page, 150.0, 280.0);
        assert!(left[2] > 200 && left[0] < 60, "the opaque half is blue: {left:?}");
        let right = pixel(&page, 250.0, 280.0);
        assert!(right.iter().all(|c| *c > 230), "the transparent half shows the paper, not red: {right:?}");
        assert!(pixel(&page, 150.0, 330.0).iter().all(|c| *c > 230), "nothing spills outside the box");
    }
}
