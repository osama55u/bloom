//! Actions on shelf files: pack them into a zip archive, or convert images to
//! PNG, JPG, one PDF, or a smaller JPG. Results go next to the first source
//! file (the temp folder when that folder is not writable) and never replace
//! an existing file.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// Longest side of a shrunk image.
const SHRINK_LONG_SIDE: u32 = 1920;
const JPEG_QUALITY: u8 = 90;
const SHRINK_QUALITY: u8 = 80;
/// Largest image file converted; a small, highly compressed file can still
/// expand into a huge bitmap, so decoding has its own limits too.
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// PDF pages are sized so their long side is an A4 page's (in points).
const PDF_LONG_SIDE_PT: f64 = 842.0;

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConvertTarget {
    Png,
    Jpg,
    Pdf,
    Shrink,
}

/// `dir/stem.ext`, or `dir/stem (2).ext` and so on when that already exists.
pub(crate) fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    let mut n = 2;
    loop {
        let candidate = dir.join(format!("{stem} ({n}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

/// Creates a new output file beside `source`, or in the temp folder when
/// that is not possible (a read-only drive or a protected folder).
fn create_output(source: &Path, stem: &str, ext: &str) -> Result<(PathBuf, File), String> {
    let beside = source.parent().map(Path::to_path_buf);
    let mut last_error = String::from("no folder to write to");
    for dir in beside
        .into_iter()
        .chain(std::iter::once(std::env::temp_dir()))
    {
        let path = unique_path(&dir, stem, ext);
        match File::options().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) => last_error = e.to_string(),
        }
    }
    Err(last_error)
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "File".to_string())
}

/// Writes `write` into a new output file, removing the file again on failure.
fn write_output(
    source: &Path,
    stem: &str,
    ext: &str,
    write: impl FnOnce(BufWriter<File>) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let (path, file) = create_output(source, stem, ext)?;
    match write(BufWriter::new(file)) {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Zip

/// Packs files and folders into one archive: `<name>.zip` for a single item,
/// `Archive.zip` for several.
pub fn zip_paths(paths: &[PathBuf]) -> Result<PathBuf, String> {
    let first = paths.first().ok_or("nothing to zip")?;
    // "Report.pdf" becomes "Report.zip", a folder keeps its whole name.
    let stem = match paths {
        [only] if only.is_dir() => only
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_stem(only)),
        [only] => file_stem(only),
        _ => "Archive".to_string(),
    };
    write_output(first, &stem, "zip", |out| {
        let mut zip = zip::ZipWriter::new(out);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true);
        let mut used = HashSet::new();
        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_stem(path));
            let name = unique_entry_name(&mut used, &name);
            add_to_zip(&mut zip, path, &name, options)?;
        }
        zip.finish()
            .map_err(|e| e.to_string())?
            .flush()
            .map_err(|e| e.to_string())
    })
}

/// Two dropped files with the same name (from different folders) get
/// "name (2).ext" inside the archive instead of clashing.
pub(crate) fn unique_entry_name(used: &mut HashSet<String>, name: &str) -> String {
    if used.insert(name.to_lowercase()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    let mut n = 2;
    loop {
        let candidate = format!("{stem} ({n}){ext}");
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

fn add_to_zip<W: Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    path: &Path,
    name: &str,
    options: zip::write::SimpleFileOptions,
) -> Result<(), String> {
    if path.is_dir() {
        zip.add_directory(format!("{name}/"), options)
            .map_err(|e| e.to_string())?;
        for entry in std::fs::read_dir(path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            // Links and junctions could loop back into the folder.
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            let child = format!("{name}/{}", entry.file_name().to_string_lossy());
            add_to_zip(zip, &entry.path(), &child, options)?;
        }
        Ok(())
    } else {
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        std::io::copy(&mut file, zip).map_err(|e| e.to_string())?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Images

fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| crate::shelf_preview::IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn load_image(path: &Path) -> Result<image::DynamicImage, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES {
        return Err("image too large".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(1024 * 1024 * 1024);
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    reader.limits(limits);
    reader.decode().map_err(|e| e.to_string())
}

/// JPEG has no transparency: see-through pixels are laid on white.
pub(crate) fn rgb_on_white(img: &image::DynamicImage) -> image::RgbImage {
    let rgba = img.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = u32::from(p[3]);
        let blend = |v: u8| ((u32::from(v) * a + 255 * (255 - a)) / 255) as u8;
        rgb.put_pixel(x, y, image::Rgb([blend(p[0]), blend(p[1]), blend(p[2])]));
    }
    rgb
}

fn encode_jpeg(img: &image::DynamicImage, quality: u8) -> Result<(Vec<u8>, u32, u32), String> {
    let rgb = rgb_on_white(img);
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    Ok((bytes, rgb.width(), rgb.height()))
}

fn convert_one(path: &Path, target: ConvertTarget) -> Result<PathBuf, String> {
    let img = load_image(path)?;
    let stem = file_stem(path);
    match target {
        ConvertTarget::Png => write_output(path, &stem, "png", |mut out| {
            img.write_to(&mut out, image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())
        }),
        ConvertTarget::Jpg | ConvertTarget::Shrink => {
            let (img, stem, quality) = if target == ConvertTarget::Shrink {
                let small = if img.width().max(img.height()) > SHRINK_LONG_SIDE {
                    img.resize(
                        SHRINK_LONG_SIDE,
                        SHRINK_LONG_SIDE,
                        image::imageops::FilterType::Lanczos3,
                    )
                } else {
                    img
                };
                (small, format!("{stem} (small)"), SHRINK_QUALITY)
            } else {
                (img, stem, JPEG_QUALITY)
            };
            let (bytes, _, _) = encode_jpeg(&img, quality)?;
            write_output(path, &stem, "jpg", |mut out| {
                out.write_all(&bytes).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())
            })
        }
        ConvertTarget::Pdf => unreachable!("PDFs collect all images into one file"),
    }
}

/// Converts the images among `paths`; other files are left out. PDF puts
/// every image on its own page of one document.
pub fn convert(paths: &[PathBuf], target: ConvertTarget) -> Result<Vec<PathBuf>, String> {
    let images: Vec<&PathBuf> = paths.iter().filter(|p| is_image(p)).collect();
    let first = *images.first().ok_or("no images to convert")?;
    if target == ConvertTarget::Pdf {
        let mut pages = Vec::new();
        for path in &images {
            if let Ok(img) = load_image(path) {
                pages.push(encode_jpeg(&img, JPEG_QUALITY)?);
            }
        }
        if pages.is_empty() {
            return Err("no readable images".into());
        }
        let stem = if images.len() == 1 {
            file_stem(first)
        } else {
            "Images".to_string()
        };
        let pdf = pdf_with_jpegs(&pages);
        return write_output(first, &stem, "pdf", |mut out| {
            out.write_all(&pdf).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())
        })
        .map(|path| vec![path]);
    }
    let mut outputs = Vec::new();
    let mut last_error = None;
    for path in images {
        match convert_one(path, target) {
            Ok(out) => outputs.push(out),
            Err(e) => last_error = Some(e),
        }
    }
    if outputs.is_empty() {
        return Err(last_error.unwrap_or_else(|| "nothing converted".into()));
    }
    Ok(outputs)
}

/// A minimal PDF with one JPEG (bytes, width, height) per page, each page
/// sized to its image.
pub(crate) fn pdf_with_jpegs(pages: &[(Vec<u8>, u32, u32)]) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    let begin = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
    };
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 3 + i * 3))
        .collect();

    begin(&mut out, &mut offsets, 1);
    out.extend_from_slice(b"<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    begin(&mut out, &mut offsets, 2);
    out.extend_from_slice(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
            kids.join(" "),
            pages.len()
        )
        .as_bytes(),
    );

    for (i, (jpeg, width, height)) in pages.iter().enumerate() {
        let page_id = 3 + i * 3;
        let (w, h) = (f64::from(*width), f64::from(*height));
        let scale = PDF_LONG_SIDE_PT / w.max(h).max(1.0);
        let (pw, ph) = (w * scale, h * scale);

        begin(&mut out, &mut offsets, page_id);
        out.extend_from_slice(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] \
                 /Resources << /XObject << /Im0 {} 0 R >> >> /Contents {} 0 R >>\nendobj\n",
                page_id + 2,
                page_id + 1
            )
            .as_bytes(),
        );

        let content = format!("q {pw:.2} 0 0 {ph:.2} 0 0 cm /Im0 Do Q");
        begin(&mut out, &mut offsets, page_id + 1);
        out.extend_from_slice(
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
                content.len()
            )
            .as_bytes(),
        );

        begin(&mut out, &mut offsets, page_id + 2);
        out.extend_from_slice(
            format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                jpeg.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(jpeg);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

// ---------------------------------------------------------------------------
// Commands

fn to_paths(paths: Vec<String>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect()
}

/// Zips shelf items; returns the archive's path.
#[tauri::command]
pub async fn shelf_zip(paths: Vec<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        zip_paths(&to_paths(paths)).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Converts the images among shelf items; returns the new files' paths.
#[tauri::command]
pub async fn shelf_convert(
    paths: Vec<String>,
    target: ConvertTarget,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        convert(&to_paths(paths), target).map(|out| {
            out.into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bloom-shelf-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn numbers_names_that_exist() {
        let dir = temp_dir("unique");
        assert_eq!(unique_path(&dir, "a", "zip"), dir.join("a.zip"));
        std::fs::write(dir.join("a.zip"), b"").unwrap();
        assert_eq!(unique_path(&dir, "a", "zip"), dir.join("a (2).zip"));
        std::fs::write(dir.join("a (2).zip"), b"").unwrap();
        assert_eq!(unique_path(&dir, "a", "zip"), dir.join("a (3).zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_archive_entry_names_apart() {
        let mut used = HashSet::new();
        assert_eq!(unique_entry_name(&mut used, "Plan.pdf"), "Plan.pdf");
        assert_eq!(unique_entry_name(&mut used, "plan.PDF"), "plan (2).PDF");
        assert_eq!(unique_entry_name(&mut used, "Plan.pdf"), "Plan (3).pdf");
        assert_eq!(unique_entry_name(&mut used, "Notes"), "Notes");
        assert_eq!(unique_entry_name(&mut used, "Notes"), "Notes (2)");
    }

    #[test]
    fn zips_files_and_folders() {
        let dir = temp_dir("zip");
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.join("folder")).unwrap();
        std::fs::write(dir.join("folder").join("b.txt"), b"world").unwrap();
        let out = zip_paths(&[dir.join("a.txt"), dir.join("folder")]).unwrap();
        assert_eq!(out, dir.join("Archive.zip"));
        let mut archive = zip::ZipArchive::new(File::open(&out).unwrap()).unwrap();
        let mut names: Vec<String> = archive
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "folder/", "folder/b.txt"]);
        let mut text = String::new();
        std::io::Read::read_to_string(&mut archive.by_name("folder/b.txt").unwrap(), &mut text)
            .unwrap();
        assert_eq!(text, "world");
        let single = zip_paths(&[dir.join("a.txt")]).unwrap();
        assert_eq!(single, dir.join("a.zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lays_transparency_on_white() {
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        img.put_pixel(1, 0, image::Rgba([10, 20, 30, 255]));
        let rgb = rgb_on_white(&image::DynamicImage::ImageRgba8(img));
        assert_eq!(rgb.get_pixel(0, 0), &image::Rgb([255, 255, 255]));
        assert_eq!(rgb.get_pixel(1, 0), &image::Rgb([10, 20, 30]));
    }

    #[test]
    fn converts_images_and_skips_other_files() {
        let dir = temp_dir("convert");
        let png = dir.join("pic.png");
        image::RgbaImage::from_pixel(4000, 1000, image::Rgba([200, 10, 10, 255]))
            .save(&png)
            .unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let paths = [png.clone(), dir.join("notes.txt")];

        let jpg = convert(&paths, ConvertTarget::Jpg).unwrap();
        assert_eq!(jpg, vec![dir.join("pic.jpg")]);
        assert_eq!(image::image_dimensions(&jpg[0]).unwrap(), (4000, 1000));

        let small = convert(&paths, ConvertTarget::Shrink).unwrap();
        assert_eq!(small, vec![dir.join("pic (small).jpg")]);
        assert_eq!(image::image_dimensions(&small[0]).unwrap(), (1920, 480));

        let again = convert(&paths, ConvertTarget::Png).unwrap();
        assert_eq!(again, vec![dir.join("pic (2).png")]);

        let pdf = convert(&paths, ConvertTarget::Pdf).unwrap();
        assert_eq!(pdf, vec![dir.join("pic.pdf")]);
        assert!(std::fs::read(&pdf[0]).unwrap().starts_with(b"%PDF-1.4"));

        assert!(convert(&[dir.join("notes.txt")], ConvertTarget::Png).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_a_pdf_whose_cross_references_point_at_its_objects() {
        let pages = vec![
            (vec![0xFF, 0xD8, 0xFF, 0xD9], 300, 200),
            (vec![1, 2, 3], 100, 400),
        ];
        let pdf = pdf_with_jpegs(&pages);
        let find = |needle: &[u8]| pdf.windows(needle.len()).position(|w| w == needle);
        assert!(find(b"/Count 2").is_some());
        assert!(find(b"/Kids [3 0 R 6 0 R]").is_some());
        // Everything from the cross-reference table on is plain ASCII.
        let xref_start = find(b"xref\n0 ").unwrap();
        let tail = std::str::from_utf8(&pdf[xref_start..]).unwrap();
        let startxref: usize = tail
            .rsplit("startxref")
            .next()
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(startxref, xref_start);
        let offsets: Vec<usize> = tail
            .lines()
            .skip(3)
            .take_while(|l| l.ends_with(" n "))
            .map(|l| l[..10].parse().unwrap())
            .collect();
        assert_eq!(offsets.len(), 8);
        for (i, offset) in offsets.iter().enumerate() {
            assert!(pdf[*offset..].starts_with(format!("{} 0 obj", i + 1).as_bytes()));
        }
    }
}
