//! What the desktop does for this program: the keyring, messages, and telling it to stop.

use std::{
    collections::HashMap,
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::Duration,
};

use drive_desktop::{keyring, session::Session, APP_ID, APP_NAME};

/// Lets this thread wait for something that others work on.
pub fn wait_for<T>(work: impl Future<Output = T>) -> T {
    struct Awake(Thread);
    impl Wake for Awake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Awake(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut work = pin!(work);
    loop {
        if let Poll::Ready(done) = work.as_mut().poll(&mut context) {
            return done;
        }
        // In case the desktop never answers, look again now and then.
        thread::park_timeout(Duration::from_secs(1));
    }
}

pub enum SignIn {
    Here(Session),
    /// The keyring is not open, or not there yet.
    Locked,
    Nobody,
}

/// Asks the person nothing, as this runs behind their back.
pub fn sign_in() -> SignIn {
    match wait_for(keyring::load_quietly()) {
        Ok(Some(Some(session))) => SignIn::Here(session),
        Ok(Some(None)) => SignIn::Nobody,
        Ok(None) | Err(_) => SignIn::Locked,
    }
}

/// Shows a message, which opens the app when it is clicked. It holds no names of files.
pub fn tell(text: &str) {
    let shown = wait_for(async {
        let bus = zbus::Connection::session().await?;
        let hints: HashMap<&str, zbus::Variant<'_>> = HashMap::from([("desktop-entry", APP_ID.into())]);
        let actions: Vec<&str> = Vec::new();
        bus.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(APP_NAME, 0u32, APP_ID, APP_NAME, text, actions, hints, -1i32),
        )
        .await
    });
    if let Err(err) = shown {
        eprintln!("could not show a message: {err}");
    }
}

/// Calls `stop` once when this program is asked to end. Has to come before any other thread is started, as
/// those take over what is set here.
pub fn when_asked_to_stop(stop: impl FnOnce() + Send + 'static) {
    // SAFETY: the set is made by the first call, and the others only read it.
    let signals = unsafe {
        let mut signals = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&raw mut signals);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&raw mut signals, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const signals, std::ptr::null_mut());
        signals
    };
    thread::spawn(move || {
        let mut which = 0;
        // SAFETY: both are valid for the whole call.
        while unsafe { libc::sigwait(&raw const signals, &raw mut which) } != 0 {}
        stop();
    });
}
