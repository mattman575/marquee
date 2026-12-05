//! Decode → resize → lossy WebP into the cache. CPU-bound: call from `spawn_blocking`.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use image::imageops::FilterType;
use image_webp::{ColorType, EncoderParams, WebPEncoder};
use marquee_core::images::image_path;

const QUALITY: u8 = 82;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// All target files already on disk? (Lets re-runs skip downloads entirely.)
pub fn all_cached(dir: &Path, stem: &str, widths: &[u32]) -> bool {
    widths.iter().all(|&w| image_path(dir, stem, w).is_file())
}

/// Write `{stem}_{w}.webp` for each width. Never upscales: a narrower source is
/// stored at its own width under the requested name.
pub fn write_variants(src: &[u8], dir: &Path, stem: &str, widths: &[u32]) -> io::Result<()> {
    let img = image::load_from_memory(src).map_err(io::Error::other)?;
    for &w in widths {
        let out = image_path(dir, stem, w);
        if out.is_file() {
            continue;
        }
        let rgb = if img.width() > w {
            img.resize(w, u32::MAX, FilterType::CatmullRom).into_rgb8()
        } else {
            img.to_rgb8()
        };
        let mut buf = Vec::with_capacity(64 * 1024);
        let mut enc = WebPEncoder::new(&mut buf);
        let mut params = EncoderParams::default(); // #[non_exhaustive]
        params.use_lossy = true;
        params.lossy_quality = QUALITY;
        enc.set_params(params);
        enc.encode(rgb.as_raw(), rgb.width(), rgb.height(), ColorType::Rgb8)
            .map_err(io::Error::other)?;

        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write-then-rename so a crash never leaves a truncated image the UI would load.
        // Unique temp name: two tasks may cache the same image concurrently.
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = out.with_extension(format!("{}.{n}.part", std::process::id()));
        std::fs::write(&tmp, &buf)?;
        std::fs::rename(&tmp, &out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizes_and_never_upscales() {
        let dir = std::env::temp_dir().join(format!("marquee-art-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // 500x750 gradient PNG as the "download".
        let src = image::RgbImage::from_fn(500, 750, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
        let mut png = Vec::new();
        src.write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        write_variants(&png, &dir, "movie/1_poster", &[200, 780]).unwrap();
        assert!(all_cached(&dir, "movie/1_poster", &[200, 780]));
        let small = image::open(image_path(&dir, "movie/1_poster", 200)).unwrap();
        assert_eq!((small.width(), small.height()), (200, 300));
        let big = image::open(image_path(&dir, "movie/1_poster", 780)).unwrap();
        assert_eq!(big.width(), 500);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
