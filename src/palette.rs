// Extracción de color a partir de carátulas y wallpapers.
use image::{DynamicImage, GenericImageView};

#[derive(Clone, Copy, Debug)]
struct Hsv {
    h: f64,
    s: f64,
    v: f64,
}

#[derive(Clone, Copy, Debug)]
struct Rgb {
    r: f64,
    g: f64,
    b: f64,
}

#[derive(Clone, Copy, Debug)]
struct Cluster {
    h: f64,
    s: f64,
    v: f64,
    count: f64,
}

#[derive(Clone, Debug)]
pub struct Extracted {
    pub accent: String,
    pub accent2: String,
    pub hue: f64,
    pub saturation: f64,
}

fn rgb_to_hsv(c: Rgb) -> Hsv {
    let max = c.r.max(c.g).max(c.b);
    let min = c.r.min(c.g).min(c.b);
    let delta = max - min;
    let mut h = if delta <= f64::EPSILON {
        0.0
    } else if (max - c.r).abs() < f64::EPSILON {
        60.0 * (((c.g - c.b) / delta) % 6.0)
    } else if (max - c.g).abs() < f64::EPSILON {
        60.0 * ((c.b - c.r) / delta + 2.0)
    } else {
        60.0 * ((c.r - c.g) / delta + 4.0)
    };
    if h < 0.0 {
        h += 360.0;
    }
    Hsv {
        h,
        s: if max <= f64::EPSILON {
            0.0
        } else {
            delta / max
        },
        v: max,
    }
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    (
        ((r + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

pub fn hex(rgb: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2)
}

fn hsl_hex(h: f64, s: f64, l: f64) -> String {
    let h = h.rem_euclid(360.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    // Antes se sumaba 0,5 *antes* de escalar a 0-255: todos los fondos de los
    // temas de wallpaper salían gris medio y todos los textos blanco puro.
    hex((
        ((r + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    ))
}

fn hue_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).abs() % 360.0;
    d.min(360.0 - d)
}

fn clusters(image: &DynamicImage) -> Vec<Cluster> {
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    // 48×48 basta para estimar la paleta y evita recorrer imágenes enormes.
    let small = image.resize(48, 48, image::imageops::FilterType::Triangle);
    let mut buckets: Vec<(f64, f64, f64, f64)> = vec![(0.0, 0.0, 0.0, 0.0); 24 * 4 * 4];
    let mut total = 0.0;
    for (_, _, px) in small.pixels() {
        let [r, g, b, a] = px.0;
        if a < 24 {
            continue;
        }
        let c = rgb_to_hsv(Rgb {
            r: r as f64 / 255.0,
            g: g as f64 / 255.0,
            b: b as f64 / 255.0,
        });
        // Ignorar casi negros y casi blancos para elegir el acento.
        let hb = ((c.h / 15.0).floor() as usize) % 24;
        let sb = ((c.s * 4.0).floor() as usize).min(3);
        let vb = ((c.v * 4.0).floor() as usize).min(3);
        let weight = 0.25 + c.s * 0.9 + (1.0 - (c.v - 0.6).abs()) * 0.35;
        let idx = hb * 16 + sb * 4 + vb;
        let slot = &mut buckets[idx];
        slot.0 += c.h * weight;
        slot.1 += c.s * weight;
        slot.2 += c.v * weight;
        slot.3 += weight;
        total += weight;
    }
    let mut out = Vec::new();
    for (hsum, ssum, vsum, count) in buckets {
        if count <= 0.0 {
            continue;
        }
        out.push(Cluster {
            h: hsum / count,
            s: ssum / count,
            v: vsum / count,
            count: count / total.max(0.0001),
        });
    }
    out.sort_by(|a, b| b.count.total_cmp(&a.count));
    out
}

fn pick_accent(clusters: &[Cluster], skip_hue: Option<f64>) -> Option<Cluster> {
    let mut candidates: Vec<(f64, Cluster)> = clusters
        .iter()
        .copied()
        .filter(|c| c.count > 0.004 && c.s > 0.16 && c.v > 0.12 && c.v < 0.96)
        .filter(|c| match skip_hue {
            Some(h) => hue_distance(c.h, h) > 42.0,
            None => true,
        })
        .map(|c| {
            let hue_penalty = if (20.0..45.0).contains(&c.h) || c.h > 345.0 {
                0.85
            } else {
                1.0
            };
            let focus = (-((c.v - 0.62).powi(2)) / 0.13).exp();
            let score = c.count.sqrt() * (0.35 + c.s) * (0.55 + focus) * hue_penalty;
            (score, c)
        })
        .collect();
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    candidates.first().map(|(_, c)| *c)
}

fn vivid(c: Option<Cluster>, fallback_hue: f64) -> (f64, String) {
    match c {
        Some(c) => {
            let s = c.s.clamp(0.42, 0.78);
            let h = c.h;
            (h, {
                let lightness = (0.55 + c.v * 0.16).clamp(0.56, 0.74);
                let rgb = hsv_to_rgb(h, s, (lightness * 1.45).min(0.95));
                hex(rgb)
            })
        }
        None => (fallback_hue, hsl_hex(fallback_hue, 0.62, 0.68)),
    }
}

pub fn extract(image: &DynamicImage, fallback_hue: f64) -> Extracted {
    let clusters = clusters(image);
    let dominant = clusters.first().copied();
    let accent_cluster = pick_accent(&clusters, None);
    let hue = accent_cluster
        .map(|c| c.h)
        .or_else(|| dominant.map(|c| c.h))
        .unwrap_or(fallback_hue);
    let (accent_hue, accent) = vivid(accent_cluster, fallback_hue);
    let second = pick_accent(&clusters, Some(accent_hue));
    let (_, accent2) = vivid(second, (accent_hue + 150.0) % 360.0);
    Extracted {
        accent,
        accent2,
        hue,
        saturation: dominant.map(|c| c.s).unwrap_or(0.4),
    }
}

pub fn cover_colors(image: &DynamicImage) -> (String, String) {
    let ex = extract(image, 18.0);
    (ex.accent, ex.accent2)
}

pub fn wallpaper_palette(image: &DynamicImage) -> crate::models::Palette {
    let ex = extract(image, 265.0);
    let hue = ex.hue;
    // La interfaz es siempre oscura, pero hereda el color y la temperatura del wallpaper.
    let bg = hsl_hex(hue, (0.16 + ex.saturation * 0.38).clamp(0.16, 0.48), 0.052);
    let bg_deep = hsl_hex(hue, (0.18 + ex.saturation * 0.34).clamp(0.16, 0.46), 0.032);
    let bg_elev = hsl_hex(hue, (0.12 + ex.saturation * 0.3).clamp(0.1, 0.38), 0.082);
    let text = hsl_hex((hue + 18.0) % 360.0, 0.28, 0.95);
    let text_soft = hsl_hex((hue + 12.0) % 360.0, 0.2, 0.82);
    let muted = hsl_hex(hue, 0.12, 0.60);
    let faint = hsl_hex(hue, 0.1, 0.43);
    crate::models::Palette {
        bg,
        bg_deep,
        bg_elev,
        text,
        text_soft,
        muted,
        faint,
        accent: ex.accent,
        accent2: ex.accent2,
        wallpaper: String::new(),
    }
}

/// Redimensiona si excede `max_dim`, codifica en JPEG con calidad controlada y
/// guarda en `target` mediante archivo temporal y renombrado atómico.
pub fn save_jpeg_thumbnail(
    target: &std::path::Path,
    image: DynamicImage,
    max_dim: u32,
    quality: u8,
) {
    save_jpeg_thumb_ref(target, &image, max_dim, quality);
}

/// Variante que toma `&DynamicImage` para reutilizar la misma imagen en varios tamaños.
pub fn save_jpeg_thumb_ref(
    target: &std::path::Path,
    image: &DynamicImage,
    max_dim: u32,
    quality: u8,
) {
    let owned;
    let rgb = if image.width() > max_dim || image.height() > max_dim {
        owned = image.resize(max_dim, max_dim, image::imageops::FilterType::CatmullRom);
        owned.to_rgb8()
    } else {
        image.to_rgb8()
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("thumb.jpg");
    let tmp = target.with_file_name(format!(".{name}.{}.{stamp}.tmp", std::process::id()));
    let encoded = std::fs::File::create(&tmp).and_then(|file| {
        let mut writer = std::io::BufWriter::new(file);
        DynamicImage::ImageRgb8(rgb)
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut writer,
                quality,
            ))
            .map_err(std::io::Error::other)
    });
    if encoded.is_ok() {
        if std::fs::rename(&tmp, target).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn luminance(hex: &str) -> f64 {
        let n = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap();
        let (r, g, b) = ((n >> 16) & 255, (n >> 8) & 255, n & 255);
        (0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)) / 255.0
    }

    #[test]
    fn hsl_conversion_matches_reference_colors() {
        assert_eq!(hsl_hex(0.0, 0.0, 0.0), "#000000");
        assert_eq!(hsl_hex(0.0, 0.0, 1.0), "#ffffff");
        assert_eq!(hsl_hex(0.0, 1.0, 0.5), "#ff0000");
        assert_eq!(hsl_hex(120.0, 1.0, 0.25), "#008000");
        assert_eq!(hsl_hex(240.0, 1.0, 0.5), "#0000ff");
        assert_eq!(hsl_hex(360.0 + 120.0, 1.0, 0.25), "#008000");
    }

    #[test]
    fn wallpaper_palette_keeps_dark_backgrounds_and_readable_text() {
        let mut image = RgbImage::new(96, 64);
        for (x, _, pixel) in image.enumerate_pixels_mut() {
            *pixel = if x < 48 {
                Rgb([40, 90, 200])
            } else {
                Rgb([220, 120, 40])
            };
        }
        let palette = wallpaper_palette(&DynamicImage::ImageRgb8(image));
        for bg in [&palette.bg, &palette.bg_deep, &palette.bg_elev] {
            assert!(luminance(bg) < 0.12, "fondo demasiado claro: {bg}");
        }
        assert!(
            luminance(&palette.text) > 0.8,
            "texto poco legible: {}",
            palette.text
        );
        assert!(luminance(&palette.muted) > luminance(&palette.faint));
        assert!(luminance(&palette.faint) > luminance(&palette.bg_elev));
        assert_ne!(
            palette.text, "#ffffff",
            "el texto hereda el tono del wallpaper"
        );
    }

    #[test]
    fn grey_cover_falls_back_to_a_coloured_accent() {
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(32, 32, Rgb([128, 128, 128])));
        let (accent, accent2) = cover_colors(&image);
        assert_ne!(accent, "#ffffff");
        assert_ne!(accent2, "#ffffff");
        assert!(
            luminance(&accent) < 0.95 && luminance(&accent) > 0.25,
            "{accent}"
        );
    }
}
