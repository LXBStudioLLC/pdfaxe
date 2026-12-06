//! Rendering. Backend: **hayro** — a pure-Rust PDF rasterizer (typst
//! ecosystem). The engine choice stays isolated in this module: everything
//! else in PDFAxe talks to the functions here only, so the backend can be
//! swapped without touching callers.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// How long an interactive caller should wait for one page. Ordinary pages
/// take milliseconds; this only ever ends a render that would otherwise
/// hold the window hostage.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// RGBA8 bitmap of a rendered page, drawn on white paper (so every pixel is
/// opaque), row-major.
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    /// RGBA, width*height*4 bytes. Opaque, so premultiplied and straight
    /// alpha are the same thing here.
    pub pixels: Vec<u8>,
    /// Page size in PDF points (pre-scale), for mapping text coordinates.
    pub point_width: f32,
    pub point_height: f32,
}

fn open_page_scale(
    pdf: Arc<Vec<u8>>,
    page_no: u32,
    target_width: u32,
) -> Result<(hayro::hayro_syntax::Pdf, f32)> {
    let pdf =
        hayro::hayro_syntax::Pdf::new(pdf).map_err(|e| anyhow!("renderer couldn't parse this PDF: {e:?}"))?;
    let pages_len = pdf.pages().len();
    if page_no < 1 || page_no as usize > pages_len {
        return Err(anyhow!("page {page_no} out of range (document has {pages_len} pages)"));
    }
    let (w_pt, _) = pdf.pages()[page_no as usize - 1].render_dimensions();
    let scale = if w_pt > 0.0 { target_width as f32 / w_pt } else { 1.0 };
    Ok((pdf, scale))
}

/// Render one page (1-based) at roughly `target_width` px.
pub fn render_page_rgba(pdf_bytes: &[u8], page_no: u32, target_width: u32) -> Result<RenderedPage> {
    render_shared(Arc::new(pdf_bytes.to_vec()), page_no, target_width)
}

/// [`render_page_rgba`] for a caller that must not be held up: the page is
/// drawn on a thread of its own (with a deep stack, so heavily nested
/// content does not overflow it), and if it has not finished within `limit`
/// the call returns an error instead of waiting. A render that panics is an
/// error too. The document is shared, not copied.
///
/// A render that runs out of time cannot be stopped; its thread is left to
/// finish (or not) on its own, and ends with the process.
pub fn render_page_rgba_within(
    pdf: &Arc<Vec<u8>>,
    page_no: u32,
    target_width: u32,
    limit: Duration,
) -> Result<RenderedPage> {
    let (send, receive) = channel();
    let pdf = Arc::clone(pdf);
    std::thread::Builder::new()
        .name("pdfaxe-render".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| render_shared(pdf, page_no, target_width)));
            let _ = send.send(outcome);
        })
        .context("couldn't start a render thread")?;
    match receive.recv_timeout(limit) {
        Ok(Ok(result)) => result,
        Ok(Err(panic)) => {
            let what = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "no details".to_owned());
            Err(anyhow!("the renderer failed on page {page_no} ({what})"))
        }
        Err(RecvTimeoutError::Timeout) => Err(anyhow!(
            "page {page_no} took longer than {} s to draw and was skipped",
            limit.as_secs().max(1)
        )),
        Err(RecvTimeoutError::Disconnected) => {
            Err(anyhow!("the renderer stopped unexpectedly on page {page_no}"))
        }
    }
}

fn render_shared(pdf: Arc<Vec<u8>>, page_no: u32, target_width: u32) -> Result<RenderedPage> {
    let (pdf, scale) = open_page_scale(pdf, page_no, target_width)?;
    let pages = pdf.pages();
    let page = &pages[page_no as usize - 1];
    let (point_width, point_height) = page.render_dimensions();
    let cache = RenderCache::new();
    let pixmap_settings = PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        // A page is a sheet of white paper: draw it on one. Left transparent,
        // black text vanishes on any dark surface the bitmap is shown on.
        bg_color: hayro::vello_cpu::color::palette::css::WHITE,
    };
    let pixmap = hayro::render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &pixmap_settings,
    );
    Ok(RenderedPage {
        width: pixmap.width() as u32,
        height: pixmap.height() as u32,
        pixels: pixmap.data_as_u8_slice().to_vec(),
        point_width,
        point_height,
    })
}

/// Render one page to PNG bytes.
pub fn render_page_png(pdf_bytes: &[u8], page_no: u32, target_width: u32) -> Result<Vec<u8>> {
    render_page_rgba(pdf_bytes, page_no, target_width)?.to_png()
}

impl RenderedPage {
    /// The page as 8-bit RGB, three bytes per pixel.
    pub fn to_rgb(&self) -> Vec<u8> {
        let mut rgb = Vec::with_capacity(self.pixels.len() / 4 * 3);
        for px in self.pixels.as_chunks::<4>().0 {
            // Opaque already; the arithmetic keeps a translucent pixel on
            // white paper should a backend ever hand one over.
            let a = px[3] as u32;
            rgb.push((px[0] as u32 + (255 - a)).min(255) as u8);
            rgb.push((px[1] as u32 + (255 - a)).min(255) as u8);
            rgb.push((px[2] as u32 + (255 - a)).min(255) as u8);
        }
        rgb
    }

    /// The page as a PNG file.
    pub fn to_png(&self) -> Result<Vec<u8>> {
        let rgb = self.to_rgb();
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&rgb)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Arc<Vec<u8>> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sample-a.pdf");
        Arc::new(std::fs::read(path).unwrap())
    }

    #[test]
    fn pages_are_drawn_on_opaque_white_paper() {
        let page = render_page_rgba(&sample(), 1, 200).unwrap();
        assert_eq!(page.pixels.len(), (page.width * page.height * 4) as usize);
        assert!(page.pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255), "every pixel is opaque");
        // The fixture's bottom margin is empty paper.
        let last_row = &page.pixels[page.pixels.len() - 4 * page.width as usize..];
        assert!(last_row.as_chunks::<4>().0.iter().all(|px| px[0] > 250 && px[1] > 250 && px[2] > 250));
        assert_eq!(page.to_rgb().len(), (page.width * page.height * 3) as usize);
        assert!(page.to_png().unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_time_limited_render_gives_the_same_picture() {
        let pdf = sample();
        let direct = render_page_rgba(&pdf, 2, 240).unwrap();
        let limited = render_page_rgba_within(&pdf, 2, 240, Duration::from_secs(120)).unwrap();
        assert_eq!((direct.width, direct.height), (limited.width, limited.height));
        assert!(direct.pixels == limited.pixels);
    }

    #[test]
    fn a_render_that_runs_out_of_time_is_an_error_not_a_wait() {
        let started = std::time::Instant::now();
        let err =
            render_page_rgba_within(&sample(), 1, 4000, Duration::ZERO).err().expect("no time, no page");
        assert!(format!("{err:#}").contains("took longer than"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_page_that_does_not_exist_is_an_ordinary_error() {
        let err = render_page_rgba_within(&sample(), 99, 200, PATIENCE).err().expect("page 99 of 5");
        assert!(format!("{err:#}").contains("out of range"), "{err:#}");
        assert!(render_page_rgba_within(&Arc::new(b"not a pdf".to_vec()), 1, 200, PATIENCE).is_err());
    }
}
