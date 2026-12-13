//! The picture a desktop notification carries.
//!
//! Single Responsibility: turn what a notification says about its picture
//! into a small PNG.
//!
//! Where it comes from, best first, as the freedesktop notification spec
//! orders it: the `image-data` hint, the `image-path` hint, the `app_icon`
//! argument, `icon_data`. kdeconnect-kde sends the first two and `icon_data`
//! (plugins/sendnotifications/pw_libnotificationmanager/notification.cpp:
//! 420-452), GSConnect sends `app_icon`
//! (src/service/components/notification.js:374). As there, only local files
//! are read, the picture is at most 256 pixels wide and high, and a themed
//! icon that only exists as SVG is not sent: the phone could not show it.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, ImageReader, RgbImage, RgbaImage};
use zbus::wire::{Structure, Variant};

/// notification.cpp:269-272.
const MAX_SIDE: u32 = 256;
/// What a file may have before it is scaled down. A photo or a screenshot of
/// a wide desktop fits; a file made to fill the memory does not.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FILE_SIDE: u32 = 12_000;
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;

/// A picture as a notification names it.
#[derive(Debug, PartialEq)]
pub(crate) enum Icon {
    /// The bytes of a picture file.
    File(Vec<u8>),
    /// Decoded already, from `image-data`.
    Pixels(Pixels),
    /// A file, a `file://` URL or the name of a themed icon.
    Named(String),
}

/// The `(iiibiiay)` of `image-data`.
#[derive(Debug, PartialEq)]
pub(crate) struct Pixels {
    width: i32,
    height: i32,
    row_stride: i32,
    alpha: bool,
    bits: i32,
    channels: i32,
    data: Vec<u8>,
}

impl Pixels {
    fn read(value: &Variant<'_>) -> Option<Self> {
        let value = match value {
            Variant::Variant(inner) => inner,
            other => other,
        };
        let Variant::Structure(structure) = value else {
            return None;
        };
        Self::from_structure(structure)
    }

    fn from_structure(structure: &Structure<'_>) -> Option<Self> {
        let [Variant::I32(width), Variant::I32(height), Variant::I32(row_stride), Variant::Bool(alpha), Variant::I32(bits), Variant::I32(channels), Variant::Array(data)] =
            structure.fields()
        else {
            return None;
        };
        let mut pixels = Self {
            width: *width,
            height: *height,
            row_stride: *row_stride,
            alpha: *alpha,
            bits: *bits,
            channels: *channels,
            data: Vec::new(),
        };
        // Nothing is copied for numbers that make no picture, and nothing
        // beyond it. `iter()` would unpack the whole of it into a value per
        // byte.
        pixels.data = (0..pixels.layout()?.bytes())
            .map(|i| data.get::<u8>(i).ok().flatten())
            .collect::<Option<_>>()?;
        Some(pixels)
    }

    /// The measures, if they fit together (notification.cpp:140-211).
    fn layout(&self) -> Option<Layout> {
        let side = |n: i32| u32::try_from(n).ok().filter(|n| (1..2048).contains(n));
        let (width, height) = (side(self.width)?, side(self.height)?);
        let channels = usize::try_from(self.channels).ok()?;
        if self.bits != 8 || !(3..=4).contains(&channels) {
            return None;
        }
        let row = width as usize * channels;
        let stride = usize::try_from(self.row_stride)
            .ok()
            // Padding to a power of two, at the most.
            .filter(|stride| (row..=row.next_power_of_two().max(64)).contains(stride))?;
        Some(Layout {
            width,
            height,
            row,
            stride,
        })
    }

    fn image(self) -> Option<DynamicImage> {
        let layout = self.layout()?;
        let Layout { width, height, .. } = layout;
        let mut tight = Vec::with_capacity(layout.row * height as usize);
        for y in 0..height as usize {
            let start = y * layout.stride;
            tight.extend_from_slice(self.data.get(start..start + layout.row)?);
        }
        if self.channels == 4 {
            if !self.alpha {
                // The fourth byte says nothing.
                let (pixels, _) = tight.as_chunks_mut::<4>();
                pixels.iter_mut().for_each(|pixel| pixel[3] = u8::MAX);
            }
            RgbaImage::from_raw(width, height, tight).map(Into::into)
        } else {
            RgbImage::from_raw(width, height, tight).map(Into::into)
        }
    }
}

struct Layout {
    width: u32,
    height: u32,
    /// Bytes in a row, without and with its padding.
    row: usize,
    stride: usize,
}

impl Layout {
    /// How many bytes that is. The last row may come without its padding.
    fn bytes(&self) -> usize {
        (self.height as usize - 1) * self.stride + self.row
    }
}

/// What the notification offers, best first.
pub(crate) fn candidates(app_icon: &str, hints: &HashMap<String, Variant<'_>>) -> Vec<Icon> {
    let pixels = |names: &[&str]| {
        let found = names.iter().find_map(|name| hints.get(*name))?;
        Pixels::read(found).map(Icon::Pixels)
    };
    let path = ["image-path", "image_path"]
        .iter()
        .find_map(|name| match hints.get(*name) {
            Some(Variant::Str(path)) => Some(path.as_str()),
            _ => None,
        });
    let named = |name: &str| (!name.is_empty()).then(|| Icon::Named(name.to_string()));
    [
        pixels(&["image-data", "image_data"]),
        path.and_then(named),
        named(app_icon),
        pixels(&["icon_data"]),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What GLib makes of an icon, best first (gio/gicon.c, `g_icon_serialize`):
/// its name or path, or `(kind, value)`.
pub(crate) fn of_gtk(icon: &Variant<'_>) -> Vec<Icon> {
    match icon {
        Variant::Variant(inner) => of_gtk(inner),
        Variant::Str(name) => vec![Icon::Named(name.to_string())],
        Variant::Structure(pair) => match pair.fields() {
            [Variant::Str(kind), value] => of_gtk_kind(kind, value),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn of_gtk_kind(kind: &str, value: &Variant<'_>) -> Vec<Icon> {
    match (kind, value) {
        (_, Variant::Variant(inner)) => of_gtk_kind(kind, inner),
        ("file", Variant::Str(url)) => vec![Icon::Named(url.to_string())],
        ("themed", Variant::Array(names)) => {
            let names = names.iter().filter_map(|name| match name {
                Variant::Str(name) => Some(Icon::Named(name.to_string())),
                _ => None,
            });
            names.collect()
        }
        ("bytes", Variant::Array(bytes)) => {
            let bytes = (0..bytes.len().min(MAX_FILE_BYTES as usize))
                .map_while(|i| bytes.get::<u8>(i).ok().flatten());
            vec![Icon::File(bytes.collect())]
        }
        _ => Vec::new(),
    }
}

/// The first of `icons` there is a picture for, as a PNG. Reads files and
/// decodes: not for an async task.
pub(crate) fn png(icons: Vec<Icon>, data_dirs: &[PathBuf]) -> Option<Vec<u8>> {
    let picture = icons.into_iter().find_map(|icon| match icon {
        Icon::Pixels(pixels) => pixels.image(),
        Icon::File(bytes) => decode(ImageReader::new(Cursor::new(bytes))),
        Icon::Named(name) => open(&file_for(&name, data_dirs)?),
    })?;
    let small = if picture.width() > MAX_SIDE || picture.height() > MAX_SIDE {
        picture.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        picture
    };
    let mut png = Cursor::new(Vec::new());
    // 8 bits a channel: all a phone needs, whatever the file had.
    DynamicImage::from(small.into_rgba8())
        .write_to(&mut png, ImageFormat::Png)
        .ok()?;
    Some(png.into_inner())
}

/// A picture for a popup, as the server takes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Picture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Picture {
    /// The picture in these bytes of a file, made small. Decodes: not for
    /// an async task.
    pub(crate) fn read(bytes: &[u8]) -> Option<Self> {
        let picture = decode(ImageReader::new(Cursor::new(bytes)))?;
        let small = picture.thumbnail(MAX_SIDE, MAX_SIDE).into_rgba8();
        Some(Self {
            width: small.width(),
            height: small.height(),
            rgba: small.into_raw(),
        })
    }

    /// The `image-data` hint: the notification specification, "Icons and
    /// Images".
    pub(crate) fn hint(&self) -> Variant<'static> {
        let side = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
        let row = side(self.width * 4);
        let (width, height) = (side(self.width), side(self.height));
        Variant::from((width, height, row, true, 8i32, 4i32, self.rgba.clone()))
    }
}

fn open(file: &Path) -> Option<DynamicImage> {
    // Asked first: opening a pipe would wait for someone to write to it.
    let metadata = std::fs::metadata(file).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    decode(ImageReader::open(file).ok()?)
}

fn decode<R: std::io::BufRead + std::io::Seek>(reader: ImageReader<R>) -> Option<DynamicImage> {
    let mut reader = reader.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_FILE_SIDE);
    limits.max_image_height = Some(MAX_FILE_SIDE);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    reader.decode().ok()
}

/// The file `name` stands for: a path, a `file://` URL, or the largest PNG
/// of a themed icon. Any other URL is refused (notification.cpp:225-243).
fn file_for(name: &str, data_dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.starts_with('/') {
        return Some(PathBuf::from(name));
    }
    if name.contains('/') {
        let path = name.strip_prefix("file://")?;
        let path = path.strip_prefix("localhost").unwrap_or(path);
        return path
            .starts_with('/')
            .then(|| percent_decoded(path))
            .flatten();
    }
    themed(name, data_dirs)
}

fn percent_decoded(path: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digits = [bytes.next()?, bytes.next()?];
            decoded.push(u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    Some(std::ffi::OsString::from_vec(decoded).into())
}

/// The largest PNG called `name` in the `hicolor` theme, where applications
/// put their own icons, or in `pixmaps`.
fn themed(name: &str, data_dirs: &[PathBuf]) -> Option<PathBuf> {
    let file = format!("{name}.png");
    data_dirs.iter().find_map(|data| {
        let sizes = std::fs::read_dir(data.join("icons/hicolor")).ok();
        let largest = sizes
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|size| {
                let dir = size.file_name();
                let pixels: u32 = dir.to_str()?.split_once('x')?.0.parse().ok()?;
                let icon = size.path().join("apps").join(&file);
                icon.is_file().then_some((pixels, icon))
            })
            .max()
            .map(|(_, icon)| icon);
        largest.or_else(|| Some(data.join("pixmaps").join(&file)).filter(|icon| icon.is_file()))
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Two pixels wide, two high, with `pad` bytes after each row.
    fn pixels(channels: i32, pad: usize) -> Pixels {
        let row = |first: u8| {
            let mut row: Vec<u8> = (first..).take(2 * channels as usize).collect();
            row.resize(row.len() + pad, 0);
            row
        };
        Pixels {
            width: 2,
            height: 2,
            row_stride: 2 * channels + pad as i32,
            alpha: channels == 4,
            bits: 8,
            channels,
            data: [row(10), row(50)].concat(),
        }
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        RgbaImage::new(width, height).save(path).unwrap();
    }

    fn size_of(png: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory_with_format(png, ImageFormat::Png).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn pixels_become_the_same_picture() {
        for pad in [0, 3] {
            let rgb = pixels(3, pad).image().unwrap().into_rgb8();
            assert_eq!(
                rgb.into_raw(),
                [10, 11, 12, 13, 14, 15, 50, 51, 52, 53, 54, 55]
            );
        }
        let png = png(vec![Icon::Pixels(pixels(4, 0))], &[]).unwrap();
        let image = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(image.into_raw(), pixels(4, 0).data);
        let mut opaque = pixels(4, 0);
        opaque.alpha = false;
        let image = opaque.image().unwrap().into_rgba8();
        let alphas: Vec<u8> = image.pixels().map(|pixel| pixel[3]).collect();
        assert_eq!(alphas, [255; 4]);
    }

    #[test]
    fn numbers_that_do_not_fit_are_no_picture() {
        let broken: [fn(&mut Pixels); 9] = [
            |p| p.width = 0,
            |p| p.width = -2,
            |p| p.height = 2048,
            |p| p.row_stride = 5,
            |p| p.row_stride = -6,
            |p| p.row_stride = 65,
            |p| p.bits = 16,
            |p| p.channels = 2,
            |p| p.data.truncate(11),
        ];
        for (i, broken) in broken.iter().enumerate() {
            let mut p = pixels(3, 0);
            broken(&mut p);
            assert!(p.image().is_none(), "{i}");
        }
        // Complete, but larger than anything shown as an icon.
        let tall = |height: i32| Pixels {
            width: 1,
            height,
            row_stride: 3,
            alpha: false,
            bits: 8,
            channels: 3,
            data: vec![0; 3 * height as usize],
        };
        assert!(tall(2047).image().is_some());
        assert!(tall(2048).image().is_none());
        // The last row without its padding is complete.
        let mut p = pixels(3, 3);
        p.data.truncate(9 + 6);
        assert!(p.image().is_some());
    }

    #[test]
    fn the_best_picture_comes_first() {
        let raw = || {
            let p = pixels(4, 0);
            Variant::from((
                p.width,
                p.height,
                p.row_stride,
                p.alpha,
                p.bits,
                p.channels,
                p.data,
            ))
        };
        let hints = HashMap::from([
            ("icon_data".to_string(), raw()),
            ("image-data".to_string(), raw()),
            ("image-path".to_string(), Variant::from("/a.png")),
        ]);
        assert_eq!(
            candidates("signal", &hints),
            [
                Icon::Pixels(pixels(4, 0)),
                Icon::Named("/a.png".into()),
                Icon::Named("signal".into()),
                Icon::Pixels(pixels(4, 0)),
            ]
        );
        assert!(candidates("", &HashMap::new()).is_empty());
        let junk = HashMap::from([("image-data".to_string(), Variant::from(1u32))]);
        assert!(candidates("", &junk).is_empty());
    }

    /// As `g_icon_serialize` writes them, and as they come in a `{sv}`.
    #[test]
    fn gtk_icons_are_read() {
        let named = |names: &[&str]| -> Vec<Icon> {
            let names = names.iter().map(|name| Icon::Named(name.to_string()));
            names.collect()
        };
        let kind = |kind: &str, value: Variant<'static>| {
            Variant::from((kind.to_string(), Variant::Variant(Box::new(value))))
        };
        assert_eq!(of_gtk(&"mail-unread".into()), named(&["mail-unread"]));
        let themed = vec!["a-b".to_string(), "a".to_string()];
        let themed = kind("themed", themed.into());
        assert_eq!(of_gtk(&themed), named(&["a-b", "a"]));
        let inside = Variant::Variant(Box::new(themed));
        assert_eq!(of_gtk(&inside), named(&["a-b", "a"]));
        let file = kind("file", "file:///a.png".into());
        assert_eq!(of_gtk(&file), named(&["file:///a.png"]));
        for junk in [1u32.into(), kind("emblem", "a".into())] {
            assert!(of_gtk(&junk).is_empty());
        }

        let mut file = Cursor::new(Vec::new());
        let picture = DynamicImage::new_rgb8(3, 2);
        picture
            .write_to(&mut file, image::ImageFormat::Png)
            .unwrap();
        let bytes = of_gtk(&kind("bytes", file.into_inner().into()));
        assert!(matches!(&bytes[..], [Icon::File(_)]));
        assert!(png(bytes, &[]).is_some());
    }

    #[test]
    fn a_large_picture_is_made_small_and_keeps_its_shape() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a b.png");
        write_png(&file, 1024, 512);
        let path = file.to_str().unwrap().to_string();
        let url = format!("file://{}", path.replace(' ', "%20"));
        for name in [path, url] {
            assert_eq!(
                size_of(&png(vec![Icon::Named(name)], &[]).unwrap()),
                (256, 128)
            );
        }
    }

    #[test]
    fn what_cannot_be_read_gives_way_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("text.png");
        std::fs::write(&text, "not a picture").unwrap();
        let file = dir.path().join("icons/hicolor/48x48/apps/app.png");
        write_png(&file, 48, 48);
        let named = |name: &str| Icon::Named(name.to_string());
        let icons = vec![
            named(text.to_str().unwrap()),
            named(dir.path().to_str().unwrap()),
            named("https://example.com/a.png"),
            named("file://%zz"),
            named("unknown-icon"),
            named("app"),
        ];
        let dirs = [dir.path().to_path_buf()];
        assert_eq!(size_of(&png(icons, &dirs).unwrap()), (48, 48));
        assert!(png(vec![named("unknown-icon")], &dirs).is_none());
    }

    #[test]
    fn the_largest_themed_icon_is_taken_from_the_first_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (home, usr) = (dir.path().join("home"), dir.path().join("usr"));
        for size in [16, 128, 64] {
            write_png(
                &home.join(format!("icons/hicolor/{size}x{size}/apps/app.png")),
                size,
                size,
            );
        }
        write_png(&usr.join("icons/hicolor/256x256/apps/app.png"), 256, 256);
        write_png(&usr.join("pixmaps/old.png"), 32, 32);
        let dirs = [home.clone(), usr.clone()];
        let found = home.join("icons/hicolor/128x128/apps/app.png");
        assert_eq!(themed("app", &dirs), Some(found));
        assert_eq!(themed("old", &dirs), Some(usr.join("pixmaps/old.png")));
    }
}
