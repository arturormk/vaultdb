//! Files as bytes and scaled images (D22), on a copy of a committed fixture.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use vaultdb_engine::{Error, Options, Vault};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn vault(test: &str) -> (Tmp, Vault) {
    let dir = std::env::temp_dir().join(format!("vaultdb-media-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault"),
        &dir,
    );
    let mut v = Vault::open(&dir, Options::default()).unwrap();
    v.sync(false).unwrap();
    (Tmp(dir), v)
}

fn encode(img: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

/// A JPEG `w` × `h`, left half red, right half blue.
fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = RgbImage::from_fn(w, h, |x, _| {
        if x < w / 2 {
            Rgb([255, 0, 0])
        } else {
            Rgb([0, 0, 255])
        }
    });
    encode(&DynamicImage::ImageRgb8(img), ImageFormat::Jpeg)
}

/// Insert an EXIF segment with this orientation after a JPEG's SOI marker.
fn with_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    let mut exif = b"Exif\0\0II*\0".to_vec();
    exif.extend(8u32.to_le_bytes()); // IFD0 offset
    exif.extend(1u16.to_le_bytes()); // one entry
    exif.extend(0x0112u16.to_le_bytes()); // Orientation
    exif.extend(3u16.to_le_bytes()); // SHORT
    exif.extend(1u32.to_le_bytes()); // count
    exif.extend(orientation.to_le_bytes());
    exif.extend([0, 0]);
    exif.extend(0u32.to_le_bytes()); // no next IFD
    let mut out = jpeg[..2].to_vec();
    out.extend([0xFF, 0xE1]);
    out.extend(((exif.len() + 2) as u16).to_be_bytes());
    out.extend(exif);
    out.extend(&jpeg[2..]);
    out
}

fn dims(bytes: &[u8]) -> (u32, u32) {
    let img = image::load_from_memory(bytes).unwrap();
    (img.width(), img.height())
}

/// Cached entries, as `<shard>/<name>`.
fn cache(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(shards) = std::fs::read_dir(dir.join(".vaultdb/thumbs")) {
        for s in shards.flatten() {
            for e in std::fs::read_dir(s.path()).unwrap().flatten() {
                out.push(format!(
                    "{}/{}",
                    s.file_name().to_string_lossy(),
                    e.file_name().to_string_lossy()
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn reads_any_file_with_the_revision_of_its_bytes() {
    let (t, mut v) = vault("read");
    let png = encode(
        &DynamicImage::ImageRgb8(RgbImage::new(3, 2)),
        ImageFormat::Png,
    );
    std::fs::write(t.0.join("assets/pic.png"), &png).unwrap();
    v.sync(false).unwrap();

    let f = v.file_ref("assets/pic.png").unwrap().read(None).unwrap();
    assert_eq!(f.bytes, png);
    assert_eq!(f.mime, "image/png");
    let indexed = v
        .query(
            "SELECT revision FROM files WHERE path = 'assets/pic.png'",
            1,
        )
        .unwrap();
    assert_eq!(indexed.rows[0][0], f.revision.as_str());

    let note = v.file_ref("Projects/Alpha.md").unwrap().read(None).unwrap();
    assert_eq!(note.mime, "text/markdown; charset=utf-8");
    assert_eq!(note.revision, v.read("Projects/Alpha.md").unwrap().revision);

    // Pinned to a revision: the same one reads, any other is refused.
    let r = v.file_ref("assets/pic.png").unwrap();
    assert!(r.read(Some(&f.revision)).is_ok());
    let e = r.read(Some("blake3:00")).unwrap_err();
    assert!(matches!(e, Error::Changed { .. }), "{e}");
    assert!(r.scaled(128, Some("blake3:00")).is_err());
}

#[test]
fn only_files_of_the_vault_are_served() {
    let (t, v) = vault("paths");
    let err = |p: &str| v.file_ref(p).unwrap_err();
    assert!(matches!(err("Nope.png"), Error::NotFound(_)));
    assert!(matches!(err("Projects"), Error::Refused(_)));
    assert!(matches!(err("../etc/passwd"), Error::InvalidPath(_)));
    assert!(matches!(err("/etc/passwd"), Error::InvalidPath(_)));
    assert!(matches!(err(".vaultdb/server.token"), Error::Protected(_)));
    assert!(matches!(err(".vaultdb/index.sqlite"), Error::Protected(_)));
    assert!(matches!(err(".obsidian/app.json"), Error::Protected(_)));
    std::os::unix::fs::symlink("/etc/hostname", t.0.join("link.txt")).unwrap();
    assert!(matches!(err("link.txt"), Error::OutsideVault(_)));
    // Hidden folders on the include list are part of the vault.
    assert!(v.file_ref(".agents/AGENTS.md").is_ok());
}

/// The path is checked on the engine's thread and read later on another:
/// a symlink swapped in between must not be followed out of the vault.
#[test]
fn links_swapped_in_after_the_check_are_not_followed() {
    let (t, v) = vault("swap");
    let outside = t.0.with_extension("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "secret").unwrap();
    let _outside = Tmp(outside.clone());

    // The file itself becomes a link.
    std::fs::write(t.0.join("a.txt"), "a").unwrap();
    let r = v.file_ref("a.txt").unwrap();
    std::fs::remove_file(t.0.join("a.txt")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), t.0.join("a.txt")).unwrap();
    assert!(matches!(r.read(None), Err(Error::OutsideVault(_))));

    // A folder on the way becomes a link.
    std::fs::create_dir_all(t.0.join("dir")).unwrap();
    std::fs::write(t.0.join("dir/secret.txt"), "mine").unwrap();
    let r = v.file_ref("dir/secret.txt").unwrap();
    assert_eq!(r.read(None).unwrap().bytes, b"mine");
    std::fs::remove_dir_all(t.0.join("dir")).unwrap();
    std::os::unix::fs::symlink(&outside, t.0.join("dir")).unwrap();
    assert!(matches!(r.read(None), Err(Error::OutsideVault(_))));
    assert!(matches!(r.scaled(128, None), Err(Error::OutsideVault(_))));
}

/// Files opened for range requests: the revision of the whole content, the
/// version kept while the path is replaced, and writes in place detected.
#[test]
fn open_files_keep_their_version_and_notice_writes_in_place() {
    use std::io::{Read, Seek, SeekFrom, Write};
    let (t, v) = vault("open");
    let p = t.0.join("assets/clip.bin");
    std::fs::write(&p, b"0123456789").unwrap();
    let r = v.file_ref("assets/clip.bin").unwrap();
    let mut f = r.open(None).unwrap();
    assert_eq!(f.revision, r.read(None).unwrap().revision);
    assert_eq!((f.size, f.mime.as_str()), (10, "text/plain; charset=utf-8"));
    assert!(matches!(
        r.open(Some("blake3:00")),
        Err(Error::Changed { .. })
    ));

    // Replaced by a rename, as VaultDB and most editors save: the open file
    // is still the old version, whole and unchanged.
    let tmp = t.0.join("assets/.new");
    std::fs::write(&tmp, b"abcdefghij").unwrap();
    std::fs::rename(&tmp, &p).unwrap();
    f.file.seek(SeekFrom::Start(4)).unwrap();
    let mut rest = String::new();
    f.file.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "456789");
    assert!(f.unchanged());

    // Written in place: noticed. And the new content gets its own revision
    // at once, even with the same size (nothing stale is remembered).
    let g = r.open(None).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .write_all(b"ABC")
        .unwrap();
    assert!(!g.unchanged());
    let h = r.open(None).unwrap();
    assert_ne!(h.revision, g.revision);
    assert_eq!(h.revision, r.read(None).unwrap().revision);

    // Left alone, its revision is remembered (not hashed again); a later
    // write in place, of the same size, is still a new version.
    std::fs::write(&p, b"0123456789").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let a = r.open(None).unwrap();
    assert_eq!(r.open(None).unwrap().revision, a.revision);
    assert!(a.unchanged());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .write_all(b"XYZ")
        .unwrap();
    assert!(!a.unchanged());
    let c = r.open(None).unwrap();
    assert_ne!(c.revision, a.revision);
    assert_eq!(c.revision, r.read(None).unwrap().revision);
}

#[test]
fn scales_to_the_next_fixed_size_and_caches_the_result() {
    let (t, mut v) = vault("scale");
    std::fs::write(t.0.join("assets/photo.jpg"), jpeg(3000, 2000)).unwrap();
    v.sync(false).unwrap();
    let r = v.file_ref("assets/photo.jpg").unwrap();

    let a = r.scaled(500, None).unwrap();
    assert_eq!(a.size, Some(512));
    assert_eq!(a.original_because, None);
    assert_eq!(a.mime, "image/jpeg");
    assert_eq!((a.width, a.height), (Some(512), Some(341)));
    assert_eq!(dims(&a.bytes), (512, 341));
    // The colours survive: red on the left, blue on the right.
    let img = image::load_from_memory(&a.bytes).unwrap().to_rgb8();
    let (l, r_) = (img.get_pixel(10, 170), img.get_pixel(500, 170));
    assert!(l[0] > 200 && l[2] < 60, "{l:?}");
    assert!(r_[2] > 200 && r_[0] < 60, "{r_:?}");

    let hex = a.revision.strip_prefix("blake3:").unwrap();
    assert_eq!(cache(&t.0), [format!("{}/{hex}-512.jpg", &hex[..2])]);
    // The vault itself is unchanged: nothing derived is written into it.
    let indexed = v.query("SELECT count(*) FROM files", 1).unwrap();
    v.sync(false).unwrap();
    assert_eq!(
        v.query("SELECT count(*) FROM files", 1).unwrap().rows,
        indexed.rows
    );

    // Served from the cache the second time, identical.
    let b = r.scaled(512, None).unwrap();
    assert_eq!(b, a);
    // Too large a request is capped at the largest size.
    assert_eq!(r.scaled(100_000, None).unwrap().size, Some(2048));
    assert!(r.scaled(0, None).is_err());
}

#[test]
fn small_and_unscalable_files_come_back_as_they_are() {
    let (t, mut v) = vault("original");
    let small = jpeg(100, 80);
    std::fs::write(t.0.join("assets/small.jpg"), &small).unwrap();
    v.sync(false).unwrap();

    let s = v
        .file_ref("assets/small.jpg")
        .unwrap()
        .scaled(128, None)
        .unwrap();
    assert_eq!(s.bytes, small);
    assert_eq!(s.size, None);
    assert_eq!(s.original_because, Some("fits"));
    assert_eq!((s.width, s.height), (Some(100), Some(80)));

    let svg = v
        .file_ref("assets/diagram.svg")
        .unwrap()
        .scaled(128, None)
        .unwrap();
    assert_eq!(svg.original_because, Some("not scalable"));
    assert_eq!(svg.mime, "image/svg+xml");
    let note = v.file_ref("Home.md").unwrap().scaled(128, None);
    assert!(
        matches!(&note, Err(Error::NotAnImage { mime, .. }) if mime.starts_with("text/markdown")),
        "{note:?}"
    );
    assert!(cache(&t.0).is_empty());
}

#[test]
fn transparency_is_kept_as_png() {
    let (t, mut v) = vault("alpha");
    let img = RgbaImage::from_fn(600, 300, |x, _| {
        if x < 300 {
            Rgba([0, 255, 0, 255])
        } else {
            Rgba([0, 0, 0, 0])
        }
    });
    let png = encode(&DynamicImage::ImageRgba8(img), ImageFormat::Png);
    std::fs::write(t.0.join("assets/logo.png"), png).unwrap();
    v.sync(false).unwrap();

    let s = v
        .file_ref("assets/logo.png")
        .unwrap()
        .scaled(256, None)
        .unwrap();
    assert_eq!(s.mime, "image/png");
    let out = image::load_from_memory(&s.bytes).unwrap().to_rgba8();
    assert_eq!(out.dimensions(), (256, 128));
    assert_eq!(out.get_pixel(10, 64)[3], 255);
    assert_eq!(out.get_pixel(250, 64)[3], 0);
}

#[test]
fn exif_orientation_is_applied() {
    let (t, mut v) = vault("exif");
    // Stored 400 × 200; orientation 6 says "rotate 90° clockwise to show".
    std::fs::write(
        t.0.join("assets/phone.jpg"),
        with_orientation(&jpeg(400, 200), 6),
    )
    .unwrap();
    v.sync(false).unwrap();

    let s = v
        .file_ref("assets/phone.jpg")
        .unwrap()
        .scaled(128, None)
        .unwrap();
    assert_eq!(dims(&s.bytes), (64, 128));
    // Red was on the left; rotated clockwise, it is on top.
    let img = image::load_from_memory(&s.bytes).unwrap().to_rgb8();
    let top = img.get_pixel(32, 10);
    assert!(top[0] > 200 && top[2] < 60, "{top:?}");
}

#[test]
fn broken_and_oversized_images_are_refused() {
    let (t, mut v) = vault("broken");
    // A PNG header promising 4000 × 4000, then garbage.
    let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    header.extend(4000u32.to_be_bytes());
    header.extend(4000u32.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    let crc = crc32(&header[12..]);
    header.extend(crc.to_be_bytes());
    let mut truncated = header;
    truncated.extend(b"\0\0\0\x10IDATgarbage-garbage");
    std::fs::write(t.0.join("assets/broken.png"), &truncated).unwrap();

    // A decompression bomb: 100 000 × 100 000 pixels.
    let mut bomb = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bomb.extend(100_000u32.to_be_bytes());
    bomb.extend(100_000u32.to_be_bytes());
    bomb.extend([8, 2, 0, 0, 0]);
    let crc = crc32(&bomb[12..]);
    bomb.extend(crc.to_be_bytes());
    std::fs::write(t.0.join("assets/bomb.png"), &bomb).unwrap();
    v.sync(false).unwrap();

    for p in ["assets/broken.png", "assets/bomb.png"] {
        let e = v.file_ref(p).unwrap().scaled(256, None).unwrap_err();
        assert!(
            matches!(&e, Error::Refused(m) if m.contains("cannot scale")),
            "{p}: {e}"
        );
        // The bytes are still served as they are.
        assert!(v.file_ref(p).unwrap().read(None).is_ok());
    }
    assert!(cache(&t.0).is_empty());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn a_changed_image_gets_new_entries_and_old_ones_are_pruned() {
    let (t, mut v) = vault("prune");
    let path = t.0.join("assets/photo.jpg");
    std::fs::write(&path, jpeg(1000, 1000)).unwrap();
    v.sync(false).unwrap();
    let r = v.file_ref("assets/photo.jpg").unwrap();
    let old = r.scaled(256, None).unwrap();
    assert_eq!(cache(&t.0).len(), 1);

    // Another program changes the image: the next request sees the new one.
    std::fs::write(&path, jpeg(1000, 500)).unwrap();
    let new = r.scaled(256, None).unwrap();
    assert_ne!(new.revision, old.revision);
    assert_eq!(dims(&new.bytes), (256, 128));
    assert_eq!(cache(&t.0).len(), 2);

    // Pruning drops the entry whose revision is gone (once the index knows).
    v.sync(true).unwrap();
    let hex = new.revision.strip_prefix("blake3:").unwrap();
    assert_eq!(cache(&t.0), [format!("{}/{hex}-256.jpg", &hex[..2])]);

    // A deleted image loses its entries too; the whole cache is disposable.
    std::fs::remove_file(&path).unwrap();
    v.sync(false).unwrap();
    assert_eq!(v.prune_images().unwrap(), 1);
    assert!(cache(&t.0).is_empty());
}
