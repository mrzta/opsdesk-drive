//! Small pictures of photos and videos: from this computer, from the drive, or made here from the whole
//! photo and then stored in the drive for the other devices. On the disk they stay sealed.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use drive_desktop::{
    photos::{belongs, is_video, Photo},
    transfers::at_once,
    DriveClient, DriveError,
};
use gtk::{
    gdk,
    glib::{self, clone},
    prelude::*,
};

use crate::{
    pictures::{decode, open_small, preview_of, Pixels, Small, PREVIEW},
    work,
};

/// In one request.
const AT_ONCE: usize = 60;
const REQUESTS: u32 = 2;
/// Whole photos that are fetched at the same time to make small ones of them.
const MAKING: u32 = 3;
/// Larger ones are not opened in memory.
const LARGEST_PHOTO: u64 = 50 * 1024 * 1024;
/// Bytes of pictures that are kept at hand.
const KEPT: usize = 192 * 1024 * 1024;

/// How large it is shown. For the smallest tiles, a quarter is enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    Normal,
    Small,
}

struct Wanted {
    photo: Photo,
    size: Size,
    /// Not any more, for example, if it was scrolled away.
    still: Box<dyn Fn() -> bool>,
    show: Box<dyn Fn(&gdk::Texture)>,
}

#[derive(Default)]
struct Kept {
    pictures: HashMap<(String, Size), gdk::Texture>,
    /// The oldest first.
    order: VecDeque<(String, Size)>,
    bytes: usize,
}

impl Kept {
    fn weight(picture: &gdk::Texture) -> usize {
        usize::try_from(picture.width() * picture.height() * 4).unwrap_or(0)
    }

    fn put(&mut self, key: (String, Size), picture: gdk::Texture) {
        self.bytes += Self::weight(&picture);
        if let Some(old) = self.pictures.insert(key.clone(), picture) {
            self.bytes -= Self::weight(&old);
        } else {
            self.order.push_back(key);
        }
        while self.bytes > KEPT
            && let Some(oldest) = self.order.pop_front()
        {
            if let Some(old) = self.pictures.remove(&oldest) {
                self.bytes -= Self::weight(&old);
            }
        }
    }
}

#[derive(Default)]
pub struct Previews {
    drive: RefCell<Option<Arc<DriveClient>>>,
    kept: RefCell<Kept>,
    waiting: RefCell<Vec<Wanted>>,
    to_make: RefCell<Vec<Wanted>>,
    requests: Cell<u32>,
    making: Cell<u32>,
    /// Those that this computer cannot make a picture of.
    without: RefCell<HashSet<String>>,
    soon: Cell<bool>,
}

/// The same as long as the contents are, so that a star or a new name fetches nothing again.
fn key(photo: &Photo, size: Size) -> (String, Size) {
    let id = if photo.content_id.is_empty() { &photo.node_id } else { &photo.content_id };
    (id.clone(), size)
}

impl Previews {
    /// Another drive, or none. Nothing of the last one stays in memory.
    pub fn set_drive(&self, drive: Option<Arc<DriveClient>>) {
        self.drive.replace(drive);
        self.kept.take();
        self.waiting.take();
        self.to_make.take();
        self.without.take();
    }

    /// The same, unless it is this one already.
    pub fn follow(&self, drive: &Arc<DriveClient>) {
        if !self.is_here(drive) {
            self.set_drive(Some(drive.clone()));
        }
    }

    pub fn ready(&self, photo: &Photo, size: Size) -> Option<gdk::Texture> {
        let kept = self.kept.borrow();
        kept.pictures.get(&key(photo, size)).or_else(|| kept.pictures.get(&key(photo, Size::Normal))).cloned()
    }

    /// Shows it now if it is at hand, or as soon as it is here.
    pub fn show(
        self: &Rc<Self>,
        photo: &Photo,
        size: Size,
        still: impl Fn() -> bool + 'static,
        show: impl Fn(&gdk::Texture) + 'static,
    ) {
        if let Some(picture) = self.ready(photo, size) {
            return show(&picture);
        }
        if !belongs(photo) || self.without.borrow().contains(&key(photo, size).0) {
            return;
        }
        let wanted = Wanted { photo: photo.clone(), size, still: Box::new(still), show: Box::new(show) };
        self.waiting.borrow_mut().push(wanted);
        self.go_on_soon();
    }

    /// With all others that are asked for at the same moment.
    fn go_on_soon(self: &Rc<Self>) {
        if !self.soon.replace(true) {
            glib::timeout_add_local_once(
                Duration::from_millis(20),
                clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || {
                        this.soon.set(false);
                        this.go_on();
                    }
                ),
            );
        }
    }

    fn go_on(self: &Rc<Self>) {
        let Some(drive) = self.drive.borrow().clone() else { return };
        while self.requests.get() < REQUESTS {
            let some = {
                let mut waiting = self.waiting.borrow_mut();
                waiting.retain(|wanted| (wanted.still)());
                // What came on screen last is what the person looks at now.
                let from = waiting.len().saturating_sub(AT_ONCE);
                waiting.split_off(from)
            };
            if some.is_empty() {
                break;
            }
            self.requests.set(self.requests.get() + 1);
            glib::spawn_future_local(self.clone().fetch(drive.clone(), some));
        }
        while self.making.get() < MAKING {
            let next = {
                let mut to_make = self.to_make.borrow_mut();
                to_make.retain(|wanted| (wanted.still)());
                to_make.pop()
            };
            let Some(next) = next else { break };
            self.making.set(self.making.get() + 1);
            glib::spawn_future_local(self.clone().make(drive.clone(), next));
        }
    }

    fn is_here(&self, drive: &Arc<DriveClient>) -> bool {
        self.drive.borrow().as_ref().is_some_and(|here| Arc::ptr_eq(here, drive))
    }

    fn put(&self, wanted: &Wanted, small: &Small) {
        let picture = small.texture();
        self.kept.borrow_mut().put(key(&wanted.photo, wanted.size), picture.clone());
        if (wanted.still)() {
            (wanted.show)(&picture);
        }
    }

    async fn fetch(self: Rc<Self>, drive: Arc<DriveClient>, some: Vec<Wanted>) {
        let sizes: HashMap<String, Size> =
            some.iter().map(|wanted| (wanted.photo.node_id.clone(), wanted.size)).collect();
        let found = work::run({
            let drive = drive.clone();
            move || {
                let found = drive.photo_previews(sizes.keys().cloned().collect())?;
                let opened = at_once(found, |preview| {
                    open_small(&preview.picture, sizes.get(&preview.node_id) == Some(&Size::Small))
                });
                let opened = opened.into_iter().filter_map(|(preview, small)| Some((preview.node_id, small?)));
                Ok::<HashMap<String, Small>, DriveError>(opened.collect())
            }
        })
        .await;
        self.requests.set(self.requests.get() - 1);
        if !self.is_here(&drive) {
            return;
        }
        // Without an answer they are asked for again when they come on screen the next time.
        if let Ok(found) = found {
            for wanted in some {
                match found.get(&wanted.photo.node_id) {
                    Some(small) => self.put(&wanted, small),
                    // A video needs a player to be opened. The phone makes its picture.
                    None if is_video(&wanted.photo) || wanted.photo.size_bytes > LARGEST_PHOTO => {}
                    None => self.to_make.borrow_mut().push(wanted),
                }
            }
        }
        self.go_on();
    }

    /// From the whole photo, once for all devices.
    async fn make(self: Rc<Self>, drive: Arc<DriveClient>, wanted: Wanted) {
        let (id, half) = (wanted.photo.node_id.clone(), wanted.size == Size::Small);
        let made = work::run({
            let drive = drive.clone();
            move || {
                let whole = drive.preview_file(id.clone())?;
                let Some(picture) = decode(&whole.data, PREVIEW) else { return Ok(None) };
                if let Some(preview) = preview_of(&picture) {
                    // It is only missed for speed, and is made again later.
                    let _ = drive.store_photo_preview(id, preview.clone());
                    if half {
                        return Ok(open_small(&preview, true));
                    }
                }
                Ok::<_, DriveError>(Some(Small::Pixels(Pixels::of(&picture))))
            }
        })
        .await;
        self.making.set(self.making.get() - 1);
        if !self.is_here(&drive) {
            return;
        }
        match made {
            Ok(Some(small)) => self.put(&wanted, &small),
            Ok(None) => drop(self.without.borrow_mut().insert(key(&wanted.photo, wanted.size).0)),
            Err(_) => {}
        }
        self.go_on();
    }
}
