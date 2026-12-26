//! In-app previews and explicit hand-over of decrypted files to Android apps.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
};

use drive_ffi::{DriveClient, NodeSummary};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{session, App, PreviewState};

const MAX_SIDE: u32 = 2048;
const MAX_SOURCE_SIDE: u32 = 30_000;
const MAX_TEXT_BYTES: usize = 100 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Jpeg,
    Png,
    Text,
    Pdf,
    Other,
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn kind_of(name: &str) -> Kind {
    match extension(name).as_str() {
        "jpg" | "jpeg" => Kind::Jpeg,
        "png" => Kind::Png,
        "txt" | "md" | "log" | "csv" | "json" | "xml" | "yaml" | "yml" | "toml" | "ini" | "rs" => Kind::Text,
        "pdf" => Kind::Pdf,
        _ => Kind::Other,
    }
}

pub(crate) fn can_show(name: &str) -> bool {
    kind_of(name) != Kind::Other
}

fn mime_of(node: &NodeSummary) -> String {
    if !node.mime_type.is_empty() && node.mime_type != "application/octet-stream" {
        return node.mime_type.clone();
    }
    match kind_of(&node.name) {
        Kind::Jpeg => "image/jpeg",
        Kind::Png => "image/png",
        Kind::Text => "text/plain",
        Kind::Pdf => "application/pdf",
        Kind::Other => "application/octet-stream",
    }
    .to_string()
}

fn file_name_for(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() || c == '/' || c == '\\' { '_' } else { c })
        .collect();
    let mut start = clean.len().saturating_sub(180);
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    match &clean[start..] {
        "" | "." | ".." => "file".to_string(),
        kept => kept.to_string(),
    }
}

fn preview_root() -> PathBuf {
    session::cache_dir().join("preview")
}

pub(crate) fn purge() {
    let _ = fs::remove_dir_all(preview_root());
}

struct Request {
    serial: u64,
    drive: Arc<DriveClient>,
    node: NodeSummary,
    auto_open: bool,
}

#[derive(Default)]
struct State {
    items: Vec<NodeSummary>,
    index: usize,
    serial: u64,
    file: Option<(PathBuf, String)>,
    handed_out: HashSet<PathBuf>,
    showing: bool,
    drive: Option<Arc<DriveClient>>,
}

#[derive(Clone)]
pub(crate) struct Preview {
    app: slint::Weak<App>,
    state: Arc<Mutex<State>>,
    requests: mpsc::Sender<Request>,
}

pub(crate) fn init(app: &App) -> Preview {
    purge();
    let state = Arc::new(Mutex::new(State::default()));
    let (requests, queue) = mpsc::channel();
    let preview = Preview {
        app: app.as_weak(),
        state: state.clone(),
        requests,
    };

    let weak = app.as_weak();
    std::thread::spawn(move || worker(queue, weak, state));

    let ui = app.global::<PreviewState>();
    let this = preview.clone();
    ui.on_previous(move || this.step(-1));
    let this = preview.clone();
    ui.on_next(move || this.step(1));
    let this = preview.clone();
    ui.on_close(move || this.close());
    let this = preview.clone();
    ui.on_open_external(move || this.hand_over("open"));
    let this = preview.clone();
    ui.on_share(move || this.hand_over("share"));
    preview
}

impl Preview {
    pub(crate) fn sign_out(&self) {
        self.close();
        purge();
    }

    pub(crate) fn open(&self, drive: Arc<DriveClient>, siblings: &[NodeSummary], id: &str) {
        let Some(chosen) = siblings.iter().find(|n| n.node_id == id && !n.is_dir) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        state.items = siblings
            .iter()
            .filter(|n| {
                n.node_id == chosen.node_id
                    || (!n.is_dir
                        && n.parent_id.as_deref() == chosen.parent_id.as_deref()
                        && kind_of(&n.name) != Kind::Other)
            })
            .cloned()
            .collect();
        state.index = state.items.iter().position(|n| n.node_id == id).unwrap_or(0);
        state.drive = Some(drive.clone());
        drop(state);
        self.load(drive, true);
    }

    pub(crate) fn is_showing(&self) -> bool {
        self.state.lock().unwrap().showing
    }

    fn step(&self, by: isize) {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.index.checked_add_signed(by).filter(|i| *i < state.items.len()) else {
            return;
        };
        state.index = index;
        let item = state.items[index].clone();
        let drive = state.drive.clone();
        drop(state);
        if let Some(app) = self.app.upgrade() {
            let ui = app.global::<PreviewState>();
            ui.set_showing(true);
            ui.set_title(item.name.clone().into());
        }
        if let Some(drive) = drive {
            self.load(drive, true);
        }
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.serial += 1;
        state.showing = false;
        state.file = None;
        state.items.clear();
        remove_all_except(&preview_root(), &state.handed_out);
        drop(state);
        if let Some(app) = self.app.upgrade() {
            let ui = app.global::<PreviewState>();
            ui.set_showing(false);
            ui.set_picture(Image::default());
            ui.set_body("".into());
            ui.set_message("".into());
        }
    }

    fn load(&self, drive: Arc<DriveClient>, auto_open: bool) {
        let mut state = self.state.lock().unwrap();
        let Some(node) = state.items.get(state.index).cloned() else { return };
        if node.size_bytes > 50 * 1024 * 1024 {
            state.serial += 1;
            state.showing = true;
            drop(state);
            self.begin_ui(&node, 0);
            if let Some(app) = self.app.upgrade() {
                app.global::<PreviewState>().set_message("This file is too large to preview".into());
            }
            return;
        }
        state.serial += 1;
        state.showing = true;
        state.file = None;
        remove_all_except(&preview_root(), &state.handed_out);
        let serial = state.serial;
        drop(state);

        self.begin_ui(&node, serial);
        let request = Request { serial, drive, node, auto_open };
        if self.requests.send(request).is_err()
            && let Some(app) = self.app.upgrade() {
                app.global::<PreviewState>().set_message("Preview is unavailable; restart the app".into());
            }
    }

    fn begin_ui(&self, node: &NodeSummary, serial: u64) {
        let Some(app) = self.app.upgrade() else { return };
        let state = self.state.lock().unwrap();
        let ui = app.global::<PreviewState>();
        ui.set_showing(true);
        ui.set_title(node.name.clone().into());
        ui.set_has_previous(state.index > 0);
        ui.set_has_next(state.index + 1 < state.items.len());
        ui.set_has_file(false);
        ui.set_kind("".into());
        ui.set_picture(Image::default());
        ui.set_body("".into());
        ui.set_zoom(1.0);
        ui.set_serial(serial as i32);
        if node.size_bytes > 50 * 1024 * 1024 {
            ui.set_message("This file is too large to preview".into());
        } else {
            ui.set_message("Loading...".into());
        }
    }

    fn hand_over(&self, method: &'static str) {
        let (path, mime) = {
            let mut state = self.state.lock().unwrap();
            let Some((path, mime)) = state.file.clone() else { return };
            if let Some(dir) = path.parent() {
                state.handed_out.insert(dir.to_path_buf());
            }
            (path, mime)
        };
        let weak = self.app.clone();
        std::thread::spawn(move || {
            if let Err(e) = call_bridge(method, &path, &mime) {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    app.global::<PreviewState>().set_message(e.into());
                });
            }
        });
    }
}

fn remove_all_except(root: &Path, keep: &HashSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        if !keep.contains(&entry.path()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

enum Content {
    Picture(SharedPixelBuffer<Rgba8Pixel>),
    Text(String),
    External,
}

fn worker(queue: mpsc::Receiver<Request>, weak: slint::Weak<App>, state: Arc<Mutex<State>>) {
    while let Ok(mut request) = queue.recv() {
        while let Ok(newer) = queue.try_recv() {
            request = newer;
        }
        if state.lock().unwrap().serial != request.serial {
            continue;
        }
        let dir = preview_root().join(request.serial.to_string());
        let path = dir.join(file_name_for(&request.node.name));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(&request, &path)))
            .unwrap_or_else(|_| Err("the file appears to be damaged".to_string()));
        if state.lock().unwrap().serial != request.serial {
            let _ = fs::remove_dir_all(&dir);
            continue;
        }
        let mime = mime_of(&request.node);
        let serial = request.serial;
        let kind = kind_of(&request.node.name);
        let auto_open = request.auto_open;
        let state = state.clone();
        let _ = weak.upgrade_in_event_loop(move |app| {
            let mut state = state.lock().unwrap();
            if state.serial != serial { return; }
            let ui = app.global::<PreviewState>();
            if path.is_file() {
                state.file = Some((path, mime));
                ui.set_has_file(true);
            }
            drop(state);
            ui.set_message("".into());
            match result {
                Ok(Content::Picture(pixels)) => {
                    ui.set_picture(Image::from_rgba8(pixels));
                    ui.set_kind("image".into());
                }
                Ok(Content::Text(text)) => {
                    ui.set_body(text.into());
                    ui.set_kind("text".into());
                }
                Ok(Content::External) => {
                    ui.set_kind("external".into());
                    if kind == Kind::Pdf && auto_open {
                        ui.invoke_open_external();
                    }
                }
                Err(e) => ui.set_message(format!("Could not preview: {e}").into()),
            }
        });
    }
}

fn fetch(request: &Request, path: &Path) -> Result<Content, String> {
    let preview = request.drive.preview_file(request.node.node_id.clone())
        .map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = File::create(path).map_err(|e| e.to_string())?;
    file.write_all(&preview.data).map_err(|e| e.to_string())?;

    match kind_of(&request.node.name) {
        Kind::Jpeg => decode_jpeg(path).map(Content::Picture),
        Kind::Png => decode_png(path).map(Content::Picture),
        Kind::Text => read_text(path).map(Content::Text),
        Kind::Pdf | Kind::Other => Ok(Content::External),
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_TEXT_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    let cut = bytes.len() > MAX_TEXT_BYTES;
    bytes.truncate(MAX_TEXT_BYTES);
    let text = String::from_utf8_lossy(&bytes);
    let mut text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    if cut {
        text.push_str("\n\n[Preview shortened. Open in another app to see the rest.]");
    }
    Ok(text)
}

struct Downscaler {
    factor: u32,
    width: u32,
    height: u32,
    source_width: u32,
    rows: u32,
    sums: Vec<[u32; 4]>,
    counts: Vec<u32>,
    out: Vec<u8>,
}

impl Downscaler {
    fn new(source_width: u32, source_height: u32) -> Self {
        let factor = source_width.max(source_height).div_ceil(MAX_SIDE).max(1);
        let width = source_width.div_ceil(factor);
        let height = source_height.div_ceil(factor);
        Self {
            factor, width, height, source_width, rows: 0,
            sums: vec![[0; 4]; width as usize],
            counts: vec![0; width as usize],
            out: Vec::with_capacity(width as usize * height as usize * 4),
        }
    }

    fn push_row(&mut self, pixel: impl Fn(usize) -> [u8; 4]) {
        for x in 0..self.source_width {
            let target = (x / self.factor) as usize;
            for (sum, value) in self.sums[target].iter_mut().zip(pixel(x as usize)) {
                *sum += u32::from(value);
            }
            self.counts[target] += 1;
        }
        self.rows += 1;
        if self.rows.is_multiple_of(self.factor) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        for (sum, count) in self.sums.iter_mut().zip(self.counts.iter_mut()) {
            if *count == 0 { continue; }
            self.out.extend(sum.map(|s| (s / *count) as u8));
            *sum = [0; 4];
            *count = 0;
        }
    }

    fn finish(mut self) -> Result<(Vec<u8>, u32, u32), String> {
        self.flush();
        if self.out.len() != self.width as usize * self.height as usize * 4 {
            return Err("the image is incomplete".to_string());
        }
        Ok((self.out, self.width, self.height))
    }
}

fn rgba_at(row: &[u8], channels: usize, x: usize) -> [u8; 4] {
    let p = &row[x * channels..(x + 1) * channels];
    match channels {
        1 => [p[0], p[0], p[0], 255],
        2 => [p[0], p[0], p[0], p[1]],
        3 => [p[0], p[1], p[2], 255],
        _ => [p[0], p[1], p[2], p[3]],
    }
}

fn pixel_buffer(rgba: &[u8], width: u32, height: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(rgba, width, height)
}

fn decode_jpeg(path: &Path) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let mut head = Vec::new();
    File::open(path).and_then(|f| f.take(128 * 1024).read_to_end(&mut head)).map_err(|e| e.to_string())?;
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = jpeg_decoder::Decoder::new(BufReader::new(file));
    decoder.set_max_decoding_buffer_size(64 * 1024 * 1024);
    decoder.read_info().map_err(|e| e.to_string())?;
    decoder.scale(MAX_SIDE as u16, MAX_SIDE as u16).map_err(|e| e.to_string())?;
    let data = decoder.decode().map_err(|e| e.to_string())?;
    let info = decoder.info().ok_or("missing image header")?;
    let channels = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => 1,
        jpeg_decoder::PixelFormat::RGB24 => 3,
        _ => return Err("this kind of JPEG is not supported".to_string()),
    };
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    let mut scaled = Downscaler::new(width, height);
    for row in data.chunks_exact(width as usize * channels) {
        scaled.push_row(|x| rgba_at(row, channels, x));
    }
    let (rgba, width, height) = scaled.finish()?;
    let (rgba, width, height) = orient(rgba, width, height, exif_orientation(&head));
    Ok(pixel_buffer(&rgba, width, height))
}

fn decode_png(path: &Path) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let (width, height, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    if width.max(height) > MAX_SOURCE_SIDE {
        return Err("the image is too large".to_string());
    }
    let channels = match reader.output_color_type().0 {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err("unsupported PNG".to_string()),
    };
    let mut scaled = Downscaler::new(width, height);
    if interlaced {
        if u64::from(width) * u64::from(height) > 16_000_000 {
            return Err("the interlaced image is too large".to_string());
        }
        let size = reader.output_buffer_size().ok_or("the image is too large")?;
        let mut frame = vec![0; size];
        reader.next_frame(&mut frame).map_err(|e| e.to_string())?;
        for row in frame.chunks_exact(width as usize * channels) {
            scaled.push_row(|x| rgba_at(row, channels, x));
        }
    } else {
        while let Some(row) = reader.next_row().map_err(|e| e.to_string())? {
            scaled.push_row(|x| rgba_at(row.data(), channels, x));
        }
    }
    let (rgba, width, height) = scaled.finish()?;
    Ok(pixel_buffer(&rgba, width, height))
}

fn exif_orientation(jpeg: &[u8]) -> u16 {
    find_orientation(jpeg).filter(|o| (1..=8).contains(o)).unwrap_or(1)
}

fn find_orientation(jpeg: &[u8]) -> Option<u16> {
    if jpeg.get(..2)? != [0xFF, 0xD8] { return None; }
    let mut at = 2;
    let tiff = loop {
        let header = jpeg.get(at..at + 4)?;
        if header[0] != 0xFF || header[1] == 0xDA { return None; }
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let body = jpeg.get(at + 4..at + 2 + length)?;
        if header[1] == 0xE1 && body.starts_with(b"Exif\0\0") { break &body[6..]; }
        at += 2 + length;
    };
    let little = tiff.get(..2)? == b"II";
    let short = |at: usize| {
        let b: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let (first, second) = (short(4)?, short(6)?);
    let (high, low) = if little { (second, first) } else { (first, second) };
    let ifd = (usize::from(high) << 16) | usize::from(low);
    for entry in 0..usize::from(short(ifd)?) {
        let at = ifd.checked_add(2 + entry * 12)?;
        if short(at)? == 0x0112 { return short(at.checked_add(8)?); }
    }
    None
}

fn orient(rgba: Vec<u8>, width: u32, height: u32, orientation: u16) -> (Vec<u8>, u32, u32) {
    if orientation <= 1 { return (rgba, width, height); }
    let (w, h) = (width as usize, height as usize);
    let (out_w, out_h) = if orientation >= 5 { (h, w) } else { (w, h) };
    let mut out = Vec::with_capacity(rgba.len());
    for y in 0..out_h {
        for x in 0..out_w {
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let from = (sy * w + sx) * 4;
            out.extend_from_slice(&rgba[from..from + 4]);
        }
    }
    (out, out_w as u32, out_h as u32)
}

#[cfg(target_os = "android")]
fn call_bridge(method: &str, path: &Path, mime: &str) -> Result<(), String> {
    use jni::objects::{JClass, JObject, JValue};
    use jni::{jni_sig, jni_str};
    let android = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(android.vm().cast()) };
    let started = vm.attach_current_thread(|env| -> Result<bool, jni::errors::Error> {
        let context = unsafe { JObject::from_raw(env, android.context().cast()) };
        let loader = env.call_method(&context, jni_str!("getClassLoader"), jni_sig!("()Ljava/lang/ClassLoader;"), &[])?.l()?;
        let name = env.new_string("com.opsdesk.drive.PreviewBridge")?;
        let class = env.call_method(&loader, jni_str!("loadClass"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[JValue::Object(name.as_ref())])?.l()?;
        let class = env.cast_local::<JClass>(class)?;
        let path = env.new_string(path.to_string_lossy())?;
        let mime = env.new_string(mime)?;
        let signature = jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z");
        let args = [JValue::Object(&context), JValue::Object(path.as_ref()), JValue::Object(mime.as_ref())];
        let method = if method == "share" { jni_str!("share") } else { jni_str!("open") };
        env.call_static_method(&class, method, signature, &args)?.z()
    }).map_err(|e| format!("Could not reach Android: {e}"))?;
    if started { Ok(()) } else { Err("No app could take this file".to_string()) }
}

#[cfg(not(target_os = "android"))]
fn call_bridge(_method: &str, _path: &Path, _mime: &str) -> Result<(), String> {
    Err("Opening and sharing files is only available on Android".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_stay_inside_their_directory() {
        assert_eq!(file_name_for(".."), "file");
        assert_eq!(file_name_for("../a.pdf"), ".._a.pdf");
        assert!(file_name_for(&format!("{}.pdf", "é".repeat(200))).len() <= 180);
    }

    #[test]
    fn exif_orientation_is_read_and_applied() {
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 34];
        jpeg.extend_from_slice(b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01");
        jpeg.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0]);
        assert_eq!(exif_orientation(&jpeg), 6);
        let (rgba, width, height) = orient(vec![1,1,1,1,2,2,2,2], 2, 1, 6);
        assert_eq!((width, height), (1, 2));
        assert_eq!(rgba, vec![1,1,1,1,2,2,2,2]);
    }
}
