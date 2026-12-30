//! From the bytes of a file to a picture on screen. Only turning [`Pixels`] into a texture belongs on the
//! main thread; everything else takes its time and runs through [`crate::work::run`].

use drive_desktop::photos::{halve, POINT};
use gtk::{
    gdk,
    gdk_pixbuf::{InterpType, Pixbuf, PixbufLoader},
    glib,
    prelude::*,
};

/// The longest side of the small pictures that all devices share.
pub const PREVIEW: i32 = 480;
/// More than any screen shows, and little enough for the memory.
pub const WHOLE: i32 = 4096;
/// The drive takes a little more, sealed.
const LARGEST_PREVIEW: usize = 60_000;

/// A picture that can go from one thread to another.
pub struct Pixels {
    width: i32,
    height: i32,
    stride: usize,
    format: gdk::MemoryFormat,
    bytes: glib::Bytes,
}

impl Pixels {
    pub fn of(picture: &Pixbuf) -> Self {
        Self {
            width: picture.width(),
            height: picture.height(),
            stride: usize::try_from(picture.rowstride()).unwrap_or(0),
            format: if picture.has_alpha() { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 },
            bytes: picture.read_pixel_bytes(),
        }
    }

    pub fn texture(&self) -> gdk::Texture {
        gdk::MemoryTexture::new(self.width, self.height, self.format, &self.bytes, self.stride).upcast()
    }

    fn half_of(picture: &gdk::Texture) -> Self {
        let length = |side: i32| usize::try_from(side).unwrap_or(0);
        let (width, height) = (length(picture.width()), length(picture.height()));
        let mut all = vec![0; width * POINT * height];
        picture.download(&mut all, width * POINT);
        let (half, width, height) = halve(&all, width, height);
        let side = |length: usize| i32::try_from(length).unwrap_or(1);
        Self {
            width: side(width),
            height: side(height),
            stride: width * POINT,
            // What `download` gives on all computers that Ubuntu runs on.
            format: gdk::MemoryFormat::B8g8r8a8Premultiplied,
            bytes: glib::Bytes::from_owned(half),
        }
    }
}

/// Something for the camera of a phone. `about` says what it is to those who cannot see it.
pub fn to_scan(text: &str, about: &str) -> Option<gtk::Image> {
    let code = code_for(text)?;
    // Not a `GtkPicture`, which asks for as much height as the page is wide.
    let image = gtk::Image::builder()
        .paintable(&code)
        .pixel_size(code.width())
        .halign(gtk::Align::Center)
        .css_classes(["to-scan"])
        .build();
    image.update_property(&[gtk::accessible::Property::Label(about)]);
    Some(image)
}

/// Black on white in any style.
fn code_for(text: &str) -> Option<gdk::Texture> {
    /// Squares of white around all others.
    const EDGE: usize = 4;
    /// About how wide it gets, in points.
    const WIDTH: usize = 240;
    let code = drive_desktop::qr_code_for(text.to_string()).ok()?;
    let width = usize::try_from(code.side).ok()?;
    // Points for each square. Fewer than this, and older phones have a hard time.
    let large = (WIDTH / (width + 2 * EDGE)).max(3);
    let side = (width + 2 * EDGE) * large;
    let dark = |x: usize, y: usize| {
        let at = |place: usize| (place / large).checked_sub(EDGE).filter(|at| *at < width);
        at(x).zip(at(y)).is_some_and(|(x, y)| code.modules[y * width + x] == 1)
    };
    let points = (0..side * side).flat_map(|at| [if dark(at % side, at / side) { 0 } else { 255 }; 3]);
    let bytes = glib::Bytes::from_owned(points.collect::<Vec<u8>>());
    let length = i32::try_from(side).ok()?;
    Some(gdk::MemoryTexture::new(length, length, gdk::MemoryFormat::R8g8b8, &bytes, side * 3).upcast())
}

/// A small picture that is ready to be shown.
pub enum Small {
    Texture(gdk::Texture),
    Pixels(Pixels),
}

impl Small {
    pub fn texture(&self) -> gdk::Texture {
        match self {
            Self::Texture(texture) => texture.clone(),
            Self::Pixels(pixels) => pixels.texture(),
        }
    }
}

/// A picture that a device of this drive made. They are small and nearly always JPEG, which GTK reads by
/// itself. Starting a program for each, as newer systems do for unknown pictures, would take much longer.
pub fn open_small(bytes: &[u8], half: bool) -> Option<Small> {
    let shared = glib::Bytes::from(bytes);
    // SAFETY: GTK promises that this may be called from any thread. Only the Rust side asks for the main
    // one. It takes nothing over and gives back a new object, or nothing and an error, which is freed.
    let texture: Option<gdk::Texture> = unsafe {
        use glib::translate::{from_glib_full, ToGlibPtr};
        let mut error = std::ptr::null_mut();
        let texture = gdk::ffi::gdk_texture_new_from_bytes(shared.to_glib_none().0, &raw mut error);
        if error.is_null() {
            from_glib_full(texture)
        } else {
            glib::ffi::g_error_free(error);
            None
        }
    };
    match texture {
        Some(texture) if half => Some(Small::Pixels(Pixels::half_of(&texture))),
        Some(texture) => Some(Small::Texture(texture)),
        None => {
            let side = if half { PREVIEW / 2 } else { PREVIEW };
            decode(bytes, side).map(|picture| Small::Pixels(Pixels::of(&picture)))
        }
    }
}

/// The right way up, and no larger than `longest` on either side, whatever the picture says of itself.
/// Nothing if this computer does not know this kind of picture, or it is damaged.
pub fn decode(bytes: &[u8], longest: i32) -> Option<Pixbuf> {
    let loader = PixbufLoader::new();
    loader.connect_size_prepared(move |loader, width, height| {
        let side = width.max(height);
        if side > longest {
            let less = |length: i32| {
                let length = i64::from(length) * i64::from(longest) / i64::from(side);
                i32::try_from(length).unwrap_or(longest).max(1)
            };
            loader.set_size(less(width), less(height));
        }
    });
    let read = loader.write(bytes);
    // Also after an error, as it complains otherwise.
    let closed = loader.close();
    read.and(closed).ok()?;
    let picture = loader.pixbuf()?;
    picture.apply_embedded_orientation().or(Some(picture))
}

/// For the other devices.
pub fn preview_of(picture: &Pixbuf) -> Option<Vec<u8>> {
    // A JPEG has no see-through parts. They would become black.
    let solid = if picture.has_alpha() {
        let (width, height) = (picture.width(), picture.height());
        picture.composite_color_simple(width, height, InterpType::Nearest, 255, 16, 0xff_ffff, 0xff_ffff)?
    } else {
        picture.clone()
    };
    ["80", "65", "45", "25"]
        .into_iter()
        .filter_map(|quality| solid.save_to_bufferv("jpeg", &[("quality", quality)]).ok())
        .find(|bytes| bytes.len() <= LARGEST_PREVIEW)
}
