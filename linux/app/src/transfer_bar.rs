//! The bar at the bottom while files are on their way. One batch at a time, in the order they were asked
//! for.

use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use adw::prelude::*;
use drive_desktop::transfers::{Meter, Outcome};
use gtk::glib::{self, clone};

use crate::work;

type Work = Box<dyn FnOnce(&Arc<Meter>) -> Outcome + Send>;

/// Files that go together.
pub struct Batch {
    /// Such as "Uploading".
    pub doing: &'static str,
    /// The name and size of each file.
    pub files: Vec<(String, u64)>,
    pub work: Work,
    /// Gets whether the person stopped it.
    pub then: Box<dyn FnOnce(Outcome, bool)>,
}

pub struct TransferBar {
    bar: gtk::Revealer,
    text: gtk::Label,
    progress: gtk::ProgressBar,
    waiting: RefCell<VecDeque<Batch>>,
    running: RefCell<Option<Arc<Meter>>>,
}

impl TransferBar {
    pub fn new() -> Rc<Self> {
        let text = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["caption"])
            .build();
        let progress = gtk::ProgressBar::builder().hexpand(true).build();
        progress.update_relation(&[gtk::accessible::Relation::LabelledBy(&[text.upcast_ref()])]);
        let lines = gtk::Box::new(gtk::Orientation::Vertical, 6);
        lines.set_valign(gtk::Align::Center);
        lines.append(&text);
        lines.append(&progress);
        let stop = gtk::Button::from_icon_name("window-close-symbolic");
        stop.set_tooltip_text(Some("Stop"));
        stop.set_valign(gtk::Align::Center);
        stop.add_css_class("flat");
        stop.add_css_class("circular");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("transfers");
        row.append(&lines);
        row.append(&stop);
        let bar = gtk::Revealer::builder()
            .child(&row)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();

        let this = Rc::new(Self {
            bar,
            text,
            progress,
            waiting: RefCell::default(),
            running: RefCell::default(),
        });
        stop.connect_clicked(clone!(
            #[weak]
            this,
            move |_| this.stop()
        ));
        this
    }

    pub fn widget(&self) -> &gtk::Revealer {
        &self.bar
    }

    pub fn is_busy(&self) -> bool {
        self.running.borrow().is_some()
    }

    /// Stops what is on its way, and forgets what waits.
    pub fn stop(&self) {
        self.waiting.borrow_mut().clear();
        if let Some(meter) = self.running.borrow().as_ref() {
            meter.stop();
        }
        self.text.set_text("Stopping…");
    }

    pub fn add(self: &Rc<Self>, batch: Batch) {
        self.waiting.borrow_mut().push_back(batch);
        if !self.is_busy() {
            // Set at once, so that two in a row do not start two.
            self.running.replace(Some(Arc::default()));
            let this = self.clone();
            glib::spawn_future_local(async move { this.run_all().await });
        }
    }

    async fn run_all(self: &Rc<Self>) {
        loop {
            // Not in the head of the loop, which would keep it borrowed.
            let Some(batch) = self.waiting.borrow_mut().pop_front() else { break };
            let meter = Arc::new(Meter::default());
            self.running.replace(Some(meter.clone()));
            let Batch { doing, files, work, then } = batch;
            self.show(doing, &files, &meter);
            self.bar.set_reveal_child(true);
            let shown = glib::timeout_add_local(Duration::from_millis(100), {
                let (this, meter) = (Rc::downgrade(self), meter.clone());
                move || {
                    let Some(this) = this.upgrade() else { return glib::ControlFlow::Break };
                    if !meter.is_stopped() {
                        this.show(doing, &files, &meter);
                    }
                    glib::ControlFlow::Continue
                }
            });
            let outcome = work::run({
                let meter = meter.clone();
                move || work(&meter)
            })
            .await;
            shown.remove();
            then(outcome, meter.is_stopped());
        }
        self.running.replace(None);
        self.bar.set_reveal_child(false);
    }

    fn show(&self, doing: &str, files: &[(String, u64)], meter: &Meter) {
        let at = meter.file();
        let name = files.get(at).map_or("", |(name, _)| name.as_str());
        let place = if files.len() > 1 { format!(" {} of {}", at + 1, files.len()) } else { String::new() };
        let more = match self.waiting.borrow().len() {
            0 => String::new(),
            _ => " · more to come".to_string(),
        };
        self.text.set_text(&format!("{doing}{place} · {name}{more}"));
        let all: u64 = files.iter().map(|(_, bytes)| bytes).sum();
        #[allow(clippy::cast_precision_loss)]
        self.progress.set_fraction(if all == 0 { 0.0 } else { (meter.bytes() as f64 / all as f64).min(1.0) });
    }
}
