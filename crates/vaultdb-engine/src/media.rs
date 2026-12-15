//! Files as bytes, and images scaled to a bounded size (D22).
//!
//! [`Vault::file_ref`] checks a path on the engine's thread; the [`FileRef`]
//! it returns reads, hashes and scales on any thread, so decoding a large
//! image never holds up writes.
//!
//! Scaled images are derived data, like the index (C1): they are cached in
//! `thumbs/` beside the index, never in the vault, keyed by the original's
//! revision and the size, so a changed image simply gets new entries. Entries
//! whose revision is no longer in the vault are pruned on sync; deleting the
//! folder at any time is safe.

use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use crate::{Error, Result, Vault, io_err};

/// The sizes a scaled image can have: the length of its longer side, in
/// pixels. A request is rounded up to the next one, so the cache stays small.
pub const IMAGE_SIZES: [u32; 5] = [128, 256, 512, 1024, 2048];

/// Formats VaultDB decodes and scales. Others (SVG, AVIF, HEIC, TIFF, BMP,
/// PDF, ...) are served as they are.
const SCALABLE: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Largest image VaultDB decodes: width and height in pixels, and memory.
const MAX_SIDE: u32 = 16_384;
const MAX_ALLOC: u64 = 512 << 20;
/// At most this many images are decoded at once, whatever the number of
/// threads asking: each may hold up to [`MAX_ALLOC`] bytes.
const MAX_DECODES: usize = 4;

const JPEG_QUALITY: u8 = 85;

/// A checked path to an existing file of the vault, ready to read on any
/// thread. Made by [`Vault::file_ref`].
#[derive(Debug, Clone)]
pub struct FileRef {
    pub path: String,
    full: PathBuf,
    /// The vault's canonical root: where the file must still be when read.
    root: PathBuf,
    thumbs: PathBuf,
}

/// A file's bytes, with the revision of exactly these bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct FileBytes {
    pub path: String,
    pub revision: String,
    /// MIME type: from the bytes when they identify one, else from the extension.
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// A vault file open for reading in parts (range requests): its revision and
/// size, from the open file, which keeps reading this version even if the
/// path is replaced meanwhile (VaultDB and most editors replace files).
#[derive(Debug)]
pub struct OpenFile {
    pub path: String,
    pub revision: String,
    pub size: u64,
    /// MIME type, from the first bytes and the extension.
    pub mime: String,
    pub file: std::fs::File,
    stamp: Stamp,
}

impl OpenFile {
    /// Is the open file still the version its revision names? False when a
    /// program wrote into it in place: what was read since may mix two
    /// versions. For a file changed within the last moments, whose times
    /// cannot tell (see [`Stamp`]), this reads the file again and compares
    /// hashes, so it may take as long as reading it.
    pub fn unchanged(&self) -> bool {
        let Ok(now) = Stamp::of(&self.file) else {
            return false;
        };
        if !now.same_version(&self.stamp) {
            return false;
        }
        if self.stamp.settled() {
            return true;
        }
        let mut h = blake3::Hasher::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut at = 0u64;
        loop {
            use std::os::unix::fs::FileExt;
            match self.file.read_at(&mut buf, at) {
                Ok(0) => break,
                Ok(n) => {
                    h.update(&buf[..n]);
                    at += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        format!("blake3:{}", h.finalize().to_hex()) == self.revision
    }
}

/// What identifies one version of a file without reading it: the inode,
/// size, and modification and change times. Any write changes the change
/// time, which programs cannot set. Times are only as fine as the kernel's
/// clock tick, so, as git does for its index ("racy git"), a revision is
/// remembered only once the file has been left alone for a while: a second
/// write within the same tick, of the same size, would otherwise go unseen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
    nlink: u64,
}

/// How long a file must be left alone before its revision is remembered.
const SETTLED: i128 = 2_000_000_000;

/// Remembered revisions; cleared when full rather than tracked by use.
static REVISIONS: Mutex<Option<std::collections::HashMap<Stamp, String>>> = Mutex::new(None);
const MAX_REMEMBERED: usize = 4096;

impl Stamp {
    fn of(f: &std::fs::File) -> io::Result<Stamp> {
        use std::os::unix::fs::MetadataExt;
        let m = f.metadata()?;
        let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        Ok(Stamp {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime_ns: ns(m.mtime(), m.mtime_nsec()),
            ctime_ns: ns(m.ctime(), m.ctime_nsec()),
            nlink: m.nlink(),
        })
    }

    /// The same content as `earlier`, as far as the times can tell? Removing
    /// a name of the file (replacing it by a rename) changes its change time
    /// and link count, not its content.
    fn same_version(&self, earlier: &Stamp) -> bool {
        (self.dev, self.ino, self.size, self.mtime_ns)
            == (earlier.dev, earlier.ino, earlier.size, earlier.mtime_ns)
            && (self.ctime_ns == earlier.ctime_ns || self.nlink != earlier.nlink)
    }

    /// Left alone long enough that a later write must change its times.
    fn settled(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as i128);
        now - self.ctime_ns.max(self.mtime_ns) >= SETTLED
    }

    fn remembered(&self) -> Option<String> {
        let map = REVISIONS.lock().unwrap_or_else(|e| e.into_inner());
        map.as_ref()?.get(self).cloned()
    }

    fn remember(&self, revision: &str) {
        if !self.settled() {
            return;
        }
        let mut map = REVISIONS.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(Default::default);
        if map.len() >= MAX_REMEMBERED {
            map.clear();
        }
        map.insert(*self, revision.to_string());
    }
}

/// An image no larger than the size asked for, or the original file.
#[derive(Debug, Clone, PartialEq)]
pub struct ScaledImage {
    pub path: String,
    /// Revision of the original file.
    pub revision: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    /// Dimensions of `bytes`, when they are a raster image.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The size used (one of [`IMAGE_SIZES`]); `None` when `bytes` is the
    /// original file.
    pub size: Option<u32>,
    /// Why the original is returned: "fits" (already no larger) or
    /// "not scalable" (a format VaultDB does not decode). `None` when scaled.
    pub original_because: Option<&'static str>,
}

impl Vault {
    /// Check `rel` (inside the vault, not a symbolic link, in a folder that
    /// is part of the vault) and that it is a file.
    pub fn file_ref(&self, rel: &str) -> Result<FileRef> {
        let full = self.resolve(rel, false)?;
        match std::fs::metadata(&full) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(Error::Refused(format!("{rel:?} is a folder, not a file"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::NotFound(rel.to_string()));
            }
            Err(e) => return Err(io_err(rel)(e)),
        }
        Ok(FileRef {
            path: rel.to_string(),
            full,
            root: self.root.clone(),
            thumbs: self.thumbs_dir(),
        })
    }

    fn thumbs_dir(&self) -> PathBuf {
        let index = self.index.path();
        index.parent().unwrap_or(index).join("thumbs")
    }

    /// Delete cached scaled images whose original revision is no longer in
    /// the vault, and leftover temporary files. Returns how many were removed.
    pub fn prune_images(&self) -> Result<usize> {
        let dir = self.thumbs_dir();
        let Ok(shards) = std::fs::read_dir(&dir) else {
            return Ok(0);
        };
        let live: std::collections::HashSet<String> = self
            .index
            .query("SELECT DISTINCT revision FROM files", usize::MAX)?
            .rows
            .iter()
            .filter_map(|r| {
                r.first()?
                    .as_str()?
                    .strip_prefix("blake3:")
                    .map(String::from)
            })
            .collect();
        let mut removed = 0;
        for shard in shards.flatten() {
            let Ok(entries) = std::fs::read_dir(shard.path()) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let keep = !name.starts_with('.')
                    && name
                        .split_once('-')
                        .is_some_and(|(hex, _)| live.contains(hex));
                if !keep && std::fs::remove_file(e.path()).is_ok() {
                    removed += 1;
                }
            }
            let _ = std::fs::remove_dir(shard.path()); // only if now empty
        }
        Ok(removed)
    }
}

/// The error for a file that is not at the revision the caller expects.
fn changed(path: &str, expected: &str, current: &str) -> Error {
    Error::Changed {
        path: path.to_string(),
        expected: expected.to_string(),
        current: current.to_string(),
    }
}

impl FileRef {
    /// Read the whole file. With `expected`, it must be at that revision.
    pub fn read(&self, expected: Option<&str>) -> Result<FileBytes> {
        let bytes = self.read_inside()?;
        let revision = vaultdb_core::revision(&bytes);
        if let Some(exp) = expected
            && exp != revision
        {
            return Err(changed(&self.path, exp, &revision));
        }
        Ok(FileBytes {
            mime: mime_type(&self.path, &bytes),
            path: self.path.clone(),
            revision,
            bytes,
        })
    }

    /// The file's bytes, from the file as it is when opened: the path was
    /// checked earlier, maybe on another thread, so the final name must not
    /// be a symbolic link now, and the file opened must still be inside the
    /// vault (a folder on the way may have been swapped for a link).
    fn read_inside(&self) -> Result<Vec<u8>> {
        let mut file = self.open_inside()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(io_err(&self.path))?;
        Ok(bytes)
    }

    /// The file, opened as [`FileRef::read_inside`] describes.
    fn open_inside(&self) -> Result<std::fs::File> {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // O_NONBLOCK: a FIFO put in its place must not block the thread.
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match opts.open(&self.full) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::NotFound(self.path.clone()));
            }
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                return Err(Error::OutsideVault(self.path.clone()));
            }
            Err(e) => return Err(io_err(&self.path)(e)),
        };
        #[cfg(target_os = "linux")]
        let real = {
            use std::os::fd::AsRawFd;
            std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
        };
        #[cfg(not(target_os = "linux"))]
        let real = self.full.canonicalize();
        if !real.map_err(io_err(&self.path))?.starts_with(&self.root) {
            return Err(Error::OutsideVault(self.path.clone()));
        }
        if !file.metadata().map_err(io_err(&self.path))?.is_file() {
            return Err(Error::Refused(format!("{:?} is not a file", self.path)));
        }
        Ok(file)
    }

    /// The file's type, from its first bytes (and its extension).
    fn head_mime(&self) -> Result<String> {
        let file = self.open_inside()?;
        let mut head = Vec::with_capacity(8 << 10);
        file.take(8 << 10)
            .read_to_end(&mut head)
            .map_err(io_err(&self.path))?;
        Ok(mime_type(&self.path, &head))
    }

    fn must_be_image(&self, mime: &str) -> Result<()> {
        if mime.starts_with("image/") {
            Ok(())
        } else {
            Err(Error::NotAnImage {
                path: self.path.clone(),
                mime: mime.to_string(),
            })
        }
    }

    /// Open the file to read any part of it, without reading it into
    /// memory. Its revision is the hash of its whole content, computed once
    /// per version of the file and remembered (see [`Stamp`]). With
    /// `expected`, the file must be at that revision.
    pub fn open(&self, expected: Option<&str>) -> Result<OpenFile> {
        use std::io::{Seek, SeekFrom};
        let mut file = self.open_inside()?;
        let mut tries = 0;
        let (stamp, revision) = loop {
            let stamp = Stamp::of(&file).map_err(io_err(&self.path))?;
            if let Some(r) = stamp.remembered() {
                break (stamp, r);
            }
            let mut h = blake3::Hasher::new();
            file.seek(SeekFrom::Start(0))
                .and_then(|_| h.update_reader(&mut file).map(|_| ()))
                .map_err(io_err(&self.path))?;
            let r = format!("blake3:{}", h.finalize().to_hex());
            // Changed while it was hashed: the hash may mix two versions.
            if Stamp::of(&file).map_err(io_err(&self.path))? == stamp {
                stamp.remember(&r);
                break (stamp, r);
            }
            tries += 1;
            if tries == 3 {
                return Err(Error::Interrupted(format!(
                    "{:?} kept changing while it was read; try again",
                    self.path
                )));
            }
        };
        if let Some(exp) = expected
            && exp != revision
        {
            return Err(changed(&self.path, exp, &revision));
        }
        let mut head = vec![0u8; 8 << 10];
        let n = {
            use std::os::unix::fs::FileExt;
            file.read_at(&mut head, 0).map_err(io_err(&self.path))?
        };
        head.truncate(n);
        Ok(OpenFile {
            mime: mime_type(&self.path, &head),
            path: self.path.clone(),
            revision,
            size: stamp.size,
            stamp,
            file,
        })
    }

    /// The image scaled so that its longer side is at most `size` pixels,
    /// rounded up to one of [`IMAGE_SIZES`]. The original is returned when
    /// it already fits, or when VaultDB cannot decode its format (SVG, HEIC,
    /// …). A file that is not an image at all is refused with
    /// [`Error::NotAnImage`], judged from its first bytes before the rest is
    /// read. With `expected`, the file must be at that revision.
    pub fn scaled(&self, size: u32, expected: Option<&str>) -> Result<ScaledImage> {
        let size = image_size(size)?;
        self.must_be_image(&self.head_mime()?)?;
        let f = self.read(expected)?;
        // Checked again: the file may have been replaced since.
        self.must_be_image(&f.mime)?;
        let dims = imagesize::blob_size(&f.bytes).ok();
        let original = |because| ScaledImage {
            width: dims.map(|d| d.width as u32),
            height: dims.map(|d| d.height as u32),
            path: f.path.clone(),
            revision: f.revision.clone(),
            mime: f.mime.clone(),
            bytes: f.bytes.clone(),
            size: None,
            original_because: Some(because),
        };
        if !SCALABLE.contains(&f.mime.as_str()) {
            return Ok(original("not scalable"));
        }
        if dims.is_some_and(|d| d.width.max(d.height) <= size as usize) {
            return Ok(original("fits"));
        }
        let hex = f.revision.strip_prefix("blake3:").unwrap_or(&f.revision);
        let shard = self.thumbs.join(&hex[..2.min(hex.len())]);
        for (ext, mime) in [("jpg", "image/jpeg"), ("png", "image/png")] {
            let cached = shard.join(format!("{hex}-{size}.{ext}"));
            if let Ok(bytes) = std::fs::read(&cached)
                && let Ok(d) = imagesize::blob_size(&bytes)
            {
                return Ok(ScaledImage {
                    path: f.path,
                    revision: f.revision,
                    mime: mime.into(),
                    width: Some(d.width as u32),
                    height: Some(d.height as u32),
                    bytes,
                    size: Some(size),
                    original_because: None,
                });
            }
        }
        let cannot =
            |e: image::ImageError| Error::Refused(format!("cannot scale {:?}: {e}", self.path));
        let _slot = DecodeSlot::take();
        let (img, orientation) = decode(&f.bytes).map_err(cannot)?;
        if img.width().max(img.height()) <= size {
            // The header understated the size: serve the original.
            return Ok(original("fits"));
        }
        let mut small = shrink(img, size);
        // Turned after scaling, so the full-size image is never copied.
        small.apply_orientation(orientation);
        let (bytes, ext, mime) = encode(&small)
            .map_err(|e| Error::Refused(format!("cannot scale {:?}: {e}", self.path)))?;
        // The cache is an optimisation: failing to store an entry is not an error.
        let _ = store(&shard, &format!("{hex}-{size}.{ext}"), &bytes);
        Ok(ScaledImage {
            path: f.path,
            revision: f.revision,
            mime: mime.into(),
            width: Some(small.width()),
            height: Some(small.height()),
            bytes,
            size: Some(size),
            original_because: None,
        })
    }
}

/// Round a requested size up to one of [`IMAGE_SIZES`].
pub fn image_size(requested: u32) -> Result<u32> {
    if requested == 0 {
        return Err(Error::Refused("size must be 1 or more (pixels)".into()));
    }
    Ok(IMAGE_SIZES
        .into_iter()
        .find(|&s| s >= requested)
        .unwrap_or(IMAGE_SIZES[IMAGE_SIZES.len() - 1]))
}

/// A place among the [`MAX_DECODES`] images being decoded, held until dropped.
struct DecodeSlot;

static DECODING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

impl DecodeSlot {
    fn take() -> DecodeSlot {
        let (n, freed) = &DECODING;
        let mut n = freed
            .wait_while(n.lock().unwrap_or_else(|e| e.into_inner()), |n| {
                *n >= MAX_DECODES
            })
            .unwrap_or_else(|e| e.into_inner());
        *n += 1;
        DecodeSlot
    }
}

impl Drop for DecodeSlot {
    fn drop(&mut self) {
        let (n, freed) = &DECODING;
        *n.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        freed.notify_one();
    }
}

/// Scale `img` so that its longer side is `size`. Lanczos works on f32
/// pixels through an intermediate as wide as its input (16 bytes a pixel):
/// a cheap area-averaging pass to twice the size first keeps that small, and
/// frees the full-size image early.
fn shrink(img: DynamicImage, size: u32) -> DynamicImage {
    // The final dimensions come from the original's, not the rounded
    // intermediate's.
    let (w, h) = (u64::from(img.width()), u64::from(img.height()));
    let long = w.max(h);
    let fit = |side: u64| ((side * u64::from(size) + long / 2) / long).max(1) as u32;
    let (to_w, to_h) = (fit(w), fit(h));
    let img = if long > 2 * u64::from(size) {
        img.thumbnail(2 * size, 2 * size)
    } else {
        img
    };
    img.resize_exact(to_w, to_h, image::imageops::FilterType::Lanczos3)
}

/// The decoded image and how it must be turned to display upright (EXIF).
fn decode(bytes: &[u8]) -> image::ImageResult<(DynamicImage, image::metadata::Orientation)> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    Ok((DynamicImage::from_decoder(decoder)?, orientation))
}

/// PNG for images with transparency, JPEG for the rest.
fn encode(img: &DynamicImage) -> image::ImageResult<(Vec<u8>, &'static str, &'static str)> {
    let mut out = Vec::new();
    if img.has_alpha() {
        img.write_with_encoder(image::codecs::png::PngEncoder::new(&mut out))?;
        Ok((out, "png", "image/png"))
    } else {
        let rgb = DynamicImage::ImageRgb8(img.to_rgb8());
        rgb.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut out,
            JPEG_QUALITY,
        ))?;
        Ok((out, "jpg", "image/jpeg"))
    }
}

/// Write a cache entry: a temporary file renamed into place, so a reader
/// never sees half of one.
fn store(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    static N: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dir.join(name)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A file's MIME type: from its bytes when they identify a format, else
/// from its extension; `application/octet-stream` when neither says.
pub fn mime_type(path: &str, bytes: &[u8]) -> String {
    if let Some(t) = infer::get(bytes) {
        return t.mime_type().to_string();
    }
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let text = |t: &str| format!("{t}; charset=utf-8");
    match ext.as_str() {
        "md" | "markdown" => text("text/markdown"),
        "txt" | "log" => text("text/plain"),
        "csv" => text("text/csv"),
        "tsv" => text("text/tab-separated-values"),
        "json" | "canvas" => "application/json".into(),
        "yaml" | "yml" => text("application/yaml"),
        "svg" => "image/svg+xml".into(),
        "html" | "htm" => text("text/html"),
        "css" => text("text/css"),
        "js" | "mjs" => text("text/javascript"),
        "xml" => "application/xml".into(),
        // `bytes` may be only the start of the file: a character cut at the
        // end still counts as text.
        _ if std::str::from_utf8(bytes).is_ok()
            || std::str::from_utf8(bytes).is_err_and(|e| e.error_len().is_none()) =>
        {
            text("text/plain")
        }
        _ => "application/octet-stream".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_round_up_and_are_capped() {
        assert_eq!(image_size(1).unwrap(), 128);
        assert_eq!(image_size(128).unwrap(), 128);
        assert_eq!(image_size(129).unwrap(), 256);
        assert_eq!(image_size(1000).unwrap(), 1024);
        assert_eq!(image_size(99_999).unwrap(), 2048);
        assert!(image_size(0).is_err());
    }

    #[test]
    fn mime_types_come_from_bytes_then_extension() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        assert_eq!(mime_type("x.dat", png), "image/png");
        assert_eq!(mime_type("a.md", b"# A"), "text/markdown; charset=utf-8");
        assert_eq!(mime_type("a.svg", b"<svg/>"), "image/svg+xml");
        assert_eq!(
            mime_type("a.bin", &[0xff, 0xfe, 0x00, 0x81]),
            "application/octet-stream"
        );
        assert_eq!(mime_type("NOTES", b"plain"), "text/plain; charset=utf-8");
    }
}
